//! The app's end of the in-game overlay pipe (see
//! `crates/steamclient/src/overlay`).
//!
//! A game whose frames go through our steamclient DLL's graphics hook
//! (D3D11, D3D12, D3D9, OpenGL, or Vulkan) connects to `<ipc pipe>-overlay`
//! with its launch token (on Linux, where Proton games can't reach a Linux
//! named pipe, to a loopback TCP port instead). Each accepted connection
//! becomes a [`Conn`] the UI picks up with [`take_new`]: it runs the overlay
//! UI for that game and sends frames back with [`Conn::send`].

#[path = "../../steamclient/src/overlay/wire.rs"]
pub mod wire;

#[cfg(all(test, not(windows)))]
#[path = "../../steamclient/src/overlay/util.rs"]
mod util;

#[cfg(all(test, not(windows)))]
#[path = "../../steamclient/src/overlay/vulkan.rs"]
mod overlay_vulkan;

use crate::ipc::LaunchLease;
use model::AppId;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};
use wire::{FromGame, ToGame};

const MAX_RELIABLE_QUEUE: usize = 64;
const MAX_OUTBOUND_BYTES: usize = 64 * 1024 * 1024;


const PUBLIC_SHOT_RGB_CAP: usize = 3840 * 2160 * 3;
const PUBLIC_SHOT_MAX_PACKETS: usize = 1024;
const PUBLIC_SHOT_TTL: std::time::Duration = std::time::Duration::from_secs(5);
const PUBLIC_SHOT_CAPABILITY_TTL: std::time::Duration = std::time::Duration::from_millis(1500);
const PUBLIC_SHOT_REFRESH:std::time::Duration=std::time::Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PublicShotTicket {
    connection: u64,
    chain: u64,
    request: u64,
}

struct PendingPublicShot {
    ticket: PublicShotTicket,
    expires: std::time::Instant,
    dispatched: bool,
    expected: Option<usize>,
    received: usize,
    packets: Vec<FromGame>,
    complete: bool,
}

/// Separate from ordinary screenshots/frames; no partial stream ever reaches
/// the app. The immutable ticket belongs to just this verified connection.
#[derive(Default)]
struct PublicShotState {
    connection: u64,
    chain: u64,
    last_request: u64,
    offer_at: Option<std::time::Instant>,
    offer_had_lane: bool,
    offer_withdrawn:bool,
    advertised_at:Option<std::time::Instant>,
    ready_at: Option<std::time::Instant>,
    ready_pending: bool,
    pending: Option<PendingPublicShot>,
}

impl PublicShotState {
    fn revoke(&mut self) {
        self.offer_at = None;
        self.revoke_capability();
        // Preserve a seen true→all-false withdrawal through expiry.
    }

    fn revoke_capability(&mut self){
        self.advertised_at=None;
        self.ready_at = None;
        self.ready_pending = false;
        self.pending = None;
        // Keep the per-chain high-water marks until a newer authenticated
        // chain/connection arrives; a late replay cannot reissue its ticket.
    }

    fn expire(&mut self, allowed: bool, generation: u64, now: std::time::Instant) {
        if !allowed || generation == 0 || self.connection != generation
            || self.offer_at.is_some_and(|at| now.saturating_duration_since(at) >= PUBLIC_SHOT_CAPABILITY_TTL)
        {
            self.revoke();
            return;
        }
        if self.advertised_at.is_some_and(|at|now.saturating_duration_since(at)>=PUBLIC_SHOT_CAPABILITY_TTL){
            self.revoke_capability();
        }
        if self.ready_at.is_some_and(|at| now.saturating_duration_since(at) >= PUBLIC_SHOT_CAPABILITY_TTL) {
            self.ready_at = None;
            self.ready_pending = false;
            self.pending = None;
        }
        if self.pending.as_ref().is_some_and(|p| now >= p.expires) {
            self.pending = None;
        }
    }

    fn observe_offer(&mut self, allowed: bool, generation: u64, connection: u64,
        chain: u64, any_lane: bool, now: std::time::Instant)
    {
        self.expire(allowed, generation, now);
        if !allowed || connection == 0 || connection != generation || chain == 0 {
            return;
        }
        if self.connection != connection {
            *self = Self { connection, ..Self::default() };
        }
        if chain < self.chain { return; }
        if chain > self.chain {
            self.revoke();
            self.chain = chain;
            self.last_request = 0;
            self.offer_had_lane=false;
            self.offer_withdrawn=false;
        } else if self.offer_had_lane && !any_lane {
            // A true→all-false terminal offer cannot re-advertise the ended
            // chain. An initial all-false offer can still be a real chain.
            self.revoke();
            self.offer_withdrawn=true;
            self.offer_had_lane=false;
            return;
        }
        if self.offer_withdrawn&&!any_lane{return;}
        self.offer_withdrawn=false;
        self.offer_at = Some(now);
        self.offer_had_lane = any_lane;
    }

    fn offer_current(&self,generation:u64,connection:u64,chain:u64,now:std::time::Instant)->bool{
        generation!=0&&generation==connection&&connection==self.connection&&chain!=0&&chain==self.chain
            &&!self.offer_withdrawn&&self.offer_at.is_some_and(|at|now.saturating_duration_since(at)<PUBLIC_SHOT_CAPABILITY_TTL)
    }
    fn mark_advertised(&mut self,generation:u64,connection:u64,chain:u64,now:std::time::Instant)->bool{
        if !self.offer_current(generation,connection,chain,now){return false;}
        self.advertised_at=Some(now);
        true
    }
    fn ready(&self, generation: u64, connection: u64, chain: u64) -> bool {
        generation != 0 && generation == connection && connection == self.connection
            && chain != 0 && chain == self.chain && self.offer_at.is_some() && !self.offer_withdrawn
            && self.advertised_at.is_some() && self.ready_at.is_some()
    }

    fn begin(&mut self, ticket: PublicShotTicket, generation: u64, now: std::time::Instant) -> bool {
        if !self.ready(generation, ticket.connection, ticket.chain)
            || ticket.request == 0 || ticket.request <= self.last_request || self.pending.is_some()
        { return false; }
        self.last_request = ticket.request;
        self.pending = Some(PendingPublicShot {
            ticket, expires: now + PUBLIC_SHOT_TTL, dispatched: false,
            expected: None, received: 0, packets: Vec::new(), complete: false,
        });
        true
    }

    fn dispatch(&mut self, ticket: PublicShotTicket) -> bool {
        let Some(p) = self.pending.as_mut() else { return false };
        if p.ticket != ticket || p.dispatched || p.complete { return false; }
        p.dispatched = true;
        true
    }

    fn cancel(&mut self, ticket: PublicShotTicket) -> bool {
        if self.pending.as_ref().is_some_and(|p| p.ticket == ticket) {
            self.pending = None;
            true
        } else { false }
    }

    fn receive(&mut self, generation: u64, body_len: usize, m: FromGame, now: std::time::Instant) -> bool {
        // Framing prefix included: even a full RGB chunk is under 64 KiB.
        let fits = body_len != 0 && body_len.checked_add(4).is_some_and(|n| n < MAX_FROM_GAME_BYTES);
        if let FromGame::PublicShotReady { connection, chain } = &m {
            if !fits || *connection != generation || generation == 0 || self.connection != *connection
                || *chain == 0 || self.chain != *chain || !self.offer_current(generation,*connection,*chain,now)
                || !self.advertised_at.is_some_and(|at|now.saturating_duration_since(at)<PUBLIC_SHOT_CAPABILITY_TTL)
            { return false; }
            // The app can consume an earlier Ready before its same-poll
            // foreground/offer becomes usable. Publish the newest authenticated
            // heartbeat again, coalesced into this one boolean; never make
            // readiness sticky only on the first receipt.
            let wake = !self.ready_pending;
            self.ready_at = Some(now);
            self.ready_pending = true;
            return wake;
        }
        let ticket = match &m {
            FromGame::PublicShotStart { connection, chain, request, .. }
            | FromGame::PublicShotChunk { connection, chain, request, .. }
            | FromGame::PublicShotEnd { connection, chain, request, .. } =>
                PublicShotTicket { connection: *connection, chain: *chain, request: *request },
            _ => return false,
        };
        if !self.ready(generation, ticket.connection, ticket.chain) { return false; }
        let Some(p) = self.pending.as_mut() else { return false };
        if p.ticket != ticket || !p.dispatched || p.complete { return false; }
        let valid = fits && p.packets.len() < PUBLIC_SHOT_MAX_PACKETS && match &m {
            FromGame::PublicShotStart { width, height, .. } => {
                if p.expected.is_some() || *width == 0 || *height == 0 || *width > 3840 || *height > 2160 {
                    false
                } else {
                    let expected = (*width as usize).checked_mul(*height as usize).and_then(|n| n.checked_mul(3));
                    p.expected = expected.filter(|n| *n <= PUBLIC_SHOT_RGB_CAP);
                    p.expected.is_some()
                }
            }
            FromGame::PublicShotChunk { offset, bytes, .. } => {
                if bytes.is_empty() || *offset as usize != p.received {
                    false
                } else if let Some(end) = p.received.checked_add(bytes.len()).filter(|end| p.expected.is_some_and(|total| *end <= total)) {
                    p.received = end;
                    true
                } else { false }
            }
            FromGame::PublicShotEnd { ok, .. } => {
                if !*ok {
                    // An actual failure receipt carries no partial private
                    // pixels and may arrive before Start.
                    p.packets.clear();
                    p.complete = true;
                    true
                } else if p.expected == Some(p.received) {
                    p.complete = true;
                    true
                } else { false }
            }
            _ => false,
        };
        if !valid {
            // A malformed matching stream is never repaired or made into a
            // legacy receipt. Preserve the ticket high-water mark.
            self.pending = None;
            return false;
        }
        p.packets.push(m);
        p.complete
    }

    fn take_packets(&mut self, generation: u64) -> Vec<FromGame> {
        if !self.ready(generation, self.connection, self.chain) { return Vec::new(); }
        let mut packets = Vec::new();
        if std::mem::take(&mut self.ready_pending) {
            packets.push(FromGame::PublicShotReady { connection: self.connection, chain: self.chain });
        }
        if self.pending.as_ref().is_some_and(|p| p.complete) {
            if let Some(mut p) = self.pending.take() {
                packets.append(&mut p.packets);
            }
        }
        packets
    }

    fn deadline(&self) -> Option<std::time::Instant> {
        [self.offer_at.map(|v| v + PUBLIC_SHOT_CAPABILITY_TTL),
            self.advertised_at.map(|v|v+PUBLIC_SHOT_CAPABILITY_TTL),
            self.ready_at.map(|v| v + PUBLIC_SHOT_CAPABILITY_TTL),
            self.pending.as_ref().map(|p| p.expires)].into_iter().flatten().min()
    }
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum PublicConfigWork {
    Actual{revision:u64,eligible:bool},
    Advertise{connection:u64,chain:u64,revision:u64},
    Cancel(PublicShotTicket),
    Revoke{connection:u64,chain:u64},
}
impl PublicConfigWork {
    fn urgent(self)->bool{matches!(self,Self::Cancel(_)|Self::Revoke{..})}
}

struct QueuedOverlay {
    body: Vec<u8>,
    public: Option<PublicShotTicket>,
    config:Option<PublicConfigWork>,
}

/// Transport defends the separate public-only frame format: every used
/// texture must be self-contained, complete and unambiguous. Rendering still
/// has to prove a real draw on the authorized game image.
fn valid_public_shot_frame(m: &ToGame) -> bool {
    let ToGame::PublicShotFrame { pixels_per_point, cursor, set, free, meshes, .. } = m else { return false };
    if !pixels_per_point.is_finite() || *pixels_per_point <= 0.0 || *cursor > wire::cursor::NOT_ALLOWED
        || set.is_empty() || meshes.is_empty()
    { return false; }
    let mut ids = std::collections::HashSet::new();
    let mut nontransparent = std::collections::HashSet::new();
    let mut used = std::collections::HashSet::new();
    let mut freed = std::collections::HashSet::new();
    // Bound encoding before allocation, with conservative per-item headers.
    let Some(mut total) = free.len().checked_mul(8).and_then(|n| n.checked_add(64)) else { return false };
    for t in set {
        let expected = (t.size[0] as usize).checked_mul(t.size[1] as usize).and_then(|n| n.checked_mul(4));
        if t.pos.is_some() || t.size[0] == 0 || t.size[1] == 0 || expected != Some(t.rgba.len()) || !ids.insert(t.id) {
            return false;
        }
        let Some(n) = total.checked_add(t.rgba.len()).and_then(|n| n.checked_add(32)).filter(|n| *n <= MAX_OUTBOUND_BYTES) else { return false };
        total = n;
        if t.rgba.chunks_exact(4).any(|pixel| pixel[3] != 0) { nontransparent.insert(t.id); }
    }
    let mut drawable = false;
    for mesh in meshes {
        if !ids.contains(&mesh.texture) || mesh.vertices.is_empty() || mesh.vertices.len() % wire::VERTEX_SIZE != 0
            || mesh.indices.is_empty() || mesh.indices.len() % 3 != 0
            || !mesh.clip.iter().all(|v| v.is_finite()) || mesh.clip[0] >= mesh.clip[2] || mesh.clip[1] >= mesh.clip[3]
        { return false; }
        used.insert(mesh.texture);
        let Some(n) = mesh.indices.len().checked_mul(4).and_then(|n| n.checked_add(mesh.vertices.len()))
            .and_then(|n| n.checked_add(32)).and_then(|n| total.checked_add(n)).filter(|n| *n <= MAX_OUTBOUND_BYTES)
        else { return false };
        total = n;
        let count = mesh.vertices.len() / wire::VERTEX_SIZE;
        for vertex in mesh.vertices.chunks_exact(wire::VERTEX_SIZE) {
            if !vertex[..16].chunks_exact(4).all(|v| f32::from_le_bytes(v.try_into().unwrap()).is_finite()) {
                return false;
            }
        }
        if mesh.indices.iter().any(|i| *i as usize >= count) { return false; }
        // A valid index list alone may still be an empty/degenerate HUD.
        for tri in mesh.indices.chunks_exact(3) {
            let vertices = [tri[0], tri[1], tri[2]].map(|i| {
                let start = i as usize * wire::VERTEX_SIZE;
                let v = &mesh.vertices[start..start + wire::VERTEX_SIZE];
                (f32::from_le_bytes(v[..4].try_into().unwrap()) as f64,
                 f32::from_le_bytes(v[4..8].try_into().unwrap()) as f64, v[19])
            });
            let [(x0,y0,a0),(x1,y1,a1),(x2,y2,a2)] = vertices;
            let area = (x1-x0)*(y2-y0)-(y1-y0)*(x2-x0);
            if nontransparent.contains(&mesh.texture) && area != 0.0 && (a0 != 0 || a1 != 0 || a2 != 0)
                && x0.max(x1).max(x2) > mesh.clip[0] as f64 && x0.min(x1).min(x2) < mesh.clip[2] as f64
                && y0.max(y1).max(y2) > mesh.clip[1] as f64 && y0.min(y1).min(y2) < mesh.clip[3] as f64
            { drawable = true; }
        }
    }
    drawable && free.iter().all(|id| ids.contains(id) && !used.contains(id) && freed.insert(*id))
}

struct OutboundState {
    reliable: VecDeque<QueuedOverlay>,
    reliable_bytes: usize,
    latest_frame: Option<Vec<u8>>,
    closed: bool,
    public_shot: PublicShotState,
    config_revision:u64,
    latest_config:Option<(u64,Vec<u8>,bool)>,
    // One replaceable control plus at most one in-flight serial writer work.
    // Urgent revocation wins over a refresh; never a separate unbounded queue.
    config_control:Option<PublicConfigWork>,
    config_inflight:Option<PublicConfigWork>,
}

impl OutboundState {
    fn queue_config_control(&mut self,work:PublicConfigWork){
        if self.closed||self.latest_config.is_none(){return;}
        if self.config_inflight==Some(work){return;}
        // One explicit cancel owns the outstanding ticket. A global revoke
        // supersedes it, but a refresh may never replace either revocation.
        if matches!(self.config_control,Some(PublicConfigWork::Revoke{..})){return;}
        if self.config_control.is_some_and(PublicConfigWork::urgent)&&!matches!(work,PublicConfigWork::Revoke{..}){return;}
        self.config_control=Some(work);
    }

    fn expire_public(&mut self, allowed: bool, generation: u64, now: std::time::Instant) {
        let old_scope=(self.public_shot.connection,self.public_shot.chain);
        let advertised=self.public_shot.advertised_at.is_some();
        let dispatched=self.public_shot.pending.as_ref().filter(|p|p.dispatched).map(|p|p.ticket);
        self.public_shot.expire(allowed && !self.closed, generation, now);
        if advertised&&self.public_shot.advertised_at.is_none(){
            self.queue_config_control(PublicConfigWork::Revoke{connection:old_scope.0,chain:old_scope.1});
        }else if let Some(ticket)=dispatched.filter(|_|self.public_shot.pending.is_none()){
            self.queue_config_control(PublicConfigWork::Cancel(ticket));
        }
        self.purge_public_queue();
    }

    fn pop_config_control(&mut self)->Option<QueuedOverlay>{
        let kind=self.config_control.take()?;
        let (_,body,_)=self.latest_config.as_ref()?;
        self.config_inflight=Some(kind);
        Some(QueuedOverlay{body:body.clone(),public:None,config:Some(kind)})
    }

    fn purge_public_queue(&mut self) {
        let active = self.public_shot.pending.as_ref().map(|p| p.ticket);
        self.reliable.retain(|m| m.public.is_none() || m.public == active);
        self.reliable_bytes = self.reliable.iter().map(|m| m.body.len()).sum();
    }

    fn pop_outbound(&mut self) -> Option<QueuedOverlay> {
        if self.config_control.is_some_and(PublicConfigWork::urgent){
            return self.pop_config_control();
        }
        if let Some(msg) = self.reliable.pop_front() {
            self.reliable_bytes = self.reliable_bytes.saturating_sub(msg.body.len());
            Some(msg)
        } else if self.config_control.is_some(){
            self.pop_config_control()
        } else {
            self.latest_frame.take().map(|body| QueuedOverlay { body, public: None,config:None })
        }
    }
}

struct Outbound {
    // Nonzero only after a versioned native HELLO, its launch token and the
    // kernel's exact loopback client socket owner have all been checked.
    render_generation: std::sync::atomic::AtomicU64,
    render_peer_birth: std::sync::atomic::AtomicU64,
    render_inbox: Mutex<VecDeque<(std::time::Instant, FromGame)>>,
    state: Mutex<OutboundState>,
    notify: tokio::sync::Notify,
    closed_notify: tokio::sync::Notify,
    public_notify: tokio::sync::Notify,
}

impl Outbound {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            render_generation: 0.into(),
            render_peer_birth: 0.into(),
            render_inbox: Default::default(),
            state: Mutex::new(OutboundState {
                reliable: VecDeque::new(),
                reliable_bytes: 0,
                latest_frame: None,
                closed: false,
                public_shot: PublicShotState::default(),
                config_revision:0,latest_config:None,config_control:None,config_inflight:None,
            }),
            notify: tokio::sync::Notify::new(),
            closed_notify: tokio::sync::Notify::new(),
            public_notify: tokio::sync::Notify::new(),
        })
    }

    fn push_frame_only(&self, body: Vec<u8>) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.closed {
            return false;
        }
        s.latest_frame = Some(body);
        drop(s);
        self.notify.notify_one();
        true
    }

    fn push_reliable(&self, body: Vec<u8>, supersedes_frame: bool) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.expire_public(parent_screenshot_allowed(), self.generation(), std::time::Instant::now());
        if s.closed {
            return false;
        }
        let next_bytes = s.reliable_bytes.saturating_add(body.len());
        // Allow a single wire-valid message on an empty queue even if large;
        // enforce queue depth and cumulative byte cap when backlog builds up.
        if s.reliable.len() >= MAX_RELIABLE_QUEUE || (!s.reliable.is_empty() && next_bytes > MAX_OUTBOUND_BYTES) {
            // Game stalled and stopped draining the overlay pipe: close both
            // directions cleanly so the game sees EOF and can reconnect instead
            // of growing memory unboundedly or dropping texture deltas.
            s.closed = true;
            s.reliable.clear();
            s.reliable_bytes = 0;
            s.latest_frame = None;
            s.public_shot.revoke();
            s.config_control=None;s.config_inflight=None;s.latest_config=None;
            drop(s);
            self.notify.notify_waiters();
            self.closed_notify.notify_waiters();
            self.public_notify.notify_one();
            return false;
        }
        if supersedes_frame {
            s.latest_frame = None;
        }
        s.reliable_bytes = next_bytes;
        s.reliable.push_back(QueuedOverlay { body, public: None,config:None });
        drop(s);
        self.notify.notify_one();
        true
    }

    fn close(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.closed = true;
        s.reliable.clear();
        s.reliable_bytes = 0;
        s.latest_frame = None;
        s.public_shot.revoke();
        s.config_control=None;s.config_inflight=None;s.latest_config=None;
        drop(s);
        self.notify.notify_waiters();
        self.closed_notify.notify_waiters();
        self.public_notify.notify_one();
    }

    fn is_closed(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).closed
    }

    async fn wait_closed(&self) {
        loop {
            let notified = self.closed_notify.notified();
            if self.is_closed() {
                return;
            }
            notified.await;
        }
    }

    fn generation(&self) -> u64 {
        self.render_generation.load(std::sync::atomic::Ordering::Acquire)
    }

    fn public_offer(&self, allowed: bool, connection: u64, chain: u64, any_lane: bool, now: std::time::Instant) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let generation=self.generation();
        let allowed=allowed&&!s.closed&&self.render_peer_birth.load(std::sync::atomic::Ordering::Acquire)!=0;
        s.expire_public(allowed,generation,now);
        let old=(s.public_shot.connection,s.public_shot.chain,s.public_shot.advertised_at.is_some());
        s.public_shot.observe_offer(allowed,generation,connection,chain,any_lane,now);
        if old.2&&s.public_shot.advertised_at.is_none(){
            s.queue_config_control(PublicConfigWork::Revoke{connection:old.0,chain:old.1});
        }
        if allowed&&s.public_shot.offer_current(generation,connection,chain,now)
            &&s.public_shot.advertised_at.is_none_or(|at|now.saturating_duration_since(at)>=PUBLIC_SHOT_REFRESH)
        {
            if let Some((revision,_,true))=s.latest_config.as_ref(){
                let revision=*revision;
                s.queue_config_control(PublicConfigWork::Advertise{connection,chain,revision});
            }
        }
        s.purge_public_queue();
        drop(s);
        self.notify.notify_one();
        self.public_notify.notify_one();
    }

    fn revoke_public(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let old=(s.public_shot.connection,s.public_shot.chain,s.public_shot.advertised_at.is_some());
        s.public_shot.revoke();
        if old.2 {s.queue_config_control(PublicConfigWork::Revoke{connection:old.0,chain:old.1});}
        s.purge_public_queue();
        drop(s);
        self.notify.notify_one();
        self.public_notify.notify_one();
    }

    fn push_actual_config(&self,allowed:bool,eligible:bool,body:Vec<u8>,now:std::time::Instant)->bool{
        let mut s=self.state.lock().unwrap_or_else(|e|e.into_inner());
        s.expire_public(allowed,self.generation(),now);
        if s.closed{return false;}
        let next_bytes=s.reliable_bytes.saturating_add(body.len());
        if s.reliable.len()>=MAX_RELIABLE_QUEUE||(!s.reliable.is_empty()&&next_bytes>MAX_OUTBOUND_BYTES){
            drop(s);self.close();return false;
        }
        let Some(revision)=s.config_revision.checked_add(1)else{return false;};
        s.config_revision=revision;
        let eligible=eligible&&allowed&&wire::real_public_shot_hotkeys(&body);
        // A zero/disabled/unmanaged real config withdraws the local capability
        // immediately; the queued ordinary packet then revokes the guest.
        if !eligible{s.public_shot.revoke_capability();s.purge_public_queue();}
        s.latest_config=Some((revision,body.clone(),eligible));
        s.reliable_bytes=s.reliable.iter().map(|m|m.body.len()).sum::<usize>().saturating_add(body.len());
        s.reliable.push_back(QueuedOverlay{body,public:None,
            config:Some(PublicConfigWork::Actual{revision,eligible})});
        drop(s);self.notify.notify_one();self.public_notify.notify_one();true
    }

    // Last chance before the existing reliable write: no lock across await.
    // A queued stale advertisement cannot grant anything; actual hotkey
    // updates still travel as ordinary Config, with the existing QA guard.
    fn prepare_config(&self,allowed:bool,work:PublicConfigWork,body:Vec<u8>,now:std::time::Instant)
        ->Option<(Vec<u8>,Option<(u64,u64,u64)>)>{
        let mut s=self.state.lock().unwrap_or_else(|e|e.into_inner());
        let g=self.generation();
        s.expire_public(allowed,g,now);
        if s.closed{return None;}
        let managed=g!=0&&self.render_peer_birth.load(std::sync::atomic::Ordering::Acquire)!=0;
        let scope=(s.public_shot.connection,s.public_shot.chain);
        let current=allowed&&managed&&s.public_shot.offer_current(g,scope.0,scope.1,now);
        let (latest_revision,latest_body,eligible)=s.latest_config.as_ref()?.clone();
        let plain=|b:&[u8]|encode_parent_overlay_message(allowed,&ToGame::decode(b).ok()?);
        match work{
            PublicConfigWork::Actual{revision,eligible:actual_eligible}=>{
                let base=plain(&body)?;
                if current&&actual_eligible&&eligible&&revision==latest_revision{
                    if let Some(extended)=wire::encode_public_shot_config(&base,scope.0,scope.1,0){
                        return Some((extended,Some((scope.0,scope.1,revision))));
                    }
                }
                s.public_shot.revoke_capability();s.purge_public_queue();
                Some((base,None))
            }
            PublicConfigWork::Advertise{connection,chain,revision}=>{
                if !current||!eligible||scope!=(connection,chain)||revision!=latest_revision
                    ||s.public_shot.advertised_at.is_some_and(|at|now.saturating_duration_since(at)<PUBLIC_SHOT_REFRESH){return None;}
                wire::encode_public_shot_config(&latest_body,connection,chain,0)
                    .map(|b|(b,Some((connection,chain,revision))))
            }
            PublicConfigWork::Cancel(ticket)=>{
                if !managed||scope!=(ticket.connection,ticket.chain)||ticket.request==0{return None;}
                let base=plain(&latest_body)?;
                if current&&eligible{
                    if let Some(extended)=wire::encode_public_shot_config(&base,ticket.connection,ticket.chain,ticket.request){
                        return Some((extended,None));
                    }
                }
                // A loss of authorization/offer revokes the entire old scope
                // via ordinary guarded Config, never sends an affirmative flag.
                s.public_shot.revoke_capability();s.purge_public_queue();
                Some((base,None))
            }
            PublicConfigWork::Revoke{connection,chain}=>{
                if !managed||scope!=(connection,chain){return None;}
                let base=plain(&latest_body)?;
                s.public_shot.revoke_capability();s.purge_public_queue();
                Some((base,None))
            }
        }
    }

    fn finish_config(&self,allowed:bool,work:PublicConfigWork,advertised:Option<(u64,u64,u64)>,now:std::time::Instant){
        let mut s=self.state.lock().unwrap_or_else(|e|e.into_inner());
        if s.config_inflight==Some(work){s.config_inflight=None;}
        let g=self.generation();
        s.expire_public(allowed,g,now);
        if let Some((connection,chain,revision))=advertised.filter(|_|allowed&&!s.closed
            &&self.render_peer_birth.load(std::sync::atomic::Ordering::Acquire)!=0){
            if s.latest_config.as_ref().is_some_and(|(r,_,eligible)|*r==revision&&*eligible){
                s.public_shot.mark_advertised(g,connection,chain,now);
            }
        }
        drop(s);self.notify.notify_one();self.public_notify.notify_one();
    }

    fn push_public(&self, allowed: bool, ticket: PublicShotTicket, body: Vec<u8>, now: std::time::Instant) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let g = self.generation();
        s.expire_public(allowed, g, now);
        let next_bytes = s.reliable_bytes.saturating_add(body.len());
        if s.closed || !allowed || body.is_empty() || next_bytes > MAX_OUTBOUND_BYTES
            || s.config_control.is_some_and(PublicConfigWork::urgent)||s.config_inflight.is_some_and(PublicConfigWork::urgent)
            || s.reliable.len() >= MAX_RELIABLE_QUEUE || !s.public_shot.begin(ticket, g, now)
        { return false; }
        // Neither coalesce into nor supersede the ordinary frame/texture lane.
        s.reliable_bytes = next_bytes;
        s.reliable.push_back(QueuedOverlay { body, public: Some(ticket),config:None });
        drop(s);
        self.notify.notify_one();
        self.public_notify.notify_one();
        true
    }

    fn begin_public_write(&self, allowed: bool, ticket: PublicShotTicket, now: std::time::Instant) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.expire_public(allowed, self.generation(), now);
        s.public_shot.dispatch(ticket)
    }

    fn public_receive(&self, allowed: bool, body_len: usize, m: FromGame, now: std::time::Instant) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let g = self.generation();
        s.expire_public(allowed, g, now);
        let changed = s.public_shot.receive(g, body_len, m, now);
        s.purge_public_queue();
        drop(s);
        self.public_notify.notify_one();
        changed
    }

    fn public_ready(&self, allowed: bool, connection: u64, chain: u64, now: std::time::Instant) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let g = self.generation();
        s.expire_public(allowed, g, now);
        s.public_shot.ready(g, connection, chain)
    }

    fn take_public_packets(&self, allowed: bool, now: std::time::Instant) -> Vec<FromGame> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let g = self.generation();
        s.expire_public(allowed, g, now);
        s.public_shot.take_packets(g)
    }

    fn cancel_public(&self, ticket: PublicShotTicket) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let dispatched=s.public_shot.pending.as_ref().is_some_and(|p|p.ticket==ticket&&p.dispatched);
        let cancelled = s.public_shot.cancel(ticket);
        if cancelled&&dispatched{s.queue_config_control(PublicConfigWork::Cancel(ticket));}
        s.purge_public_queue();
        drop(s);
        self.notify.notify_one();
        self.public_notify.notify_one();
        cancelled
    }

    /// Expire even when ordinary traffic stops. No lock across an await.
    async fn expire_public_shots(&self) {
        loop {
            let changed = self.public_notify.notified();
            let deadline = {
                let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if s.closed { return; }
                s.expire_public(parent_screenshot_allowed(), self.generation(), std::time::Instant::now());
                if s.config_control.is_some(){self.notify.notify_one();}
                s.public_shot.deadline()
            };
            if let Some(deadline) = deadline {
                tokio::select! {
                    _ = changed => {},
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {},
                }
            } else {
                changed.await;
            }
        }
    }

    async fn recv_queued(&self) -> Option<QueuedOverlay> {
        loop {
            let notified = self.notify.notified();
            {
                let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
                s.expire_public(parent_screenshot_allowed(), self.generation(), std::time::Instant::now());
                if let Some(msg) = s.pop_outbound() { return Some(msg); }
                if s.closed {
                    return None;
                }
            }
            notified.await;
        }
    }

    #[cfg(test)]
    async fn recv(&self) -> Option<Vec<u8>> {
        self.recv_queued().await.map(|msg| msg.body)
    }
}

/// One game process drawing the overlay itself.
pub struct Conn {
    pub app_id: AppId,
    pub pid: u32,
    /// Back buffer size from the game's hello.
    pub size: (u32, u32),
    pub from_game: std::sync::mpsc::Receiver<FromGame>,
    to_game: Arc<Outbound>,
    // Remains attached to exactly the launching token, not just a reusable pid/app.
    lifetime: tokio::sync::watch::Receiver<()>,
}

impl Conn {
    pub fn take_render_packets(&self) -> Vec<(std::time::Instant, FromGame)> {
        let mut q = self
            .to_game
            .render_inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.is_closed() {
            q.clear();
        }
        q.drain(..).collect()
    }
    /// Compare the compositor-authenticated root's process identity with the
    /// kernel-verified IPC peer. A PID alone is never sufficient to issue.
    pub fn managed_game_peer(&self, pid: u32, start_ticks: u64) -> Option<u64> {
        let recorded = self
            .to_game
            .render_peer_birth
            .load(std::sync::atomic::Ordering::Acquire);
        if start_ticks == 0 || recorded != start_ticks {
            return None;
        }
        self.managed_layer_generation(pid)
    }
    pub fn managed_layer_generation(&self, expected_pid: u32) -> Option<u64> {
        let g = self
            .to_game
            .render_generation
            .load(std::sync::atomic::Ordering::Acquire);
        (expected_pid != 0 && self.pid == expected_pid && g != 0 && !self.is_closed()).then_some(g)
    }

    /// Queue a message; false once the game is gone.
    /// Mesh-only frames coalesce into a single latest-frame slot so a stalled
    /// game never causes unbounded memory growth.
    pub fn send(&self, m: &ToGame) -> bool {
        self.send_with_permission(parent_screenshot_allowed(), m)
    }

    fn send_with_permission(&self, allowed: bool, m: &ToGame) -> bool {
        if !allowed { self.to_game.revoke_public(); }
        if self.is_closed() { return false }
        if let ToGame::PublicShotFrame { connection, chain, request, .. } = m {
            if !allowed || self.app_id == 0
                || self.managed_layer_generation(self.pid) != Some(*connection)
                || self.to_game.render_peer_birth.load(std::sync::atomic::Ordering::Acquire) == 0
                || !valid_public_shot_frame(m)
            { return false; }
            let body = m.encode();
            if self.managed_layer_generation(self.pid) != Some(*connection) { return false; }
            return self.to_game.push_public(allowed, PublicShotTicket { connection: *connection, chain: *chain, request: *request },
                body, std::time::Instant::now());
        }
        if let ToGame::RenderRequest{ticket,..} = m {
            if self.managed_layer_generation(self.pid) != Some(ticket.connection_generation){return false;}
        }
        if matches!(m,ToGame::RenderChallenge{..}|ToGame::RenderWelcome(_)){return false;} // transport handshake only
        let Some(body)=encode_parent_overlay_message(allowed,m) else {return false;};
        if matches!(m,ToGame::Config{..}){
            let eligible=allowed&&self.app_id!=0&&self.managed_layer_generation(self.pid).is_some()
                &&self.to_game.render_peer_birth.load(std::sync::atomic::Ordering::Acquire)!=0;
            return self.to_game.push_actual_config(allowed,eligible,body,std::time::Instant::now());
        }
        match m {
            ToGame::Frame { set, free, .. } if set.is_empty() && free.is_empty() => {
                self.to_game.push_frame_only(body)
            }
            // Texture-bearing frames and closing the overlay supersede any older
            // queued mesh-only frame so a stale frame never renders after close.
            ToGame::Frame { .. } | ToGame::SetOpen(false) => self.to_game.push_reliable(body, true),
            _ => self.to_game.push_reliable(body, false),
        }
    }

    /// Queue an already encoded message.
    pub fn send_encoded(&self, body: Vec<u8>) -> bool {
        if body.first().is_some_and(|v|wire::is_config_message(*v)){
            // Raw callers may not smuggle a managed version extension. Exact
            // legacy Config goes through the typed current-permission path;
            // existing PROBE_V1 decodes to its original managed RenderRequest.
            return ToGame::decode(&body).is_ok_and(|m|match &m{
                ToGame::Config{..} if body.len()==11=>self.send(&m),
                ToGame::RenderRequest{..}=>self.send(&m),
                _=>false,
            });
        }
        if body.first().is_some_and(|v| wire::is_managed_to_game(*v)) {
            return ToGame::decode(&body).is_ok_and(|m| !matches!(&m, ToGame::PublicShotFrame { .. }) && self.send(&m));
        }
        if !parent_screenshot_allowed() {
            // Encoded callers cannot bypass the same typed QA gate.
            return ToGame::decode(&body).is_ok_and(|m| !matches!(&m, ToGame::PublicShotFrame { .. }) && self.send(&m));
        }
        !self.is_closed() && self.to_game.push_reliable(body, false)
    }

    /// The application still checks its current foreground game's owned
    /// scope and explicit user action. This is only live transport capability.
    pub fn public_shot_ready(&self, connection: u64, chain: u64) -> bool {
        let allowed = parent_screenshot_allowed() && self.app_id != 0
            && self.managed_layer_generation(self.pid).is_some()
            && self.to_game.render_peer_birth.load(std::sync::atomic::Ordering::Acquire) != 0;
        // Querying a stale ticket/chain cannot revoke the actual live scope.
        self.to_game.public_ready(allowed, connection, chain, std::time::Instant::now())
    }

    /// Dedicated bounded receipt queue; never enters the legacy F12 assembler.
    pub fn take_public_shot_packets(&self) -> Vec<FromGame> {
        let allowed = parent_screenshot_allowed() && self.app_id != 0
            && self.managed_layer_generation(self.pid).is_some()
            && self.to_game.render_peer_birth.load(std::sync::atomic::Ordering::Acquire) != 0;
        self.to_game.take_public_packets(allowed, std::time::Instant::now())
    }

    /// Application-side scope/focus loss withdraws exactly its own pending
    /// ticket, not another request, game, or connection. Late responses drop.
    pub fn cancel_public_shot(&self, connection: u64, chain: u64, request: u64) -> bool {
        self.to_game.cancel_public(PublicShotTicket { connection, chain, request })
    }

    pub fn is_closed(&self) -> bool {
        self.lifetime.has_changed().is_err() || self.to_game.is_closed()
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        if self
            .to_game
            .render_generation
            .load(std::sync::atomic::Ordering::Acquire)
            != 0
        {
            self.to_game.close();
        }
    }
}
static NEW: Mutex<Vec<Conn>> = Mutex::new(Vec::new());
type Waker = Arc<dyn Fn() + Send + Sync>;
static WAKER: OnceLock<Waker> = OnceLock::new();

/// Called whenever a game connects or sends input (the UI repaints).
pub fn set_waker(f: impl Fn() + Send + Sync + 'static) {
    let _ = WAKER.set(Arc::new(f));
}

fn wake() {
    if let Some(w) = WAKER.get() {
        w();
    }
}

/// Connections made since the last call.
pub fn take_new() -> Vec<Conn> {
    std::mem::take(&mut *NEW.lock().unwrap()).into_iter().filter(|c| !c.is_closed()).collect()
}

/// Take pending connections for one retiring game, preserving other handshakes.
pub fn take_for(app_id: AppId) -> Vec<Conn> {
    take_matching(&mut NEW.lock().unwrap(), app_id)
}

fn take_matching(queue: &mut Vec<Conn>, app_id: AppId) -> Vec<Conn> {
    if !queue.iter().any(|c| c.app_id == app_id) {
        return Vec::new();
    }
    let (retired, remaining) = std::mem::take(queue).into_iter().partition(|c| c.app_id == app_id);
    *queue = remaining;
    retired
}

/// A game connected and nobody picked it up yet.
pub fn has_new() -> bool {
    let mut queue = NEW.lock().unwrap();
    queue.retain(|c| !c.is_closed());
    !queue.is_empty()
}

/// Accept overlay connections on `<pipe>-overlay`. `app_for` checks a
/// launch token (the same tokens as the steamclient pipe).
#[cfg(windows)]
pub(crate) async fn accept(pipe: String, app_for: impl Fn(&str) -> Option<LaunchLease> + Send + Sync + 'static) {
    use tokio::net::windows::named_pipe::ServerOptions;
    let name = wire::pipe_name(&pipe);
    let app_for: Arc<dyn Fn(&str) -> Option<LaunchLease> + Send + Sync> = Arc::new(app_for);
    let mut first = true;
    loop {
        let server = match ServerOptions::new().first_pipe_instance(first).reject_remote_clients(true).create(&name) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("overlay pipe {name}: {e}");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            }
        };
        first = false;
        if server.connect().await.is_err() {
            continue;
        }
        tokio::spawn(serve(server, app_for.clone()));
    }
}

/// Accept overlay connections from Proton games on a loopback socket.
#[cfg(not(windows))]
pub(crate) async fn accept_tcp(listener: tokio::net::TcpListener, app_for: impl Fn(&str) -> Option<LaunchLease> + Send + Sync + 'static) {
    let app_for: Arc<dyn Fn(&str) -> Option<LaunchLease> + Send + Sync> = Arc::new(app_for);
    loop {
        match listener.accept().await {
            Ok((stream, peer)) if peer.ip().is_loopback() => {
                let _ = stream.set_nodelay(true);
                let endpoints = stream.local_addr().ok().map(|server| (server, peer));
                tokio::spawn(serve_bound(stream, app_for.clone(), endpoints));
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("overlay socket: {e}");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
    }
}

const MAX_HELLO_BYTES: usize = 512;
const MAX_FROM_GAME_BYTES: usize = 64 * 1024;

async fn read_message(r: &mut (impl tokio::io::AsyncRead + Unpin), max_bytes: usize) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let n = r.read_u32_le().await? as usize;
    if n == 0 || n > max_bytes {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "bad overlay message"));
    }
    let mut body = vec![0u8; n];
    r.read_exact(&mut body).await?;
    Ok(body)
}

#[cfg(any(windows, test))]
async fn serve<S>(pipe: S, app_for: Arc<dyn Fn(&str) -> Option<LaunchLease> + Send + Sync>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
{
    serve_bound(pipe, app_for, None).await;
}

#[cfg(any(target_os = "linux", test))]
fn birth_from_stat(stat: &str, pid: u32) -> Option<u64> {
    // Field 2 may contain spaces or ')'; count after the last close paren.
    let (head, fields) = stat.rsplit_once(')')?;
    if head.split_once('(')?.0.trim().parse::<u32>().ok()? != pid {
        return None;
    }
    fields
        .split_ascii_whitespace()
        .nth(19)?
        .parse::<u64>()
        .ok()
        .filter(|n| *n != 0)
}
#[cfg(target_os = "linux")]
fn birth_ticks(pid: u32) -> Option<u64> {
    birth_from_stat(
        &std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?,
        pid,
    )
}
/// Credentials come from a kernel AF_UNIX connection, not from TCP. The
/// abstract name is bound BEFORE the prompt, contains no credential/token,
/// and disappears on close (including timeout/cancel). The stream carries no
/// app data. Port owner, process birth and actual Unix PID/UID must all agree.
#[cfg(target_os = "linux")]
async fn credential_handshake(
    w: &mut (impl tokio::io::AsyncWrite + Unpin),
    pid: u32,
    g: u64,
    endpoints: (std::net::SocketAddr, std::net::SocketAddr),
) -> Option<u64> {
    use std::os::{
        linux::net::SocketAddrExt,
        unix::{
            fs::MetadataExt,
            net::{SocketAddr, UnixListener},
        },
    };
    use tokio::io::AsyncWriteExt;
    let (server, client) = endpoints;
    if pid == 0 || g == 0 {
        return None;
    }
    let birth = tokio::task::spawn_blocking(move || {
        let before = birth_ticks(pid)?;
        (verified_socket_owner(pid, server, client) && birth_ticks(pid) == Some(before))
            .then_some(before)
    })
    .await
    .ok()??;
    let host_pid = std::process::id();
    let addr = SocketAddr::from_abstract_name(wire::credential_socket(host_pid, g)).ok()?;
    let listener = UnixListener::bind_addr(&addr).ok()?;
    listener.set_nonblocking(true).ok()?;
    let listener = tokio::net::UnixListener::from_std(listener).ok()?;
    let m = ToGame::RenderChallenge {
        host_pid,
        connection: g,
    }
    .encode();
    let mut frame = Vec::with_capacity(m.len() + 4);
    frame.extend_from_slice(&(m.len() as u32).to_le_bytes());
    frame.extend_from_slice(&m);
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        w.write_all(&frame).await.ok()?;
        w.flush().await.ok()?;
        let (stream, _) = listener.accept().await.ok()?;
        let cred = stream.peer_cred().ok()?; // SO_PEERCRED on Linux
        let pid_ok = cred.pid().and_then(|n| u32::try_from(n).ok()) == Some(pid);
        let uid = std::fs::metadata("/proc/self").ok()?.uid();
        (pid_ok && cred.uid() == uid && birth_ticks(pid) == Some(birth)).then_some(birth)
    })
    .await
    .ok()?
}

/// A self-reported PID or a loopback token alone isn't a layer identity.
/// Check the already established *client-side* socket inode against the
/// claimed process. No command lines, FD targets or network contents are used.
/// If procfs, IPv4 tuples or identity are unavailable retain legacy overlay only.
#[cfg(target_os = "linux")]
fn verified_socket_owner(
    pid: u32,
    server: std::net::SocketAddr,
    client: std::net::SocketAddr,
) -> bool {
    use std::{
        fs,
        io::{BufRead, BufReader},
        os::unix::fs::{FileTypeExt, MetadataExt},
    };
    let (std::net::SocketAddr::V4(server), std::net::SocketAddr::V4(client)) = (server, client)
    else {
        return false;
    };
    if pid == 0 || !server.ip().is_loopback() || !client.ip().is_loopback() {
        return false;
    }
    let root = std::path::PathBuf::from(format!("/proc/{pid}"));
    let Ok(process) = fs::metadata(&root) else {
        return false;
    };
    let address = |a: std::net::SocketAddrV4| {
        format!(
            "{:08X}:{:04X}",
            u32::from_ne_bytes(a.ip().octets()),
            a.port()
        )
    };
    let (local, remote) = (address(client), address(server));
    let Ok(tcp) = fs::File::open(root.join("net/tcp")) else {
        return false;
    };
    let mut inode = None;
    for row in BufReader::new(tcp).lines().skip(1).take(65536) {
        let Ok(row) = row else { return false };
        let mut f = row.split_ascii_whitespace();
        f.next();
        if f.next() != Some(local.as_str())
            || f.next() != Some(remote.as_str())
            || f.next() != Some("01")
        {
            continue;
        }
        let Some(n) = f
            .nth(5)
            .and_then(|n| n.parse::<u64>().ok())
            .filter(|n| *n != 0)
        else {
            return false;
        };
        if inode.replace(n).is_some() {
            return false;
        }
    }
    let Some(inode) = inode else { return false };
    let Ok(fds) = fs::read_dir(root.join("fd")) else {
        return false;
    };
    // stat follows the procfs link, without inspecting paths or opening user FDs.
    let owns = fds.take(65536).filter_map(Result::ok).any(|f| {
        fs::metadata(f.path()).is_ok_and(|m| m.file_type().is_socket() && m.ino() == inode)
    });
    owns && fs::metadata(&root)
        .is_ok_and(|now| now.dev() == process.dev() && now.ino() == process.ino())
}
static NEXT_RENDER_CONNECTION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

async fn serve_bound<S>(pipe: S, app_for: Arc<dyn Fn(&str) -> Option<LaunchLease> + Send + Sync>,
    endpoints: Option<(std::net::SocketAddr,std::net::SocketAddr)>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
{
    use tokio::io::AsyncWriteExt;
    let (mut r, mut w) = tokio::io::split(pipe);
    let hello = tokio::time::timeout(std::time::Duration::from_secs(10), read_message(&mut r, MAX_HELLO_BYTES)).await;
    let Ok(Ok(Ok(handshake))) = hello.map(|m| m.map(|b| FromGame::decode(&b))) else {return;};
    let (token,pid,width,height,versioned)=match handshake {
        FromGame::Hello{token,pid,width,height}=>(token,pid,width,height,false),
        FromGame::LayerHello{token,pid,width,height}=>(token,pid,width,height,true),
        _=>return,
    };
    let Some((app_id, mut lifetime)) = app_for(&token) else {
        tracing::warn!("overlay: connection with an unknown launch token");
        return;
    };
    tracing::info!("in-game overlay: app {app_id} (pid {pid}) draws it, {width}x{height}");
    let (in_tx, in_rx) = std::sync::mpsc::channel();
    let outbound = Outbound::new();
    let generation = if versioned && endpoints.is_some() && lifetime.has_changed().is_ok() {
        NEXT_RENDER_CONNECTION
            .fetch_update(
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
                |v| v.checked_add(1),
            )
            .unwrap_or(0)
    } else {
        0
    };
    #[cfg(target_os = "linux")]
    let birth = if let (Some(ep), true) = (endpoints, generation != 0) {
        tokio::select! {biased; _=lifetime.changed()=>return, result=credential_handshake(&mut w,pid,generation,ep)=>result}
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    let birth = None::<u64>;
    let generation = if let Some(birth) = birth.filter(|_| lifetime.has_changed().is_ok()) {
        outbound
            .render_peer_birth
            .store(birth, std::sync::atomic::Ordering::Release);
        outbound
            .render_generation
            .store(generation, std::sync::atomic::Ordering::Release);
        if !outbound.push_reliable(ToGame::RenderWelcome(generation).encode(), false)
            || !outbound.push_reliable(wire::half_rate_observer_config(generation), false) {
            return;
        }
        generation
    } else {
        0
    };
    NEW.lock().unwrap().push(Conn {
        app_id, pid, size: (width, height), from_game: in_rx, to_game: outbound.clone(), lifetime: lifetime.clone(),
    });
    wake();
    let writer_out = outbound.clone();
    let mut writer_lifetime = lifetime.clone();
    let writer = tokio::spawn(async move {
        tokio::select! {
            biased;
            _ = writer_lifetime.changed() => {},
            _ = writer_out.expire_public_shots() => {},
            _ = async {
                while let Some(QueuedOverlay { mut body, public, config }) = writer_out.recv_queued().await {
                    if let Some(ticket) = public
                        && !writer_out.begin_public_write(parent_screenshot_allowed(), ticket, std::time::Instant::now())
                    { continue; }
                    let mut advertised=None;
                    if let Some(work)=config{
                        let Some((prepared,advertise))=writer_out.prepare_config(parent_screenshot_allowed(),work,body,std::time::Instant::now())else{
                            writer_out.finish_config(parent_screenshot_allowed(),work,None,std::time::Instant::now());continue;
                        };
                        body=prepared;advertised=advertise;
                    }
                    let mut buf = Vec::with_capacity(body.len() + 4);
                    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
                    buf.extend_from_slice(&body);
                    if w.write_all(&buf).await.is_err() || w.flush().await.is_err() {
                        break;
                    }
                    if let Some(work)=config{
                        writer_out.finish_config(parent_screenshot_allowed(),work,advertised,std::time::Instant::now());
                    }
                }
            } => {},
        }
        writer_out.close();
    });
    loop {
        let body = tokio::select! {
            biased;
            _ = lifetime.changed() => break,
            _ = outbound.wait_closed() => break,
            res = read_message(&mut r, MAX_FROM_GAME_BYTES) => match res {
                Ok(b) => b,
                Err(_) => break,
            },
        };
        match FromGame::decode(&body) {
            // The handshake belongs to this connection only.
            Ok(FromGame::Hello { .. } | FromGame::LayerHello { .. }) => break,
            Ok(FromGame::RenderOffer { connection, .. } | FromGame::HalfRateReadback { connection, .. })
                if generation == 0 || connection != generation =>
            {
                continue;
            }
            Ok(FromGame::RenderReply(t, _))
                if generation == 0 || t.connection_generation != generation =>
            {
                continue;
            }
            Ok(m @ (FromGame::RenderOffer { .. } | FromGame::RenderReply(..) | FromGame::HalfRateReadback { .. })) => {
                if let FromGame::RenderOffer { connection, chain, half_rate, pacing, tearing } = &m {
                    outbound.public_offer(parent_screenshot_allowed()&&app_id!=0&&generation!=0&&lifetime.has_changed().is_ok(),
                        *connection,*chain,*half_rate||*pacing||*tearing,std::time::Instant::now());
                }
                // Timestamp on ingress, never when a stalled UI eventually polls.
                // Overflow invalidates the connection (and its permits) rather
                // than silently dropping an ordered revoke/chain transition.
                {
                    let mut q = outbound
                        .render_inbox
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if q.len() >= 64 {
                        break;
                    }
                    q.push_back((std::time::Instant::now(), m));
                }
                wake();
            }
            Ok(m @ (FromGame::PublicShotReady { .. } | FromGame::PublicShotStart { .. }
                | FromGame::PublicShotChunk { .. } | FromGame::PublicShotEnd { .. })) => {
                let allowed = parent_overlay_receipt_allowed(parent_screenshot_allowed(), &m)
                    && app_id != 0 && generation != 0 && lifetime.has_changed().is_ok()
                    && outbound.render_peer_birth.load(std::sync::atomic::Ordering::Acquire) != 0;
                // Only the complete, bounded, exact ticket enters the dedicated
                // app queue. No fallback to the untagged legacy screenshot.
                if outbound.public_receive(allowed, body.len(), m, std::time::Instant::now()) {
                    wake();
                }
            }
            Ok(m) => {
                if matches!(&m, FromGame::Resize { .. }) { outbound.revoke_public(); }
                // Drop the entire capture family at the transport boundary,
                // including unsolicited/late ACKs and partial RGB streams.
                // Continue normal overlay input, rendering and EOF handling.
                if !parent_overlay_receipt_allowed(parent_screenshot_allowed(),&m) {continue;}
                if in_tx.send(m).is_err() {
                    break;
                }
                wake();
            }
            Err(_) => break,
        }
    }
    outbound.close();
    // If the UI never picked up the connection, do not keep an EOF handle in
    // the queue. Match the actual connection, not a pid reused by the next game.
    NEW.lock().unwrap().retain(|c| !Arc::ptr_eq(&c.to_game, &outbound));
    writer.abort();
    let _ = writer.await;
    // Dropping `r`, `w`, and `in_tx` closes both transport halves and tells the UI the game is gone.
    drop(in_tx);
    wake();
}

/// Screenshots captured or viewed in Aurora stay local unless the user
/// explicitly confirms an upload action for that specific screenshot.
pub const AUTO_UPLOAD_SCREENSHOTS: bool = false;

/// The parent process must never capture into or mutate the ordinary gallery
/// of an explicitly isolated QA session. Unlike arbitrary environment values,
/// this flag represents the validated, process-lifetime QA scope.
pub fn parent_screenshot_allowed() -> bool {
    !crate::store::qa_transfers_active()
}

// VK=0 is ignored by both renderer config parsers. This nonzero code has
// no existing VK-to-X11 mapping, while the transport/persistence fences
// are authoritative even for a guest that ignores the hotkey setting.
pub const QA_DISABLED_SCREENSHOT_VK: u32 = u32::MAX;

fn encode_parent_overlay_message(allowed: bool, m:&ToGame) -> Option<Vec<u8>> {
    if !allowed {
        match m {
            ToGame::TakeScreenshot | ToGame::PublicShotFrame { .. }=>return None,
            ToGame::Config{overlay_mods,overlay_vk,..}=>return Some(ToGame::Config {
                overlay_mods:*overlay_mods,overlay_vk:*overlay_vk,shot_mods:0,shot_vk:QA_DISABLED_SCREENSHOT_VK,
            }.encode()),
            _=>{}
        }
    }
    Some(m.encode())
}

fn parent_overlay_receipt_allowed(allowed: bool, m:&FromGame)->bool {
    allowed || !matches!(m,FromGame::Screenshot(_) | FromGame::ScreenshotStart{..}
        | FromGame::ScreenshotChunk(_) | FromGame::ScreenshotEnd
        | FromGame::PublicShotReady { .. } | FromGame::PublicShotStart { .. }
        | FromGame::PublicShotChunk { .. } | FromGame::PublicShotEnd { .. })
}

const QA_SCREENSHOT_DENIED: &str = "Screenshots are unavailable in private QA mode.";

fn with_parent_screenshot_permission<T>(allowed: bool, action: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    if !allowed { return Err(QA_SCREENSHOT_DENIED.into()); }
    action()
}

/// Explicit consent gate for any screenshot upload flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenshotUploadPolicy {
    /// Local storage only: never auto-upload on capture, exit, or gallery view.
    LocalOnly,
    /// Explicitly confirmed by the user for a single screenshot.
    ExplicitUserConfirmed,
}

/// Returns `true` only when the user has explicitly confirmed an upload.
pub const fn may_upload_screenshot(policy: ScreenshotUploadPolicy) -> bool {
    matches!(policy, ScreenshotUploadPolicy::ExplicitUserConfirmed)
}

/// A saved local screenshot (main JPEG/PNG and optional 200px thumbnail).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalScreenshot {
    pub path: std::path::PathBuf,
    pub thumb: Option<std::path::PathBuf>,
    pub name: String,
    pub modified: u64,
}

/// Folder where screenshots for `app_id` live (Steam's `userdata` folder when
/// available, otherwise Aurora's own config data folder).
pub fn screenshots_dir(steam_root: &std::path::Path, account_id: u32, app_id: AppId) -> std::path::PathBuf {
    if !steam_root.as_os_str().is_empty() && account_id != 0 {
        steam_root
            .join("userdata")
            .join(account_id.to_string())
            .join("760")
            .join("remote")
            .join(app_id.to_string())
            .join("screenshots")
    } else {
        crate::store::config_dir().join("screenshots").join(app_id.to_string())
    }
}

// Automatic picks must never include the ownerless legacy folder. That
// folder is a separate, explicit choice in the two gallery views.
fn account_remote(root: &std::path::Path, account_id: u32) -> Option<std::path::PathBuf> {
    (root.is_absolute() && account_id != 0)
        .then(|| root.join("userdata").join(account_id.to_string()).join("760/remote"))
}

fn real_dirs(root: &std::path::Path, dir: &std::path::Path) -> bool {
    let Ok(relative) = dir.strip_prefix(root) else { return false };
    let mut cursor = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else { return false };
        cursor.push(name);
        if !std::fs::symlink_metadata(&cursor).is_ok_and(|m| m.is_dir()) {
            return false;
        }
    }
    true
}

pub fn current_screenshot_folder(root: &std::path::Path, account_id: u32, app_id: AppId) -> Option<std::path::PathBuf> {
    if !parent_screenshot_allowed() { return None; }
    let dir = account_remote(root, account_id)?.join(app_id.to_string()).join("screenshots");
    real_dirs(root, &dir).then_some(dir)
}

#[test]
fn w114_qa_parent_wire_blocks_requests_and_all_stream_receipts_without_disabling_overlay() {
    let take=ToGame::TakeScreenshot;
    assert!(encode_parent_overlay_message(false,&take).is_none());
    assert_eq!(encode_parent_overlay_message(true,&take),Some(take.encode()));
    let config=ToGame::Config{overlay_mods:wire::MOD_SHIFT,overlay_vk:9,shot_mods:0,shot_vk:0x7B};
    let guarded=encode_parent_overlay_message(false,&config).unwrap();
    assert_eq!(ToGame::decode(&guarded).unwrap(),ToGame::Config{
        overlay_mods:wire::MOD_SHIFT,overlay_vk:9,shot_mods:0,shot_vk:QA_DISABLED_SCREENSHOT_VK,
    });
    assert_eq!(encode_parent_overlay_message(true,&config),Some(config.encode()));
    let close=ToGame::SetOpen(false);
    assert_eq!(encode_parent_overlay_message(false,&close),Some(close.encode()));
    for msg in [FromGame::Screenshot(true),FromGame::Screenshot(false),
        FromGame::ScreenshotStart{width:1,height:1},FromGame::ScreenshotChunk(vec![0,0,0]),FromGame::ScreenshotEnd] {
        assert!(!parent_overlay_receipt_allowed(false,&msg));
        assert!(parent_overlay_receipt_allowed(true,&msg));
    }
    assert!(parent_overlay_receipt_allowed(false,&FromGame::Fps(60)));
    assert!(parent_overlay_receipt_allowed(false,&FromGame::Opened(true)));
}

#[test]
fn w114_qa_parent_screenshot_permission_rejects_before_any_destination_or_writer() {
    // No filesystem, capture, environment, or global QA-state setup: a
    // denied operation must not evaluate the supplied destination closure.
    let denied = with_parent_screenshot_permission(false, || -> Result<(), String> {
        panic!("QA must not resolve, create, delete, or write a gallery path")
    });
    assert_eq!(denied, Err(QA_SCREENSHOT_DENIED.to_owned()));
    let mut called=false;
    assert_eq!(with_parent_screenshot_permission(true, || {called=true;Ok(17)}),Ok(17));
    assert!(called);
}

#[test]
fn automatic_screenshot_sources_need_an_account_root() {
    let root = if cfg!(windows) { std::path::Path::new("D:/fixture") } else { std::path::Path::new("/fixture") };
    assert!(account_remote(root, 0).is_none());
    assert!(account_remote(std::path::Path::new("relative"), 7).is_none());
    assert_eq!(account_remote(root, 7).unwrap(), root.join("userdata/7/760/remote"));
    assert_ne!(account_remote(root, 7), account_remote(root, 8));
}

fn screenshot_stamp()->String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}{m:02}{d:02}{:02}{:02}{:02}", rem / 3600, rem / 60 % 60, rem % 60)
}

fn reserve_screenshot_file(dir: &std::path::Path, ext: &str) -> Result<(std::path::PathBuf, std::fs::File), String> {
    let stamp=screenshot_stamp();
    for n in 1..=10_000u32 {
        let path = dir.join(format!("{stamp}_{n}.{ext}"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("could not allocate unique screenshot filename".into())
}

/// Encode an RGB frame as JPEG + 200px wide thumbnail into Steam's screenshot library.
pub fn save_screenshot_rgb(steam_root: &std::path::Path, account_id: u32, app_id: AppId, width: u32, height: u32, rgb: Vec<u8>) -> Result<std::path::PathBuf, String> {
    // The destination helper can fall back to config_dir(); gate even that
    // lookup, before any IO, decoding, temp file, or gallery write.
    with_parent_screenshot_permission(parent_screenshot_allowed(), ||
        save_screenshot_rgb_in(&screenshots_dir(steam_root, account_id, app_id), width, height, rgb))
}

fn save_screenshot_rgb_in(dir: &std::path::Path, width: u32, height: u32, rgb: Vec<u8>) -> Result<std::path::PathBuf, String> {
    with_parent_screenshot_permission(parent_screenshot_allowed(), || Ok(()))?;
    use std::io::Write;
    const THUMB_WIDTH: u32 = 200;
    if width == 0 || height == 0 {
        return Err("empty screenshot dimensions".into());
    }
    let expected = (width as usize).checked_mul(height as usize).and_then(|px| px.checked_mul(3)).ok_or("screenshot dimensions overflow")?;
    if rgb.len() != expected {
        return Err(format!("bad screenshot buffer size: {} != {expected}", rgb.len()));
    }
    std::fs::create_dir_all(dir.join("thumbnails")).map_err(|e| e.to_string())?;
    let img = image::RgbImage::from_raw(width, height, rgb).ok_or("bad image size")?;
    let (path, file) = reserve_screenshot_file(dir, "jpg")?;
    let write_res = (|| -> Result<(), String> {
        let mut writer = std::io::BufWriter::new(file);
        img.write_to(&mut writer, image::ImageFormat::Jpeg).map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    let th = THUMB_WIDTH.min(width).max(1);
    let thumb = image::imageops::thumbnail(&img, th, (height as u64 * th as u64 / width.max(1) as u64).max(1) as u32);
    let _ = thumb.save_with_format(dir.join("thumbnails").join(path.file_name().unwrap_or_default()), image::ImageFormat::Jpeg);
    Ok(path)
}

// Public HUD capture has its own memory preparation and final publication.
// The old F12 paths above keep their existing behavior and format.
pub struct PreparedPublicShotRgb {
    jpeg:Vec<u8>,
    thumbnail:Vec<u8>,
}

fn encode_public_shot_rgb_memory(width:u32,height:u32,rgb:Vec<u8>)->Result<PreparedPublicShotRgb,String>{
    if width==0||height==0||width>3840||height>2160{return Err("invalid public screenshot dimensions".into());}
    let size=(width as usize).checked_mul(height as usize).and_then(|n|n.checked_mul(3)).ok_or("public screenshot size overflow")?;
    if size>PUBLIC_SHOT_RGB_CAP||rgb.len()!=size{return Err("invalid public screenshot buffer".into());}
    let img=image::RgbImage::from_raw(width,height,rgb).ok_or("bad image size")?;
    let th=200u32.min(width).max(1);
    let thumb=image::imageops::thumbnail(&img,th,(height as u64*th as u64/width as u64).max(1) as u32);
    let mut jpeg=std::io::Cursor::new(Vec::new());
    let mut thumbnail=std::io::Cursor::new(Vec::new());
    img.write_to(&mut jpeg,image::ImageFormat::Jpeg).map_err(|e|e.to_string())?;
    thumb.write_to(&mut thumbnail,image::ImageFormat::Jpeg).map_err(|e|e.to_string())?;
    let (jpeg,thumbnail)=(jpeg.into_inner(),thumbnail.into_inner());
    if jpeg.is_empty()||thumbnail.is_empty()||jpeg.len()>MAX_OUTBOUND_BYTES||thumbnail.len()>PUBLIC_SHOT_RGB_CAP{
        return Err("public screenshot encoding exceeds bounds".into());
    }
    Ok(PreparedPublicShotRgb{jpeg,thumbnail})
}

pub fn prepare_public_shot_rgb(width:u32,height:u32,rgb:Vec<u8>)->Result<PreparedPublicShotRgb,String>{
    with_parent_screenshot_permission(parent_screenshot_allowed(),||encode_public_shot_rgb_memory(width,height,rgb))
}

/// Native game-only retains its lossless PNG, including its original bytes.
/// Prepare entirely in memory before entering the shared scoped publisher.
pub struct PreparedNativeShotPng {
    png:Vec<u8>,
    thumbnail:Vec<u8>,
}

fn encode_native_shot_png_memory(png:Vec<u8>)->Result<PreparedNativeShotPng,String>{
    // Same maximum raw geometry/PNG bound as the one-frame game producer.
    const MAX_NATIVE_PNG:usize=3840*2160*4+1024*1024;
    if png.len()>MAX_NATIVE_PNG || png.get(..8)!=Some(b"\x89PNG\r\n\x1a\n".as_slice())
        || png.get(8..16)!=Some(b"\0\0\0\rIHDR".as_slice()){
        return Err("invalid native screenshot PNG".into());
    }
    let dimension=|range:std::ops::Range<usize>|->Option<u32>{
        Some(u32::from_be_bytes(png.get(range)?.try_into().ok()?))
    };
    let width=dimension(16..20).ok_or("invalid native screenshot width")?;
    let height=dimension(20..24).ok_or("invalid native screenshot height")?;
    if width==0||height==0||width>3840||height>2160{
        return Err("invalid native screenshot dimensions".into());
    }
    // This is the already bounded, authenticated game-only PNG, not desktop
    // or user filesystem input. Check dimensions before decoding/thumbnail.
    let decoded=image::load_from_memory_with_format(&png,image::ImageFormat::Png)
        .map_err(|_|"invalid native screenshot PNG")?;
    if decoded.width()!=width||decoded.height()!=height{
        return Err("native screenshot dimensions changed".into());
    }
    let th=200u32.min(width).max(1);
    let thumb=decoded.thumbnail(th,(height as u64*th as u64/width as u64).max(1) as u32);
    let mut thumbnail=std::io::Cursor::new(Vec::new());
    thumb.write_to(&mut thumbnail,image::ImageFormat::Png).map_err(|_|"native screenshot thumbnail failed")?;
    let thumbnail=thumbnail.into_inner();
    if thumbnail.is_empty()||thumbnail.len()>MAX_NATIVE_PNG{
        return Err("native screenshot thumbnail exceeds bounds".into());
    }
    Ok(PreparedNativeShotPng{png,thumbnail})
}

pub fn prepare_native_shot_png(png:Vec<u8>)->Result<PreparedNativeShotPng,String>{
    with_parent_screenshot_permission(parent_screenshot_allowed(),||encode_native_shot_png_memory(png))
}

fn public_shot_commit_allowed(allowed:&dyn Fn()->bool)->Result<(),String>{
    if parent_screenshot_allowed()&&allowed(){Ok(())}else{Err("public screenshot ticket revoked".into())}
}

#[cfg(target_os="linux")]
fn remove_own_public_link(source:&std::path::Path,dest:&std::path::Path){
    use std::os::unix::fs::MetadataExt;
    // Never remove an old or replacement file. Only undo our own freshly
    // linked inode, and never follow a destination symlink.
    if let (Ok(a),Ok(b))=(std::fs::symlink_metadata(source),std::fs::symlink_metadata(dest)){
        if a.is_file()&&b.is_file()&&a.dev()==b.dev()&&a.ino()==b.ino(){
            let _=std::fs::remove_file(dest);
        }
    }
}

/// Final local publication only. The caller supplies the freshly validated
/// exact screenshot directory and holds the sealed same-ticket Route guard.
/// No fallback directory, re-encoding, network or overwrite is possible.
pub fn publish_prepared_public_shot_rgb(dir:&std::path::Path,prepared:PreparedPublicShotRgb,
    allowed:&dyn Fn()->bool)->Result<std::path::PathBuf,String>{
    publish_prepared_screenshot(dir,prepared.jpeg,prepared.thumbnail,"jpg",allowed)
}

/// Lossless game-only counterpart; identical target checks and own-link
/// rollback as the already guarded public path, never the legacy raw writer.
pub fn publish_prepared_native_shot_png(dir:&std::path::Path,prepared:PreparedNativeShotPng,
    allowed:&dyn Fn()->bool)->Result<std::path::PathBuf,String>{
    publish_prepared_screenshot(dir,prepared.png,prepared.thumbnail,"png",allowed)
}

fn publish_prepared_screenshot(dir:&std::path::Path,main_bytes:Vec<u8>,thumb_bytes:Vec<u8>,ext:&'static str,
    allowed:&dyn Fn()->bool)->Result<std::path::PathBuf,String>{
    public_shot_commit_allowed(allowed)?;
    #[cfg(not(target_os="linux"))]
    {let _=(dir,main_bytes,thumb_bytes,ext);return Err("native public screenshot unavailable".into());}
    #[cfg(target_os="linux")]
    {
        use std::io::Write;
        if !dir.is_absolute()||dir.file_name().and_then(|n|n.to_str())!=Some("screenshots"){
            return Err("invalid public screenshot directory".into());
        }
        let thumb_dir=dir.join("thumbnails");
        public_shot_commit_allowed(allowed)?;
        std::fs::create_dir_all(&thumb_dir).map_err(|e|e.to_string())?;
        // The app revalidates all existing target path components immediately
        // before this call. Recheck the two final directories before any write.
        for path in [dir,thumb_dir.as_path()]{
            let meta=std::fs::symlink_metadata(path).map_err(|e|e.to_string())?;
            if !meta.file_type().is_dir()||std::fs::canonicalize(path).map_err(|e|e.to_string())?.as_path()!=path{
                return Err("public screenshot directory changed".into());
            }
        }
        public_shot_commit_allowed(allowed)?;
        let mut main=tempfile::NamedTempFile::new_in(dir).map_err(|e|e.to_string())?;
        public_shot_commit_allowed(allowed)?;
        let mut thumb=tempfile::NamedTempFile::new_in(&thumb_dir).map_err(|e|e.to_string())?;
        main.write_all(&main_bytes).and_then(|_|main.flush()).map_err(|e|e.to_string())?;
        public_shot_commit_allowed(allowed)?;
        thumb.write_all(&thumb_bytes).and_then(|_|thumb.flush()).map_err(|e|e.to_string())?;
        let stamp=screenshot_stamp();
        // The temporary byte files remain ours until both unique hard links
        // are published. hard_link never replaces an existing destination.
        for n in 1..=10_000u32{
            public_shot_commit_allowed(allowed)?;
            let name=format!("{stamp}_{n}.{ext}");
            let path=dir.join(&name);
            let thumb_path=thumb_dir.join(&name);
            match std::fs::hard_link(thumb.path(),&thumb_path){
                Ok(())=>{}
                Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>continue,
                Err(e)=>return Err(e.to_string()),
            }
            if let Err(e)=public_shot_commit_allowed(allowed){
                remove_own_public_link(thumb.path(),&thumb_path);return Err(e);
            }
            match std::fs::hard_link(main.path(),&path){
                Ok(())=>{
                    if let Err(e)=public_shot_commit_allowed(allowed){
                        remove_own_public_link(main.path(),&path);
                        remove_own_public_link(thumb.path(),&thumb_path);
                        return Err(e);
                    }
                    return Ok(path);
                }
                Err(e)=>{
                    remove_own_public_link(thumb.path(),&thumb_path);
                    if e.kind()!=std::io::ErrorKind::AlreadyExists{return Err(e.to_string());}
                }
            }
        }
        Err("could not allocate unique public screenshot filename".into())
    }
}

#[cfg(test)]
#[test]
fn w50_public_screenshot_preparation_is_bounded_memory_and_rejects_bad_dimensions(){
    assert!(encode_public_shot_rgb_memory(0,1,vec![]).is_err());
    assert!(encode_public_shot_rgb_memory(3841,1,vec![]).is_err());
    assert!(encode_public_shot_rgb_memory(1,2161,vec![]).is_err());
    assert!(encode_public_shot_rgb_memory(1,1,vec![0;2]).is_err());
    let prepared=encode_public_shot_rgb_memory(2,2,vec![80;12]).unwrap();
    assert!(prepared.jpeg.starts_with(&[0xff,0xd8]));
    assert!(prepared.thumbnail.starts_with(&[0xff,0xd8]));
    assert!(public_shot_commit_allowed(&||false).is_err());
}

#[cfg(test)]
#[test]
fn w52_native_screenshot_preparation_retains_lossless_bytes_and_rejects_bad_header(){
    // Entirely synthetic 2x2 buffer; no screenshot file, account, or path.
    let img=image::RgbaImage::from_pixel(2,2,image::Rgba([11,22,33,255]));
    let mut bytes=std::io::Cursor::new(Vec::new());
    img.write_to(&mut bytes,image::ImageFormat::Png).unwrap();
    let bytes=bytes.into_inner();
    let p=encode_native_shot_png_memory(bytes.clone()).unwrap();
    assert_eq!(p.png,bytes);
    assert!(p.thumbnail.starts_with(b"\x89PNG\r\n\x1a\n"));
    let thumb=image::load_from_memory_with_format(&p.thumbnail,image::ImageFormat::Png).unwrap();
    assert_eq!((thumb.width(),thumb.height()),(2,2));
    let mut huge=bytes.clone();huge[16..20].copy_from_slice(&3841u32.to_be_bytes());
    assert!(encode_native_shot_png_memory(huge).is_err());
    assert!(encode_native_shot_png_memory(bytes[..20].to_vec()).is_err());
    assert!(encode_native_shot_png_memory(vec![1,2,3]).is_err());
    // Authorization is checked before any directory inspection.
    let result=publish_prepared_native_shot_png(std::path::Path::new("not-a-destination"),p,&||false);
    assert!(result.is_err());
}

/// Persist a validated PNG screenshot + 200px wide thumbnail into Aurora's screenshot directory.
pub fn save_screenshot_png(steam_root: &std::path::Path, account_id: u32, app_id: AppId, png: &[u8]) -> Result<std::path::PathBuf, String> {
    with_parent_screenshot_permission(parent_screenshot_allowed(), ||
        save_screenshot_png_in(&screenshots_dir(steam_root, account_id, app_id), png))
}

fn save_screenshot_png_in(dir: &std::path::Path, png: &[u8]) -> Result<std::path::PathBuf, String> {
    with_parent_screenshot_permission(parent_screenshot_allowed(), || Ok(()))?;
    use std::io::Write;
    const THUMB_WIDTH: u32 = 200;
    if png.is_empty() {
        return Err("empty PNG screenshot".into());
    }
    let decoded = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|e| format!("invalid PNG screenshot: {e}"))?;
    let width = decoded.width();
    let height = decoded.height();
    if width == 0 || height == 0 {
        return Err("empty screenshot dimensions".into());
    }
    std::fs::create_dir_all(dir.join("thumbnails")).map_err(|e| e.to_string())?;
    let (path, mut file) = reserve_screenshot_file(dir, "png")?;
    let write_res = (|| -> Result<(), String> {
        file.write_all(png).map_err(|e| e.to_string())?;
        file.flush().map_err(|e| e.to_string())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    let th = THUMB_WIDTH.min(width).max(1);
    let thumb = decoded.thumbnail(th, (height as u64 * th as u64 / width.max(1) as u64).max(1) as u32);
    let _ = thumb.save_with_format(dir.join("thumbnails").join(path.file_name().unwrap_or_default()), image::ImageFormat::Png);
    Ok(path)
}

/// List local screenshots for `app_id` (newest first).
pub fn list_screenshots(steam_root: &std::path::Path, account_id: u32, app_id: AppId) -> Vec<LocalScreenshot> {
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    if let Some(dir) = current_screenshot_folder(steam_root, account_id, app_id) {
        collect_screenshots_in(&dir, &mut seen, &mut out);
    }
    out.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| b.name.cmp(&a.name)));
    out
}

fn collect_screenshots_in(dir: &std::path::Path, seen: &mut std::collections::BTreeSet<std::path::PathBuf>, out: &mut Vec<LocalScreenshot>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let path = entry.path();
        if !entry.file_type().is_ok_and(|ty| ty.is_file()) {
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if !matches!(ext.as_str(), "jpg" | "jpeg" | "png") {
            continue;
        }
        if !seen.insert(path.clone()) {
            continue;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let thumb_path = dir.join("thumbnails").join(&name);
        let thumb = thumb_path.is_file().then_some(thumb_path);
        let modified = entry.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
        out.push(LocalScreenshot { path, thumb, name, modified });
    }
}

/// List all local screenshots recorded across every game on this machine (newest first).
pub fn list_all_screenshots() -> Vec<(AppId, LocalScreenshot)> {
    if !parent_screenshot_allowed() { return Vec::new(); }
    let mut out = Vec::new();
    collect_screenshot_library(&crate::store::config_dir().join("screenshots"), false, &mut out);
    out.sort_by(|a, b| b.1.modified.cmp(&a.1.modified).then_with(|| b.1.name.cmp(&a.1.name)));
    out
}

pub(crate) fn last_screenshot(steam_root: Option<&std::path::Path>, account_id: u32) -> Option<LocalScreenshot> {
    if !parent_screenshot_allowed() { return None; }
    let root = steam_root?;
    let remote = account_remote(root, account_id)?;
    if !real_dirs(root, &remote) { return None; }
    let mut shots = Vec::new();
    collect_screenshot_library(&remote, true, &mut shots);
    shots.into_iter().map(|(_, s)| s).max_by(|a, b| {
        a.modified.cmp(&b.modified).then_with(|| a.name.cmp(&b.name))
    })
}

fn collect_screenshot_library(base: &std::path::Path, steam_layout: bool, out: &mut Vec<(AppId, LocalScreenshot)>) {
    let Ok(rd) = std::fs::read_dir(base) else { return };
    let mut seen = std::collections::BTreeSet::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let Some(app_id) = entry.file_name().to_str().and_then(|s| s.parse::<AppId>().ok()) else {
            continue;
        };
        let mut per_app = Vec::new();
        let dir = if steam_layout { entry.path().join("screenshots") } else { entry.path() };
        if steam_layout && !real_dirs(base, &dir) { continue; }
        collect_screenshots_in(&dir, &mut seen, &mut per_app);
        for s in per_app {
            out.push((app_id, s));
        }
    }
}

/// Delete a screenshot and its companion thumbnail from disk without following symlinks.
pub fn delete_screenshot(path: &std::path::Path) -> Result<(), String> {
    with_parent_screenshot_permission(parent_screenshot_allowed(), || Ok(()))?;
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("refusing to delete non-regular screenshot path".into());
    }
    std::fs::remove_file(path).map_err(|e| e.to_string())?;
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let thumbs_dir = parent.join("thumbnails");
        if std::fs::symlink_metadata(&thumbs_dir)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
        {
            let thumb = thumbs_dir.join(name);
            if std::fs::symlink_metadata(&thumb)
                .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
            {
                let _ = std::fs::remove_file(thumb);
            }
        }
    }
    Ok(())
}

/// Request from a running game to open the in-game modal or floating keyboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextInputRequest {
    pub app_id: AppId,
    pub floating: bool,
    pub password: bool,
    pub multiline: bool,
    pub description: String,
    /// Optional Unicode character limit (`None` = unlimited).
    pub max_chars: Option<usize>,
    /// Text already in the game's field before opening the OSK.
    pub original_text: String,
}

/// Completion event emitted back to the requesting game when the OSK closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextInputResult {
    pub app_id: AppId,
    pub floating: bool,
    pub submitted: bool,
    /// Committed UTF-8 text when `submitted` is true; original text preserved when false.
    pub text: String,
}

impl TextInputResult {
    /// UTF-8 byte length including NUL terminator when submitted, or `0` when cancelled.
    pub fn utf8_len_with_nul(&self) -> usize {
        if self.submitted {
            self.text.len().saturating_add(1)
        } else {
            0
        }
    }

    /// Encode this completion into the loopback [`crate::ipc::protocol::GameEvent`]
    /// pushed back to the requesting game token, bounding modal UTF-8 text cleanly
    /// at a valid character boundary via [`copy_utf8_cstr`].
    pub fn into_ipc_event(self, request_id: u64) -> crate::ipc::protocol::GameEvent {
        if self.floating {
            crate::ipc::protocol::GameEvent::FloatingGamepadTextInputDismissed { request_id }
        } else {
            let text = if self.submitted {
                let mut bounded = vec![0u8; 4096];
                let n = copy_utf8_cstr(&self.text, &mut bounded);
                if n > 0 {
                    String::from_utf8_lossy(&bounded[..n - 1]).into_owned()
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            crate::ipc::protocol::GameEvent::GamepadTextInputDismissed {
                request_id,
                app_id: self.app_id,
                submitted: self.submitted,
                text,
            }
        }
    }
}

/// Active in-game OSK editing session that keeps the original text separate from
/// the mutable draft so cancelling (`Esc` / `B` / dismiss) never overwrites it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextInputSession {
    app_id: AppId,
    floating: bool,
    password: bool,
    multiline: bool,
    description: String,
    max_chars: Option<usize>,
    original_text: String,
    draft: String,
}

impl TextInputSession {
    pub fn begin(req: TextInputRequest) -> Self {
        let draft = req.original_text.clone();
        Self {
            app_id: req.app_id,
            floating: req.floating,
            password: req.password,
            multiline: req.multiline,
            description: req.description,
            max_chars: req.max_chars,
            original_text: req.original_text,
            draft,
        }
    }

    pub fn app_id(&self) -> AppId {
        self.app_id
    }

    pub fn is_floating(&self) -> bool {
        self.floating
    }

    pub fn is_password(&self) -> bool {
        self.password
    }

    pub fn is_multiline(&self) -> bool {
        self.multiline
    }

    pub fn description(&self) -> &str {
        &self.description
    }

    pub fn max_chars(&self) -> Option<usize> {
        self.max_chars
    }

    pub fn original_text(&self) -> &str {
        &self.original_text
    }

    pub fn draft(&self) -> &str {
        &self.draft
    }

    pub fn draft_mut(&mut self) -> &mut String {
        &mut self.draft
    }

    /// Confirm the draft, stripping interior NULs and clamping safely to `max_chars`
    /// Unicode scalar values without splitting multi-byte UTF-8 sequences.
    pub fn submit(self) -> TextInputResult {
        let limit = self.max_chars.unwrap_or(usize::MAX);
        let mut clean = String::with_capacity(self.draft.len());
        for ch in self.draft.chars().filter(|&c| c != '\0').take(limit) {
            clean.push(ch);
        }
        TextInputResult {
            app_id: self.app_id,
            floating: self.floating,
            submitted: true,
            text: clean,
        }
    }

    /// Cancel the session (`Esc` / `B` / dismiss), discarding all draft edits and
    /// preserving the game's original text without overwriting.
    pub fn cancel(self) -> TextInputResult {
        TextInputResult {
            app_id: self.app_id,
            floating: self.floating,
            submitted: false,
            text: self.original_text,
        }
    }
}

/// Copy `text` into a NUL-terminated UTF-8 byte buffer without splitting multi-byte
/// characters or panicking on small/empty buffers. Returns bytes written (including NUL).
pub fn copy_utf8_cstr(text: &str, buf: &mut [u8]) -> usize {
    if buf.is_empty() {
        return 0;
    }
    let mut n = text.len().min(buf.len() - 1);
    while n > 0 && !text.is_char_boundary(n) {
        n -= 1;
    }
    buf[..n].copy_from_slice(&text.as_bytes()[..n]);
    buf[n] = 0;
    n + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retiring_game_preserves_other_handshakes_in_order() {
        let (live, _) = tokio::sync::watch::channel(());
        let conn = |app_id, pid| Conn {
            app_id, pid, size: (1, 1),
            from_game: std::sync::mpsc::channel().1,
            to_game: Outbound::new(), lifetime: live.subscribe(),
        };
        let mut queue = vec![conn(2, 10), conn(1, 11), conn(3, 12), conn(1, 13)];
        let ids = |items: &[Conn]| items.iter().map(|c| c.pid).collect::<Vec<_>>();
        assert_eq!(ids(&take_matching(&mut queue, 1)), [11, 13]);
        assert!(take_matching(&mut queue, 1).is_empty());
        assert_eq!(ids(&queue), [10, 12]);
    }

    #[tokio::test]
    async fn w33_overlay_forgets_live_pipe_on_retirement_even_when_peer_stays_open() {
        use tokio::io::AsyncWriteExt;
        use std::time::Duration;
        let app = 4_000_033;
        let (owner, lease) = tokio::sync::watch::channel(());
        let (mut client, server) = tokio::io::duplex(1024);
        let task = tokio::spawn(serve(server, Arc::new(move |token| {
            (token == "fixture-a").then(|| (app, lease.clone()))
        })));
        let hello = FromGame::Hello { token: "fixture-a".into(), pid: 73, width: 16, height: 16 }.encode();
        client.write_u32_le(hello.len() as u32).await.unwrap();
        client.write_all(&hello).await.unwrap();
        let old = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(c) = take_for(app).pop() { break c }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        assert!(!old.is_closed());
        drop(owner);
        // The old UI handle is invalid even before the background task is scheduled.
        assert!(old.is_closed());
        let open = ToGame::SetOpen(true).encode();
        assert!(!old.send_encoded(open.clone()));
        tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
        assert!(matches!(old.from_game.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
        // A distinct token with a reused app id/pid is not closed with the old one.
        let (next_owner, next) = tokio::sync::watch::channel(());
        let next = Conn { app_id: app, pid: 73, size: (16, 16), from_game: std::sync::mpsc::channel().1,
            to_game: Outbound::new(), lifetime: next };
        assert!(!next.is_closed());
        assert!(next.send_encoded(open));
        drop(next_owner);
        assert!(next.is_closed());
    }

    #[tokio::test]
    async fn retired_overlay_eof_preserves_a_pending_same_app_and_pid_successor() {
        use std::future::{Future, poll_fn};
        use std::pin::pin;
        use std::task::Poll;
        use tokio::io::AsyncWriteExt;

        fn take_fixture(app: AppId, peer: &Arc<Outbound>) -> bool {
            super::NEW.lock().unwrap().iter()
                .any(|c| c.app_id == app && Arc::ptr_eq(&c.to_game, peer) && !c.is_closed())
        }
        let app = 4_000_046;
        let pid = 73; // Deliberately identical in the two independent leases.
        let hello = |token: &str| FromGame::Hello {
            token: token.into(), pid, width: 16, height: 16,
        }.encode();
        let (old_owner, old_lease) = tokio::sync::watch::channel(());
        let (mut old_client, old_server) = tokio::io::duplex(1024);
        let mut old = pin!(serve(old_server, Arc::new(move |token| {
            (token == "old-fixture").then(|| (app, old_lease.clone()))
        })));
        let old_hello = hello("old-fixture");
        old_client.write_u32_le(old_hello.len() as u32).await.unwrap();
        old_client.write_all(&old_hello).await.unwrap();
        poll_fn(|cx| { assert!(old.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
        let previous = take_for(app).pop().expect("old connection was admitted");
        assert!(!previous.is_closed());

        // Keep the old server future parked until the same title's successor
        // is already queued. No timing, process or socket dependency.
        drop(old_owner);
        assert!(previous.is_closed());
        let (next_owner, next_lease) = tokio::sync::watch::channel(());
        let (mut next_client, next_server) = tokio::io::duplex(1024);
        let mut next = pin!(serve(next_server, Arc::new(move |token| {
            (token == "next-fixture").then(|| (app, next_lease.clone()))
        })));
        let next_hello = hello("next-fixture");
        next_client.write_u32_le(next_hello.len() as u32).await.unwrap();
        next_client.write_all(&next_hello).await.unwrap();
        poll_fn(|cx| { assert!(next.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
        let successor = super::NEW.lock().unwrap().iter()
            .find(|c| c.app_id == app && c.pid == pid)
            .map(|c| c.to_game.clone()).expect("successor queued before old cleanup");
        assert!(!Arc::ptr_eq(&successor, &previous.to_game));
        old.await;
        assert!(take_fixture(app, &successor), "old EOF must not remove the live successor");
        let live = take_for(app).pop().expect("successor still available");
        assert!(!live.is_closed());
        assert!(live.send_encoded(ToGame::SetOpen(true).encode()));
        let bytes = tokio::time::timeout(
            std::time::Duration::from_secs(2), read_message(&mut next_client, MAX_FROM_GAME_BYTES)
        ).await.unwrap().unwrap();
        assert_eq!(ToGame::decode(&bytes).unwrap(), ToGame::SetOpen(true));
        drop(next_owner);
        next.await;
        assert!(live.is_closed());
    }


    #[tokio::test]
    async fn retiring_overlay_discards_ready_old_input_before_loading_other_game() {
        use std::future::{Future, poll_fn};
        use std::pin::pin;
        use std::task::Poll;
        use tokio::io::AsyncWriteExt;

        async fn transmit(peer: &mut tokio::io::DuplexStream, msg: FromGame) {
            let body = msg.encode();
            peer.write_u32_le(body.len() as u32).await.unwrap();
            peer.write_all(&body).await.unwrap();
        }

        let old_app = 4_900_031;
        let next_app = 4_900_032;
        let pid = 73; // PID is deliberately reused across independent leases.
        let hello = |token: &str| FromGame::Hello {
            token: token.into(),
            pid,
            width: 16,
            height: 16,
        };
        let (old_owner, old_lease) = tokio::sync::watch::channel(());
        let (mut old_client, old_server) = tokio::io::duplex(1024);
        let mut old = pin!(serve(old_server, Arc::new(move |token| {
            (token == "retiring-overlay-fixture").then(|| (old_app, old_lease.clone()))
        })));
        transmit(&mut old_client, hello("retiring-overlay-fixture")).await;
        poll_fn(|cx| {
            assert!(old.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        }).await;
        let previous = take_for(old_app).pop().expect("valid retiring connection");
        assert!(!previous.is_closed());

        // Park the old reader with an open edge and an FPS update both ready.
        // Retire its launch before that reader is polled again.
        transmit(&mut old_client, FromGame::Opened(true)).await;
        transmit(&mut old_client, FromGame::Fps(99)).await;
        drop(old_owner);
        assert!(previous.is_closed());
        assert!(!previous.send(&ToGame::SetOpen(true)));

        let (next_owner, next_lease) = tokio::sync::watch::channel(());
        let (mut next_client, next_server) = tokio::io::duplex(1024);
        let mut next = pin!(serve(next_server, Arc::new(move |token| {
            (token == "next-overlay-fixture").then(|| (next_app, next_lease.clone()))
        })));
        transmit(&mut next_client, hello("next-overlay-fixture")).await;
        transmit(&mut next_client, FromGame::Opened(false)).await;
        transmit(&mut next_client, FromGame::Fps(42)).await;
        poll_fn(|cx| {
            assert!(next.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        }).await;

        old.await;
        assert!(matches!(
            previous.from_game.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
        let active = take_for(next_app).pop().expect("other game survives late old cleanup");
        assert_eq!((active.app_id, active.pid), (next_app, pid));
        assert_eq!(active.from_game.try_recv(), Ok(FromGame::Opened(false)));
        assert_eq!(active.from_game.try_recv(), Ok(FromGame::Fps(42)));
        assert!(matches!(
            active.from_game.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        assert!(active.send(&ToGame::SetOpen(true)));
        let bytes = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            read_message(&mut next_client, MAX_FROM_GAME_BYTES),
        ).await.unwrap().unwrap();
        assert_eq!(ToGame::decode(&bytes).unwrap(), ToGame::SetOpen(true));
        drop(next_owner);
        next.await;
        assert!(active.is_closed());
    }

    #[test]
    fn caps_pre_hello_to_512_and_post_hello_to_64k() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            use tokio::io::AsyncWriteExt;

            // 1. Pre-Hello > 512 bytes must be rejected before decoding/auth.
            let (mut client, server) = tokio::io::duplex(4096);
            let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let seen2 = seen.clone();
            let task = tokio::spawn(serve(server, Arc::new(move |_| {
                seen2.store(true, std::sync::atomic::Ordering::SeqCst);
                None
            })));
            let big_hello = FromGame::Hello { token: "t".repeat(600), pid: 1, width: 800, height: 600 }.encode();
            assert!(big_hello.len() > 512);
            let mut framed = Vec::new();
            framed.extend_from_slice(&(big_hello.len() as u32).to_le_bytes());
            framed.extend_from_slice(&big_hello);
            let _ = client.write_all(&framed).await;
            drop(client);
            task.await.unwrap();
            assert!(!seen.load(std::sync::atomic::Ordering::SeqCst), "oversized pre-Hello must be rejected before token lookup");

            // 2. Valid Hello (<= 512 bytes) followed by > 64 KiB FromGame frame must fail closed.
            let (mut client2, server2) = tokio::io::duplex(128 * 1024);
            let (live, _) = tokio::sync::watch::channel(());
            let task2 = tokio::spawn(serve(server2, Arc::new(move |tok| (tok == "ok-tok").then(|| (730, live.subscribe())))));
            let ok_hello = FromGame::Hello { token: "ok-tok".into(), pid: 42, width: 1280, height: 720 }.encode();
            assert!(ok_hello.len() <= 512);
            let mut framed2 = Vec::new();
            framed2.extend_from_slice(&(ok_hello.len() as u32).to_le_bytes());
            framed2.extend_from_slice(&ok_hello);
            // Post-hello frame claiming 65537 bytes (> 64 KiB) without sending body:
            // capped reader rejects length header immediately without waiting for 65537 bytes!
            let too_big = 64 * 1024 + 1usize;
            framed2.extend_from_slice(&(too_big as u32).to_le_bytes());
            let _ = client2.write_all(&framed2).await;
            let finished = tokio::time::timeout(std::time::Duration::from_millis(300), task2).await;
            assert!(finished.is_ok(), "serve must terminate immediately on >64KiB post-Hello frame");
        });
    }

    #[test]
    fn saves_lists_and_deletes_screenshots() {
        let root = std::env::temp_dir().join(format!("aurora-shots-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = screenshots_dir(&root, 12345, 553850);
        assert!(dir.ends_with("userdata/12345/760/remote/553850/screenshots"));

        let saved = save_screenshot_rgb(&root, 12345, 553850, 320, 180, vec![180; 320 * 180 * 3]).unwrap();
        assert!(saved.is_file());
        let list = list_screenshots(&root, 12345, 553850);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].path, saved);
        assert!(list[0].thumb.as_ref().is_some_and(|t| t.is_file()));

        delete_screenshot(&saved).unwrap();
        assert!(list_screenshots(&root, 12345, 553850).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn saves_and_lists_png_screenshots() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let img = image::RgbImage::from_pixel(16, 12, image::Rgb([30, 140, 210]));
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();

        let saved = save_screenshot_png(root, 42, 70300, &png).unwrap();
        assert!(saved.is_file());
        assert_eq!(saved.extension().and_then(|e| e.to_str()), Some("png"));
        let list = list_screenshots(root, 42, 70300);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].path, saved);
        assert!(list[0].thumb.as_ref().is_some_and(|t| t.is_file()));

        // Invalid PNG bytes are rejected cleanly without writing files.
        assert!(save_screenshot_png(root, 42, 70300, b"not-a-png").is_err());
        assert_eq!(list_screenshots(root, 42, 70300).len(), 1);
    }

    #[test]
    fn delete_screenshot_removes_png_and_thumbnail_and_guard_blocks_auto_upload() {
        assert!(!AUTO_UPLOAD_SCREENSHOTS);
        assert!(!may_upload_screenshot(ScreenshotUploadPolicy::LocalOnly));
        assert!(may_upload_screenshot(ScreenshotUploadPolicy::ExplicitUserConfirmed));

        let root = std::env::temp_dir().join(format!("aurora-shots-png-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = screenshots_dir(&root, 99, 440);
        let thumbs = dir.join("thumbnails");
        std::fs::create_dir_all(&thumbs).unwrap();
        let png = dir.join("sample.png");
        let thumb = thumbs.join("sample.png");
        std::fs::write(&png, b"png").unwrap();
        std::fs::write(&thumb, b"thumb").unwrap();

        let listed = list_screenshots(&root, 99, 440);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, png);
        assert_eq!(listed[0].thumb.as_deref(), Some(thumb.as_path()));

        delete_screenshot(&png).unwrap();
        assert!(!png.exists());
        assert!(!thumb.exists());
        assert!(list_screenshots(&root, 99, 440).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn outbound_coalesces_mesh_frames_and_preserves_reliable_order() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let out = Outbound::new();
            assert!(out.push_reliable(b"ctrl-1".to_vec(), false));
            assert!(out.push_frame_only(b"frame-old".to_vec()));
            assert!(out.push_frame_only(b"frame-new".to_vec()));
            assert_eq!(out.recv().await.as_deref(), Some(b"ctrl-1".as_slice()));
            assert_eq!(out.recv().await.as_deref(), Some(b"frame-new".as_slice()));

            // A texture-bearing frame supersedes any older pending mesh-only frame.
            assert!(out.push_frame_only(b"frame-stale".to_vec()));
            assert!(out.push_reliable(b"tex-frame".to_vec(), true));
            assert_eq!(out.recv().await.as_deref(), Some(b"tex-frame".as_slice()));

            // Overflowing reliable queue closes cleanly instead of growing unboundedly.
            for _ in 0..MAX_RELIABLE_QUEUE {
                assert!(out.push_reliable(vec![1; 16], false));
            }
            assert!(!out.push_reliable(vec![1; 16], false));
            assert!(out.is_closed());
            assert!(out.recv().await.is_none());
        });
    }


    fn public_frame(connection: u64, chain: u64, request: u64) -> ToGame {
        let mut vertices = Vec::new();
        for (x, y) in [(0.0f32, 0.0f32), (4.0, 0.0), (0.0, 4.0)] {
            for value in [x, y, 0.0, 0.0] { vertices.extend_from_slice(&value.to_le_bytes()); }
            vertices.extend_from_slice(&[255; 4]);
        }
        ToGame::PublicShotFrame {
            connection, chain, request, pixels_per_point: 1.0, cursor: wire::cursor::ARROW,
            set: vec![wire::TexSet { id: 7, pos: None, size: [1,1], linear: false, rgba: vec![255;4] }],
            free: vec![],
            meshes: vec![wire::Mesh { clip: [0.0,0.0,4.0,4.0], texture: 7, vertices, indices: vec![0,1,2] }],
        }
    }

    fn shot_ready(g: u64, chain: u64) -> FromGame {
        FromGame::PublicShotReady { connection: g, chain }
    }
    fn shot_token(g: u64, chain: u64, request: u64) -> PublicShotTicket {
        PublicShotTicket { connection: g, chain, request }
    }
    fn shot_start(t: PublicShotTicket, width: u32, height: u32) -> FromGame {
        FromGame::PublicShotStart { connection: t.connection, chain: t.chain, request: t.request, width, height }
    }
    fn shot_chunk(t: PublicShotTicket, offset: u32, bytes: Vec<u8>) -> FromGame {
        FromGame::PublicShotChunk { connection: t.connection, chain: t.chain, request: t.request, offset, bytes }
    }
    fn shot_end(t: PublicShotTicket, ok: bool) -> FromGame {
        FromGame::PublicShotEnd { connection: t.connection, chain: t.chain, request: t.request, ok }
    }
    fn setup_shot(now: std::time::Instant) -> PublicShotState {
        let mut s = PublicShotState::default();
        s.observe_offer(true, 19, 19, 3, true, now);
        assert!(!s.receive(19,17,shot_ready(19,3),now)); // Offer does not prove a written Config.
        assert!(s.mark_advertised(19,19,3,now));
        assert!(s.receive(19, 17, shot_ready(19,3), now));
        assert_eq!(s.take_packets(19), vec![shot_ready(19,3)]);
        s
    }

    #[test]
    fn w50_public_ready_latest_heartbeat_recovers_after_consumer_drained_early() {
        let now=std::time::Instant::now();
        let mut s=setup_shot(now);
        // setup drained the first capability (e.g. before ROOT's current sync).
        let later=now+PUBLIC_SHOT_REFRESH;
        s.observe_offer(true,19,19,3,true,later);
        assert!(s.mark_advertised(19,19,3,later));
        assert!(s.receive(19,17,shot_ready(19,3),later));
        assert!(!s.receive(19,17,shot_ready(19,3),later)); // bounded coalescing
        assert_eq!(s.take_packets(19),vec![shot_ready(19,3)]);
        assert!(s.take_packets(19).is_empty());
        let next=later+PUBLIC_SHOT_REFRESH;
        s.observe_offer(true,19,19,4,true,next);
        assert!(s.mark_advertised(19,19,4,next));
        assert!(!s.receive(19,17,shot_ready(19,3),next));
        assert!(s.receive(19,17,shot_ready(19,4),next));
        assert_eq!(s.take_packets(19),vec![shot_ready(19,4)]);
        s.expire(false,19,next);
        assert!(s.take_packets(19).is_empty());
    }

    #[test]
    fn w50_public_shot_frame_requires_private_atlas_independent_full_texture_and_real_geometry() {
        let frame = public_frame(19,3,1);
        assert!(valid_public_shot_frame(&frame));
        let mut patched = frame.clone();
        if let ToGame::PublicShotFrame { set, .. } = &mut patched { set[0].pos = Some([0,0]); }
        assert!(!valid_public_shot_frame(&patched));
        let mut duplicate = frame.clone();
        if let ToGame::PublicShotFrame { set, .. } = &mut duplicate { set.push(set[0].clone()); }
        assert!(!valid_public_shot_frame(&duplicate));
        let mut missing = frame.clone();
        if let ToGame::PublicShotFrame { meshes, .. } = &mut missing { meshes[0].texture = 8; }
        assert!(!valid_public_shot_frame(&missing));
        let mut incomplete = frame.clone();
        if let ToGame::PublicShotFrame { set, .. } = &mut incomplete { set[0].rgba.pop(); }
        assert!(!valid_public_shot_frame(&incomplete));
        let mut premature = frame.clone();
        if let ToGame::PublicShotFrame { free, .. } = &mut premature { free.push(7); }
        assert!(!valid_public_shot_frame(&premature));
        let mut empty = frame.clone();
        if let ToGame::PublicShotFrame { meshes, .. } = &mut empty { meshes[0].indices = vec![0,0,0]; }
        assert!(!valid_public_shot_frame(&empty));
        let mut invalid_index = frame.clone();
        if let ToGame::PublicShotFrame { meshes, .. } = &mut invalid_index { meshes[0].indices[2] = 3; }
        assert!(!valid_public_shot_frame(&invalid_index));
        let mut alpha_zero = frame.clone();
        if let ToGame::PublicShotFrame { meshes, .. } = &mut alpha_zero {
            for v in meshes[0].vertices.chunks_exact_mut(wire::VERTEX_SIZE) { v[19] = 0; }
        }
        assert!(!valid_public_shot_frame(&alpha_zero));
        let mut transparent_atlas = frame.clone();
        if let ToGame::PublicShotFrame { set, .. } = &mut transparent_atlas { set[0].rgba.fill(0); }
        assert!(!valid_public_shot_frame(&transparent_atlas));
        let mut nan = frame.clone();
        if let ToGame::PublicShotFrame { pixels_per_point, .. } = &mut nan { *pixels_per_point = f32::NAN; }
        assert!(!valid_public_shot_frame(&nan));
        assert!(encode_parent_overlay_message(true, &frame).is_some_and(|body| !body.is_empty()));
        assert!(encode_parent_overlay_message(false, &frame).is_none());
        for m in [shot_ready(19,3),shot_start(shot_token(19,3,1),1,1),
            shot_chunk(shot_token(19,3,1),0,vec![1,2,3]),shot_end(shot_token(19,3,1),true)] {
            assert!(!parent_overlay_receipt_allowed(false, &m));
            assert!(parent_overlay_receipt_allowed(true, &m));
        }
    }

    fn mock_actual_config()->ToGame{
        ToGame::Config{overlay_mods:wire::MOD_SHIFT,overlay_vk:9,shot_mods:0,shot_vk:0x7b}
    }

    // The pure in-memory queue/writer boundary: only call finish after the
    // simulated successful flush, never use a real IPC/socket/guest.
    fn mock_config_write(out:&Outbound,allowed:bool,now:std::time::Instant)->Option<(Vec<u8>,PublicConfigWork)>{
        let msg=out.state.lock().unwrap().pop_outbound()?;
        let work=msg.config.expect("mock expects a real config/control work");
        let prepared=out.prepare_config(allowed,work,msg.body,now);
        out.finish_config(allowed,work,prepared.as_ref().and_then(|(_,ad)|*ad),now);
        prepared.map(|(b,_)|(b,work))
    }

    #[test]
    fn w50_public_shot_config_real_hotkeys_refresh_revocation_and_exact_cancel(){
        let live=tokio::sync::watch::channel(());
        let conn=Conn{app_id:7,pid:73,size:(8,8),from_game:std::sync::mpsc::channel().1,
            to_game:Outbound::new(),lifetime:live.1};
        let out=&conn.to_game;
        let now=std::time::Instant::now();
        let cfg=mock_actual_config();
        let base=cfg.encode();
        assert!(conn.send_with_permission(true,&cfg)); // unmanaged legacy
        let (b,_)=mock_config_write(out,true,now).unwrap();
        assert_eq!(b,base);assert!(wire::public_shot_config(&b).is_none());
        // A synthetic managed connection still requires real latest Config
        // belonging to that authorization, and current Offer.
        out.render_generation.store(19,std::sync::atomic::Ordering::Release);
        out.render_peer_birth.store(4317,std::sync::atomic::Ordering::Release);
        out.public_offer(true,19,3,false,now); // independent legitimate initial offer
        assert!(out.state.lock().unwrap().config_control.is_none());
        assert!(!out.public_receive(true,17,shot_ready(19,3),now));
        assert!(conn.send_with_permission(true,&cfg));
        {
            let m=out.state.lock().unwrap().pop_outbound().unwrap();
            let work=m.config.unwrap();
            let (extended,ad)=out.prepare_config(true,work,m.body,now).unwrap();
            assert_eq!(wire::public_shot_config(&extended),Some((19,3,0)));
            assert_eq!(ToGame::decode(&extended).unwrap(),cfg);
            assert!(!out.public_receive(true,17,shot_ready(19,3),now)); // not yet written
            out.finish_config(true,work,ad,now);
        }
        assert!(out.public_receive(true,17,shot_ready(19,3),now));
        assert!(out.public_ready(true,19,3,now));
        assert!(!conn.send_encoded(wire::encode_public_shot_config(&base,19,3,0).unwrap()));
        let short=now+std::time::Duration::from_millis(499);
        out.public_offer(true,19,3,true,short);
        assert!(out.state.lock().unwrap().config_control.is_none());
        let refresh=now+PUBLIC_SHOT_REFRESH;
        out.public_offer(true,19,3,true,refresh);
        out.public_offer(true,19,3,true,refresh);
        let (b,_)=mock_config_write(out,true,refresh).unwrap();
        assert_eq!(wire::public_shot_config(&b),Some((19,3,0)));assert_eq!(ToGame::decode(&b).unwrap(),cfg);
        assert!(out.state.lock().unwrap().config_control.is_none());
        let ticket=shot_token(19,3,1);
        assert!(out.push_public(true,ticket,public_frame(19,3,1).encode(),refresh));
        let m=out.state.lock().unwrap().pop_outbound().unwrap();assert_eq!(m.public,Some(ticket));
        assert!(out.begin_public_write(true,ticket,refresh));
        assert!(!out.cancel_public(shot_token(19,3,2)));
        assert!(out.cancel_public(ticket));
        assert!(!out.push_public(true,shot_token(19,3,2),public_frame(19,3,2).encode(),refresh));
        let (cancel,_)=mock_config_write(out,true,refresh).unwrap();
        assert_eq!(wire::public_shot_config(&cancel),Some((19,3,1)));
        assert!(out.public_ready(true,19,3,refresh)); // cancel never grants/extends readiness
        let withdraw=refresh+PUBLIC_SHOT_REFRESH;
        out.public_offer(true,19,3,false,withdraw);
        let (ordinary,_)=mock_config_write(out,true,withdraw).unwrap();
        assert_eq!(ordinary,base);assert!(!out.public_ready(true,19,3,withdraw));
        out.public_offer(true,19,3,false,withdraw);
        assert!(!out.public_receive(true,17,shot_ready(19,3),withdraw));
        assert!(out.state.lock().unwrap().config_control.is_none());
        out.public_offer(true,19,4,false,withdraw);
        let (new,_)=mock_config_write(out,true,withdraw).unwrap();
        assert_eq!(wire::public_shot_config(&new),Some((19,4,0)));
        assert!(!out.public_receive(true,17,shot_ready(19,3),withdraw));
        assert!(out.public_receive(true,17,shot_ready(19,4),withdraw));
        // Existing parent permission denies both ACKs and extension sends.
        assert!(!out.public_ready(false,19,4,withdraw));
        let (qa,_)=mock_config_write(out,false,withdraw).unwrap();
        assert!(wire::public_shot_config(&qa).is_none());
        assert_eq!(ToGame::decode(&qa).unwrap(),ToGame::Config{
            overlay_mods:wire::MOD_SHIFT,overlay_vk:9,shot_mods:0,shot_vk:QA_DISABLED_SCREENSHOT_VK});
        assert!(!out.public_receive(false,17,shot_ready(19,4),withdraw));
        drop(live.0);
    }

    #[test]
    fn w50_public_shot_typed_only_reliable_once_and_ordinary_frame_still_coalesces() {
        let live = tokio::sync::watch::channel(());
        let conn = Conn { app_id: 7, pid: 73, size: (8,8), from_game: std::sync::mpsc::channel().1,
            to_game: Outbound::new(), lifetime: live.1 };
        let now = std::time::Instant::now();
        let frame = public_frame(19,3,1);
        assert!(!conn.send_with_permission(true, &frame)); // ordinary/unmanaged
        conn.to_game.render_generation.store(19, std::sync::atomic::Ordering::Release);
        conn.to_game.render_peer_birth.store(4317, std::sync::atomic::Ordering::Release);
        conn.to_game.public_offer(true, 19, 3, true, now);
        assert!(!conn.send_with_permission(true, &frame)); // offer is not explicit Ready
        assert!(!conn.to_game.public_receive(true, 17, shot_ready(18,3), now));
        assert!(!conn.to_game.public_receive(true,17,shot_ready(19,3),now)); // requires actual Config too
        assert!(conn.send_with_permission(true,&mock_actual_config()));
        let (ad,_)=mock_config_write(&conn.to_game,true,now).unwrap();
        assert_eq!(wire::public_shot_config(&ad),Some((19,3,0)));
        assert!(conn.to_game.public_receive(true, 17, shot_ready(19,3), now));
        assert!(!conn.to_game.public_ready(true,18,3,now));
        assert!(!conn.to_game.public_ready(true,19,2,now));
        assert!(conn.to_game.public_ready(true,19,3,now));
        assert!(!conn.send_with_permission(false, &frame)); // QA deny also revokes ready
        assert!(!conn.to_game.public_ready(true,19,3,now));
        conn.to_game.public_offer(true,19,3,true,now);
        let (revoke,_)=mock_config_write(&conn.to_game,true,now).unwrap();
        assert!(wire::public_shot_config(&revoke).is_none());
        conn.to_game.public_offer(true,19,3,true,now);
        let (ad,_)=mock_config_write(&conn.to_game,true,now).unwrap();
        assert_eq!(wire::public_shot_config(&ad),Some((19,3,0)));
        assert!(conn.to_game.public_receive(true,17,shot_ready(19,3),now));
        assert!(!conn.send_with_permission(true, &public_frame(18,3,1)));
        assert!(!conn.send_with_permission(true, &public_frame(19,4,1)));
        assert!(!conn.send_with_permission(true, &public_frame(19,3,0)));
        let encoded = frame.encode();
        assert!(wire::is_managed_to_game(encoded[0])); // codec must classify the tag even in malformed raw messages
        assert!(!conn.send_encoded(encoded.clone()));
        assert!(!conn.send_encoded(vec![encoded[0]]));
        let ordinary = |cursor| ToGame::Frame { pixels_per_point: 1.0, cursor, set: vec![], free: vec![], meshes: vec![] };
        assert!(conn.send_with_permission(true, &ordinary(0)));
        assert!(conn.send_with_permission(true, &frame));
        assert!(!conn.send_with_permission(true, &frame)); // duplicate
        assert!(!conn.send_with_permission(true, &public_frame(19,3,2))); // one live ticket
        assert!(conn.send_with_permission(true, &ordinary(1))); // latest ordinary, never replaces public
        let (public, normal) = {
            let mut q = conn.to_game.state.lock().unwrap();
            (q.pop_outbound().unwrap(), q.pop_outbound().unwrap())
        };
        assert_eq!(public.body, encoded);
        assert_eq!(public.public, Some(shot_token(19,3,1)));
        assert_eq!(normal.body, ordinary(1).encode());
        assert!(normal.public.is_none());
        assert!(conn.to_game.begin_public_write(true, shot_token(19,3,1), now));
        assert!(!conn.to_game.begin_public_write(true, shot_token(19,3,1), now));
        assert!(!conn.cancel_public_shot(19,3,2));
        assert!(conn.cancel_public_shot(19,3,1));
        assert!(!conn.send_with_permission(true, &frame)); // never reuse cancelled ticket
        assert!(!conn.send_with_permission(true,&public_frame(19,3,2))); // exact cancel still pending
        let (cancel,_)=mock_config_write(&conn.to_game,true,now).unwrap();
        assert_eq!(wire::public_shot_config(&cancel),Some((19,3,1)));
        assert!(conn.send_with_permission(true, &public_frame(19,3,2)));
        conn.to_game.revoke_public(); // resize/withdrawal purges only public
        assert!(conn.to_game.state.lock().unwrap().reliable.is_empty());
        assert!(!conn.to_game.begin_public_write(true, shot_token(19,3,2), now));
        drop(live.0);
        assert!(!conn.send_with_permission(true, &public_frame(19,3,3)));
        assert!(conn.take_public_shot_packets().is_empty());
    }

    #[test]
    fn w50_public_shot_exact_stream_no_partial_wrong_ticket_or_legacy_fallback() {
        let now = std::time::Instant::now();
        let mut s = setup_shot(now);
        let first = shot_token(19,3,1);
        let other = shot_token(19,3,2);
        assert!(!s.receive(19, 32, shot_start(first,2,1), now));
        assert!(s.begin(first,19,now));
        assert!(!s.receive(19, 32, shot_start(first,2,1), now));
        assert!(s.dispatch(first));
        assert!(!s.receive(19, 32, shot_start(other,2,1), now));
        assert!(!s.receive(19, 32, shot_start(first,2,1), now));
        assert!(!s.receive(19, 36, shot_chunk(first,0,vec![1,2,3]), now));
        assert!(s.take_packets(19).is_empty());
        assert!(!s.receive(19, 36, shot_chunk(first,3,vec![4,5,6]), now));
        assert!(s.take_packets(19).is_empty());
        assert!(s.receive(19, 26, shot_end(first,true), now));
        assert!(!s.begin(other,19,now)); // completed unread ticket still owns budget
        assert_eq!(s.take_packets(19), vec![shot_start(first,2,1),
            shot_chunk(first,0,vec![1,2,3]),shot_chunk(first,3,vec![4,5,6]),shot_end(first,true)]);
        assert!(!s.begin(first,19,now));
        assert!(s.begin(other,19,now));
        assert!(s.dispatch(other));
        assert!(!s.receive(19,32,shot_start(other,2,1),now));
        assert!(!s.receive(19,36,shot_chunk(other,0,vec![9,8,7]),now));
        assert!(s.receive(19,26,shot_end(other,false),now));
        assert_eq!(s.take_packets(19),vec![shot_end(other,false)]);
        assert!(s.take_packets(19).is_empty());
    }

    #[test]
    fn w50_public_shot_invalid_rgb_offset_packet_limit_and_true_recovery() {
        let now = std::time::Instant::now();
        let mut s = setup_shot(now);
        for (request, bad_width, bad_height) in [(1,0,1),(2,3841,1),(3,3840,2161)] {
            let t=shot_token(19,3,request);
            assert!(s.begin(t,19,now) && s.dispatch(t));
            assert!(!s.receive(19,32,shot_start(t,bad_width,bad_height),now));
            assert!(s.pending.is_none());
            assert!(s.take_packets(19).is_empty());
        }
        let t=shot_token(19,3,4);
        assert!(s.begin(t,19,now) && s.dispatch(t));
        assert!(!s.receive(19,32,shot_start(t,1,1),now));
        assert!(!s.receive(19,36,shot_chunk(t,1,vec![1,2,3]),now)); // gap
        assert!(s.pending.is_none());
        let t=shot_token(19,3,5);
        assert!(s.begin(t,19,now) && s.dispatch(t));
        assert!(!s.receive(19,32,shot_start(t,1,1),now));
        assert!(!s.receive(19,MAX_FROM_GAME_BYTES-4,shot_chunk(t,0,vec![1,2,3]),now));
        assert!(s.pending.is_none()); // strict framed cap
        let t=shot_token(19,3,6);
        assert!(s.begin(t,19,now) && s.dispatch(t));
        assert!(!s.receive(19,32,shot_start(t,1024,1),now));
        for i in 0..PUBLIC_SHOT_MAX_PACKETS {
            assert!(!s.receive(19,34,shot_chunk(t,i as u32,vec![1]),now));
        }
        assert!(s.pending.is_none());
        let t=shot_token(19,3,7);
        assert!(s.begin(t,19,now) && s.dispatch(t));
        assert!(!s.receive(19,32,shot_start(t,1,1),now));
        assert!(!s.receive(19,26,shot_end(t,true),now)); // truncated
        assert!(s.pending.is_none());
        let t=shot_token(19,3,8);
        assert!(s.begin(t,19,now) && s.dispatch(t));
        assert!(s.receive(19,26,shot_end(t,false),now));
        assert_eq!(s.take_packets(19),vec![shot_end(t,false)]);
    }

    #[test]
    fn w50_public_shot_scope_refresh_revoke_timeout_and_qa_drop_old_receipts() {
        let now = std::time::Instant::now();
        let mut s = setup_shot(now);
        let t=shot_token(19,3,1);
        assert!(s.begin(t,19,now) && s.dispatch(t));
        assert!(!s.receive(19,32,shot_start(t,1,1),now));
        assert!(!s.receive(19,36,shot_chunk(t,0,vec![1,2,3]),now));
        assert!(s.receive(19,26,shot_end(t,true),now));
        s.expire(false,19,now);
        assert!(s.take_packets(19).is_empty());
        assert!(!s.ready(19,19,3));
        let later=now+PUBLIC_SHOT_TTL;
        s.observe_offer(true,19,19,3,true,later);
        assert!(s.mark_advertised(19,19,3,later));
        assert!(s.receive(19,17,shot_ready(19,3),later));
        assert!(!s.begin(t,19,later)); // no replay after revoke
        let t2=shot_token(19,3,2);
        assert!(s.begin(t2,19,later));
        s.expire(true,19,later+PUBLIC_SHOT_CAPABILITY_TTL);
        assert!(s.pending.is_none()); // capability lost even before ticket timeout
        assert!(!s.ready(19,19,3));
        let later=later+PUBLIC_SHOT_TTL;
        s.observe_offer(true,19,19,4,true,later);
        assert!(!s.receive(19,17,shot_ready(19,3),later));
        assert!(!s.receive(19,17,shot_ready(19,4),later));
        assert!(s.mark_advertised(19,19,4,later));
        assert!(s.receive(19,17,shot_ready(19,4),later));
        s.observe_offer(true,19,19,3,true,later); // no rewind
        let t=shot_token(19,4,1);
        assert!(s.begin(t,19,later));
        s.expire(true,20,later); // replaced connection
        assert!(!s.dispatch(t));
        assert!(s.take_packets(20).is_empty());
        s.observe_offer(true,20,20,1,true,later);
        assert!(s.mark_advertised(20,20,1,later));
        assert!(s.receive(20,17,shot_ready(20,1),later));
        assert!(s.begin(shot_token(20,1,1),20,later)); // new binding recovers

        // Fresh capability heartbeats cannot extend an explicit ticket's
        // fixed deadline. A later distinct request remains available.
        for tick in 1..=10 {
            let at = later + std::time::Duration::from_millis(tick * 500);
            s.observe_offer(true,20,20,1,true,at);
            assert!(s.mark_advertised(20,20,1,at));
            let _ = s.receive(20,17,shot_ready(20,1),at);
        }
        assert!(s.pending.is_none());
        assert!(s.ready(20,20,1));
        assert!(!s.begin(shot_token(20,1,1),20,later+PUBLIC_SHOT_TTL));
        assert!(s.begin(shot_token(20,1,2),20,later+PUBLIC_SHOT_TTL));
    }

    #[test]
    fn text_input_session_submits_chinese_utf8_and_cancel_preserves_original() {
        // Submit Pinyin-composed Chinese text with char limit clamping.
        let mut session = TextInputSession::begin(TextInputRequest {
            app_id: 570,
            floating: false,
            password: false,
            multiline: false,
            description: "输入角色名".into(),
            max_chars: Some(4),
            original_text: "旧名字".into(),
        });
        session.draft_mut().clear();
        session.draft_mut().push_str("你好\0世界啊");
        let submitted = session.submit();
        assert!(submitted.submitted);
        assert!(!submitted.floating);
        assert_eq!(submitted.app_id, 570);
        assert_eq!(submitted.text, "你好世界");
        assert_eq!(submitted.utf8_len_with_nul(), 13); // 12 UTF-8 bytes + NUL

        // Cancel discards edits and preserves original text without overwriting.
        let mut cancelled_session = TextInputSession::begin(TextInputRequest {
            app_id: 570,
            floating: true,
            password: false,
            multiline: false,
            description: "聊天".into(),
            max_chars: Some(16),
            original_text: "原始文本".into(),
        });
        cancelled_session.draft_mut().push_str("已修改但取消");
        let cancelled = cancelled_session.cancel();
        assert!(!cancelled.submitted);
        assert!(cancelled.floating);
        assert_eq!(cancelled.text, "原始文本");
        assert_eq!(cancelled.utf8_len_with_nul(), 0);
    }

    #[test]
    fn copy_utf8_cstr_handles_multibyte_boundaries_without_panics() {
        let text = "中文🎮测试"; // 3 + 3 + 4 + 3 + 3 = 16 bytes
        let mut empty = [];
        assert_eq!(copy_utf8_cstr(text, &mut empty), 0);

        for (cap, expected) in [
            (1usize, ""),
            (3, ""),
            (4, "中"),
            (6, "中"),
            (7, "中文"),
            (10, "中文"),
            (11, "中文🎮"),
            (17, "中文🎮测试"),
        ] {
            let mut buf = vec![0xAAu8; cap];
            let written = copy_utf8_cstr(text, &mut buf);
            assert_eq!(written, expected.len() + 1);
            assert_eq!(buf[written - 1], 0);
            assert_eq!(std::str::from_utf8(&buf[..written - 1]).unwrap(), expected);
        }
    }
}

#[cfg(test)]
#[test]
fn managed_peer_requires_real_birth_and_same_pid_not_hello_fields() {
    let mut fields = vec!["0"; 21];
    fields[0] = "R";
    fields[19] = "4317";
    let stat = format!("73 (process ) with space) {}", fields.join(" "));
    assert_eq!(birth_from_stat(&stat, 73), Some(4317));
    assert_eq!(birth_from_stat(&stat, 74), None);
    let live = tokio::sync::watch::channel(());
    let conn = Conn {
        app_id: 7,
        pid: 73,
        size: (8, 8),
        from_game: std::sync::mpsc::channel().1,
        to_game: Outbound::new(),
        lifetime: live.1,
    };
    assert_eq!(conn.managed_game_peer(73, 4317), None); // ordinary Steam/TCP hello
    conn.to_game
        .render_peer_birth
        .store(4317, std::sync::atomic::Ordering::Release);
    conn.to_game
        .render_generation
        .store(19, std::sync::atomic::Ordering::Release);
    assert_eq!(conn.managed_game_peer(73, 4317), Some(19));
    assert_eq!(conn.managed_game_peer(74, 4317), None);
    assert_eq!(conn.managed_game_peer(73, 4318), None);
    drop(live.0);
    assert_eq!(conn.managed_game_peer(73, 4317), None);
}
