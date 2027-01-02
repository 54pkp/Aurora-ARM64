//! The overlay drawn inside the game (see `crates/steamclient/src/overlay`).
//!
//! When a game we started draws the overlay itself, its DLL connects over a
//! pipe. We run the overlay's UI (the same code as the window overlay in
//! `overlay.rs`) in a separate egui context with the game's mouse and
//! keyboard as input, and send the resulting triangles and textures back for
//! the DLL to draw on top of the game's frames.

use client::ingame::Conn;
use client::ingame::wire::{self, FromGame, Input, ToGame};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, Vec2};
use model::AppId;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct PollResult {
    pub alive: bool,
    pub opened: Option<bool>,
    pub fps: Option<u32>,
    pub screenshot_saved: Option<bool>,
    pub screenshot_rgb: Option<(u32, u32, Vec<u8>)>,
}

const MAX_SCREENSHOT_BYTES: usize = 64 * 1024 * 1024;
const INITIAL_SCREENSHOT_CAPACITY: usize = 1024 * 1024;

#[derive(Default)]
struct ScreenshotAssembler {
    active: Option<ScreenshotStream>,
}

struct ScreenshotStream {
    width: u32,
    height: u32,
    expected_bytes: usize,
    rgb: Vec<u8>,
    failed: bool,
}

impl ScreenshotAssembler {
    fn start(&mut self, width: u32, height: u32) {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(3));
        if let Some(expected_bytes) = expected.filter(|&c| c > 0 && c <= MAX_SCREENSHOT_BYTES) {
            self.active = Some(ScreenshotStream {
                width,
                height,
                expected_bytes,
                rgb: Vec::with_capacity(expected_bytes.min(INITIAL_SCREENSHOT_CAPACITY)),
                failed: false,
            });
        } else {
            self.active = Some(ScreenshotStream {
                width: 0,
                height: 0,
                expected_bytes: 0,
                rgb: Vec::new(),
                failed: true,
            });
        }
    }

    fn push_chunk(&mut self, chunk: &[u8]) {
        let Some(stream) = self.active.as_mut() else { return };
        if stream.failed {
            return;
        }
        if stream.rgb.len().saturating_add(chunk.len()) <= stream.expected_bytes {
            stream.rgb.extend_from_slice(chunk);
        } else {
            stream.rgb.clear();
            stream.failed = true;
        }
    }

    fn finish(&mut self) -> Option<Result<(u32, u32, Vec<u8>), ()>> {
        let stream = self.active.take()?;
        if !stream.failed && stream.expected_bytes > 0 && stream.rgb.len() == stream.expected_bytes {
            Some(Ok((stream.width, stream.height, stream.rgb)))
        } else {
            Some(Err(()))
        }
    }

    fn clear(&mut self) {
        self.active = None;
    }
}


const PUBLIC_SHOT_TTL: Duration = Duration::from_secs(5);
const PUBLIC_SHOT_MAX_PACKETS: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PublicShotBinding {
    scope: Scope,
    foreground_lease: (u64, u32),
    connection: u64,
    chain: u64,
    size: (u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PublicShotTicket {
    binding: PublicShotBinding,
    request: u64,
}

struct PublicShotStream {
    expected: usize,
    rgb: Vec<u8>,
}

struct PendingPublicShot {
    ticket: PublicShotTicket,
    expires: Instant,
    stream: Option<PublicShotStream>,
    packets: usize,
    result: Option<Result<(u32, u32, Vec<u8>), ()>>,
}

impl PendingPublicShot {
    fn receive_packet(&mut self, m: FromGame) -> Result<(),()> {
        self.packets += 1;
        if self.packets > PUBLIC_SHOT_MAX_PACKETS { return Err(()); }
        match m {
            FromGame::PublicShotStart { width, height, .. } => {
                if self.stream.is_some() || (width,height) != self.ticket.binding.size { return Err(()); }
                let expected = public_rgb_len(width,height).ok_or(())?;
                let mut rgb = Vec::new();
                rgb.try_reserve_exact(expected).map_err(|_| ())?;
                self.stream = Some(PublicShotStream { expected, rgb });
            }
            FromGame::PublicShotChunk { offset, bytes, .. } => {
                let stream = self.stream.as_mut().ok_or(())?;
                if bytes.is_empty() || bytes.len() > wire::PUBLIC_SHOT_MAX_CHUNK_BYTES
                    || offset as usize != stream.rgb.len()
                    || stream.rgb.len().checked_add(bytes.len()).is_none_or(|n| n > stream.expected)
                { return Err(()); }
                stream.rgb.extend_from_slice(&bytes);
            }
            FromGame::PublicShotEnd { ok, .. } => {
                let stream = self.stream.take().ok_or(())?;
                if !ok || stream.rgb.len() != stream.expected { return Err(()); }
                let (width,height) = self.ticket.binding.size;
                self.result = Some(Ok((width,height,stream.rgb)));
            }
            _ => return Err(()),
        }
        Ok(())
    }
}

#[derive(Default)]
struct PublicShotState {
    // Only the dedicated transport's explicit Ready can populate this.
    ready: Option<(u64, u64)>,
    last_request: u64,
    active: Option<PendingPublicShot>,
}

fn public_rgb_len(width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 || width > 3840 || height > 2160 { return None; }
    (width as usize).checked_mul(height as usize)?.checked_mul(3)
        .filter(|n| *n <= wire::PUBLIC_SHOT_MAX_RGB)
}

impl PublicShotState {
    fn claim_request(&mut self, request: u64) -> bool {
        // A rejected explicit operation may not be retried every repaint.
        if request == 0 || request <= self.last_request { return false; }
        self.last_request = request;
        if self.active.as_ref().is_some_and(|p| p.result.as_ref().is_some_and(|r| r.is_err())) {
            self.active = None;
        }
        self.active.is_none()
    }

    fn submit(&mut self, binding: PublicShotBinding, request: u64, now: Instant) {
        self.active = Some(PendingPublicShot {
            ticket: PublicShotTicket { binding, request },
            expires: now + PUBLIC_SHOT_TTL,
            stream: None,
            packets: 0,
            result: None,
        });
    }

    /// An invalidated ticket can surface exactly one explicit failure but
    /// cannot retain any RGB, even if a successful result was already queued.
    fn fail(&mut self) -> Option<PublicShotTicket> {
        let p = self.active.as_mut()?;
        if p.result.as_ref().is_some_and(|r| r.is_err()) { return None; }
        p.stream = None;
        p.result = Some(Err(()));
        Some(p.ticket)
    }

    fn revalidate(&mut self, binding: Option<PublicShotBinding>, now: Instant) -> Option<PublicShotTicket> {
        if self.active.as_ref().is_some_and(|p| Some(p.ticket.binding) != binding || now >= p.expires) {
            return self.fail();
        }
        None
    }

    fn receive(&mut self, m: FromGame, binding: Option<PublicShotBinding>, now: Instant) -> Option<PublicShotTicket> {
        if let Some(t) = self.revalidate(binding, now) { return Some(t); }
        let Some(p) = self.active.as_mut() else { return None };
        let (connection, chain, request) = match &m {
            FromGame::PublicShotStart { connection, chain, request, .. }
            | FromGame::PublicShotChunk { connection, chain, request, .. }
            | FromGame::PublicShotEnd { connection, chain, request, .. } => (*connection, *chain, *request),
            _ => return None,
        };
        if (connection, chain, request) != (p.ticket.binding.connection, p.ticket.binding.chain, p.ticket.request) {
            return None; // unsolicited/stale packets cannot poison a newer ticket
        }
        if p.result.is_some() { return None; }
        if p.receive_packet(m).is_err() { return self.fail(); }
        None
    }

    fn take(&mut self, request: u64) -> Option<Result<(u32,u32,Vec<u8>),()>> {
        if self.active.as_ref().is_none_or(|p| p.ticket.request != request || p.result.is_none()) {
            return None;
        }
        self.active.take()?.result
    }
}

#[derive(Clone)]
struct WakeGate {
    alive: Arc<AtomicBool>,
    wake_at: Arc<Mutex<Option<Instant>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WakeStatus {
    Idle,
    Due,
    Defer(Duration),
}

impl WakeGate {
    fn new() -> Self {
        Self {
            alive: Arc::new(AtomicBool::new(true)),
            wake_at: Arc::new(Mutex::new(None)),
        }
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Record an earliest repaint timestamp if this session is still alive.
    /// Returns `false` once deactivated so stale egui contexts never busy-wake
    /// the main window after game exit.
    fn schedule(&self, at: Instant) -> bool {
        if !self.is_alive() {
            return false;
        }
        let mut slot = self.wake_at.lock().unwrap_or_else(|e| e.into_inner());
        if !self.is_alive() {
            *slot = None;
            return false;
        }
        if slot.is_none_or(|s| at < s) {
            *slot = Some(at);
        }
        true
    }

    /// Seed a visible frame for a fresh renderer or after sending a clear.
    /// Passive HUD/toasts can already be visible without an input or size edge.
    fn prepare_visible_frame(&self, sent_empty: &mut bool, last_run: Option<Instant>) {
        if *sent_empty || last_run.is_none() {
            *sent_empty = false;
            self.wake_now();
        }
    }

    fn wake_now(&self) -> bool {
        self.schedule(Instant::now())
    }

    fn clear(&self) {
        *self.wake_at.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn deactivate(&self) {
        self.alive.store(false, Ordering::Release);
        self.clear();
    }

    fn check_due(&self, last_run: Option<Instant>, now: Instant) -> WakeStatus {
        if !self.is_alive() {
            return WakeStatus::Idle;
        }
        let Some(at) = *self.wake_at.lock().unwrap_or_else(|e| e.into_inner()) else {
            return WakeStatus::Idle;
        };
        // At most ~60 frames a second.
        let earliest = last_run.map(|t| t + Duration::from_millis(15)).unwrap_or(now);
        let at = at.max(earliest);
        if at <= now {
            WakeStatus::Due
        } else {
            WakeStatus::Defer(at - now)
        }
    }
}

use crate::overlay::{
    ManagedRenderIntent as Intent, ManagedRenderLane as LaneStatus, ManagedRenderPhase as Phase,
    ManagedRenderScope as Scope, ManagedRenderStatus as Status,
};
use wire::{
    RenderAdmission as Admission, RenderLane as Lane, RenderReply as Reply, RenderTicket as Ticket,
};
#[derive(Clone, Copy)]
struct Offer {
    connection: u64,
    chain: u64,
    available: [bool; 2],
    tearing: bool,
    at: Instant,
}
#[derive(Clone, Copy)]
struct Request {
    t: Ticket,
    target: u32,
    phase: Phase,
    sequence: u64,
    proof: Option<Reply>,
    at: Instant,
    sent: Instant,
}
#[derive(Default)]
struct RenderHost {
    offer: Option<Offer>,
    half_observation: Option<(u64, u64, wire::HalfRateReason, Instant)>,
    half_grant_observation: Option<(Ticket, wire::HalfRateReason, Instant)>,
    scope: Option<Scope>,
    foreground_lease: Option<(u64, u32)>,
    requests: [Option<Request>; 2],
    ready: [Option<(u64, u64, u64)>; 2],
    tearing: Option<Request>,
    tear_ready: Option<(u64,u64,u64)>,
    tear_sequence: Option<(u64,u64,u64)>, // connection + chain, also across On/Off tickets
    next: u64,
}
impl RenderHost {
    fn receive(&mut self, m: FromGame, connection: Option<u64>, now: Instant) {
        match m {
            FromGame::RenderOffer {
                connection: c,
                chain,
                half_rate,
                pacing,
                tearing,
            } if Some(c) == connection && c != 0 && chain != 0 => {
                if self
                    .offer
                    .is_some_and(|old| old.connection == c && (chain < old.chain || now < old.at))
                {
                    return;
                }
                if self.offer.is_none_or(|old| (old.connection, old.chain) != (c, chain))
                    || !(half_rate || pacing || tearing) {
                    self.half_observation = None;
                    self.half_grant_observation = None;
                }
                self.offer = Some(Offer {
                    connection: c,
                    chain,
                    available: [half_rate, pacing],
                    tearing,
                    at: now,
                });
            }
            FromGame::HalfRateReadback { connection: c, chain, ticket, reason }
                if Some(c) == connection && self.offer.is_some_and(|o|
                    o.connection == c && o.chain == chain && now.checked_duration_since(o.at)
                        .is_some_and(|age| age < PROBE_TTL)) =>
            {
                if let Some(t) = ticket {
                    if self.requests[0].is_some_and(|r| r.t == t && r.target == 1
                        && matches!(r.phase, Phase::Armed | Phase::Observed) && now >= r.at)
                        && self.half_grant_observation.is_none_or(|(_, _, at)| now >= at) {
                        self.half_grant_observation = Some((t, reason, now));
                    }
                } else if !reason.requires_ticket() && self.half_observation.is_none_or(|(_,_,_,at)| now >= at) {
                    self.half_observation = Some((c, chain, reason, now));
                }
                // No observation advances r.at, proof/sequence, or a lease.
            }
            FromGame::RenderReply(t, reply) if Some(t.connection_generation) == connection => {
                let (lane, sequence) = match reply {
                    Reply::Admission(Lane::WaylandTearing,_) | Reply::TearingHintSent{..} => {
                        self.receive_tearing(t,reply,now);return;
                    }
                    Reply::Admission(l @ (Lane::HalfRate | Lane::FramePacing), _) => (l,0),
                    Reply::Shaded {
                        submit_sequence,
                        fragment_width,
                        fragment_height,
                        covered_draws,
                        ..
                    } if submit_sequence != 0
                        && covered_draws > 0
                        && matches!((fragment_width, fragment_height), (2, 1) | (1, 2)) =>
                    {
                        (Lane::HalfRate, submit_sequence)
                    }
                    Reply::Paced {
                        present_sequence,
                        waited_ns,
                        interval_ns,
                        present_result,
                        per_chain_result,
                        ..
                    } if present_sequence != 0
                        && waited_ns != 0
                        && interval_ns != 0
                        && matches!(present_result, 0 | 1000001003)
                        && per_chain_result.is_none_or(|r| matches!(r, 0 | 1000001003)) =>
                    {
                        (Lane::FramePacing, present_sequence)
                    }
                    _ => return,
                };
                let Some(r) = self.requests[lane as usize].as_mut() else {
                    return;
                };
                if now.checked_duration_since(r.at).is_none_or(|age| age >= Duration::from_millis(2500))
                    || r.t != t
                    || !matches!(r.phase, Phase::Requested | Phase::Armed | Phase::Observed)
                {
                    return;
                }
                if self.offer.is_none_or(|o| {
                    o.chain != t.chain_generation
                        || o.connection != t.connection_generation
                        || now.checked_duration_since(o.at).is_none_or(|age| age >= PROBE_TTL)
                }) {
                    return;
                }
                match reply {
                    Reply::Admission(_, a) => {
                        let next = match a {
                            Admission::Armed if r.target != 0 && r.phase == Phase::Requested => {
                                Phase::Armed
                            }
                            Admission::Rejected => Phase::Rejected,
                            Admission::NextLaunchRequired => Phase::NextLaunchRequired,
                            Admission::Released if r.target == 0 => Phase::Released,
                            _ => return,
                        };
                        if lane == Lane::HalfRate && next != Phase::Armed { self.half_grant_observation = None; }
                        r.phase = next;
                        r.proof = None;
                        r.sequence = 0;
                    }
                    _ => {
                        if r.target == 0
                            || !matches!(r.phase, Phase::Armed | Phase::Observed)
                            || sequence <= r.sequence
                        {
                            return;
                        }
                        if let Reply::Paced { target_fps, .. } = reply
                            && target_fps != r.target
                        {
                            return;
                        }
                        r.sequence = sequence;
                        r.proof = Some(reply);
                        r.phase = Phase::Observed;
                    }
                }
                r.at = now;
            }
            _ => {}
        }
    }
    fn receive_tearing(&mut self,t:Ticket,reply:Reply,now:Instant) {
        let Some(o)=self.offer else {return;};
        let Some(r)=self.tearing.as_mut() else {return;};
        if r.t!=t || (o.connection,o.chain)!=(t.connection_generation,t.chain_generation)
            || now.checked_duration_since(o.at).is_none_or(|age|age>=PROBE_TTL)
            || now.checked_duration_since(r.at).is_none_or(|age|age>=Duration::from_millis(2500)
                && !(r.phase==Phase::Observed && matches!(reply,Reply::Admission(Lane::WaylandTearing,Admission::Rejected))))
            || !self.scope.is_some_and(|s| (s.playing_revision,s.output_generation)
                ==(t.launch_generation,t.output_generation)){return;}
        match reply {
            Reply::Admission(Lane::WaylandTearing,Admission::Rejected)
                if matches!(r.phase,Phase::Requested | Phase::Armed | Phase::Observed) => {
                r.phase=Phase::Rejected;r.proof=None;r.sequence=0;
            }
            Reply::Admission(Lane::WaylandTearing,Admission::Armed) if r.phase==Phase::Requested
                && (r.target==0 || o.tearing) => r.phase=Phase::Armed,
            Reply::TearingHintSent{submit_sequence,allow} if r.phase==Phase::Armed
                && submit_sequence>r.sequence && u32::from(allow)==r.target
                && !self.tear_sequence.is_some_and(|(c,k,n)| (c,k)==(o.connection,o.chain) && submit_sequence<=n)
                && (!allow || o.tearing) => {
                self.tear_sequence=Some((o.connection,o.chain,submit_sequence));
                r.sequence=submit_sequence;r.proof=Some(reply);
                // "Observed" here records sending an owned surface hint, not scanout.
                r.phase=if allow {Phase::Observed} else {Phase::Released};
            }
            _=>return,
        }
        r.at=now;
    }
    fn withdraw_tearing(&mut self,send:&mut impl FnMut(ToGame)->bool){
        if let Some(r)=self.tearing.take() && r.target!=0 && let Some(id)=self.next_request(){
            send(ToGame::RenderRequest{ticket:Ticket{request_id:id,..r.t},
                lane:Lane::WaylandTearing,target:0});
        }
        self.tear_ready=None;
    }
    fn drive_tearing(&mut self,wanted:Option<(Scope,bool)>,connection:Option<u64>,now:Instant,
                     mut send:impl FnMut(ToGame)->bool)->Option<LaneStatus>{
        let offer=self.offer.filter(|o|Some(o.connection)==connection && connection.is_some()
            && now.checked_duration_since(o.at).is_some_and(|age|age<PROBE_TTL));
        let Some(((scope,allow),o))=wanted.filter(|(s,_)|Some(*s)==self.scope).zip(offer) else{
            self.withdraw_tearing(&mut send);return None;
        };
        if self.tearing.is_some_and(|r| (r.t.connection_generation,r.t.chain_generation,
               r.t.launch_generation,r.t.output_generation)!=(o.connection,o.chain,scope.playing_revision,scope.output_generation)){
            self.withdraw_tearing(&mut send);
        }
        let target=u32::from(o.tearing && allow);
        let old=self.tearing;
        if old.map_or(target!=0,|r| r.target!=target){
            let t=Ticket{connection_generation:o.connection,launch_generation:scope.playing_revision,
                output_generation:scope.output_generation,chain_generation:o.chain,request_id:self.next_request()?};
            let ok=send(ToGame::RenderRequest{ticket:t,lane:Lane::WaylandTearing,target});
            self.tearing=Some(Request{t,target,phase:if ok {Phase::Requested}else{Phase::Rejected},
                sequence:0,proof:None,at:now,sent:now});
        } else if let Some(mut r)=old {
            if matches!(r.phase,Phase::Requested | Phase::Armed)
                && now.checked_duration_since(r.at).is_none_or(|age|age>=Duration::from_millis(2500)){
                self.withdraw_tearing(&mut send);
                r.phase=Phase::TimedOut;r.proof=None;r.sequence=0;
            } else if matches!(r.phase,Phase::Requested | Phase::Armed | Phase::Observed)
                && now.checked_duration_since(r.sent).is_some_and(|age|age>=Duration::from_millis(450)){
                // Heartbeats refresh the lease, never the evidence timestamp.
                if !send(ToGame::RenderRequest{ticket:r.t,lane:Lane::WaylandTearing,target:r.target}){
                    r.phase=Phase::Rejected;r.proof=None;r.sequence=0;
                }
                r.sent=now;
            }
            self.tearing=Some(r);
        }
        if let Some(r)=self.tearing{
            return Some(LaneStatus{connection_generation:o.connection,resource_generation:o.chain,
                request_id:r.t.request_id,target:r.target,phase:r.phase,sequence:r.sequence,evidence:r.proof,
                received_at: None, half_rate_reason: None});
        }
        if self.tear_ready.is_none_or(|(c,k,_)|(c,k)!=(o.connection,o.chain)){
            let id=self.next_request()?;self.tear_ready=Some((o.connection,o.chain,id));
        }
        Some(LaneStatus{connection_generation:o.connection,resource_generation:o.chain,
            request_id:self.tear_ready?.2,phase:if o.tearing{Phase::Ready}else{Phase::Unavailable},..Default::default()})
    }
    fn next_request(&mut self) -> Option<u64> {
        self.next = self.next.checked_add(1)?;
        Some(self.next)
    }
    fn withdraw(&mut self, mut send: impl FnMut(ToGame) -> bool) {
        self.withdraw_tearing(&mut send);
        for (i, lane) in [(0, Lane::HalfRate), (1, Lane::FramePacing)] {
            if let Some(r) = self.requests[i].take()
                && r.target != 0
                && let Some(id) = self.next_request()
            {
                send(ToGame::RenderRequest {
                    ticket: Ticket {
                        request_id: id,
                        ..r.t
                    },
                    lane,
                    target: 0,
                });
            }
        }
        self.scope = None;
        self.half_observation = None;
        self.half_grant_observation = None;
        self.foreground_lease = None;
        self.ready = [None; 2];
    }
    fn sync(
        &mut self,
        wanted: Option<Intent>,
        connection: Option<u64>,
        now: Instant,
        mut send: impl FnMut(ToGame) -> bool,
    ) -> Option<(Scope, Status)> {
        let offer = self.offer.filter(|o| {
            Some(o.connection) == connection
                && now.checked_duration_since(o.at).is_some_and(|age| age < PROBE_TTL)
        });
        let Some((intent, o)) = wanted.zip(offer) else {
            self.withdraw(&mut send);
            return None;
        };
        if self.scope != Some(intent.scope)
            || self.foreground_lease != Some(intent.foreground_lease)
            || self.requests.iter().flatten().any(|r| {
                r.t.chain_generation != o.chain || r.t.connection_generation != o.connection
            })
        {
            self.withdraw(&mut send);
        }
        self.scope = Some(intent.scope);
        self.foreground_lease = Some(intent.foreground_lease);
        let mut status = [LaneStatus::default(); 2];
        for (i, lane) in [(0, Lane::HalfRate), (1, Lane::FramePacing)] {
            let policy = intent.no_frame_generation && (i == 0 || intent.no_external_limiter);
            let desired = if i == 0 {
                u32::from(intent.half_rate)
            } else {
                intent.target_fps.unwrap_or(0)
            };
            let can = o.available[i] && policy && wire::supported_target(lane, desired);
            let target = if can { desired } else { 0 };
            // After an acknowledged Off expires as evidence, expose fresh
            // capability rather than reissuing Off or greying a supported lane.
            // Its readiness watermark must be newer than the retired receipt.
            if target == 0 && self.requests[i].is_some_and(|r| {
                r.phase == Phase::Released && now.checked_duration_since(r.at)
                    .is_none_or(|age| age >= crate::bigpicture::quick_access::perf_profile::NATIVE_RENDER_FRESH)
            }) {
                self.requests[i] = None;
                self.ready[i] = None;
            }
            let current = self.requests[i];
            if current.is_some_and(|r| r.target != target) || (current.is_none() && target != 0) {
                if i == 0 { self.half_grant_observation = None; }
                let id = self.next_request()?;
                let t = Ticket {
                    connection_generation: o.connection,
                    launch_generation: intent.scope.playing_revision,
                    output_generation: intent.scope.output_generation,
                    chain_generation: o.chain,
                    request_id: id,
                };
                let ok = send(ToGame::RenderRequest {
                    ticket: t,
                    lane,
                    target,
                });
                self.requests[i] = Some(Request {
                    t,
                    target,
                    phase: if ok {
                        Phase::Requested
                    } else {
                        Phase::Rejected
                    },
                    sequence: 0,
                    proof: None,
                    at: now,
                    sent: now,
                });
            } else if let Some(mut r) = current {
                if matches!(r.phase, Phase::Requested | Phase::Armed | Phase::Observed) {
                    if now.saturating_duration_since(r.at) >= Duration::from_millis(2500) {
                        if r.target != 0
                            && let Some(id) = self.next_request()
                        {
                            send(ToGame::RenderRequest {
                                ticket: Ticket {
                                    request_id: id,
                                    ..r.t
                                },
                                lane,
                                target: 0,
                            });
                        }
                        // A known driver rejection is different from mere absence of
                        // a draw/submit opportunity. Neither is application proof.
                        r.phase = if i == 0 && self.half_grant_observation.is_some_and(|(t, why, at)|
                            t == r.t && why == wire::HalfRateReason::VariantFailed
                                && now.checked_duration_since(at).is_some_and(|age| age < PROBE_TTL)) {
                            Phase::Rejected
                        } else { Phase::TimedOut };
                        r.proof = None;
                        r.sequence = 0;
                    } else if r.target != 0
                        && now.saturating_duration_since(r.sent) >= Duration::from_millis(450)
                    {
                        if !send(ToGame::RenderRequest {
                            ticket: r.t,
                            lane,
                            target: r.target,
                        }) {
                            r.phase = Phase::Rejected;
                            r.proof = None;
                            r.sequence = 0;
                        }
                        r.sent = now;
                    }
                    self.requests[i] = Some(r);
                }
            }
            if self.ready[i].is_none_or(|(c, k, _)| (c, k) != (o.connection, o.chain)) {
                let ready_id = self.next_request()?;
                self.ready[i] = Some((o.connection, o.chain, ready_id));
            }
            status[i] = if let Some(r) = self.requests[i] {
                LaneStatus {
                    connection_generation: o.connection,
                    resource_generation: o.chain,
                    request_id: r.t.request_id,
                    phase: r.phase,
                    target: r.target,
                    sequence: r.sequence,
                    evidence: r.proof,
                    received_at: matches!(r.phase, Phase::Observed | Phase::Released).then_some(r.at),
                    half_rate_reason: None,
                }
            } else {
                LaneStatus {
                    connection_generation: o.connection,
                    resource_generation: o.chain,
                    request_id: self.ready[i]?.2,
                    target,
                    phase: if can {
                        Phase::Ready
                    } else {
                        Phase::Unavailable
                    },
                    ..Default::default()
                }
            };
            if i == 0 && policy && !matches!(status[i].phase, Phase::Observed | Phase::Released | Phase::NextLaunchRequired) {
                let grant = self.half_grant_observation.filter(|(t, _, at)|
                    self.requests[0].is_some_and(|r| r.t == *t && r.target == 1)
                        && now.checked_duration_since(*at).is_some_and(|age| age < PROBE_TTL))
                    .map(|(_, why, at)| (why, at));
                let snapshot = self.half_observation.filter(|(c,k,_,at)| (*c,*k)==(o.connection,o.chain)
                    && now.checked_duration_since(*at).is_some_and(|age| age < PROBE_TTL))
                    .map(|(_,_,why,at)| (why,at));
                // A pre-grant snapshot must not stand in for a currently
                // authorized draw opportunity or a real submission receipt.
                status[i].half_rate_reason = grant.or_else(|| {
                    (matches!(status[i].phase, Phase::Ready | Phase::Unavailable | Phase::TimedOut)
                        || status[i].target == 0).then_some(snapshot).flatten()
                });
            }
        }
        Some((
            intent.scope,
            Status {
                half_rate: status[0],
                frame_pacing: status[1],
            },
        ))
    }
}

/// Sequence numbers count successful presentation API calls, not panel scanouts.
/// The first interval ends at last_sequence - (intervals_us.len() - 1); gaps
/// between requested batches must not be drawn as contiguous samples.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PresentIntervals {
    pub(crate) connection_generation: u64,
    pub(crate) chain_generation: u64,
    pub(crate) last_sequence: u64,
    pub(crate) intervals_us: Vec<u32>,
}

type PresentScope = (Scope, u64, u64);
const PROBE_TTL: Duration = Duration::from_micros(wire::PRESENT_TTL_US as u64);
#[derive(Default)]
struct PresentTracker {
    scope: Option<PresentScope>,
    next: u64,
    high: u64,
    pending: Option<(Ticket, Instant)>,
    sample: Option<(Instant, PresentIntervals)>,
    last_clock: Option<Instant>,
}
impl PresentTracker {
    fn drive(&mut self, scope: Option<PresentScope>, now: Instant, wanted: bool,
             mut send: impl FnMut(ToGame) -> bool) {
        let rollback = self.last_clock.is_some_and(|prev| now < prev);
        self.last_clock = Some(now);
        if self.scope != scope || rollback {
            self.scope = scope;
            self.pending = None; self.sample = None; self.high = 0;
        }
        if self.sample.as_ref().is_some_and(|(at,_)| now.checked_duration_since(*at)
            .is_none_or(|age| age >= PROBE_TTL)) { self.sample = None; }
        if self.pending.is_some_and(|(_,at)| now.checked_duration_since(at)
            .is_none_or(|age| age >= PROBE_TTL)) { self.pending = None; }
        let Some((s, connection_generation, chain_generation)) = self.scope else { return };
        if rollback || !wanted || self.pending.is_some() || s.playing_revision == 0
            || s.output_generation == 0 || connection_generation == 0 || chain_generation == 0 { return; }
        let Some(id) = self.next.checked_add(1) else {return};
        self.next = id;
        let t = Ticket { connection_generation, chain_generation, launch_generation:s.playing_revision,
            output_generation:s.output_generation, request_id:id };
        if send(ToGame::RenderRequest {ticket:t,lane:Lane::PresentIntervals,target:0}) {
            self.pending = Some((t, now));
        }
    }
    fn receive(&mut self, t:Ticket, reply:Reply, connection:Option<u64>, at:Instant) {
        let Some((pending, requested)) = self.pending else {return};
        if pending != t || connection != Some(t.connection_generation) {return}
        let Some(age) = at.checked_duration_since(requested) else {
            self.pending = None; self.sample = None; return;
        };
        if age >= PROBE_TTL { self.pending = None; return; }
        let Reply::PresentIntervals {last_sequence,count,intervals_us} = reply else {return};
        let n = usize::from(count);
        if n == 0 || n > wire::PRESENT_CAP || last_sequence <= u64::from(count)
            || last_sequence - u64::from(count) + 1 <= self.high {return}
        let values = &intervals_us[..n];
        if values.iter().any(|&v| v == 0 || v >= wire::PRESENT_TTL_US)
            || values.iter().map(|&v| u128::from(v)).sum::<u128>() > age.as_micros() {return}
        // Every interval has BOTH endpoints after this specific request reached
        // the producer. Expire from *send*, not from read/paint: no clock sync,
        // queue-delay rejuvenation, cross-output reset or physical-scanout claim.
        self.pending = None; self.high = last_sequence;
        self.last_clock = Some(self.last_clock.map_or(at, |old| old.max(at)));
        self.sample = Some((requested, PresentIntervals {connection_generation:t.connection_generation,
            chain_generation:t.chain_generation, last_sequence, intervals_us:values.to_vec()}));
    }
    fn fresh(&self, scope: PresentScope, now: Instant) -> Option<(PresentIntervals, Instant)> {
        let (sent, sample) = self.sample.as_ref()?;
        let until = sent.checked_add(PROBE_TTL)?;
        (self.scope == Some(scope) && self.last_clock.is_none_or(|c| now >= c)
            && *sent <= now && now < until).then(|| (sample.clone(), until))
    }
    #[cfg(test)]
    fn get(&self, scope: PresentScope, now: Instant) -> Option<PresentIntervals> {
        self.fresh(scope, now).map(|(sample, _)| sample)
    }
}

pub struct Session {
    present: PresentTracker,
    present_interest: AtomicBool,
    pub conn: Conn,
    render: RenderHost,
    pub ctx: egui::Context,
    size: (u32, u32),
    input: CapturedInput,
    started: Instant,
    /// When the overlay's UI wants to run again (egui's repaint requests).
    wake_gate: WakeGate,
    last_run: Option<Instant>,
    /// The last frame sent drew nothing.
    sent_empty: bool,
    pixels_per_point: f32,
    theme: Option<ui::Theme>,
    fps: Option<u32>,
    shot_buf: ScreenshotAssembler,
    public_shot: PublicShotState,
    // poll -> current foreground sync -> explicit request/take. No cached
    // preceding poll's scope may authorize this cycle's public screenshot.
    public_scope_synced: bool,
    public_poll_drained: bool,
    disconnected: bool,
}

impl Session {
    pub fn new(conn: Conn, main: &egui::Context, rt: &tokio::runtime::Runtime, theme: &ui::Theme, fonts: Option<&ui::CustomFonts>) -> Self {
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        ui::install_fonts_for_theme(&ctx, false, theme.weight_preset, fonts);
        crate::image_cache::ImageCache::install(&ctx, rt.handle().clone());
        theme.apply(&ctx);
        no_animations(&ctx);
        let wake_gate = WakeGate::new();
        let (wg, main) = (wake_gate.clone(), main.clone());
        // Images loading, animations, the clock: run again when it asks,
        // unless the renderer session has already disconnected or exited.
        ctx.set_request_repaint_callback(move |info| {
            if wg.schedule(Instant::now() + info.delay) {
                wake(&main, info.delay);
            }
        });
        let size = (conn.size.0.max(1), conn.size.1.max(1));
        Self {
            conn,
            render: RenderHost::default(),
            present: PresentTracker::default(),
            present_interest: AtomicBool::new(false),
            ctx,
            size,
            input: CapturedInput::default(),
            started: Instant::now(),
            wake_gate,
            last_run: None,
            sent_empty: false,
            pixels_per_point: 1.0,
            theme: Some(theme.clone()),
            fps: None,
            shot_buf: ScreenshotAssembler::default(),
            public_shot: PublicShotState::default(),
            public_scope_synced: false,
            public_poll_drained: false,
            disconnected: false,
        }
    }

    pub(crate) fn sync_render(&mut self, intent: Option<Intent>) -> Option<(Scope, Status)> {
        let live = intent.filter(|i| self.is_alive() && i.scope.app_id == self.conn.app_id);
        let c = live.and_then(|i| {
            self.conn
                .managed_game_peer(i.scope.peer_pid, i.scope.peer_start_ticks)
        });
        let conn = &self.conn;
        let now = Instant::now();
        let result = self.render.sync(live, c, now, |m| conn.send(&m));
        let scope = result.as_ref().and_then(|(s, status)| {
            let lane = &status.half_rate;
            (Some(lane.connection_generation) == c).then_some((
                *s, lane.connection_generation, lane.resource_generation))
        });
        self.present.drive(scope, now, self.present_interest.swap(false, Ordering::Relaxed),
            |m| conn.send(&m));
        self.public_scope_synced = self.public_poll_drained && result.is_some();
        self.revalidate_public_shot(Instant::now());
        result
    }

    /// Only the foreground native session owner may supply the same-launch
    /// profile's preference here. None withdraws; a positive receipt only
    /// confirms a scoped hint was sent on a native submission.
    pub(crate) fn sync_wayland_tearing(&mut self,wanted:Option<(Scope,bool)>)->Option<LaneStatus>{
        let live=wanted.filter(|(s,_)|self.is_alive() && self.render.scope==Some(*s)
            && s.app_id==self.conn.app_id);
        let c=live.and_then(|(s,_)|self.conn.managed_game_peer(s.peer_pid,s.peer_start_ticks));
        let conn=&self.conn;
        self.render.drive_tearing(live,c,Instant::now(),|m|conn.send(&m))
    }

    /// Call only for the active detailed game HUD. A request is registered on
    /// demand; None means no authenticated, fresh successful-present evidence.
    pub(crate) fn present_intervals(&self, scope: Scope) -> Option<(PresentIntervals, Instant)> {
        if !self.is_alive() || self.conn.app_id != scope.app_id || self.render.scope != Some(scope) {
            return None;
        }
        let c = self.conn.managed_game_peer(scope.peer_pid, scope.peer_start_ticks)?;
        let offer = self.render.offer?;
        let now = Instant::now();
        if offer.connection != c || now.checked_duration_since(offer.at)? >= PROBE_TTL {return None;}
        self.present_interest.store(true, Ordering::Relaxed);
        let (batch, until) = self.present.fresh((scope,c,offer.chain), now)?;
        Some((batch, until.min(offer.at.checked_add(PROBE_TTL)?)))
    }

    fn mark_disconnected(&mut self) {
        self.public_scope_synced = false;
        self.public_poll_drained = false;
        self.public_shot.ready = None;
        self.fail_public_shot();
        self.present = PresentTracker::default();
        self.present_interest.store(false, Ordering::Relaxed);
        self.render = RenderHost::default();
        self.disconnected = true;
        self.wake_gate.deactivate();
        self.input.set_open(&self.ctx, false);
        self.shot_buf.clear();
        self.fps = None;
        self.sent_empty = true;
    }

    pub fn is_alive(&self) -> bool {
        !self.disconnected && !self.conn.is_closed()
    }

    pub fn is_active_for(&self, active_app: Option<AppId>) -> bool {
        self.is_alive() && active_app == Some(self.conn.app_id)
    }

    pub fn send_config(&self, overlay_mods: u8, overlay_vk: u32, shot_mods: u8, shot_vk: u32) {
        if self.is_alive() {
            self.conn.send(&ToGame::Config { overlay_mods, overlay_vk, shot_mods, shot_vk });
        }
    }

    pub fn take_screenshot(&self) -> bool {
        self.is_alive() && self.conn.send(&ToGame::TakeScreenshot)
    }

    fn current_public_offer(&self, now: Instant) -> Option<(u64,u64)> {
        if !self.is_alive() || !client::ingame::parent_screenshot_allowed() { return None; }
        let connection = self.conn.managed_layer_generation(self.conn.pid)?;
        let o = self.render.offer?;
        if o.connection != connection || connection == 0 || o.chain == 0
            || now.checked_duration_since(o.at)? >= PROBE_TTL
            || !self.conn.public_shot_ready(connection,o.chain)
        { return None; }
        Some((connection,o.chain))
    }

    fn public_shot_binding(&self, now: Instant) -> Option<PublicShotBinding> {
        // Old non-Odin paths keep the exact existing F12 behaviour.
        if !cfg!(all(target_os = "linux", target_arch = "aarch64")) || self.input.open { return None; }
        let scope = self.render.scope?;
        let lease = self.render.foreground_lease?;
        if scope.owner == 0 || scope.app_id == 0 || scope.app_id != self.conn.app_id
            || scope.playing_revision == 0 || scope.output_generation == 0
            || scope.peer_pid == 0 || scope.peer_start_ticks == 0 || lease.0 == 0 || lease.1 == 0
        { return None; }
        let (connection,chain) = self.current_public_offer(now)?;
        if self.public_shot.ready != Some((connection,chain))
            || self.conn.managed_game_peer(scope.peer_pid,scope.peer_start_ticks) != Some(connection)
        { return None; }
        public_rgb_len(self.size.0,self.size.1)?;
        Some(PublicShotBinding { scope, foreground_lease: lease, connection, chain, size: self.size })
    }

    fn cancel_public_transport(&self, ticket: PublicShotTicket) {
        let b = ticket.binding;
        self.conn.cancel_public_shot(b.connection,b.chain,ticket.request);
    }

    fn fail_public_shot(&mut self) {
        if let Some(ticket) = self.public_shot.fail() { self.cancel_public_transport(ticket); }
    }

    fn revalidate_public_shot(&mut self, now: Instant) {
        if self.public_shot.ready != self.current_public_offer(now) {
            self.public_shot.ready = None; // only an explicit Ready can set it again
        }
        let binding = self.public_shot_binding(now);
        if let Some(ticket) = self.public_shot.revalidate(binding,now) { self.cancel_public_transport(ticket); }
    }

    fn poll_public_shot(&mut self) {
        for m in self.conn.take_public_shot_packets() {
            let now = Instant::now();
            if let FromGame::PublicShotReady { connection, chain } = &m {
                if self.current_public_offer(now) == Some((*connection,*chain)) {
                    self.public_shot.ready = Some((*connection,*chain));
                }
                continue;
            }
            let binding = self.public_shot_binding(now);
            if let Some(ticket) = self.public_shot.receive(m,binding,now) { self.cancel_public_transport(ticket); }
        }
        self.revalidate_public_shot(Instant::now());
    }

    /// Only call after this poll's validated current foreground sync and the
    /// explicit one-shot user authorization. The closure MUST draw solely
    /// this app's public live performance HUD, never ordinary overlay content.
    pub(crate) fn run_public_shot(&mut self, main: &egui::Context, request: u64, ui: impl FnMut(&mut egui::Ui)) -> bool {
        self.revalidate_public_shot(Instant::now());
        if !self.public_shot.claim_request(request) || !self.public_scope_synced { return false; }
        let Some(binding) = self.public_shot_binding(Instant::now()) else { return false };
        let Some(theme) = self.theme.as_ref() else { return false };
        let ticket = PublicShotTicket { binding, request };
        let Some(frame) = draw_public_shot_frame(ticket,Some(theme),ui) else { return false };
        // The isolated draw may have taken time. No re-targeting its result
        // onto a newer foreground/swapchain/capability.
        if self.public_shot_binding(Instant::now()) != Some(binding) || !self.conn.send(&frame) {
            return false;
        }
        self.public_shot.submit(binding,request,Instant::now());
        self.wake_now();
        wake(main,Duration::from_millis(15));
        wake(main,PUBLIC_SHOT_TTL);
        true // submitted, never a capture-success receipt
    }

    /// Only consume after the same poll's current foreground sync. A stale
    /// result can surface failure but never RGB for a later game/account.
    pub(crate) fn take_public_shot(&mut self, request: u64) -> Option<Result<(u32,u32,Vec<u8>),()>> {
        self.revalidate_public_shot(Instant::now());
        if !self.public_scope_synced
            && !self.public_shot.active.as_ref().is_some_and(|p| p.ticket.request == request
                && p.result.as_ref().is_some_and(|r| r.is_err()))
        { return None; }
        self.public_shot.take(request)
    }

    pub(crate) fn cancel_public_shot(&mut self) {
        if let Some(p) = self.public_shot.active.take() { self.cancel_public_transport(p.ticket); }
    }

    /// Read what the game sent. Returns events and whether the game is still alive.
    pub fn poll(&mut self) -> PollResult {
        self.public_scope_synced = false;
        self.public_poll_drained = false;
        let mut res = PollResult { alive: true, opened: None, fps: None, screenshot_saved: None, screenshot_rgb: None };
        if self.disconnected || self.conn.is_closed() {
            self.mark_disconnected();
            res.alive = false;
            return res;
        }
        let generation = self.conn.managed_layer_generation(self.conn.pid);
        for (at, m) in self.conn.take_render_packets() {
            if Instant::now().checked_duration_since(at).is_some_and(|age| age < PROBE_TTL) {
                if let FromGame::RenderReply(t, reply @ Reply::PresentIntervals {..}) = m {
                    self.present.receive(t, reply, generation, at);
                } else { self.render.receive(m, generation, at); }
            }
        }
        loop {
            match self.conn.from_game.try_recv() {
                Ok(FromGame::Opened(open)) => {
                    if open { self.fail_public_shot(); }
                    self.input.set_open(&self.ctx, open);
                    res.opened = Some(open);
                    self.wake_now();
                }
                Ok(FromGame::Resize { width, height }) => {
                    self.public_shot.ready = None;
                    self.fail_public_shot();
                    if width > 0 && height > 0 {
                        self.size = (width, height);
                        self.wake_now();
                    }
                }
                Ok(FromGame::Input { modifiers, events }) => {
                    if self.input.push(modifiers, events, self.native()) {
                        self.wake_now();
                    }
                }
                Ok(FromGame::Fps(n)) => {
                    if self.fps != Some(n) {
                        self.fps = Some(n);
                        self.wake_now();
                    }
                    res.fps = Some(n);
                }
                Ok(FromGame::Screenshot(ok)) => {
                    res.screenshot_saved = Some(ok);
                    self.wake_now();
                    return res;
                }
                Ok(FromGame::ScreenshotStart { width, height }) => {
                    self.shot_buf.start(width, height);
                }
                Ok(FromGame::ScreenshotChunk(chunk)) => {
                    self.shot_buf.push_chunk(&chunk);
                }
                Ok(FromGame::ScreenshotEnd) => {
                    match self.shot_buf.finish() {
                        Some(Ok((w, h, rgb))) => {
                            res.screenshot_rgb = Some((w, h, rgb));
                            self.wake_now();
                            // Deliver before another screenshot or disconnect can replace this result.
                            return res;
                        }
                        Some(Err(())) => {
                            res.screenshot_saved = Some(false);
                            self.wake_now();
                            return res;
                        }
                        None => {}
                    }
                }
                Ok(FromGame::RenderOffer { .. } | FromGame::RenderReply(..) | FromGame::HalfRateReadback { .. }) => {} // accepted only from timed, bound inbox
                // A public receipt on the ordinary queue is not authority.
                Ok(FromGame::PublicShotReady { .. } | FromGame::PublicShotStart { .. }
                    | FromGame::PublicShotChunk { .. } | FromGame::PublicShotEnd { .. }) => {}
                Ok(FromGame::Hello { .. } | FromGame::LayerHello { .. }) => {}
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    // Apply ordinary Resize/Open edges first. The separate
                    // public queue may already hold the new chain's Ready;
                    // draining it before Resize would erase the fresh receipt.
                    self.public_poll_drained = true;
                    self.poll_public_shot();
                    return res;
                },
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.mark_disconnected();
                    res.alive = false;
                    res.opened = None;
                    return res;
                }
            }
        }
    }

    /// Points per back-buffer pixel: sized as if the game's resolution were
    /// a 1080p screen.
    fn native(&self) -> f32 {
        (self.size.1.max(1) as f32 / 1080.0).clamp(0.75, 3.0)
    }

    /// Keep the overlay's look in step with the app's theme.
    pub fn theme(&mut self, theme: &ui::Theme) {
        if self.theme.as_ref() != Some(theme) {
            theme.apply(&self.ctx);
            no_animations(&self.ctx);
            self.theme = Some(theme.clone());
            self.wake_now();
        }
    }

    pub(crate) fn wake_now(&self) {
        self.wake_gate.wake_now();
    }

    /// Tell the game to open or close (the overlay's close button, Esc, a
    /// game asking for a dialog).
    pub fn set_open(&mut self, open: bool) {
        if open { self.fail_public_shot(); }
        if !self.is_alive() {
            self.mark_disconnected();
            return;
        }
        if self.input.set_open(&self.ctx, open) {
            if !self.conn.send(&ToGame::SetOpen(open)) {
                self.mark_disconnected();
                return;
            }
            self.wake_now();
        }
    }

    /// Only allow opening when this renderer belongs to `active_app`.
    /// A mismatched or disconnected session always releases game input.
    pub fn set_open_for(&mut self, active_app: Option<AppId>, open: bool) {
        if !self.is_active_for(active_app) {
            self.public_scope_synced = false;
            self.fail_public_shot();
        }
        self.set_open(open && self.is_active_for(active_app));
    }
}

// Pinned panels can still draw after the game has taken back input. Process
// capture edges in wire order, even when a single poll ends up open again.
#[derive(Default)]
struct CapturedInput {
    open: bool,
    cancel_pointer: bool,
    events: Vec<Event>,
    modifiers: Modifiers,
}

impl CapturedInput {
    fn set_open(&mut self, ctx: &egui::Context, open: bool) -> bool {
        if self.open == open {
            return false;
        }
        self.open = open;
        if !open {
            self.events.clear();
            self.modifiers = Modifiers::default();
            // This context belongs only to the in-game renderer. Cancel
            // held inputs without inventing a release that could click.
            self.cancel_pointer |= ctx.input_mut(|i| {
                let held = i.pointer.any_down();
                i.keys_down.clear();
                i.modifiers = Modifiers::default();
                i.pointer = Default::default();
                held
            });
            ctx.stop_dragging();
            ctx.memory_mut(|m| m.stop_text_input());
            egui::Popup::close_all(ctx);
        }
        true
    }

    fn take_events(&mut self) -> Vec<Event> {
        // egui clears the previous click target in a pass with no held
        // buttons. If we reopened before that pass, defer the first click.
        if std::mem::take(&mut self.cancel_pointer)
            && self.events.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, .. }))
        {
            return Vec::new();
        }
        std::mem::take(&mut self.events)
    }

    fn push(&mut self, mods: u8, events: Vec<Input>, ppp: f32) -> bool {
        if !self.open {
            return false;
        }
        let m = Modifiers {
            alt: mods & wire::MOD_ALT != 0,
            ctrl: mods & wire::MOD_CTRL != 0,
            shift: mods & wire::MOD_SHIFT != 0,
            mac_cmd: false,
            command: mods & wire::MOD_CTRL != 0,
        };
        if m != self.modifiers {
            self.modifiers = m;
            self.events.push(Event::ModifiersChanged(m));
        }
        let ppp = if ppp.is_finite() && ppp > 0.0 { ppp } else { 1.0 };
        let pos = |x: f32, y: f32| Pos2::new(x / ppp, y / ppp);
        for e in events {
            match e {
                Input::Move { x, y } if x.is_finite() && y.is_finite() => self.events.push(Event::PointerMoved(pos(x, y))),
                Input::Move { .. } => {}
                Input::Button { button, down, x, y } if x.is_finite() && y.is_finite() => {
                    let button = match button {
                        0 => PointerButton::Primary,
                        1 => PointerButton::Secondary,
                        2 => PointerButton::Middle,
                        3 => PointerButton::Extra1,
                        _ => PointerButton::Extra2,
                    };
                    self.events.push(Event::PointerMoved(pos(x, y)));
                    self.events.push(Event::PointerButton { pos: pos(x, y), button, pressed: down, modifiers: m });
                }
                Input::Button { .. } => {}
                Input::Wheel { x, y } if x.is_finite() && y.is_finite() => self.events.push(Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: Vec2::new(x, y),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: m,
                }),
                Input::Wheel { .. } => {}
                Input::Key { vk, down, repeat } => {
                    if down && m.ctrl {
                        match vk {
                            0x43 => self.events.push(Event::Copy),
                            0x58 => self.events.push(Event::Cut),
                            // Ctrl+V comes as Paste with the text.
                            0x56 => continue,
                            _ => {}
                        }
                    }
                    if let Some(key) = key_from_vk(vk) {
                        // egui recomputes repeat from its held keys. A hold
                        // across capture loss must not become a submit, click or Back.
                        // Text and arrow repeats stay available to editors.
                        if down && repeat && matches!(key, Key::Escape | Key::BrowserBack | Key::Enter | Key::Space) {
                            continue;
                        }
                        self.events.push(Event::Key { key, physical_key: None, pressed: down, repeat, modifiers: m });
                    }
                }
                Input::Text(t) => self.events.push(Event::Text(t)),
                Input::Paste(t) => self.events.push(Event::Paste(t)),
                Input::Leave => self.events.push(Event::PointerGone),
            }
        }
        true
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancel_public_shot();
        let conn = &self.conn;
        self.render.withdraw(|m| conn.send(&m));
        self.wake_gate.deactivate();
        self.shot_buf.clear();
    }
}

impl Session {
    /// Whether the UI should run now; if not yet, asks the main window to
    /// come back in time.
    fn due(&self, main: &egui::Context) -> bool {
        match self.wake_gate.check_due(self.last_run, Instant::now()) {
            WakeStatus::Idle => false,
            WakeStatus::Due => true,
            WakeStatus::Defer(delay) => {
                wake(main, delay);
                false
            }
        }
    }

    /// Run the overlay UI with the game's input and send the frame. `draw`
    /// is false when nothing should show (closed, nothing pinned).
    pub fn run(&mut self, main: &egui::Context, draw: bool, ui: impl FnMut(&mut egui::Ui)) {
        if !self.is_alive() {
            self.mark_disconnected();
            return;
        }
        if !draw {
            if !self.sent_empty {
                if !self.conn.send(&ToGame::Frame { pixels_per_point: self.pixels_per_point, cursor: wire::cursor::ARROW, set: vec![], free: vec![], meshes: vec![] }) {
                    self.mark_disconnected();
                    return;
                }
                self.sent_empty = true;
            }
            self.wake_gate.clear();
            self.input.events.clear();
            return;
        }
        self.wake_gate
            .prepare_visible_frame(&mut self.sent_empty, self.last_run);
        if !self.due(main) {
            return;
        }
        self.wake_gate.clear();
        self.last_run = Some(Instant::now());
        let (w, h) = (self.size.0.max(1) as f32, self.size.1.max(1) as f32);
        // Sized for the game's resolution, like it was a 1080p screen.
        let native = self.native();
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(w, h) / native)),
            time: Some(self.started.elapsed().as_secs_f64()),
            predicted_dt: 1.0 / 60.0,
            events: self.input.take_events(),
            focused: true,
            max_texture_side: Some(8192),
            ..Default::default()
        };
        let vp = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
        vp.native_pixels_per_point = Some(native);
        vp.focused = Some(true);
        vp.monitor_size = Some(Vec2::new(w, h) / native);
        if !self.input.events.is_empty() {
            // Only the single deferred batch above. Never wake a hidden overlay.
            self.wake_now();
            wake(main, Duration::from_millis(15));
        }
        let mut out = self.ctx.run_ui(raw, ui);
        self.pixels_per_point = out.pixels_per_point;
        for c in &out.platform_output.commands {
            match c {
                egui::OutputCommand::CopyText(t) => main.copy_text(t.clone()),
                egui::OutputCommand::OpenUrl(u) => {
                    if crate::links::validate_http_url(&u.url).is_some() {
                        main.open_url(u.clone());
                    }
                }
                _ => {}
            }
        }
        if let Some(info) = out.viewport_output.get(&egui::ViewportId::ROOT) {
            if info.repaint_delay < Duration::from_secs(3600) {
                let at = Instant::now() + info.repaint_delay;
                if self.wake_gate.schedule(at) {
                    wake(main, info.repaint_delay.max(Duration::from_millis(15)));
                }
            }
        }
        let cursor = cursor(out.platform_output.cursor_icon);
        let mut textures = std::mem::take(&mut out.textures_delta);
        let set = textures
            .set
            .iter()
            .flat_map(|(id, deltas)| deltas.iter().map(move |d| (id, d)))
            .map(|(id, d)| {
                let egui::ImageData::Color(img) = &d.image;
                wire::TexSet {
                    id: tex_id(*id),
                    pos: d.pos.map(|[x, y]| [x as u32, y as u32]),
                    size: [img.size[0] as u32, img.size[1] as u32],
                    linear: d.options.magnification == egui::TextureFilter::Linear,
                    rgba: img.as_raw().to_vec(),
                }
            })
            .collect();
        let free = textures.free.iter().map(|id| tex_id(*id)).collect();
        // Handed to the game; egui checks that nobody dropped them unseen.
        textures.clear();
        let meshes = self
            .ctx
            .tessellate(out.shapes, out.pixels_per_point)
            .into_iter()
            .filter_map(|p| match p.primitive {
                egui::epaint::Primitive::Mesh(m) if !m.indices.is_empty() => {
                    let mut vertices = Vec::with_capacity(m.vertices.len() * wire::VERTEX_SIZE);
                    for v in &m.vertices {
                        for f in [v.pos.x, v.pos.y, v.uv.x, v.uv.y] {
                            vertices.extend_from_slice(&f.to_le_bytes());
                        }
                        vertices.extend_from_slice(&v.color.to_array());
                    }
                    let c = p.clip_rect;
                    Some(wire::Mesh { clip: [c.min.x, c.min.y, c.max.x, c.max.y], texture: tex_id(m.texture_id), vertices, indices: m.indices })
                }
                _ => None,
            })
            .collect();
        if !self.conn.send(&ToGame::Frame { pixels_per_point: out.pixels_per_point, cursor, set, free, meshes }) {
            self.mark_disconnected();
        }
    }
}


// No ordinary Session context, input events, shared atlas, image cache, or
// platform callback may be used to create this one public-only frame.
fn public_frame_texture(id: egui::TextureId, deltas: &[egui::epaint::ImageDelta], budget: &mut usize) -> Option<wire::TexSet> {
    let egui::TextureId::Managed(n) = id else { return None };
    if n > u64::MAX >> 1 { return None; }
    let (full, patches) = deltas.split_first()?;
    if full.pos.is_some() { return None; } // never consult an older atlas
    let egui::ImageData::Color(img) = &full.image;
    let [w, h] = img.size;
    let bytes = w.checked_mul(h)?.checked_mul(4)?;
    if w == 0 || h == 0 || img.as_raw().len() != bytes { return None; }
    let width = u32::try_from(w).ok()?;
    let height = u32::try_from(h).ok()?;
    *budget = budget.checked_sub(bytes.checked_add(32)?)?;
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(bytes).ok()?;
    rgba.extend_from_slice(img.as_raw());
    // A further patch is admissible only onto the complete, freshly produced
    // texture from THIS render. Fold it in memory; no offset TexSet leaves.
    for patch in patches {
        let [x, y] = patch.pos?;
        if patch.options != full.options { return None; }
        let egui::ImageData::Color(img) = &patch.image;
        let [pw, ph] = img.size;
        let row = pw.checked_mul(4)?;
        if pw == 0 || ph == 0 || img.as_raw().len() != row.checked_mul(ph)?
            || x.checked_add(pw)? > w || y.checked_add(ph)? > h
        { return None; }
        for j in 0..ph {
            let at = (y + j).checked_mul(w)?.checked_add(x)?.checked_mul(4)?;
            let src = j.checked_mul(row)?;
            rgba.get_mut(at..at.checked_add(row)?)?.copy_from_slice(img.as_raw().get(src..src.checked_add(row)?)?);
        }
    }
    Some(wire::TexSet {
        id: tex_id(id), pos: None, size: [width,height],
        linear: full.options.magnification == egui::TextureFilter::Linear, rgba,
    })
}

fn public_frame_from_output(ctx: &egui::Context, ticket: PublicShotTicket, screen: Rect, mut out: egui::FullOutput) -> Option<ToGame> {
    let mut textures = std::mem::take(&mut out.textures_delta);
    let result = (|| {
        // Never execute clipboard, URL, IME/window, or other platform effects
        // from the public-only callback. No secondary viewport may be painted.
        if !out.platform_output.commands.is_empty() || out.viewport_output.keys().any(|id| *id != egui::ViewportId::ROOT)
            || !out.pixels_per_point.is_finite() || out.pixels_per_point <= 0.0
        { return None; }
        let mut budget = wire::PUBLIC_SHOT_MAX_FRAME.checked_sub(64)?;
        let mut meshes = Vec::new();
        let mut used = std::collections::HashSet::new();
        for primitive in ctx.tessellate(std::mem::take(&mut out.shapes), out.pixels_per_point) {
            let egui::epaint::Primitive::Mesh(m) = primitive.primitive else { return None };
            if m.indices.is_empty() { continue; }
            let c = primitive.clip_rect.intersect(screen);
            if ![c.min.x,c.min.y,c.max.x,c.max.y].iter().all(|n| n.is_finite()) { return None; }
            if c.min.x >= c.max.x || c.min.y >= c.max.y { continue; }
            let egui::TextureId::Managed(n) = m.texture_id else { return None };
            if n > u64::MAX >> 1 || m.vertices.is_empty() || m.indices.len()%3 != 0
                || m.indices.iter().any(|i| *i as usize >= m.vertices.len())
                || m.vertices.iter().any(|v| ![v.pos.x,v.pos.y,v.uv.x,v.uv.y].iter().all(|f| f.is_finite()))
            { return None; }
            // Non-drawing tessellated geometry is not a public HUD. Omit only
            // triangles whose entire mesh cannot paint; never send a blank frame.
            if !m.indices.chunks_exact(3).any(|tri| {
                let [a,b,c]=[tri[0],tri[1],tri[2]].map(|i| m.vertices[i as usize]);
                let area = (b.pos.x as f64-a.pos.x as f64)*(c.pos.y as f64-a.pos.y as f64)
                    -(b.pos.y as f64-a.pos.y as f64)*(c.pos.x as f64-a.pos.x as f64);
                area != 0.0 && (a.color.a()!=0 || b.color.a()!=0 || c.color.a()!=0)
            }) { continue; }
            let vertex_bytes = m.vertices.len().checked_mul(wire::VERTEX_SIZE)?;
            budget = budget.checked_sub(vertex_bytes.checked_add(m.indices.len().checked_mul(4)?)?.checked_add(32)?)?;
            let mut vertices = Vec::new();
            vertices.try_reserve_exact(vertex_bytes).ok()?;
            for v in &m.vertices {
                for value in [v.pos.x, v.pos.y, v.uv.x, v.uv.y] {
                    if !value.is_finite() { return None; }
                    vertices.extend_from_slice(&value.to_le_bytes());
                }
                vertices.extend_from_slice(&v.color.to_array());
            }
            used.insert(m.texture_id);
            if used.len() > 1024 || meshes.len() >= 16_384 { return None; }
            meshes.push(wire::Mesh { clip: [c.min.x,c.min.y,c.max.x,c.max.y],
                texture: tex_id(m.texture_id), vertices, indices: m.indices });
        }
        if meshes.is_empty() { return None; }
        let mut set = Vec::new();
        for id in used {
            if textures.free.contains(&id) { return None; }
            let delta = textures.set.get(&id)?;
            set.push(public_frame_texture(id, delta, &mut budget)?);
        }
        set.sort_unstable_by_key(|t| t.id);
        if set.is_empty() { return None; }
        // The native renderer owns these fresh scratch textures until its
        // image fence. Never forward ordinary/shared texture frees.
        Some(ToGame::PublicShotFrame {
            connection: ticket.binding.connection, chain: ticket.binding.chain, request: ticket.request,
            pixels_per_point: out.pixels_per_point, cursor: wire::cursor::ARROW, set, free: vec![], meshes,
        })
    })();
    // Fresh textures are intentionally either serialized or discarded, on
    // EVERY exit. A rejected frame must not leave egui's texture-drop guard.
    textures.clear();
    result
}

fn draw_public_shot_frame(ticket: PublicShotTicket, theme: Option<&ui::Theme>, ui: impl FnMut(&mut egui::Ui)) -> Option<ToGame> {
    let (width,height) = ticket.binding.size;
    public_rgb_len(width,height)?;
    let ctx = egui::Context::default();
    if let Some(theme) = theme {
        // Built-in public font definitions, no private/custom main atlas.
        ui::install_fonts_for_theme(&ctx, false, theme.weight_preset, None);
        theme.apply(&ctx);
    }
    no_animations(&ctx);
    ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
    let native = (height as f32 / 1080.0).clamp(0.75, 3.0);
    let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(width as f32,height as f32) / native);
    let mut raw = egui::RawInput {
        screen_rect: Some(screen), time: Some(0.0), predicted_dt: 1.0/60.0,
        focused: false, max_texture_side: Some(4096), ..Default::default()
    };
    let viewport = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
    viewport.native_pixels_per_point = Some(native);
    viewport.monitor_size = Some(screen.size());
    viewport.focused = Some(false);
    let out = ctx.run_ui(raw, ui);
    public_frame_from_output(&ctx,ticket,screen,out)
}

fn tex_id(id: egui::TextureId) -> u64 {
    match id {
        egui::TextureId::Managed(n) => n << 1,
        egui::TextureId::User(n) => (n << 1) | 1,
    }
}

fn cursor(c: egui::CursorIcon) -> u8 {
    use egui::CursorIcon as C;
    use wire::cursor::*;
    match c {
        C::PointingHand => HAND,
        C::Text | C::VerticalText => TEXT,
        C::ResizeHorizontal | C::ResizeEast | C::ResizeWest | C::ResizeColumn => RESIZE_H,
        C::ResizeVertical | C::ResizeNorth | C::ResizeSouth | C::ResizeRow => RESIZE_V,
        C::ResizeNwSe | C::ResizeNorthWest | C::ResizeSouthEast => RESIZE_NWSE,
        C::ResizeNeSw | C::ResizeNorthEast | C::ResizeSouthWest => RESIZE_NESW,
        C::Move | C::Grab | C::Grabbing | C::AllScroll => MOVE,
        C::NotAllowed | C::NoDrop => NOT_ALLOWED,
        _ => ARROW,
    }
}

/// Windows virtual-key code to egui's key.
fn key_from_vk(vk: u32) -> Option<Key> {
    Some(match vk {
        0x08 => Key::Backspace,
        0x09 => Key::Tab,
        0x0D => Key::Enter,
        0x1B => Key::Escape,
        0x20 => Key::Space,
        0x21 => Key::PageUp,
        0x22 => Key::PageDown,
        0x23 => Key::End,
        0x24 => Key::Home,
        0x25 => Key::ArrowLeft,
        0x26 => Key::ArrowUp,
        0x27 => Key::ArrowRight,
        0x28 => Key::ArrowDown,
        0x2D => Key::Insert,
        0x2E => Key::Delete,
        0x30..=0x39 => Key::from_name(&char::from_u32(vk)?.to_string())?,
        0x41..=0x5A => Key::from_name(&char::from_u32(vk)?.to_string())?,
        0x70..=0x7B => Key::from_name(&format!("F{}", vk - 0x6F))?,
        // Only an already delivered VK_BROWSER_BACK. Printable B is text,
        // and the renderer has no ownership signal for a physical gamepad.
        0xA6 => Key::BrowserBack,
        0xBA => Key::Semicolon,
        0xBB => Key::Equals,
        0xBC => Key::Comma,
        0xBD => Key::Minus,
        0xBE => Key::Period,
        0xBF => Key::Slash,
        0xC0 => Key::Backtick,
        0xDB => Key::OpenBracket,
        0xDC => Key::Backslash,
        0xDD => Key::CloseBracket,
        0xDE => Key::Quote,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_reopen_uses_only_the_new_input_batch() {
        let ctx = egui::Context::default();
        let mut input = CapturedInput::default();
        let enter = Input::Key { vk: 0x0D, down: true, repeat: false };
        assert!(!input.push(0, vec![enter.clone()], 1.0));
        assert!(input.set_open(&ctx, true));
        assert!(input.push(wire::MOD_CTRL, vec![Input::Paste("old".into()), enter.clone()], 1.0));
        assert!(input.set_open(&ctx, false));
        assert!(!input.push(0, vec![enter], 1.0));
        assert!(input.set_open(&ctx, true));
        assert!(input.push(0, vec![Input::Text("new".into())], 1.0));
        assert!(!input.set_open(&ctx, true));
        assert!(matches!(input.events.as_slice(), [Event::Text(t)] if t == "new"));
        assert!(input.modifiers.is_none());
    }

    #[test]
    fn renderer_close_cancels_drag_without_clicking_on_reopen() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut input = CapturedInput::default();
        let press = Input::Button { button: 0, down: true, x: 9.0, y: 8.0 };
        input.set_open(&ctx, true);
        input.push(wire::MOD_CTRL, vec![press.clone(), Input::Key { vk: 0x1B, down: true, repeat: false }], 1.0);
        let raw = egui::RawInput { events: input.take_events(), ..Default::default() };
        let mut out = ctx.run_ui(raw, |_| {});
        textures.finish(&mut out);
        assert!(ctx.input(|i| i.pointer.any_down() && i.key_down(Key::Escape)));
        input.set_open(&ctx, false);
        assert!(ctx.input(|i| !i.pointer.any_down() && i.keys_down.is_empty() && i.modifiers.is_none()));
        input.set_open(&ctx, true);
        input.push(0, vec![press], 1.0);
        assert!(input.take_events().is_empty());
        let mut out = ctx.run_ui(Default::default(), |ui| assert!(!ui.input(|i| i.pointer.any_click())));
        textures.finish(&mut out);
        assert!(matches!(input.take_events().as_slice(),
            [Event::PointerMoved(_), Event::PointerButton { pressed: true, .. }]));
        assert!(input.take_events().is_empty());
    }

    #[test]
    fn renderer_back_only_accepts_an_explicit_fresh_navigation_key() {
        let ctx = egui::Context::default();
        let mut input = CapturedInput::default();
        input.set_open(&ctx, true);
        let key = |vk, down, repeat| Input::Key { vk, down, repeat };
        input.push(0, vec![
            key(0x42, true, false), Input::Text("b".into()),
            key(0xC4, true, false), // VK_GAMEPAD_B has no exclusive owner on this wire.
            key(0x1B, true, true), key(0xA6, true, true),
            key(0x0D, true, true), key(0x20, true, true),
            key(0xA6, true, false), key(0xA6, false, false),
        ], 1.0);
        assert!(matches!(input.take_events().as_slice(), [
            Event::Key { key: Key::B, pressed: true, .. }, Event::Text(t),
            Event::Key { key: Key::BrowserBack, pressed: true, .. },
            Event::Key { key: Key::BrowserBack, pressed: false, .. },
        ] if t == "b"));
    }

    #[test]
    fn keys() {
        assert_eq!(key_from_vk(0x41), Some(Key::A));
        assert_eq!(key_from_vk(0x35), Some(Key::Num5));
        assert_eq!(key_from_vk(0x7B), Some(Key::F12));
        assert_eq!(key_from_vk(0x1B), Some(Key::Escape));
        assert_eq!(key_from_vk(0xFF), None);
    }

    #[test]
    fn non_finite_pointer_and_scale_values_never_poison_input() {
        let ctx = egui::Context::default();
        let mut input = CapturedInput::default();
        input.set_open(&ctx, true);
        assert!(input.push(
            0,
            vec![
                Input::Move { x: f32::NAN, y: 10.0 },
                Input::Button { button: 0, down: true, x: f32::INFINITY, y: 2.0 },
                Input::Wheel { x: 0.0, y: f32::NEG_INFINITY },
                Input::Move { x: 24.0, y: 12.0 },
            ],
            0.0,
        ));
        assert!(matches!(
            input.take_events().as_slice(),
            [Event::PointerMoved(p)] if *p == Pos2::new(24.0, 12.0)
        ));
    }


    fn public_binding(size: (u32,u32)) -> PublicShotBinding {
        PublicShotBinding {
            scope: Scope { owner: 7, app_id: 9, playing_revision: 11, output_generation: 12,
                peer_pid: 73, peer_start_ticks: 4317 },
            foreground_lease: (14,15), connection: 19, chain: 3, size,
        }
    }
    fn public_ticket(size: (u32,u32), request: u64) -> PublicShotTicket {
        PublicShotTicket { binding: public_binding(size), request }
    }
    fn public_start(t: PublicShotTicket, width: u32, height: u32) -> FromGame {
        FromGame::PublicShotStart { connection: t.binding.connection, chain: t.binding.chain,
            request: t.request, width, height }
    }
    fn public_chunk(t: PublicShotTicket, offset: u32, bytes: Vec<u8>) -> FromGame {
        FromGame::PublicShotChunk { connection: t.binding.connection, chain: t.binding.chain,
            request: t.request, offset, bytes }
    }
    fn public_end(t: PublicShotTicket, ok: bool) -> FromGame {
        FromGame::PublicShotEnd { connection: t.binding.connection, chain: t.binding.chain,
            request: t.request, ok }
    }

    #[test]
    fn w50_public_shot_desk_exact_ticket_once_complete_rgb_not_ordinary_assembler() {
        let now = Instant::now();
        let t = public_ticket((2,1),1);
        let mut public = PublicShotState::default();
        let mut legacy = ScreenshotAssembler::default();
        legacy.start(1,1);
        legacy.push_chunk(&[9,8,7]);
        assert!(!public.claim_request(0));
        assert!(public.claim_request(1));
        public.submit(t.binding,1,now);
        assert!(!public.claim_request(1));
        assert!(!public.claim_request(2)); // rejected explicit request also cannot replay
        let wrong = PublicShotTicket { request: 2, ..t };
        assert_eq!(public.receive(public_start(wrong,2,1),Some(t.binding),now),None);
        assert_eq!(public.receive(FromGame::ScreenshotStart { width:2,height:1 },Some(t.binding),now),None);
        assert_eq!(public.receive(public_start(t,2,1),Some(t.binding),now),None);
        assert_eq!(public.receive(public_chunk(t,0,vec![1,2,3]),Some(t.binding),now),None);
        assert!(public.take(1).is_none());
        assert_eq!(public.receive(public_chunk(t,3,vec![4,5,6]),Some(t.binding),now),None);
        assert!(public.take(1).is_none());
        assert_eq!(public.receive(public_end(t,true),Some(t.binding),now),None);
        assert!(public.take(2).is_none());
        assert_eq!(public.take(1),Some(Ok((2,1,vec![1,2,3,4,5,6]))));
        assert!(public.take(1).is_none());
        assert_eq!(legacy.finish(),Some(Ok((1,1,vec![9,8,7]))));
        assert!(!public.claim_request(2));
        assert!(public.claim_request(3));
    }

    #[test]
    fn w50_public_shot_desk_scope_loss_and_deadline_destroy_even_completed_rgb() {
        let now=Instant::now();
        let t=public_ticket((1,1),1);
        let changed = [
            PublicShotBinding { scope: Scope { owner: 8, ..t.binding.scope }, ..t.binding },
            PublicShotBinding { scope: Scope { playing_revision: 99, ..t.binding.scope }, ..t.binding },
            PublicShotBinding { scope: Scope { output_generation: 99, ..t.binding.scope }, ..t.binding },
            PublicShotBinding { scope: Scope { peer_start_ticks: 99, ..t.binding.scope }, ..t.binding },
            PublicShotBinding { foreground_lease: (14,99), ..t.binding },
            PublicShotBinding { connection: 20, ..t.binding },
            PublicShotBinding { chain: 4, ..t.binding },
            PublicShotBinding { size: (2,1), ..t.binding },
        ];
        for binding in changed.into_iter().map(Some).chain(std::iter::once(None)) {
            let mut s=PublicShotState::default();
            assert!(s.claim_request(1));s.submit(t.binding,1,now);
            s.receive(public_start(t,1,1),Some(t.binding),now);
            s.receive(public_chunk(t,0,vec![1,2,3]),Some(t.binding),now);
            s.receive(public_end(t,true),Some(t.binding),now);
            assert_eq!(s.revalidate(binding,now),Some(t));
            assert_eq!(s.take(1),Some(Err(())));
            assert!(s.take(1).is_none());
        }
        let mut s=PublicShotState::default();
        assert!(s.claim_request(1));s.submit(t.binding,1,now);
        assert_eq!(s.revalidate(Some(t.binding),now+PUBLIC_SHOT_TTL),Some(t));
        assert_eq!(s.take(1),Some(Err(())));
        assert!(!s.claim_request(1));
        assert!(s.claim_request(2));
        s.submit(t.binding,2,now+PUBLIC_SHOT_TTL);
        assert_eq!(s.receive(public_start(t,1,1),Some(t.binding),now+PUBLIC_SHOT_TTL),None);
        assert!(s.take(2).is_none());
    }

    #[test]
    fn w50_public_shot_desk_invalid_rgb_bounds_contiguous_offsets_and_packet_cap() {
        assert_eq!(public_rgb_len(3840,2160),Some(24_883_200));
        assert!(public_rgb_len(3841,2160).is_none() && public_rgb_len(3840,2161).is_none());
        let now=Instant::now();
        let t=public_ticket((2,1),1);
        let mut s=PublicShotState::default();
        assert!(s.claim_request(1));s.submit(t.binding,1,now);
        assert_eq!(s.receive(public_start(t,1,1),Some(t.binding),now),Some(t)); // wrong frame extent
        assert_eq!(s.take(1),Some(Err(())));
        let t=PublicShotTicket { request:2,..t };
        assert!(s.claim_request(2));s.submit(t.binding,2,now);
        s.receive(public_start(t,2,1),Some(t.binding),now);
        assert_eq!(s.receive(public_chunk(t,1,vec![1,2,3]),Some(t.binding),now),Some(t));
        assert_eq!(s.take(2),Some(Err(())));
        let t=PublicShotTicket { request:3,..t };
        assert!(s.claim_request(3));s.submit(t.binding,3,now);
        s.receive(public_start(t,2,1),Some(t.binding),now);
        s.receive(public_chunk(t,0,vec![1,2,3]),Some(t.binding),now);
        assert_eq!(s.receive(public_end(t,true),Some(t.binding),now),Some(t));
        assert_eq!(s.take(3),Some(Err(())));
        let t=public_ticket((1024,1),4);
        assert!(s.claim_request(4));s.submit(t.binding,4,now);
        s.receive(public_start(t,1024,1),Some(t.binding),now);
        for i in 0..PUBLIC_SHOT_MAX_PACKETS-1 {
            assert_eq!(s.receive(public_chunk(t,i as u32,vec![1]),Some(t.binding),now),None);
        }
        assert_eq!(s.receive(public_chunk(t,(PUBLIC_SHOT_MAX_PACKETS-1) as u32,vec![1]),Some(t.binding),now),Some(t));
        assert_eq!(s.take(4),Some(Err(())));
    }

    #[test]
    fn w50_public_shot_desk_texture_patches_only_on_fresh_complete_atlas() {
        use egui::{Color32, ColorImage, TextureId, TextureOptions};
        use egui::epaint::ImageDelta;
        let full = ImageDelta::full(ColorImage::filled([2,2],Color32::BLACK),TextureOptions::NEAREST);
        let patch = ImageDelta::partial([1,1],ColorImage::filled([1,1],Color32::WHITE),TextureOptions::NEAREST);
        let mut budget=1024;
        let packed=public_frame_texture(TextureId::Managed(7),&[full.clone(),patch.clone()],&mut budget).unwrap();
        assert_eq!(packed.id,14);
        assert!(packed.pos.is_none());
        assert_eq!(packed.size,[2,2]);
        assert_eq!(&packed.rgba[12..16],&[255;4]);
        assert_eq!(&packed.rgba[..4],&[0,0,0,255]);
        assert!(public_frame_texture(TextureId::Managed(7),&[patch.clone()],&mut 1024).is_none());
        assert!(public_frame_texture(TextureId::User(7),&[full.clone()],&mut 1024).is_none());
        assert!(public_frame_texture(TextureId::Managed(7),&[full.clone(),full.clone()],&mut 1024).is_none());
        let outside = ImageDelta::partial([2,2],ColorImage::filled([1,1],Color32::WHITE),TextureOptions::NEAREST);
        assert!(public_frame_texture(TextureId::Managed(7),&[full.clone(),outside],&mut 1024).is_none());
        assert!(public_frame_texture(TextureId::Managed(7),&[full],&mut 1).is_none());
    }

    #[test]
    fn w50_public_shot_desk_isolated_single_pass_public_draw_no_platform_or_blank_frame() {
        let ticket=public_ticket((128,64),1);
        let normal=egui::Context::default();
        let key=egui::Id::new("fixture-ordinary-context");
        normal.data_mut(|d| d.insert_temp(key, true));
        let mut calls=0;
        let frame=draw_public_shot_frame(ticket,None,|ui| {
            calls+=1;
            assert!(ui.ctx().data(|d| d.get_temp::<bool>(key)).is_none());
            assert!(ui.ctx().input(|i| i.events.is_empty()));
            assert!(!ui.ctx().input(|i| i.raw.focused));
            ui.label("60 FPS");
            let rect=Rect::from_min_size(Pos2::new(2.0,2.0),Vec2::new(12.0,12.0));
            ui.painter().rect_filled(rect,0.0,egui::Color32::WHITE);
        }).expect("fresh public frame must be self-contained");
        assert_eq!(calls,1);
        assert!(normal.data(|d| d.get_temp::<bool>(key)).unwrap());
        let ToGame::PublicShotFrame{connection,chain,request,set,free,meshes,..} = &frame else { panic!("not public") };
        assert_eq!((*connection,*chain,*request),(19,3,1));
        assert!(free.is_empty() && !set.is_empty() && !meshes.is_empty());
        assert!(set.iter().all(|t| t.pos.is_none()));
        for mesh in meshes { assert_eq!(set.iter().filter(|t| t.id==mesh.texture).count(),1); }
        assert!(!frame.encode().is_empty()); // actual signed CODEC accepts full public frame
        assert!(draw_public_shot_frame(ticket,None,|_| {}).is_none());
        assert!(draw_public_shot_frame(ticket,None,|ui| {
            ui.label("60 FPS");
            ui.ctx().copy_text("synthetic command must not be forwarded".to_string());
        }).is_none());
    }

    #[test]
    fn screenshot_assembler_rejects_truncated_oversized_and_invalid_streams() {
        let mut asm = ScreenshotAssembler::default();
        // Stray end without start produces no spurious failure.
        assert!(asm.finish().is_none());

        // Valid exact-size stream succeeds.
        asm.start(2, 2);
        asm.push_chunk(&[1, 2, 3, 4, 5, 6]);
        asm.push_chunk(&[7, 8, 9, 10, 11, 12]);
        assert_eq!(asm.finish(), Some(Ok((2, 2, (1..=12).collect()))));

        // Truncated stream reports a clean error on end.
        asm.start(2, 2);
        asm.push_chunk(&[1, 2, 3]);
        assert_eq!(asm.finish(), Some(Err(())));

        // Oversized chunk beyond declared dimensions fails cleanly.
        asm.start(1, 1);
        asm.push_chunk(&[1, 2, 3, 4]);
        assert_eq!(asm.finish(), Some(Err(())));

        // Zero or overflowing dimensions fail cleanly on end.
        asm.start(0, 10);
        asm.push_chunk(&[1, 2, 3]);
        assert_eq!(asm.finish(), Some(Err(())));

        asm.start(u32::MAX, u32::MAX);
        assert_eq!(asm.finish(), Some(Err(())));

        // Disconnect clear drops any half-received capture.
        asm.start(2, 2);
        asm.push_chunk(&[1, 2, 3]);
        asm.clear();
        assert!(asm.finish().is_none());
    }

    #[test]
    fn visible_wake_bootstraps_fresh_renderer_without_waking_idle_or_retired() {
        let t = Instant::now();
        let gate = WakeGate::new();
        let mut sent_empty = false;
        assert_eq!(gate.check_due(None, t), WakeStatus::Idle);
        gate.prepare_visible_frame(&mut sent_empty, None);
        assert!(!sent_empty);
        assert_eq!(gate.check_due(None, Instant::now()), WakeStatus::Due);

        gate.clear();
        gate.prepare_visible_frame(&mut sent_empty, Some(t));
        assert_eq!(gate.check_due(Some(t), t), WakeStatus::Idle);

        sent_empty = true;
        gate.prepare_visible_frame(&mut sent_empty, Some(t));
        assert!(!sent_empty);
        assert_eq!(
            gate.check_due(Some(t), Instant::now() + Duration::from_millis(15)),
            WakeStatus::Due,
        );

        gate.deactivate();
        sent_empty = true;
        gate.prepare_visible_frame(&mut sent_empty, None);
        assert_eq!(gate.check_due(None, Instant::now()), WakeStatus::Idle);
    }

    #[test]
    fn wake_gate_suppresses_repaints_after_disconnect_without_busy_waking() {
        let gate = WakeGate::new();
        let cb_handle = gate.clone();
        let now = Instant::now();

        assert!(gate.is_alive());
        assert_eq!(gate.check_due(None, now), WakeStatus::Idle);

        // Active session accepts repaint schedules and throttles to ~60Hz.
        assert!(cb_handle.schedule(now));
        assert_eq!(gate.check_due(None, now), WakeStatus::Due);
        assert!(matches!(gate.check_due(Some(now), now), WakeStatus::Defer(d) if d == Duration::from_millis(15)));

        // Deactivating on disconnect/exit clears pending wakes and rejects
        // any late repaint callbacks from background image loaders.
        gate.deactivate();
        assert!(!gate.is_alive());
        assert_eq!(gate.check_due(None, now + Duration::from_secs(1)), WakeStatus::Idle);
        assert!(!cb_handle.schedule(now));
        assert!(!gate.wake_now());
        assert_eq!(gate.check_due(None, now + Duration::from_secs(1)), WakeStatus::Idle);
    }
}

/// The in-game UI only gets frames when the app's main window repaints, so
/// fades and smooth scrolling stutter there. Hover and scroll change at once.
fn no_animations(ctx: &egui::Context) {
    ctx.all_styles_mut(|s| {
        s.animation_time = 0.0;
        s.scroll_animation = egui::style::ScrollAnimation::none();
    });
}

/// The helper window whose frames run the in-game overlay (see
/// `overlay::keep_ticking`).
pub fn tick() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("steaminrust-ingame-tick")
}

/// Ask for an in-game overlay frame after `delay`: on the helper window, and
/// on the main window (which runs it when the helper can't).
pub fn wake(main: &egui::Context, delay: Duration) {
    main.request_repaint_after_for(delay, tick());
    main.request_repaint_after_for(delay, egui::ViewportId::ROOT);
}

#[cfg(test)]
mod managed_wire_tests {
    use super::*;

    #[test]
    fn uiw35_tearing_is_separate_and_only_exact_sent_or_restored_is_evidence() {
        let now=Instant::now();let (mut h,i,_,_)=setup(now);
        let st=h.drive_tearing(Some((i.scope,true)),Some(7),now,|_|panic!("no capability")).unwrap();
        assert_eq!(st.phase,Phase::Unavailable);
        h.receive(FromGame::RenderOffer{connection:7,chain:8,half_rate:true,pacing:true,tearing:true},Some(7),now);
        let issue=|h:&mut RenderHost,on:bool| {
            let mut sent=None;
            let st=h.drive_tearing(Some((i.scope,on)),Some(7),now,|m|{sent=Some(m);true}).unwrap();
            assert_eq!(st.phase,Phase::Requested);
            let Some(ToGame::RenderRequest{ticket,lane:Lane::WaylandTearing,target})=sent else {panic!()};
            assert_eq!(target,u32::from(on));ticket
        };
        let t=issue(&mut h,true);
        let success=Reply::TearingHintSent{submit_sequence:11,allow:true};
        let armed=Reply::Admission(Lane::WaylandTearing,Admission::Armed);
        let receive=|h:&mut RenderHost,t,m|h.receive(FromGame::RenderReply(t,m),Some(7),now);
        receive(&mut h,t,success); // no acceptance yet
        assert_eq!(h.tearing.unwrap().phase,Phase::Requested);
        receive(&mut h,t,armed);
        for wrong in [Ticket{connection_generation:8,..t},Ticket{chain_generation:3,..t},
            Ticket{launch_generation:4,..t},Ticket{output_generation:5,..t},Ticket{request_id:99,..t}] {
            receive(&mut h,wrong,success);
        }
        receive(&mut h,t,Reply::TearingHintSent{submit_sequence:12,allow:false});
        receive(&mut h,t,Reply::Admission(Lane::WaylandTearing,Admission::Released));
        receive(&mut h,t,Reply::PresentIntervals{last_sequence:2,count:1,intervals_us:[100;wire::PRESENT_CAP]});
        assert_eq!(h.tearing.unwrap().phase,Phase::Armed);
        receive(&mut h,t,success);
        receive(&mut h,t,Reply::TearingHintSent{submit_sequence:50,allow:true});
        assert_eq!((h.tearing.unwrap().sequence,h.tearing.unwrap().proof),(11,Some(success)));
        assert_eq!(h.requests[0].unwrap().phase,Phase::Requested);
        assert_eq!(h.requests[1].unwrap().phase,Phase::Requested);
        let off=issue(&mut h,false);
        receive(&mut h,off,armed);
        receive(&mut h,t,success);receive(&mut h,off,success); // old permit and wrong target
        receive(&mut h,off,Reply::TearingHintSent{submit_sequence:11,allow:false}); // same submission as On
        assert_eq!(h.tearing.unwrap().phase,Phase::Armed);
        receive(&mut h,off,Reply::TearingHintSent{submit_sequence:15,allow:false});
        assert_eq!(h.tearing.unwrap().phase,Phase::Released);
        assert!(h.drive_tearing(Some((i.scope,true)),None,now,|_|panic!("released")).is_none());
        assert!(h.tearing.is_none());
    }

    #[test]
    fn uiw35_tearing_withdraws_on_owner_change_or_stale_offer() {
        let now=Instant::now();let (mut h,i,_,_)=setup(now);
        h.receive(FromGame::RenderOffer{connection:7,chain:8,half_rate:true,pacing:true,tearing:true},Some(7),now);
        h.drive_tearing(Some((i.scope,true)),Some(7),now,|_|true).unwrap();let t=h.tearing.unwrap().t;
        let another=Scope{owner:i.scope.owner+1,..i.scope};
        let mut sent=Vec::new();
        assert!(h.drive_tearing(Some((another,true)),Some(7),now,|m|{sent.push(m);true}).is_none());
        assert!(matches!(sent.as_slice(),[ToGame::RenderRequest{ticket,lane:Lane::WaylandTearing,target:0}]
            if ticket.request_id>t.request_id && ticket.chain_generation==t.chain_generation));
        assert!(h.drive_tearing(Some((i.scope,true)),Some(7),now+PROBE_TTL,|_|panic!("expired")).is_none());
    }

    #[test]
    fn uiw35_present_tickets_scope_order_ttl_and_disconnect() {
        let t = Instant::now();
        let (_, i, _, _) = setup(t);
        let key = (i.scope,7,8);
        let mut h = PresentTracker::default();
        h.drive(Some(key), t, false, |_| panic!("off must not request"));
        h.drive(Some(key), t, true, |_|true);
        let (ticket,_) = h.pending.unwrap();
        let mut d = [0; wire::PRESENT_CAP]; d[..3].copy_from_slice(&[8_000,24_000,64_000]);
        let p = Reply::PresentIntervals{last_sequence:44,count:3,intervals_us:d};
        let at = t + Duration::from_millis(100);
        h.receive(ticket,p,Some(6),at); assert!(h.get(key,at).is_none());
        h.receive(Ticket{request_id:ticket.request_id+1,..ticket},p,Some(7),at);
        assert!(h.get(key,at).is_none());
        h.receive(ticket,p,Some(7),at);
        assert_eq!(h.get(key,t+Duration::from_millis(1499)).unwrap().intervals_us,[8_000,24_000,64_000]);
        assert_eq!(h.fresh(key,at).unwrap().1, t + PROBE_TTL);
        assert_eq!(h.fresh(key,t+Duration::from_millis(1499)).unwrap().1, t + PROBE_TTL);
        assert!(h.get(key,t+Duration::from_millis(1500)).is_none());
        h.drive(Some(key),at,true, |_|true);
        let (second,_) = h.pending.unwrap();
        h.receive(second,p,Some(7),at+Duration::from_millis(100));
        assert!(h.pending.is_some()); // replay / older last_sequence cannot replace accepted history
        let out = (Scope{output_generation:i.scope.output_generation+1,..i.scope},7,8);
        h.drive(Some(out),at,true, |_|true);
        assert!(h.get(out,at).is_none());
        h.receive(second,p,Some(7),at+Duration::from_millis(100)); assert!(h.get(out,at).is_none());
        h.drive(None,at,false, |_|panic!());assert!(h.pending.is_none());
        h.drive(Some(key),at,true, |_|true);
        h.drive(Some(key),t,true, |_|panic!());assert!(h.pending.is_none());
        h.drive(Some(key),t,true, |_|true);
        let (late,_) = h.pending.unwrap();
        h.receive(late,p,Some(7),t+PROBE_TTL);
        assert!(h.get(key,t+PROBE_TTL).is_none());
    }
    fn setup(now: Instant) -> (RenderHost, Intent, Ticket, Ticket) {
        let mut h = RenderHost::default();
        let i = Intent {
            scope: Scope {
                owner: 1,
                app_id: 11,
                playing_revision: 3,
                output_generation: 4,
                peer_pid: 33,
                peer_start_ticks: 38,
            },
            foreground_lease: (5, 10),
            half_rate: true,
            target_fps: Some(30),
            no_frame_generation: true,
            no_external_limiter: true,
        };
        h.receive(
            FromGame::RenderOffer {
                connection: 7,
                chain: 8,
                half_rate: true,
                pacing: true,
                tearing: false,
            },
            Some(7),
            now,
        );
        let mut ts = Vec::new();
        let status = h
            .sync(Some(i), Some(7), now, |m| {
                if let ToGame::RenderRequest { ticket, target, .. } = m {
                    assert_ne!(target, 0);
                    ts.push(ticket);
                }
                true
            })
            .unwrap()
            .1;
        assert_eq!(status.half_rate.phase, Phase::Requested);
        assert_eq!(status.frame_pacing.phase, Phase::Requested);
        assert_ne!(ts[0].request_id, ts[1].request_id);
        (h, i, ts[0], ts[1])
    }
    #[test]
    fn w52_vrs_observation_does_not_renew_or_prove_a_grant() {
        use wire::HalfRateReason::*;
        let start = Instant::now();
        let (mut h, i, t, _) = setup(start);
        let observation = |ticket, reason| FromGame::HalfRateReadback {
            connection: 7, chain: 8, ticket: Some(ticket), reason };
        let at = start + Duration::from_millis(10);
        h.receive(observation(t, WaitingForDraw), Some(7), at);
        assert!(h.half_grant_observation.is_none()); // no Armed yet
        h.receive(FromGame::RenderReply(t, Reply::Admission(Lane::HalfRate, Admission::Armed)), Some(7), at);
        h.receive(observation(Ticket { request_id: t.request_id + 1, ..t }, VariantFailed), Some(7), at);
        assert!(h.half_grant_observation.is_none());
        h.receive(observation(t, WaitingForDraw), Some(7), at);
        let (_, s) = h.sync(Some(i), Some(7), at, |_|true).unwrap();
        assert_eq!(s.half_rate.phase, Phase::Armed);
        assert_eq!(s.half_rate.half_rate_reason, Some((WaitingForDraw, at)));
        assert_eq!(s.half_rate.sequence, 0);
        assert_eq!(s.half_rate.evidence, None);
        assert_eq!(h.requests[0].unwrap().at, at);
        h.receive(proof(t, 8), Some(7), at + Duration::from_millis(1));
        let (_, s) = h.sync(Some(i), Some(7), at + Duration::from_millis(1), |_|true).unwrap();
        assert_eq!(s.half_rate.phase, Phase::Observed);
        assert!(s.half_rate.half_rate_reason.is_none());
        h.sync(None, Some(7), at, |_|true);
        assert!(h.half_grant_observation.is_none());
        h.receive(observation(t, VariantFailed), Some(7), at);
        assert!(h.half_grant_observation.is_none());
    }
    fn proof(t: Ticket, n: u64) -> FromGame {
        FromGame::RenderReply(
            t,
            Reply::Shaded {
                submit_sequence: n,
                image_index: 0,
                fragment_width: 1,
                fragment_height: 2,
                covered_draws: 1,
            },
        )
    }
    #[test]
    fn vrs_needs_same_armed_draw_ticket_and_never_uses_hud_fps_or_pacing() {
        let now = Instant::now();
        let (mut h, i, t, f) = setup(now);
        h.receive(FromGame::Fps(120), Some(7), now);
        h.receive(proof(t, 2), Some(7), now); // even valid-looking draws before admission
        assert_eq!(h.requests[0].unwrap().phase, Phase::Requested);
        h.receive(
            FromGame::RenderReply(t, Reply::Admission(Lane::HalfRate, Admission::Armed)),
            Some(7),
            now,
        );
        for other in [
            Ticket {
                request_id: f.request_id,
                ..t
            },
            Ticket {
                connection_generation: 9,
                ..t
            },
            Ticket {
                launch_generation: 9,
                ..t
            },
            Ticket {
                output_generation: 9,
                ..t
            },
            Ticket {
                chain_generation: 9,
                ..t
            },
        ] {
            h.receive(proof(other, 2), Some(7), now);
        }
        h.receive(proof(t, 2), Some(17), now);
        assert_eq!(h.requests[0].unwrap().phase, Phase::Armed);
        h.receive(proof(t, 8), Some(7), now);
        h.receive(proof(t, 2), Some(7), now);
        let st = h.sync(Some(i), Some(7), now, |_| true).unwrap().1;
        assert_eq!(st.half_rate.phase, Phase::Observed);
        assert_eq!(st.half_rate.sequence, 8);
        assert_eq!(st.frame_pacing.phase, Phase::Requested);
    }
    #[test]
    fn w43_same_renderer_new_sway_lease_needs_a_fresh_draw_and_authenticated_restore() {
        let start = Instant::now();
        let (mut host, intent, old, _) = setup(start);
        let admit = |t, a| FromGame::RenderReply(t, Reply::Admission(Lane::HalfRate, a));
        host.receive(admit(old, Admission::Armed), Some(7), start);
        host.receive(proof(old, 8), Some(7), start);

        let next = start + Duration::from_millis(50);
        let replacement = Intent { foreground_lease: (6, 10), ..intent };
        let mut commands = Vec::new();
        let (_, lanes) = host.sync(Some(replacement), Some(7), next, |msg| {
            if let ToGame::RenderRequest { ticket, lane: Lane::HalfRate, target } = msg {
                commands.push((ticket, target));
            }
            true
        }).unwrap();
        let [(retire, 0), (fresh, 1)] = commands.as_slice() else { panic!("retire then re-admit") };
        let fresh = *fresh;
        assert!(old.request_id < retire.request_id && retire.request_id < fresh.request_id);
        assert_eq!(lanes.half_rate.phase, Phase::Requested);
        assert!(lanes.half_rate.received_at.is_none());
        host.receive(proof(old, 9), Some(7), next);
        host.receive(admit(old, Admission::Released), Some(7), next);
        assert_eq!(host.requests[0].unwrap().phase, Phase::Requested);
        host.receive(admit(fresh, Admission::Armed), Some(7), next);
        host.receive(proof(fresh, 10), Some(7), next);
        let poll = next + Duration::from_millis(30);
        let (_, lanes) = host.sync(Some(replacement), Some(7), poll, |_| true).unwrap();
        assert_eq!(lanes.half_rate.received_at, Some(next));

        let off = Intent { half_rate: false, ..replacement };
        let mut restore = None;
        let (_, lanes) = host.sync(Some(off), Some(7), poll, |msg| {
            if let ToGame::RenderRequest { ticket, lane: Lane::HalfRate, target: 0 } = msg {
                restore = Some(ticket);
            }
            true
        }).unwrap();
        assert_eq!(lanes.half_rate.phase, Phase::Requested);
        assert!(lanes.half_rate.received_at.is_none());
        let restore = restore.unwrap();
        host.receive(admit(restore, Admission::Released), Some(7), poll);
        let (_, lanes) = host.sync(Some(off), Some(7), poll, |_| true).unwrap();
        assert_eq!(lanes.half_rate.phase, Phase::Released);
        assert_eq!(lanes.half_rate.received_at, Some(poll));

        let expired = poll + crate::bigpicture::quick_access::perf_profile::NATIVE_RENDER_FRESH;
        host.receive(FromGame::RenderOffer {
            connection: 7, chain: 8, half_rate: true, pacing: true, tearing: false,
        }, Some(7), expired);
        let (_, lanes) = host.sync(Some(off), Some(7), expired, |msg| {
            assert!(!matches!(msg, ToGame::RenderRequest { lane: Lane::HalfRate, .. }));
            true
        }).unwrap();
        assert_eq!(lanes.half_rate.phase, Phase::Ready);
        assert!(lanes.half_rate.request_id > restore.request_id);
        assert!(lanes.half_rate.received_at.is_none());
        host.receive(admit(restore, Admission::Released), Some(7), expired);
        assert!(host.requests[0].is_none());

        assert!(host.sync(None, Some(7), expired, |_| true).is_none());
        assert!(host.foreground_lease.is_none());
        let (_, resumed) = host.sync(Some(replacement), Some(7), expired, |_| true).unwrap();
        assert_ne!(resumed.half_rate.request_id, fresh.request_id);
        assert_eq!(resumed.half_rate.phase, Phase::Requested);
        assert!(resumed.half_rate.received_at.is_none());
    }

    #[test]
    fn limiter_requires_own_target_wait_and_successful_present() {
        let now = Instant::now();
        let (mut h, _, _, t) = setup(now);
        h.receive(
            FromGame::RenderReply(t, Reply::Admission(Lane::FramePacing, Admission::Armed)),
            Some(7),
            now,
        );
        for (fps, wait, res, phase) in [
            (45, 100, 0, Phase::Armed),
            (30, 0, 0, Phase::Armed),
            (30, 100, -4, Phase::Armed),
            (30, 100, 0, Phase::Observed),
        ] {
            h.receive(
                FromGame::RenderReply(
                    t,
                    Reply::Paced {
                        present_sequence: 4,
                        target_fps: fps,
                        waited_ns: wait,
                        interval_ns: 33_333_333,
                        present_result: res,
                        call_duration_ns: 9,
                        per_chain_result: None,
                    },
                ),
                Some(7),
                now,
            );
            assert_eq!(h.requests[1].unwrap().phase, phase);
        }
        assert_eq!(h.requests[0].unwrap().phase, Phase::Requested);
    }
    #[test]
    fn timeout_disconnect_replacement_and_external_policy_retire_independently() {
        let now = Instant::now();
        let (mut h, mut i, t, f) = setup(now);
        let late = now + Duration::from_secs(3);
        h.receive(
            FromGame::RenderOffer {
                connection: 7,
                chain: 8,
                half_rate: true,
                pacing: true,
                tearing: false,
            },
            Some(7),
            late,
        );
        h.receive(
            FromGame::RenderReply(t, Reply::Admission(Lane::HalfRate, Admission::Armed)),
            Some(7),
            late,
        );
        let mut cmds = Vec::new();
        let s = h
            .sync(Some(i), Some(7), late, |m| {
                cmds.push(m);
                true
            })
            .unwrap()
            .1;
        assert_eq!(s.half_rate.phase, Phase::TimedOut);
        assert_eq!(s.frame_pacing.phase, Phase::TimedOut);
        assert_eq!(cmds.len(), 2);
        assert!(
            cmds.iter()
                .all(|m| matches!(m, ToGame::RenderRequest { target: 0, .. }))
        );
        assert!(h.sync(Some(i), None, late, |_| false).is_none());
        i.no_external_limiter = false;
        h.receive(
            FromGame::RenderOffer {
                connection: 10,
                chain: 12,
                half_rate: true,
                pacing: true,
                tearing: false,
            },
            Some(10),
            late,
        );
        let s = h.sync(Some(i), Some(10), late, |_| true).unwrap().1;
        assert_eq!(s.frame_pacing.phase, Phase::Unavailable);
        assert_eq!(s.half_rate.phase, Phase::Requested);
        assert_eq!(
            (
                s.half_rate.connection_generation,
                s.half_rate.resource_generation
            ),
            (10, 12)
        );
        h.receive(proof(t, 300), Some(10), late);
        h.receive(
            FromGame::RenderReply(f, Reply::Admission(Lane::FramePacing, Admission::Armed)),
            Some(10),
            late,
        );
        assert_eq!(h.requests[0].unwrap().phase, Phase::Requested);
        assert!(h.requests[1].is_none());
        assert!(h.sync(None, None, late, |_| false).is_none());
        assert!(h.scope.is_none());
    }
}
