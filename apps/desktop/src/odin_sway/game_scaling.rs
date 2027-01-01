//! Native game scaling owns a separate, authenticated Wayland object, not
//! a gyro, recording, HUD, or Vulkan lease. No desktop output commands.
use super::recording_scope::{self, Key as CandidateKey, ManagedPeer};
use std::{
    cell::RefCell,
    io,
    os::fd::{AsFd, AsRawFd},
    sync::{Arc, Mutex, Weak, atomic::{AtomicBool, Ordering::{Acquire, Release}}, mpsc},
    thread,
    time::{Duration, Instant},
};
use tokio::runtime::Builder;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    protocol::{wl_callback, wl_registry}};

mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("../../packaging/odin3/experiments/aurora-game-scaling-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("../../packaging/odin3/experiments/aurora-game-scaling-v1.xml");
}
use protocol::aurora_game_scaling_v1::{AuroraGameScalingV1 as Scale, Event, Request as WireRequest};
use client::{ManagedResolutionLimit, ManagedResolutionObserver};
use client::perf_profile::NativeTextureFilter as Filter;

/// Geometry-only on v1/v2. A v3 reply echoes all three distinct values.
/// None sampled means the compositor could not prove scaled GPU sampling
/// (including direct scanout/1:1). It does not mean linear.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FilterReceipt {
    pub(crate) requested: Filter,
    pub(crate) configured: Option<Filter>,
    pub(crate) sampled: Option<Filter>,
}

impl FilterReceipt {
    fn decode(requested: u32, configured: u32, sampled: u32) -> Option<Self> {
        let value = |raw| Filter::from_wire(raw).map(|v| (v != Filter::Native).then_some(v));
        Some(Self { requested: Filter::from_wire(requested)?, configured: value(configured)?, sampled: value(sampled)? })
    }

    fn valid(self, wanted: Filter, rejected: bool) -> bool {
        self.requested == wanted && if rejected {
            self.configured.is_none() && self.sampled.is_none()
        } else {
            self.configured.is_some()
                && (wanted == Filter::Native || self.configured == Some(wanted))
                && self.sampled.is_none_or(|sample| self.configured == Some(sample))
        }
    }
}

fn binding_version(offered: u32) -> Option<u32> { (offered > 0).then(|| offered.min(3)) }


const ROOT_TTL: Duration = crate::overlay::MANAGED_RENDER_ROOT_TTL;
const REQUEST_TTL: Duration = Duration::from_millis(500);
const SETUP_TTL: Duration = Duration::from_secs(1);
const RETRY: Duration = Duration::from_secs(1);
// Existing Sway game_scaling.c LIMIT for ready/resize logical extents.
const MAX_LOGICAL_EXTENT: u32 = 32_768;

fn invalid() -> io::Error { io::Error::other("managed game scaling lease unavailable") }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Scope {
    owner: u64, login: u64, app: u32, launch: u64,
}

impl Scope {
    pub(crate) fn new(owner: u64, login: u64, app: u32, launch: u64) -> Option<Self> {
        (owner != 0 && login != 0 && app != 0 && launch != 0)
            .then_some(Self { owner, login, app, launch })
    }

    fn instance(self, pid: u32, birth: u64) -> Option<String> {
        (pid > 1 && birth != 0).then(|| format!("{:016x}-{:016x}-{:08x}-{:016x}", self.login, self.launch, pid, birth))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub(crate) enum Mode { Auto = 0, Integer = 1, Fit = 2, Stretch = 3, Fill = 4 }

impl Mode {
    fn from_wire(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Auto), 1 => Some(Self::Integer), 2 => Some(Self::Fit),
            3 => Some(Self::Stretch), 4 => Some(Self::Fill), _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Rect { pub(crate) x:i32, pub(crate) y:i32, pub(crate) width:u32, pub(crate) height:u32 }

impl Rect {
    fn within(self, (w,h): (u32,u32)) -> bool {
        self.width > 0 && self.height > 0 && self.x >= 0 && self.y >= 0
            && (self.x as u32).checked_add(self.width).is_some_and(|x| x <= w)
            && (self.y as u32).checked_add(self.height).is_some_and(|y| y <= h)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Ticket {
    pub(crate) connection_generation: u64,
    pub(crate) output_generation: u32,
    // C05 epoch is the server-owned, immutable native surface/configure
    // incarnation, NOT an egl frame, Wayland client-local object id, or HUD id.
    pub(crate) resource_generation: u32,
    pub(crate) seq: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Receipt {
    pub(crate) ticket: Ticket,
    pub(crate) mode: Mode,
    pub(crate) filter: Option<FilterReceipt>,
    pub(crate) source: Rect,
    pub(crate) destination: Rect,
    pub(crate) commit: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FailureKind { Rejected, TimedOut, Unconfirmed }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Failure {
    pub(crate) ticket: Ticket,
    pub(crate) mode: Mode,
    pub(crate) kind: FailureKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Status {
    NoManagedForeground, ProviderUnavailable, Checking, ResolutionPending, Ready(Ticket),
    Pending { ticket: Ticket, mode: Mode }, Applied(Receipt),
    // Failure remains the most recent attempt, even after a new native
    // lease reaches Ready. The optional ticket is current proof to retry,
    // never evidence the failed request succeeded.
    Failed { failure: Failure, retry_ready: Option<Ticket> },
}

fn unavailable_status(failure: Option<Failure>) -> Status {
    failure.map_or(Status::ProviderUnavailable, |failure| Status::Failed {
        failure, retry_ready: None,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Submission { Sent(Ticket), AlreadyApplied(Receipt) }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Blocked { NotCurrent, NoCurrentProof, Busy, TransportFailed }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Target { epoch:u32, output:u32, source:(u32,u32), destination:(u32,u32) }

// Opaque exact native root proof. Process identity is solely for the
// authenticated render transport, not UI, logging or an estimated FPS.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NativeForegroundProof {
    scope: Scope,
    pub(crate) connection_generation: u64,
    pub(crate) output_generation: u32,
    pub(crate) resource_generation: u32,
    pub(crate) peer_pid: u32,
    pub(crate) peer_start_ticks: u64,
}

// Local recording of the exact read-only foreground visit. The passive
// layer output generation is a separate domain from the XDG output receipt.
#[derive(Default)]
pub(crate) struct HudSeriesCursor {
    owner: Option<(NativeForegroundProof, u64, u64)>, // root + layer generation + wake
    since_ns: u64,
    last_ns: u64,
    // A proof can disappear or rotate between the draw's sync and paint.
    // Preserve this invalidation until the next explicit sync sees it.
    paint_invalidated: bool,
}

impl HudSeriesCursor {
    pub(crate) fn clear(&mut self) { self.owner = None; }
    pub(crate) fn paint_epoch_invalidated(&self) -> bool { self.paint_invalidated }

    fn reject_paint(&mut self) {
        self.paint_invalidated |= self.owner.is_some();
        self.clear();
    }

    fn sample_current(&mut self, owner: (NativeForegroundProof,u64,u64), clock: Option<u64>) -> bool {
        if self.owner != Some(owner) { self.reject_paint(); return false; }
        if !self.observe(Some(owner),clock) {
            self.paint_invalidated = true;
            return false;
        }
        true
    }

    fn sync(&mut self, owner: Option<(NativeForegroundProof,u64,u64)>, clock: Option<u64>) -> (bool,bool) {
        let previous=self.owner;
        let invalidated=std::mem::take(&mut self.paint_invalidated);
        let active=if owner.is_none() { self.clear(); false } else { self.observe(owner,clock) };
        (active, invalidated || self.owner != previous)
    }

    fn observe(&mut self, owner: Option<(NativeForegroundProof, u64, u64)>, clock: Option<u64>) -> bool {
        let Some(now) = clock.filter(|&n| n > 0 && n >= self.last_ns) else {
            self.clear(); return false;
        };
        self.last_ns = now;
        let Some(owner) = owner.filter(|(_, layer, _)| *layer != 0) else {
            self.clear(); return false;
        };
        if self.owner != Some(owner) {
            self.owner = Some(owner);
            self.since_ns = now.saturating_add(1);
        }
        true
    }
}

impl NativeForegroundProof {
    fn new(scope: Scope, generation: u64, target: Target, pid: u32, birth: u64) -> Option<Self> {
        (generation != 0 && target.valid() && pid > 1 && birth != 0).then_some(Self {
            scope,
            connection_generation: generation,
            output_generation: target.output,
            resource_generation: target.epoch,
            peer_pid: pid,
            peer_start_ticks: birth,
        })
    }

    pub(crate) fn owns_ticket(self, ticket: Ticket) -> bool {
        self.connection_generation == ticket.connection_generation
            && self.output_generation == ticket.output_generation
            && self.resource_generation == ticket.resource_generation
    }

    fn matches_target(self, target: Target) -> bool {
        target.valid()
            && self.connection_generation != 0
            && self.peer_pid > 1
            && self.peer_start_ticks != 0
            && self.output_generation == target.output
            && self.resource_generation == target.epoch
    }

    // W19-15 is the single authority for the actual final native launch
    // policy and its current child lineage. Query on every ROOT tick, never
    // infer exclusion from a QAM preference, an empty plugin list or FPS.
    fn managed_render_intent(
        self,
        profile: &client::perf_profile::PerformanceProfile,
    ) -> Option<crate::overlay::ManagedRenderIntent> {
        self.intent_with_policy(profile, client::managed_render_policy)
    }

    fn intent_with_policy(
        self,
        profile: &client::perf_profile::PerformanceProfile,
        policy: impl FnOnce(u64, u64, model::AppId, u64, u32, u64) -> Option<(bool, bool)>,
    ) -> Option<crate::overlay::ManagedRenderIntent> {
        let (no_fg, no_external) = policy(
            self.scope.owner,
            self.scope.login,
            self.scope.app,
            self.scope.launch,
            self.peer_pid,
            self.peer_start_ticks,
        )?;
        Some(crate::overlay::ManagedRenderIntent::from_profile(
            self.render_scope(),
            self.render_lease(),
            profile,
            no_fg,
            no_external,
        ))
    }

    fn render_lease(self) -> (u64, u32) {
        (self.connection_generation, self.resource_generation)
    }

    fn render_scope(self) -> crate::overlay::ManagedRenderScope {
        crate::overlay::ManagedRenderScope {
            owner: self.scope.owner,
            app_id: self.scope.app,
            playing_revision: self.scope.launch,
            output_generation: u64::from(self.output_generation),
            peer_pid: self.peer_pid,
            peer_start_ticks: self.peer_start_ticks,
        }
    }
}

impl Target {
    fn valid(self) -> bool {
        self.epoch != 0 && self.output != 0
            && [self.source.0, self.source.1, self.destination.0, self.destination.1]
                .into_iter().all(|d| (1..=MAX_LOGICAL_EXTENT).contains(&d))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Command { ticket:Ticket, mode:Mode, filter:Option<Filter>, deadline:Instant }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LimitCommand { ticket: Ticket, limit: ManagedResolutionLimit, deadline: Instant }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LimitResult { ticket: Ticket, status: u32, width: u32, height: u32, commit: u32 }

fn valid_limit(limit: ManagedResolutionLimit) -> bool {
    (1..=MAX_LOGICAL_EXTENT).contains(&limit.width)
        && (1..=MAX_LOGICAL_EXTENT).contains(&limit.height)
}

// The refresh is a new logical source from the same server object/output.
// The receipt's dimensions describe the actual transformed committed buffer.
fn valid_limit_result(request: LimitCommand, original: Target, refresh: Option<Target>,
    result: LimitResult, last_commit: u32, now: Instant) -> bool
{
    if !valid_limit(request.limit) || request.ticket != result.ticket || now >= request.deadline { return false; }
    match result.status {
        0 => result.commit > last_commit && result.width > 0 && result.height > 0
            && result.width <= request.limit.width && result.height <= request.limit.height
            && refresh.is_some_and(|t| t.valid() && t.epoch == original.epoch
                && t.output == original.output && t.destination == original.destination),
        1 => result.width == 0 && result.height == 0 && result.commit == 0 && refresh.is_none(),
        _ => false,
    }
}

#[derive(Default)]
struct Gate {
    version: u32,
    target: Option<Target>,
    root: Option<NativeForegroundProof>,
    pending: Option<Command>,
    limit_pending: Option<LimitCommand>,
    applied: Option<Receipt>,
    failure: Option<Failure>,
    seq: u32,
    last_commit: u32,
}

impl Gate {
    fn ready(&mut self, target: Target) -> bool {
        if self.target.is_some() || !target.valid() { return false; }
        self.target = Some(target);
        true
    }

    // Called only after a complete authenticated compositor dispatch batch.
    // Keep geometry, scope, birth and output in the same gate; no independent
    // UI/HUD lookup may fill missing data.
    fn seal_ready(&mut self, root: NativeForegroundProof, target: Target) -> bool {
        if !root.matches_target(target) || self.root.is_some() || !self.ready(target) {
            return false;
        }
        self.root = Some(root);
        true
    }

    fn native_root(
        &self,
        scope: Scope,
        generation: u64,
        now: Instant,
    ) -> Option<NativeForegroundProof> {
        let root = self.root?;
        let target = self.target?;
        (root.scope == scope
            && root.connection_generation == generation
            && root.matches_target(target)
            && self.pending.is_none_or(|p| now < p.deadline)
            // Unlike a presentation-only scale, the v2 configure can replace
            // the backing buffer without changing the output or object epoch.
            && self.limit_pending.is_none())
        .then_some(root)
    }

    fn begin_limit(&mut self, generation: u64, limit: ManagedResolutionLimit, now: Instant)
        -> Result<LimitCommand, Blocked>
    {
        let target = self.target.ok_or(Blocked::NoCurrentProof)?;
        if !valid_limit(limit) { return Err(Blocked::NoCurrentProof); }
        if self.pending.is_some() || self.limit_pending.is_some() || self.seq != 0 {
            return Err(Blocked::Busy);
        }
        self.seq = self.seq.checked_add(1).ok_or(Blocked::TransportFailed)?;
        let ticket = Ticket { connection_generation: generation, output_generation: target.output,
            resource_generation: target.epoch, seq: self.seq };
        let command = LimitCommand { ticket, limit, deadline: now.checked_add(REQUEST_TTL).ok_or(Blocked::TransportFailed)? };
        self.limit_pending = Some(command);
        Ok(command)
    }

    fn confirm_limit(&mut self, result: LimitResult, refresh: Option<Target>, now: Instant) -> bool {
        let (Some(request), Some(target)) = (self.limit_pending, self.target) else { return false; };
        if !valid_limit_result(request, target, refresh, result, self.last_commit, now) { return false; }
        self.limit_pending = None;
        if result.status == 0 {
            self.target = refresh;
            self.applied = None;
            self.last_commit = result.commit;
        }
        true
    }

    #[cfg(test)]
    fn begin(&mut self, generation:u64, mode:Mode, now:Instant) -> Result<Command, Blocked> {
        self.begin_scale(generation, mode, None, now)
    }

    fn begin_scale(&mut self, generation:u64, mode:Mode, filter:Option<Filter>, now:Instant) -> Result<Command, Blocked> {
        let target = self.target.ok_or(Blocked::NoCurrentProof)?;
        if self.pending.is_some() || self.limit_pending.is_some() { return Err(Blocked::Busy); }
        self.seq = self.seq.checked_add(1).ok_or(Blocked::TransportFailed)?;
        let ticket = Ticket { connection_generation:generation, output_generation:target.output,
            resource_generation:target.epoch, seq:self.seq };
        let command = Command { ticket, mode, filter:filter.filter(|_| self.version >= 3), deadline:now.checked_add(REQUEST_TTL).ok_or(Blocked::TransportFailed)? };
        self.pending = Some(command);
        self.failure = None;
        Ok(command)
    }

    fn failed(&mut self, request: Command, kind: FailureKind) -> bool {
        if self.pending != Some(request) { return false; }
        self.pending = None;
        self.failure = Some(Failure { ticket: request.ticket, mode: request.mode, kind });
        true
    }

    fn timeout(&mut self, request: Command, now: Instant) -> bool {
        now >= request.deadline && self.failed(request, FailureKind::TimedOut)
    }

    fn retiring_failure(&self) -> Option<Failure> {
        self.failure.or_else(|| self.pending.map(|q| Failure {
            ticket: q.ticket, mode: q.mode, kind: FailureKind::Unconfirmed,
        }))
    }

    fn ready_ticket(&self, generation: u64) -> Option<Ticket> {
        let target = self.target?;
        let root = self.root?;
        (root.connection_generation == generation && root.matches_target(target)
            && self.pending.is_none() && self.limit_pending.is_none()).then_some(Ticket {
            connection_generation: generation, output_generation: target.output,
            resource_generation: target.epoch, seq: 0,
        })
    }

    fn confirm(&mut self, receipt:Receipt, now:Instant) -> bool {
        let Some(request) = self.pending.filter(|p| p.ticket == receipt.ticket) else { return false; };
        let Some(target) = self.target else { return false; };
        if !valid_receipt(request, target, self.last_commit, receipt, now) { return false; }
        self.pending = None;
        self.last_commit = receipt.commit;
        self.applied = Some(receipt);
        self.failure = None;
        true
    }

    fn applied_for(&self, ready: Ticket) -> Option<Receipt> {
        let target = self.target?;
        self.applied.filter(|r| r.ticket.seq != 0 && r.commit != 0
            && r.commit == self.last_commit && r.ticket == (Ticket { seq: r.ticket.seq, ..ready })
            && matches_geometry(target, *r))
    }
}

fn valid_rejection(request: Command, receipt: Receipt, status: u32, now: Instant) -> bool {
    let empty = Rect { x: 0, y: 0, width: 0, height: 0 };
    status == 1 && valid_filter(request, receipt, true) && receipt.ticket == request.ticket && receipt.mode == request.mode
        && now < request.deadline && receipt.commit == 0
        && receipt.source == empty && receipt.destination == empty
}

// Validate the logical geometry committed by the existing Sway provider. These
// are protocol invariants, not permission to scale or evidence of physical display.
fn matches_geometry(target: Target, receipt: Receipt) -> bool {
    if !target.valid() || !receipt.source.within(target.source)
        || !receipt.destination.within(target.destination) {
        return false;
    }
    if receipt.mode == Mode::Auto {
        // Auto restores the compositor's native placement, which can be clipped
        // or off-centre. Only the provider knows its origin on the output.
        return receipt.source.x == 0 && receipt.source.y == 0
            && receipt.source.width == receipt.destination.width
            && receipt.source.height == receipt.destination.height;
    }

    let (sw, sh) = target.source;
    let (tw, th) = target.destination;
    // Target::valid already enforces the compositor's admitted logical
    // extent for every mode, including native Auto and initial ready proof.
    let ratio = |a: u32, b: u32, c: u32| ((u64::from(a) * u64::from(b)) / u64::from(c)) as u32;
    let width_limited = u64::from(tw) * u64::from(sh) <= u64::from(th) * u64::from(sw);
    let (source, destination) = match receipt.mode {
        Mode::Integer => {
            let n = (tw / sw).min(th / sh);
            if n == 0 { return false; }
            ((sw, sh), (sw * n, sh * n))
        }
        Mode::Fit if width_limited => ((sw, sh), (tw, ratio(tw, sh, sw))),
        Mode::Fit => ((sw, sh), (ratio(th, sw, sh), th)),
        Mode::Stretch => ((sw, sh), (tw, th)),
        Mode::Fill if width_limited => ((ratio(tw, sh, th), sh), (tw, th)),
        Mode::Fill => ((sw, ratio(th, sw, tw)), (tw, th)),
        Mode::Auto => unreachable!(),
    };
    let centered = |(w, h): (u32, u32), (width, height): (u32, u32)| Rect {
        x: ((w - width) / 2) as i32, y: ((h - height) / 2) as i32, width, height,
    };
    receipt.source == centered(target.source, source)
        && receipt.destination == centered(target.destination, destination)
}

// The same gate validates early wire dispatch, then publication after the
// entire batch (including any revoke or geometry change).
fn valid_filter(request: Command, receipt: Receipt, rejected: bool) -> bool {
    match (request.filter, receipt.filter) {
        (None, None) => true,
        (Some(wanted), Some(result)) => result.valid(wanted, rejected),
        _ => false, // a legacy result cannot settle a filtered request and vice versa
    }
}

fn valid_receipt(request:Command, target:Target, last_commit:u32, receipt:Receipt, now:Instant) -> bool {
    valid_filter(request, receipt, false) && receipt.ticket == request.ticket && receipt.mode == request.mode && now < request.deadline
        && request.ticket.seq != 0 && request.ticket.resource_generation == target.epoch
        && request.ticket.output_generation == target.output
        && receipt.commit > last_commit && matches_geometry(target, receipt)
}

struct Shared {
    live:AtomicBool, last_root:Mutex<Instant>, gate:Mutex<Gate>,
    // Set once on the worker, only after connect_display verifies the actual
    // socket credentials. A fresh PID/name read from the paint thread is not proof.
    hud_peer: std::sync::OnceLock<ManagedPeer>,
    resolution: Mutex<Option<ManagedResolutionObserver>>,
}

impl Shared {
    fn new(now: Instant, failure: Option<Failure>) -> Self {
        Self {
            live: AtomicBool::new(true),
            hud_peer: Default::default(),
            last_root: Mutex::new(now),
            gate: Mutex::new(Gate { failure, ..Gate::default() }),
            resolution: Mutex::new(None),
        }
    }

    fn available(&self) -> bool { self.available_at(Instant::now()) }

    fn available_at(&self, now: Instant) -> bool {
        if !self.live.load(Acquire) { return false; }
        let recent = self.last_root.lock().ok()
            .is_some_and(|at| now.saturating_duration_since(*at) < ROOT_TTL);
        recent && self.live.load(Acquire)
    }

    fn scale_status(&self, generation: u64, now: Instant) -> Status {
        let Ok(gate) = self.gate.try_lock() else {
            // Checking preserves the last host UI state; never return it for
            // a dead/expired lease just because the wire still owns the gate.
            return if self.available_at(now) { Status::Checking } else { Status::ProviderUnavailable };
        };
        if !self.available_at(now) { return unavailable_status(gate.retiring_failure()); }
        let ready = gate.ready_ticket(generation);
        let status = if let Some(p) = gate.pending {
            // Only the wire that actually sent this command may declare a
            // response timeout. Until that disposition arrives, stay checking.
            if now < p.deadline { Status::Pending { ticket: p.ticket, mode: p.mode } }
                else { Status::Checking }
        } else if let Some(failure) = gate.failure {
            Status::Failed { failure, retry_ready: ready }
        } else if gate.limit_pending.is_some() {
            Status::ResolutionPending
        } else if let Some(ready) = ready {
            gate.applied_for(ready).map_or(Status::Ready(ready), Status::Applied)
        } else {
            Status::Checking
        };
        // Revocation can race the read; this includes retry readiness.
        if self.available_at(now) { status } else { unavailable_status(gate.retiring_failure()) }
    }

    fn touch(&self, now:Instant) {
        if let Ok(mut at) = self.last_root.try_lock() { *at = now.max(*at); }
    }

    fn begin_resolution(&self, observer: ManagedResolutionObserver, t: Ticket) -> bool {
        let Ok(mut slot) = self.resolution.lock() else { return false; };
        if !self.available() || slot.is_some() || !observer.begin(t.resource_generation, t.output_generation, t.seq) {
            return false;
        }
        *slot = Some(observer);
        true
    }

    fn publish_resolution(&self, result: LimitResult) -> bool {
        let Ok(slot) = self.resolution.lock() else { return false; };
        self.available() && slot.as_ref().is_some_and(|w| w.result(result.ticket.resource_generation,
            result.ticket.output_generation, result.ticket.seq, result.status,
            result.width, result.height, result.commit))
    }

    fn touch_resolution(&self) -> bool {
        let Ok(slot) = self.resolution.lock() else { return false; };
        self.available() && slot.as_ref().is_none_or(|w| w.touch())
    }

    fn retire(&self) {
        self.live.store(false, Release);
        // Release only this observer's serial; an old worker cannot retire its successor.
        if let Ok(mut slot) = self.resolution.lock() { drop(slot.take()); }
    }
}

// QAM's native drawer is painted on the same UI thread with GameMenu
// temporarily moved out of BigPicture. Expose the same exact-scope status as
// the controller: a weak live worker, or only historical failure while idle.
// No retained worker, cached application receipt, or renderer authority.
fn texture_support(shared: &Shared, scope:Scope, generation:u64) -> (u32, Option<bool>) {
    let read = || {
        if !shared.available() { return None; }
        let g = shared.gate.lock().ok()?;
        Some((g.version, g.native_root(scope, generation, Instant::now())?))
    };
    let Some((version, root)) = read() else { return (0,None); };
    if version < 3 { return (version,None); }
    let permitted = client::perf_profile::managed_texture_permission(scope.owner, scope.login, scope.app,
        scope.launch, root.peer_pid, root.peer_start_ticks);
    if read() == Some((version,root)) { (version,permitted) } else { (0,None) }
}

pub(crate) fn filter_readback(scope:Scope) -> ((u32, Option<bool>), Status) {
    SCALE_READBACK.with(|slot| {
        let source = slot.borrow();
        let view = source.as_ref().filter(|view| view.scope == scope)?;
        let _owner = view.owner.upgrade()?;
        let ScaleReadbackSource::Active { generation, shared } = &view.source else { return None; };
        let shared = shared.upgrade()?;
        let support = texture_support(&shared, scope, *generation);
        Some((support,shared.scale_status(*generation,Instant::now())))
    }).unwrap_or(((0,None),Status::NoManagedForeground))
}

enum ScaleReadbackSource {
    Active { generation: u64, shared: Weak<Shared> },
    Idle { failure: Option<Failure> },
}

struct ScaleReadback {
    scope: Scope,
    owner: Weak<()>,
    source: ScaleReadbackSource,
}

thread_local! {
    static SCALE_READBACK: RefCell<Option<ScaleReadback>> = const { RefCell::new(None) };
}

pub(crate) fn current_readback(scope: Scope) -> Status {
    readback_at(scope, Instant::now())
}

fn readback_at(scope: Scope, now: Instant) -> Status {
    SCALE_READBACK.with(|slot| {
        let source = slot.borrow();
        let Some(view) = source.as_ref().filter(|view| view.scope == scope) else {
            return Status::NoManagedForeground;
        };
        let Some(_owner) = view.owner.upgrade() else { return Status::NoManagedForeground; };
        match &view.source {
            ScaleReadbackSource::Active { generation, shared } => {
                shared.upgrade().map_or(Status::ProviderUnavailable, |shared| shared.scale_status(*generation, now))
            }
            ScaleReadbackSource::Idle { failure } => unavailable_status(*failure),
        }
    })
}

/// Revalidate the existing sealed observer before ROOT dispatch or QAM
/// delivery. A same-launch replacement on the same output is still a
/// different authority. This is a weak view of the live worker, not another
/// Wayland roundtrip or a scaling application receipt.
pub(crate) fn render_owner_is_live(
    login: u64,
    intent: crate::overlay::ManagedRenderIntent,
    now: Instant,
) -> bool {
    render_scope_is_live(login, intent.scope, intent.foreground_lease, now)
}

pub(crate) fn render_scope_is_live(login: u64, i: crate::overlay::ManagedRenderScope,
    lease: (u64, u32), now: Instant) -> bool {
    Scope::new(i.owner, login, i.app_id, i.playing_revision)
        .and_then(|scope| foreground_readback(scope, now))
        .is_some_and(|root| root.render_scope() == i && root.render_lease() == lease)
}

pub(crate) fn foreground_readback(scope: Scope, now: Instant) -> Option<NativeForegroundProof> {
    SCALE_READBACK.with(|slot| {
        let source = slot.borrow();
        let view = source.as_ref().filter(|v| v.scope == scope)?;
        let _owner = view.owner.upgrade()?;
        let ScaleReadbackSource::Active { generation, shared } = &view.source else { return None };
        let shared = shared.upgrade().filter(|s| s.available_at(now))?;
        let gate = shared.gate.lock().ok()?;
        let root = gate.native_root(scope, *generation, now)?;
        shared.available().then_some(root)
    })
}

struct Worker { shared:Arc<Shared>, send:mpsc::SyncSender<Command> }

impl Drop for Worker {
    fn drop(&mut self) { self.shared.retire(); }
}

impl Worker {
    fn spawn(scope: Scope, generation: u64, now: Instant, failure: Option<Failure>) -> io::Result<Self> {
        // Seed both readers before the thread can publish a fresh native root.
        let shared = Arc::new(Shared::new(now, failure));
        let (send, commands) = mpsc::sync_channel(1);
        let other = shared.clone();
        thread::Builder::new().name("odin-game-scaling".into()).spawn(move || {
            let _ = run(scope, generation, &other, commands);
            other.retire();
        })?;
        Ok(Self { shared, send })
    }
}

#[derive(Default)]
pub(crate) struct Controller {
    scope:Option<Scope>, worker:Option<Worker>, generation:u64, next:Option<Instant>,
    // Used while no worker exists; a replacement gate inherits only this outcome.
    failure: Option<Failure>,
    readback_owner: Arc<()>,
}

impl Controller {
    fn expose_readback(&self) {
        SCALE_READBACK.with(|slot| {
            let mut slot = slot.borrow_mut();
            let owner = Arc::downgrade(&self.readback_owner);
            if let Some(scope) = self.scope {
                let source = match &self.worker {
                    Some(worker) => ScaleReadbackSource::Active {
                        generation: self.generation,
                        shared: Arc::downgrade(&worker.shared),
                    },
                    None => ScaleReadbackSource::Idle { failure: self.failure },
                };
                *slot = Some(ScaleReadback { scope, owner, source });
            } else if slot.as_ref().is_some_and(|view| view.owner.ptr_eq(&owner)) {
                *slot = None;
            }
        });
    }

    pub(crate) fn sync_foreground(&mut self, scope: Option<Scope>, now: Instant) {
        self.sync_foreground_with(scope, now, Worker::spawn);
    }

    fn sync_foreground_with(&mut self, scope: Option<Scope>, now: Instant,
        spawn: impl FnOnce(Scope, u64, Instant, Option<Failure>) -> io::Result<Worker>,
    ) {
        if self.scope != scope {
            self.worker = None;
            self.scope = scope;
            self.next = None;
            self.failure = None;
            self.expose_readback();
        }
        let Some(scope) = scope else { return; };
        if let Some(w) = &self.worker {
            // Do not revive a root heartbeat after a pause or suspension.
            if w.shared.available_at(now) {
                w.shared.touch(now);
                return;
            }
            w.shared.retire();
            // A disconnected/revoked request is unconfirmed, not an invented
            // rejection or timeout. Exact terminal evidence survives this
            // same-scope lease replacement, but never crosses a new scope.
            if let Ok(gate) = w.shared.gate.lock() {
                self.failure = gate.retiring_failure().or(self.failure);
            }
            self.worker = None;
            self.next = now.checked_add(RETRY);
            self.expose_readback();
        }
        if self.next.is_some_and(|n| n > now) { return; }
        self.next = now.checked_add(RETRY);
        let Some(generation) = self.generation.checked_add(1) else { return; };
        self.generation = generation;
        self.worker = spawn(scope, generation, now, self.failure).ok();
        if self.worker.is_some() { self.failure = None; }
        self.expose_readback();
    }

    pub(crate) fn revoke(&mut self) { self.sync_foreground(None, Instant::now()); }

    pub(crate) fn status(&self, scope:Scope) -> Status {
        self.status_at(scope, Instant::now())
    }

    fn status_at(&self, scope: Scope, now: Instant) -> Status {
        if self.scope != Some(scope) { return Status::NoManagedForeground; }
        let Some(w) = self.worker.as_ref() else {
            return unavailable_status(self.failure);
        };
        w.shared.scale_status(self.generation, now)
    }

    // Only the current live worker can export its sealed foreground. This
    // is not a scale application receipt; even a pending scale can coexist.
    pub(crate) fn native_foreground(&self, scope: Scope) -> Option<NativeForegroundProof> {
        if self.scope != Some(scope) {
            return None;
        }
        let worker = self.worker.as_ref().filter(|w| w.shared.available())?;
        // This gate never holds a compositor roundtrip or I/O. A brief
        // concurrent dispatch is not a lost foreground and must not
        // unnecessarily kill a live render permit.
        let gate = worker.shared.gate.lock().ok()?;
        let proof = gate.native_root(scope, self.generation, Instant::now())?;
        worker.shared.available().then_some(proof)
    }

    pub(crate) fn sync_hud_series(&self, cursor: &mut HudSeriesCursor, visit: Option<(Scope,u64)>,
        wake: u64) -> (bool, bool) {
        let owner = visit.and_then(|(scope, layer)| Some((self.native_foreground(scope)?, layer, wake)));
        let clock=owner.and_then(|_|super::feedback::monotonic_ns());
        cursor.sync(owner,clock)
    }

    pub(crate) fn hud_series_for_paint(&self, cursor: &mut HudSeriesCursor,
        scope: Scope, layer: u64, wake: u64) -> Option<crate::bigpicture::perf_hud_layout::FrametimeRing> {
        if crate::odin_resume::recovery::global_wake_epoch() != wake { cursor.reject_paint(); return None; }
        let Some(root) = self.native_foreground(scope) else { cursor.reject_paint(); return None; };
        // The draw's sync, not a late paint call, may install a new resource
        // owner and reset the corresponding frame receipt/cadence.
        if !cursor.sample_current((root,layer,wake), super::feedback::monotonic_ns()) { return None; }
        let peer = self.worker.as_ref()?.shared.hud_peer.get()?;
        let ring = super::feedback::game_present_ring(wake, peer, root.resource_generation,
            root.output_generation, cursor.since_ns, cursor.last_ns)?;
        if self.native_foreground(scope) != Some(root) || crate::odin_resume::recovery::global_wake_epoch() != wake {
            cursor.reject_paint(); return None;
        }
        Some(ring)
    }

    pub(crate) fn managed_render_intent(
        &self,
        scope: Scope,
        profile: &client::perf_profile::PerformanceProfile,
    ) -> Option<crate::overlay::ManagedRenderIntent> {
        let root = self.native_foreground(scope)?;
        let intent = root.managed_render_intent(profile)?;
        // Authority lookup must not race a stale root's revoke or a new
        // configure/output being observed. Recheck before publication.
        (self.native_foreground(scope) == Some(root)).then_some(intent)
    }

    pub(crate) fn texture_support(&self, scope: Scope) -> (u32, Option<bool>) {
        if self.scope != Some(scope) { return (0,None); }
        let Some(w) = self.worker.as_ref() else { return (0,None); };
        texture_support(&w.shared, scope, self.generation)
    }

    pub(crate) fn request_filtered(&mut self, scope:Scope, mode:Mode, filter: Option<Filter>,
        fresh: bool, expected: Option<NativeForegroundProof>) -> Result<Submission, Blocked> {
        let expected = expected.ok_or(Blocked::NoCurrentProof)?;
        self.request_selection(scope, mode, filter, fresh, Instant::now(), Some(expected))
    }

    #[cfg(test)]
    fn request_at(&mut self, scope: Scope, mode: Mode, now: Instant) -> Result<Submission, Blocked> {
        self.request_selection(scope, mode, None, false, now, None)
    }

    fn request_selection(&mut self, scope: Scope, mode: Mode, filter: Option<Filter>, fresh: bool,
        now: Instant, expected: Option<NativeForegroundProof>) -> Result<Submission, Blocked> {
        if self.scope != Some(scope) { return Err(Blocked::NotCurrent); }
        let w = self.worker.as_ref().filter(|w| w.shared.available_at(now)).ok_or(Blocked::NoCurrentProof)?;
        let mut gate = w.shared.gate.try_lock().map_err(|_| Blocked::Busy)?;
        if gate.pending.is_some() || gate.limit_pending.is_some() { return Err(Blocked::Busy); }
        let ready = gate.ready_ticket(self.generation).ok_or(Blocked::NoCurrentProof)?;
        if expected.is_some_and(|proof| gate.native_root(scope, self.generation, now) != Some(proof))
            || !w.shared.available_at(now) {
            return Err(Blocked::NoCurrentProof);
        }
        let filter = filter.filter(|_| gate.version >= 3);
        if !fresh && gate.failure.is_none()
            && let Some(a) = gate.applied_for(ready).filter(|a| a.mode == mode && a.filter.map(|f| f.requested) == filter)
        {
            return if w.shared.available_at(now) { Ok(Submission::AlreadyApplied(a)) }
                else { Err(Blocked::NoCurrentProof) };
        }
        let request = gate.begin_scale(self.generation, mode, filter, now)?;
        if w.send.try_send(request).is_err() {
            let _ = gate.failed(request, FailureKind::Unconfirmed);
            w.shared.retire();
            return Err(Blocked::TransportFailed);
        }
        Ok(Submission::Sent(request.ticket))
    }
}

struct Wire {
    shared:Arc<Shared>, scope:Scope, pid:u32, birth:u64, instance:String, generation:u64,
    registry_done:bool, global:Option<u32>, proxy:Option<Scale>,
    observing:bool, target:Option<Target>, pending:Option<Command>, pending_flushed: bool,
    limit_checked: bool, limit_pending: Option<LimitCommand>, resize_ready: Option<Target>,
    limit_result: Option<(LimitResult, Option<Target>)>,
    last_commit:u32, applied:Option<Receipt>, rejected:Option<Command>,
}

impl Drop for Wire {
    fn drop(&mut self) { self.retire_wire(); }
}

impl Dispatch<wl_registry::WlRegistry,()> for Wire {
    fn event(s:&mut Self, registry:&wl_registry::WlRegistry, event:wl_registry::Event,
             _: &(), _: &Connection, q:&QueueHandle<Self>) {
        match event {
            wl_registry::Event::Global { name, interface, version } if interface=="aurora_game_scaling_v1" => {
                let Some(version) = binding_version(version).filter(|_| s.global.is_none()) else {
                    s.shared.retire(); return;
                };
                s.global = Some(name);
                s.proxy = Some(registry.bind(name,version,q,()));
            }
            wl_registry::Event::GlobalRemove { name } if s.global == Some(name) => s.retire_wire(),
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback,()> for Wire {
    fn event(s:&mut Self, _: &wl_callback::WlCallback, _: wl_callback::Event,
             _: &(), _: &Connection, _: &QueueHandle<Self>) {
        s.registry_done = true;
    }
}

impl Dispatch<Scale,()> for Wire {
    fn event(s:&mut Self, proxy:&Scale, event:Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if !s.shared.available() || s.proxy.as_ref() != Some(proxy) { s.retire_wire(); return; }
        match event {
            Event::Ready { epoch, output_generation, app_id, game_pid, launch_instance,
                source_width, source_height, target_width, target_height } => {
                let target = Target { epoch, output:output_generation,
                    source:(source_width,source_height), destination:(target_width,target_height) };
                if !target.valid() || app_id != s.scope.app || game_pid != s.pid || launch_instance != s.instance {
                    s.retire_wire(); return;
                }
                if s.observing && s.target.is_none() {
                    s.observing = false;
                    s.target = Some(target);
                } else if s.limit_pending.is_some() && s.resize_ready.is_none()
                    && s.target.is_some_and(|old| old.epoch == target.epoch && old.output == target.output
                        && old.destination == target.destination)
                {
                    // A successful v2 configure reports its refreshed source before its receipt.
                    s.resize_ready = Some(target);
                } else {
                    s.retire_wire(); return;
                }
            }
            Event::Result { epoch, output_generation, seq, mode, status, src_x, src_y, src_width, src_height,
                dst_x, dst_y, dst_width, dst_height, commit } => {
                s.scale_result(epoch, output_generation, seq, mode, status, None,
                    Rect { x:src_x, y:src_y, width:src_width, height:src_height },
                    Rect { x:dst_x, y:dst_y, width:dst_width, height:dst_height }, commit);
            }
            Event::FilteredResult { epoch, output_generation, seq, mode, filter, status, configured_filter, sampled_filter,
                src_x, src_y, src_width, src_height, dst_x, dst_y, dst_width, dst_height, commit } => {
                // A stale response must not even parse into the new request.
                if !s.pending.is_some_and(|q| q.ticket.seq == seq && q.ticket.resource_generation == epoch
                    && q.ticket.output_generation == output_generation) { return; }
                let Some(f) = FilterReceipt::decode(filter, configured_filter, sampled_filter) else {
                    s.retire_wire(); return;
                };
                s.scale_result(epoch, output_generation, seq, mode, status, Some(f),
                    Rect { x:src_x, y:src_y, width:src_width, height:src_height },
                    Rect { x:dst_x, y:dst_y, width:dst_width, height:dst_height }, commit);
            }
            Event::LimitResult { epoch, output_generation, seq, status, width, height, commit } => {
                let ticket = Ticket { connection_generation: s.generation, output_generation,
                    resource_generation: epoch, seq };
                let Some(request) = s.limit_pending.filter(|q| q.ticket == ticket) else { return; };
                let Some(target) = s.target else { s.retire_wire(); return; };
                let result = LimitResult { ticket, status, width, height, commit };
                let refresh = s.resize_ready.take();
                if !valid_limit_result(request, target, refresh, result, s.last_commit, Instant::now()) {
                    s.retire_wire(); return;
                }
                s.limit_pending = None;
                if status == 0 {
                    s.target = refresh;
                    s.last_commit = commit;
                }
                s.limit_result = Some((result, refresh));
            }
            // This object never accepts a new scope. No global rollback, and
            // no regrant/repaint from old events after revoke/error.
            Event::Revoked { .. } | Event::Unavailable { .. } => s.retire_wire(),
            _ => s.retire_wire(),
        }
    }
}

impl Wire {
    fn scale_result(&mut self, epoch:u32, output_generation:u32, seq:u32, mode:u32, status:u32,
        filter:Option<FilterReceipt>, source:Rect, destination:Rect, commit:u32) {
        let ticket = Ticket { connection_generation:self.generation, output_generation,
            resource_generation:epoch, seq };
        let Some(request) = self.pending.filter(|q| q.ticket == ticket) else { return; };
        let (Some(target), Some(mode)) = (self.target, Mode::from_wire(mode)) else {
            self.retire_wire(); return;
        };
        let r = Receipt { ticket, mode, commit, filter, source, destination };
        let now = Instant::now();
        if now >= request.deadline {
            // The actual sent request has expired; settle it once,
            // regardless of a late positive or negative reply.
            return;
        }
        if valid_rejection(request, r, status, now) {
            self.pending = None;
            self.rejected = Some(request);
        } else if status == 0 && valid_receipt(request, target, self.last_commit, r, now) {
            self.pending = None;
            self.last_commit = commit;
            self.applied = Some(r);
        } else {
            // Malformed/unknown response: do not invent its reason.
            self.retire_wire();
        }
    }

    fn settle_rejection(&mut self) -> io::Result<()> {
        if let Some(q) = self.rejected.take() {
            let mut gate = self.shared.gate.lock().map_err(|_| invalid())?;
            if !gate.failed(q, FailureKind::Rejected) { return Err(invalid()); }
        }
        Ok(())
    }

    fn retire_wire(&mut self) {
        // Preserve only an already validated negative receipt before making
        // the worker unavailable to the controller. Positive evidence still
        // requires the whole live dispatch batch.
        if let Some(q) = self.rejected.take() {
            if let Ok(mut gate) = self.shared.gate.lock() {
                let _ = gate.failed(q, FailureKind::Rejected);
                // Never expose old Ready between recording this negative
                // and retiring the lease. Both become visible with the lock.
                self.shared.retire();
                return;
            }
        }
        self.shared.retire();
    }

    fn settle(&mut self) -> io::Result<()> {
        // Call after dispatching the whole batch. In particular an Applied
        // followed by a revoke in the same batch must never reach the host.
        let now = Instant::now();
        // The server may explicitly reject and then revoke in the same
        // dispatch batch. A validated negative receipt is still historical
        // evidence of that attempt; it cannot confer retry readiness.
        self.settle_rejection()?;
        if self.shared.available() && let Some(q) = self.pending.filter(|p| now >= p.deadline) {
            let mut gate = self.shared.gate.lock().map_err(|_| invalid())?;
            // The local queue could have accepted this command without a
            // successful transport flush. That is unconfirmed, not a runtime
            // response timeout. Retire under the gate before exposing Ready.
            let recorded = if self.pending_flushed { gate.timeout(q, now) }
                else { gate.failed(q, FailureKind::Unconfirmed) };
            self.shared.retire();
            if !recorded { return Err(invalid()); }
            return Err(invalid());
        }
        if !self.shared.available() || self.limit_pending.is_some_and(|p| now >= p.deadline) {
            return Err(invalid());
        }
        if let Some(target) = self.target {
            if !self.limit_checked {
                self.limit_checked = true;
                let proxy = self.proxy.as_ref().ok_or_else(invalid)?;
                // v1 still scales normally. v2 may negotiate a finite cap only
                // after the same real spawned process/scope is authenticated.
                let expected = (proxy.version() >= 2).then(|| client::managed_resolution_request(
                    self.scope.owner, self.scope.login, self.scope.app, self.scope.launch)).flatten();
                let observer = if let Some(limit) = expected {
                    let watch = client::begin_managed_resolution_observation(
                        self.scope.owner, self.scope.login, self.scope.app, self.scope.launch,
                        self.pid, self.birth).ok_or_else(invalid)?;
                    if watch.limit() != limit { return Err(invalid()); }
                    Some(watch)
                } else { None };
                let request = {
                    let mut gate = self.shared.gate.lock().map_err(|_| invalid())?;
                    if !self.shared.available() { return Err(invalid()); }
                    let root = NativeForegroundProof::new(self.scope, self.generation, target, self.pid, self.birth)
                        .ok_or_else(invalid)?;
                    gate.version = proxy.version();
                    if !gate.seal_ready(root, target) { return Err(invalid()); }
                    observer.as_ref().map(|w| gate.begin_limit(self.generation, w.limit(), now))
                        .transpose().map_err(|_| invalid())?
                };
                if let (Some(observer), Some(q)) = (observer, request) {
                    if !self.shared.begin_resolution(observer, q.ticket) { return Err(invalid()); }
                    // A managed configure can change the source backing buffer.
                    // Fence only the same authenticated capture process before
                    // the request can reach Sway; a new geometry needs a new
                    // observation/grant. Ordinary presentation-only mode Apply
                    // below never crops or retargets the raw game capture.
                    recording_scope::fence_resolution_change(
                        CandidateKey { owner:self.scope.owner,app:self.scope.app,launch:self.scope.launch },
                        self.pid,self.birth);
                    proxy.send_request(WireRequest::SetLimit {
                        epoch: q.ticket.resource_generation, output_generation: q.ticket.output_generation,
                        seq: q.ticket.seq, width: q.limit.width, height: q.limit.height,
                        allow_internal: u32::from(q.limit.allow_internal),
                    }).map_err(|_| invalid())?;
                    self.limit_pending = Some(q);
                }
            }
            if let Some((result, refresh)) = self.limit_result.take() {
                {
                    let mut gate = self.shared.gate.lock().map_err(|_| invalid())?;
                    if !self.shared.available() || !gate.confirm_limit(result, refresh, now) {
                        return Err(invalid());
                    }
                }
                if !self.shared.publish_resolution(result) { return Err(invalid()); }
            }
            if let Some(r) = self.applied.take() {
                let mut gate = self.shared.gate.lock().map_err(|_| invalid())?;
                if !self.shared.available() || !gate.confirm(r, now) { return Err(invalid()); }
            }
        }
        if !self.shared.touch_resolution() { return Err(invalid()); }
        Ok(())
    }

    fn submit(&mut self, q:Command) -> io::Result<()> {
        let t = self.target.ok_or_else(invalid)?;
        if !self.shared.available() || self.pending.is_some() || self.limit_pending.is_some()
            || !self.limit_checked || Instant::now() >= q.deadline ||
            q.ticket.connection_generation != self.generation || q.ticket.output_generation != t.output ||
            q.ticket.resource_generation != t.epoch || q.ticket.seq == 0 {
            return Err(invalid());
        }
        let proxy = self.proxy.as_ref().ok_or_else(invalid)?;
        match q.filter {
            Some(filter) if proxy.version() >= 3 && (filter == Filter::Native ||
                client::perf_profile::managed_texture_permission(self.scope.owner,self.scope.login,self.scope.app,
                    self.scope.launch,self.pid,self.birth) == Some(true)) => proxy.send_request(WireRequest::ApplyFiltered {
                epoch:t.epoch, output_generation:t.output, seq:q.ticket.seq, mode:q.mode as u32, filter:filter as u32,
            }),
            None => proxy.send_request(WireRequest::Apply {
                epoch:t.epoch, output_generation:t.output, seq:q.ticket.seq, mode:q.mode as u32,
            }),
            _ => return Err(invalid()),
        }.map_err(|_| invalid())?;
        self.pending = Some(q);
        self.pending_flushed = false;
        Ok(())
    }
}

fn pump(conn:&Connection, queue:&mut EventQueue<Wire>, wire:&mut Wire) -> io::Result<()> {
    queue.dispatch_pending(wire).map_err(|_| invalid())?;
    wire.settle()?;
    // No flush after expiry/revoke: the socket may hold an old command.
    queue.flush().map_err(|_| invalid())?;
    if wire.pending.is_some() { wire.pending_flushed = true; }
    let Some(guard) = queue.prepare_read() else { return Ok(()); };
    let mut fd = libc::pollfd { fd:conn.as_fd().as_raw_fd(), events:libc::POLLIN, revents:0 };
    // SAFETY: live compositor socket; one pollfd; bounded 5ms wait.
    let n = unsafe { libc::poll(&mut fd, 1, 5) };
    if n < 0 {
        let err = io::Error::last_os_error();
        return if err.kind() == io::ErrorKind::Interrupted { Ok(()) } else { Err(err) };
    }
    if n > 0 {
        if fd.revents != libc::POLLIN { return Err(invalid()); }
        guard.read().map_err(|_| invalid())?;
        queue.dispatch_pending(wire).map_err(|_| invalid())?;
    }
    wire.settle()
}

fn run(scope:Scope, generation:u64, shared:&Arc<Shared>, commands:mpsc::Receiver<Command>) -> io::Result<()> {
    let rt = Builder::new_current_thread().enable_io().enable_time().build()?;
    let peer = ManagedPeer::current().ok_or_else(invalid)?;
    // Reuse only authenticated launcher/compositor peer and passive process
    // inspection, never recording or input permission. The private global
    // separately pins the real foreground root, process birth and configure.
    let key = CandidateKey { owner:scope.owner, app:scope.app, launch:scope.launch };
    let candidate = rt.block_on(recording_scope::inspect(key, &peer)).ok_or_else(invalid)?;
    let pid = candidate.scene.view.pid;
    let instance = scope.instance(pid, candidate.scene.started).ok_or_else(invalid)?;
    let socket = rt.block_on(peer.connect_display()).ok_or_else(invalid)?;
    if !shared.available() { return Err(invalid()); }
    let conn = Connection::from_socket(socket).map_err(|_| invalid())?;
    shared.hud_peer.set(peer).map_err(|_| invalid())?;
    let mut queue = conn.new_event_queue::<Wire>();
    let q = queue.handle();
    let _registry = conn.display().get_registry(&q,());
    conn.display().sync(&q,());
    let mut wire = Wire { shared:shared.clone(), scope, pid, birth:candidate.scene.started, instance, generation, registry_done:false,
        global:None, proxy:None, observing:false, target:None, pending:None, pending_flushed:false,
        limit_checked:false, limit_pending:None, resize_ready:None, limit_result:None,
        last_commit:0, applied:None, rejected:None };
    let setup = Instant::now() + SETUP_TTL;
    while !wire.registry_done {
        if Instant::now() >= setup { return Err(invalid()); }
        pump(&conn, &mut queue, &mut wire)?;
    }
    let proxy = wire.proxy.clone().ok_or_else(invalid)?;
    wire.observing = true;
    proxy.send_request(WireRequest::Observe { app_id:scope.app, game_pid:pid,
        launch_instance:wire.instance.clone() }).map_err(|_| invalid())?;
    let setup = Instant::now() + SETUP_TTL;
    loop {
        pump(&conn, &mut queue, &mut wire)?;
        if wire.target.is_none() && Instant::now() >= setup { return Err(invalid()); }
        match commands.try_recv() {
            Ok(command) => wire.submit(command)?,
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
        }
    }
    // Dropping this private connection retires the exclusively owned server
    // resource/a lease. Do not flush release/destroy + any now-stale apply.
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Target { Target { epoch:23, output:7, source:(640,480), destination:(1280,720) } }

    fn receipt(q:Command, commit:u32) -> Receipt {
        let full = Rect { x: 0, y: 0, width: 640, height: 480 };
        let (source, destination) = match q.mode {
            Mode::Auto | Mode::Integer => (full, Rect { x: 320, y: 120, ..full }),
            Mode::Fit => (full, Rect { x: 160, y: 0, width: 960, height: 720 }),
            Mode::Stretch => (full, Rect { x: 0, y: 0, width: 1280, height: 720 }),
            Mode::Fill => (Rect { y: 60, height: 360, ..full },
                Rect { x: 0, y: 0, width: 1280, height: 720 }),
        };
        Receipt { ticket: q.ticket, mode: q.mode, filter:None, commit, source, destination }
    }

    #[test]
    fn w52_series_cursor_rearms_on_exact_proof_layer_wake_return_and_clock_reversal() {
        let old=NativeForegroundProof::new(Scope::new(1,2,3,4).unwrap(),5,target(),71,123).unwrap();
        let mut c=HudSeriesCursor::default();
        let owner=Some((old,41,6));
        assert!(c.observe(owner,Some(99))); assert_eq!(c.since_ns,100);
        assert!(c.observe(owner,Some(121))); assert_eq!(c.since_ns,100);
        let mut at = 121;
        for different in [
            (NativeForegroundProof {scope: Scope::new(8,2,3,4).unwrap(),..old},41,6),
            (NativeForegroundProof {scope: Scope::new(1,8,3,4).unwrap(),..old},41,6),
            (NativeForegroundProof {scope: Scope::new(1,2,8,4).unwrap(),..old},41,6),
            (NativeForegroundProof {scope: Scope::new(1,2,3,8).unwrap(),..old},41,6),
            (NativeForegroundProof {connection_generation:17,..old},41,6),
            (NativeForegroundProof {resource_generation:19,..old},41,6),
            (NativeForegroundProof {output_generation:21,..old},41,6),
            (NativeForegroundProof {peer_pid:73,..old},41,6),
            (NativeForegroundProof {peer_start_ticks:127,..old},41,6),
            (old,42,6),(old,41,7)] {
            at += 3;
            assert!(c.observe(Some(different),Some(at))); assert_eq!(c.since_ns,at+1);
            assert!(c.observe(Some(different),Some(at+1))); assert_eq!(c.since_ns,at+1);
            assert!(c.observe(owner,Some(at+2))); assert_eq!(c.since_ns,at+3);
        }
        at += 3;
        assert!(!c.observe(None,Some(at))); assert!(c.owner.is_none());
        assert!(c.observe(owner,Some(at+1))); assert_eq!(c.since_ns,at+2);
        assert!(!c.observe(owner,Some(100))); assert!(c.owner.is_none());
        assert!(!c.observe(owner,None)); assert!(!c.observe(owner,Some(at)));
        assert!(c.observe(owner,Some(at+2))); assert_eq!(c.since_ns,at+3);
    }

    #[test]
    fn w52_m24i_hud_paint_cannot_retarget_between_sync_and_present() {
        let old=NativeForegroundProof::new(Scope::new(1,2,3,4).unwrap(),5,target(),71,123).unwrap();
        let new=NativeForegroundProof{resource_generation:19,..old};
        let a=(old,41,6); let b=(new,41,6);
        let mut c=HudSeriesCursor::default();
        assert_eq!(c.sync(Some(a),Some(100)),(true,true));
        assert!(c.sample_current(a,Some(101)));
        assert!(!c.sample_current(b,Some(102))); // same app/output, new resource
        assert!(c.owner.is_none() && c.paint_epoch_invalidated());
        assert_eq!(c.sync(Some(b),Some(103)),(true,true));
        assert!(!c.paint_epoch_invalidated());
        assert!(!c.sample_current(a,Some(104)));
        // An observed gap must retire old frame evidence even if there
        // is no owner at the next sync, not disappear with cursor.clear().
        assert_eq!(c.sync(None,Some(105)),(false,true));
        assert_eq!(c.sync(None,Some(106)),(false,false));
        assert_eq!(c.sync(Some(a),Some(107)),(true,true));
        assert!(!c.sample_current((old,41,7),Some(108)));
        assert_eq!(c.sync(Some(a),Some(109)),(true,true)); // old identity returns after a gap
        assert!(c.sample_current(a,Some(110)));
        assert_eq!(c.sync(Some(a),Some(111)),(true,false));
    }

    #[test]
    fn native_root_is_sealed_only_for_same_scope_birth_output_and_live_generation() {
        let scope = Scope::new(1, 2, 3, 4).unwrap();
        let t = target();
        let now = Instant::now();
        let mut gate = Gate::default();
        assert!(gate.native_root(scope, 5, now).is_none());
        assert!(NativeForegroundProof::new(scope, 5, t, 71, 0).is_none());
        assert!(NativeForegroundProof::new(scope, 0, t, 71, 123).is_none());
        let root = NativeForegroundProof::new(scope, 5, t, 71, 123).unwrap();
        assert!(!gate.seal_ready(root, Target { output: 8, ..t }));
        assert!(gate.seal_ready(root, t));
        assert!(gate.native_root(scope, 5, now) == Some(root));
        assert!(
            gate.native_root(Scope::new(1, 9, 3, 4).unwrap(), 5, now)
                .is_none()
        );
        assert!(
            gate.native_root(Scope::new(1, 2, 3, 9).unwrap(), 5, now)
                .is_none()
        );
        assert!(gate.native_root(scope, 6, now).is_none());
        let p = gate.begin(5, Mode::Fit, now).unwrap();
        assert!(gate.native_root(scope, 5, now) == Some(root));
        assert!(gate.native_root(scope, 5, p.deadline).is_none());
        assert!(!gate.seal_ready(root, t));
    }

    #[test]
    fn native_render_uses_full_profile_and_exact_policy_scope_or_withdraws() {
        use client::perf_profile::{FpsLimit, PerformanceProfile};
        let root =
            NativeForegroundProof::new(Scope::new(41, 42, 43, 44).unwrap(), 9, target(), 71, 123)
                .unwrap();
        let profile = PerformanceProfile {
            half_rate_shading: true,
            fps_limit: FpsLimit::Fps40,
            ..PerformanceProfile::default()
        };
        assert!(
            root.intent_with_policy(&profile, |_, _, _, _, _, _| None)
                .is_none()
        );
        let intent = root
            .intent_with_policy(&profile, |owner, login, app, launch, pid, birth| {
                assert_eq!(
                    (owner, login, app, launch, pid, birth),
                    (41, 42, 43, 44, 71, 123)
                );
                Some((true, false))
            })
            .unwrap();
        assert_eq!(intent.scope.owner, 41);
        assert_eq!(intent.scope.app_id, 43);
        assert_eq!(intent.scope.playing_revision, 44);
        assert_eq!(intent.scope.peer_start_ticks, 123);
        assert_eq!(intent.scope.output_generation, 7);
        assert_eq!(intent.foreground_lease, (9, 23));
        assert!(intent.half_rate);
        assert_eq!(intent.target_fps, Some(40));
        assert!(intent.no_frame_generation);
        assert!(!intent.no_external_limiter);
        let off = PerformanceProfile {
            half_rate_shading: false,
            fps_limit: FpsLimit::Off,
            ..profile
        };
        let intent = root
            .intent_with_policy(&off, |_, _, _, _, _, _| Some((false, true)))
            .unwrap();
        assert!(!intent.half_rate);
        assert_eq!(intent.target_fps, None);
        assert!(!intent.no_frame_generation);
        assert!(intent.no_external_limiter);
    }

    #[test]
    fn w52_filter_negotiation_echo_and_sample_need_the_exact_ticket() {
        for (offered, bound) in [(0,None),(1,Some(1)),(2,Some(2)),(3,Some(3)),(12,Some(3))] {
            assert_eq!(binding_version(offered),bound);
            let Some(version) = bound else { continue };
            let mut g = Gate { version, ..Default::default() };
            let now = Instant::now(); assert!(g.ready(target()));
            let q = g.begin_scale(5,Mode::Fit,Some(Filter::Nearest),now).unwrap();
            assert_eq!(q.filter,(version >= 3).then_some(Filter::Nearest));
            let plain = receipt(q,1);
            if version < 3 { assert!(g.confirm(plain,now)); continue; }
            assert!(!g.confirm(plain,now));
            assert_eq!(FilterReceipt::decode(2,9,0),None);
            assert!(!g.confirm(Receipt { filter: FilterReceipt::decode(1,1,1), ..plain },now));
            assert!(!g.confirm(Receipt { filter: FilterReceipt::decode(2,2,1), ..plain },now));
            let configured = Receipt { filter: FilterReceipt::decode(2,2,0), ..plain };
            assert!(g.confirm(configured,now));
            assert_eq!(g.applied.unwrap().filter.unwrap().sampled,None);
            let linear = g.begin_scale(5,Mode::Fit,Some(Filter::Linear),now).unwrap();
            assert_eq!(linear.ticket.seq,q.ticket.seq+1);
            assert!(g.begin_scale(5,Mode::Fit,None,now).is_err());
            let proof = Receipt { filter:FilterReceipt::decode(1,1,1), ..receipt(linear,2) };
            assert!(!g.confirm(configured,now));
            assert!(!g.confirm(Receipt {ticket:Ticket {output_generation:8,..linear.ticket},..proof},now));
            assert!(!g.confirm(Receipt {ticket:Ticket {resource_generation:24,..linear.ticket},..proof},now));
            assert!(!g.confirm(proof,linear.deadline));
            assert!(g.confirm(proof,now));
            let again = g.begin_scale(5,Mode::Fit,Some(Filter::Nearest),now).unwrap();
            assert!(again.ticket.seq > linear.ticket.seq);
            let r = rejection(again);
            assert!(!valid_rejection(again,r,1,now));
            assert!(!valid_rejection(again,Receipt {filter:FilterReceipt::decode(2,2,0),..r},1,now));
            assert!(valid_rejection(again,Receipt {filter:FilterReceipt::decode(2,0,0),..r},1,now));
            assert!(g.failed(again,FailureKind::Rejected));
            assert!(!g.confirm(Receipt {filter:FilterReceipt::decode(2,2,2),..receipt(again,3)},now));
        }
    }

    #[test]
    fn all_five_modes_require_fresh_committed_geometry_without_vk() {
        let mut gate = Gate::default();
        let now = Instant::now();
        assert_eq!(gate.begin(1, Mode::Auto, now), Err(Blocked::NoCurrentProof));
        assert!(gate.ready(target()));
        for (i, mode) in [Mode::Auto,Mode::Integer,Mode::Fit,Mode::Stretch,Mode::Fill].into_iter().enumerate() {
            assert_eq!(Mode::from_wire(i as u32), Some(mode));
            let q = gate.begin(99, mode, now).unwrap();
            assert_eq!(q.ticket.resource_generation,23);
            assert_eq!(gate.begin(99, mode, now), Err(Blocked::Busy));
            assert!(!gate.confirm(receipt(q,0),now));
            let r = receipt(q,i as u32 + 1);
            assert!(gate.confirm(r,now));
            assert_eq!(gate.applied,Some(r));
        }
    }

    #[test]
    fn tune_does_not_follow_rotated_or_new_surface_on_old_object() {
        let mut old = Gate::default();
        let mut new = Gate::default();
        let now = Instant::now();
        assert!(old.ready(target()));
        let q = old.begin(1,Mode::Fit,now).unwrap();
        let rotated = Target { output:8, epoch:24, destination:(720,1280), ..target() };
        assert!(!old.ready(rotated));
        assert!(new.ready(rotated));
        let q2 = new.begin(2,Mode::Fit,now).unwrap();
        assert!(!new.confirm(receipt(q,1),now));
        let wide = receipt(q2,2);
        assert!(!new.confirm(wide,now));
        let dst = Rect { x:0, y:370, width:720, height:540 };
        let tuned = Receipt { destination:dst, ..wide };
        assert!(new.confirm(tuned,now));
        assert_eq!(new.applied,Some(tuned));
    }

    #[test]
    fn rejects_old_commit_mode_output_and_late_result() {
        let mut gate = Gate::default();
        let now = Instant::now();
        gate.ready(target());
        let q = gate.begin(4,Mode::Auto,now).unwrap();
        assert!(gate.confirm(receipt(q,10),now));
        let newer = gate.begin(4,Mode::Fill,now).unwrap();
        let good = receipt(newer,11);
        assert!(!gate.confirm(Receipt { mode:Mode::Auto, ..good },now));
        assert!(!gate.confirm(Receipt { commit:10, ..good },now));
        assert!(!gate.confirm(receipt(q,9),now));
        assert!(!gate.confirm(good,newer.deadline));
    }

    fn rejection(q: Command) -> Receipt {
        let empty = Rect { x: 0, y: 0, width: 0, height: 0 };
        Receipt { ticket: q.ticket, mode: q.mode, filter:None, source: empty, destination: empty, commit: 0 }
    }

    #[test]
    fn w29_scale_exact_rejection_timeout_and_unknown_do_not_replace_last_success() {
        let now = Instant::now();
        let mut gate = Gate::default();
        assert!(gate.ready(target()));
        let a = gate.begin(4, Mode::Auto, now).unwrap();
        let applied = receipt(a, 1);
        assert!(gate.confirm(applied, now));
        let b = gate.begin(4, Mode::Fill, now).unwrap();
        let rejected = rejection(b);
        assert!(valid_rejection(b, rejected, 1, now));
        assert!(!valid_rejection(b, rejected, 2, now));
        assert!(!valid_rejection(b, Receipt { commit: 1, ..rejected }, 1, now));
        assert!(!valid_rejection(b, Receipt { mode: Mode::Fit, ..rejected }, 1, now));
        assert!(!valid_rejection(b, Receipt { source: applied.source, ..rejected }, 1, now));
        assert!(!valid_rejection(b, Receipt { ticket: a.ticket, ..rejected }, 1, now));
        assert!(!valid_rejection(b, rejected, 1, b.deadline));
        assert!(gate.failed(b, FailureKind::Rejected));
        assert_eq!(gate.applied, Some(applied));
        assert_eq!(gate.failure.unwrap().kind, FailureKind::Rejected);
        assert!(!gate.confirm(receipt(b, 2), now));
        let c = gate.begin(4, Mode::Auto, now).unwrap();
        assert_ne!(c.ticket, a.ticket);
        assert_eq!(gate.retiring_failure().unwrap().kind, FailureKind::Unconfirmed);
        assert!(!gate.timeout(c, now));
        assert!(gate.timeout(c, c.deadline));
        assert_eq!(gate.failure.unwrap().kind, FailureKind::TimedOut);
        assert!(!gate.confirm(receipt(c, 2), c.deadline));
        let retried = gate.begin(4, Mode::Auto, c.deadline).unwrap();
        assert!(gate.confirm(receipt(retried, 2), c.deadline));
        assert!(gate.failure.is_none());
        assert_eq!(gate.applied.unwrap().ticket, retried.ticket);
    }

    fn synthetic_worker(scope: Scope, generation: u64, target: Target, now: Instant)
        -> (Worker, mpsc::Receiver<Command>) {
        let shared = Arc::new(Shared::new(now, None));
        assert!(shared.gate.lock().unwrap().seal_ready(
            NativeForegroundProof::new(scope, generation, target, 71, 123).unwrap(), target));
        let (send, recv) = mpsc::sync_channel(1);
        (Worker { shared, send }, recv)
    }

    #[test]
    fn w43_render_owner_expires_or_replaces_even_with_same_game_peer_and_output() {
        let now = Instant::now();
        let scope = Scope::new(1, 2, 3, 4).unwrap();
        let t = target();
        let snapshot = |generation, target| {
            NativeForegroundProof::new(scope, generation, target, 71, 123)
                .unwrap()
                .intent_with_policy(&client::perf_profile::PerformanceProfile::default(),
                    |_, _, _, _, _, _| Some((true, true)))
                .unwrap()
        };
        let (first, _first_rx) = synthetic_worker(scope, 5, t, now);
        let mut controller = Controller { scope: Some(scope), worker: Some(first), generation: 5, ..Default::default() };
        controller.expose_readback();
        let intent = snapshot(5, t);
        assert!(render_owner_is_live(2, intent, now));
        assert!(!render_owner_is_live(3, intent, now));
        assert!(!render_owner_is_live(2, snapshot(5, Target { epoch: t.epoch + 1, ..t }), now));
        assert!(!render_owner_is_live(2, intent, now + ROOT_TTL));

        controller.worker.as_ref().unwrap().shared.retire();
        assert!(!render_owner_is_live(2, intent, now));
        let (replacement, _replacement_rx) = synthetic_worker(scope, 6, t, now);
        controller.worker = Some(replacement);
        controller.generation = 6;
        controller.expose_readback();
        assert!(!render_owner_is_live(2, intent, now));
        assert!(render_owner_is_live(2, snapshot(6, t), now));
    }

    #[test]
    fn w52_scale_ready_and_auto_reject_out_of_provider_logical_bounds() {
        let now = Instant::now();
        let scope = Scope::new(1, 2, 3, 4).unwrap();
        let original = target();
        let mut gate = Gate::default();
        assert!(gate.ready(original));
        let q = gate.begin(5, Mode::Auto, now).unwrap();
        let good = receipt(q, 1);
        assert!(matches_geometry(original, good));
        for bad in [
            Target { source: (MAX_LOGICAL_EXTENT + 1, original.source.1), ..original },
            Target { source: (original.source.0, u32::MAX), ..original },
            Target { destination: (MAX_LOGICAL_EXTENT + 1, original.destination.1), ..original },
            Target { destination: (original.destination.0, u32::MAX), ..original },
        ] {
            assert!(!bad.valid());
            assert!(!Gate::default().ready(bad));
            assert!(NativeForegroundProof::new(scope, 5, bad, 71, 123).is_none());
            assert!(!matches_geometry(bad, good));
        }
        assert!(Target { source: (MAX_LOGICAL_EXTENT, 1),
            destination: (1, MAX_LOGICAL_EXTENT), ..original }.valid());
        let mut gate = Gate::default();
        assert!(gate.ready(original));
        let cap = ManagedResolutionLimit { width: 640, height: 360, allow_internal: false };
        let limit = gate.begin_limit(5, cap, now).unwrap();
        let result = LimitResult { ticket: limit.ticket, status: 0, width: 640, height: 360, commit: 2 };
        let malformed = Target { source: (MAX_LOGICAL_EXTENT + 1, 360), ..original };
        assert!(!gate.confirm_limit(result, Some(malformed), now));
        assert_eq!(gate.target, Some(original));
        assert!(gate.confirm_limit(result, Some(Target { source: (640, 360), ..original }), now));
    }

    #[test]
    fn w38_scale_requires_mode_geometry_and_real_auto_fallback() {
        let now = Instant::now();
        let mut gate = Gate::default();
        assert!(gate.ready(target()));
        let fit = gate.begin(5, Mode::Fit, now).unwrap();
        let good = receipt(fit, 1);
        // In-bounds, but really an unscaled source/destination.
        assert!(!gate.confirm(Receipt { destination: good.source, ..good }, now));
        assert!(!gate.confirm(Receipt {
            destination: Rect { x: 159, ..good.destination }, ..good
        }, now));
        assert!(gate.confirm(good, now));
        let auto = gate.begin(5, Mode::Auto, now).unwrap();
        assert!(!gate.confirm(Receipt { ticket: auto.ticket, mode: auto.mode, commit: 2, ..good }, now));
        // Compositor's actual native content may be clipped and off centre;
        // equal geometry plus a new authenticated accepted commit is proof.
        let crop = Rect { x: 0, y: 0, width: 630, height: 478 };
        let restored = Receipt { source: crop, destination: Rect { x: 319, y: 117, ..crop },
            ..receipt(auto, 2) };
        assert!(gate.confirm(restored, now));
        let new_source = Target { source: (800, 600), ..target() };
        assert!(!matches_geometry(new_source, good));
        let too_small = Target { destination: (600, 460), ..target() };
        let integer = Receipt {
            mode: Mode::Integer, destination: Rect { width: 600, height: 460, ..crop }, ..good
        };
        assert!(!matches_geometry(too_small, integer));
    }

    #[test]
    fn w38_scale_live_readback_never_carries_applied_to_replacement() {
        let now = Instant::now();
        let scope = Scope::new(1, 2, 3, 4).unwrap();
        let (worker, commands) = synthetic_worker(scope, 5, target(), now);
        let mut c = Controller { scope: Some(scope), worker: Some(worker), generation: 5, ..Default::default() };
        c.expose_readback();
        assert!(matches!(readback_at(scope, now), Status::Ready(_)));
        assert!(matches!(c.request_at(scope, Mode::Fit, now), Ok(Submission::Sent(_))));
        let q = commands.try_recv().unwrap();
        assert!(matches!(readback_at(scope, now), Status::Pending { .. }));
        let applied = receipt(q, 1);
        {
            let w = c.worker.as_ref().unwrap();
            let mut gate = w.shared.gate.lock().unwrap();
            assert!(gate.confirm(applied, now));
        }
        assert_eq!(readback_at(scope, now), Status::Applied(applied));
        assert_eq!(c.request_at(scope, Mode::Fit, now), Ok(Submission::AlreadyApplied(applied)));
        let wrong = Scope::new(1, 9, 3, 4).unwrap();
        assert_eq!(readback_at(wrong, now), Status::NoManagedForeground);
        {
            let w = c.worker.as_ref().unwrap();
            let _busy = w.shared.gate.lock().unwrap();
            assert_eq!(readback_at(scope, now), Status::Checking);
            w.shared.retire();
            assert_eq!(readback_at(scope, now), Status::ProviderUnavailable);
            assert_eq!(c.status_at(scope, now), Status::ProviderUnavailable);
        }
        let replacement = Target { epoch: 24, source: (800, 600), ..target() };
        let (new, next) = synthetic_worker(scope, 6, replacement, now);
        c.worker = Some(new);
        c.generation = 6;
        c.expose_readback();
        assert!(matches!(readback_at(scope, now), Status::Ready(Ticket { resource_generation: 24, .. })));
        assert!(matches!(c.request_at(scope, Mode::Fit, now), Ok(Submission::Sent(_))));
        let replacing = next.try_recv().unwrap();
        let mut gate = c.worker.as_ref().unwrap().shared.gate.lock().unwrap();
        assert!(!gate.confirm(applied, now));
        assert!(!gate.confirm(Receipt { ticket: replacing.ticket, ..applied }, now));
        let fresh = Receipt {
            source: Rect { x: 0, y: 0, width: 800, height: 600 },
            ..receipt(replacing, 1)
        };
        assert!(gate.confirm(fresh, now));
        drop(gate);
        assert_eq!(readback_at(scope, now), Status::Applied(fresh));
        assert_eq!(readback_at(scope, now + ROOT_TTL), Status::ProviderUnavailable);
    }

    #[test]
    fn w53_m44r_filtered_auto_and_output_replacement_publish_only_current_view() {
        let now = Instant::now();
        let scope = Scope::new(1, 2, 3, 4).unwrap();
        let old_target = Target {
            source: (1280, 720), destination: (1920, 1080), ..target()
        };
        let (old, commands) = synthetic_worker(scope, 5, old_target, now);
        old.shared.gate.lock().unwrap().version = 3;
        let mut c = Controller {
            scope: Some(scope), worker: Some(old), generation: 5, ..Default::default()
        };
        c.expose_readback();
        let proof = foreground_readback(scope, now).unwrap();
        let full = Rect { x: 0, y: 0, width: 1920, height: 1080 };
        let source = Rect { width: 1280, height: 720, ..full };
        let submit = |c: &mut Controller, mode, filter| {
            let sent = c.request_selection(scope, mode, Some(filter), false, now, Some(proof));
            let q = commands.try_recv().expect("changed selection sends a new command");
            assert_eq!(sent, Ok(Submission::Sent(q.ticket)));
            assert_eq!(readback_at(scope, now), Status::Pending { ticket: q.ticket, mode });
            q
        };
        let q = submit(&mut c, Mode::Fit, Filter::Nearest);
        let nearest = Receipt {
            ticket: q.ticket, mode: q.mode, filter: FilterReceipt::decode(2, 2, 2),
            source, destination: full, commit: 1,
        };
        let confirm = |c: &Controller, r| c.worker.as_ref().unwrap().shared
            .gate.lock().unwrap().confirm(r, now);
        assert!(confirm(&c, nearest));

        let q = submit(&mut c, Mode::Fit, Filter::Linear);
        let linear = Receipt {
            ticket: q.ticket, filter: FilterReceipt::decode(1, 1, 1), commit: 2, ..nearest
        };
        assert!(!confirm(&c, nearest));
        assert!(!confirm(&c, Receipt { filter: nearest.filter, ..linear }));
        assert_eq!(readback_at(scope, now), Status::Pending { ticket: q.ticket, mode: q.mode });
        assert!(confirm(&c, linear));

        let q = submit(&mut c, Mode::Auto, Filter::Native);
        let auto = Receipt {
            ticket: q.ticket, mode: q.mode, filter: FilterReceipt::decode(0, 1, 0),
            destination: Rect { x: 320, y: 180, ..source }, commit: 3, ..linear
        };
        assert!(!confirm(&c, linear));
        assert!(!confirm(&c, Receipt { destination: full, ..auto }));
        assert!(confirm(&c, auto));
        assert_eq!(readback_at(scope, now), Status::Applied(auto));
        let filter = auto.filter.unwrap();
        assert_eq!((filter.requested, filter.configured, filter.sampled),
            (Filter::Native, Some(Filter::Linear), None));

        let (new, next) = synthetic_worker(scope, 6, Target {
            epoch: 24, output: 8, source: (1280, 800), ..old_target
        }, now);
        new.shared.gate.lock().unwrap().version = 3;
        c.worker = Some(new);
        c.generation = 6;
        c.expose_readback();
        let current = foreground_readback(scope, now).unwrap();
        assert!(matches!(readback_at(scope, now), Status::Ready(t) if current.owns_ticket(t)));
        assert_eq!(c.request_selection(scope, Mode::Fill, Some(Filter::Nearest), false, now, Some(proof)),
            Err(Blocked::NoCurrentProof));
        assert!(next.try_recv().is_err());
        let sent = c.request_selection(scope, Mode::Fill, Some(Filter::Nearest), false, now, Some(current));
        let q = next.try_recv().unwrap();
        assert_eq!(sent, Ok(Submission::Sent(q.ticket)));
        let fill = Receipt {
            ticket: q.ticket, mode: q.mode, source: Rect { y: 40, ..source },
            destination: full, commit: 1, filter: FilterReceipt::decode(2, 2, 2),
        };
        assert!(!confirm(&c, auto));
        assert!(!confirm(&c, Receipt { ticket: Ticket { output_generation: proof.output_generation, ..q.ticket }, ..fill }));
        assert!(!confirm(&c, Receipt { destination: Rect { x: 960, width: 960, ..full }, ..fill }));
        assert_eq!(readback_at(scope, now), Status::Pending { ticket: q.ticket, mode: q.mode });
        assert!(confirm(&c, fill));
        assert_eq!(readback_at(scope, now), Status::Applied(fill));
        assert_eq!(readback_at(scope, now + ROOT_TTL), Status::ProviderUnavailable);
    }

    #[test]
    fn w52_scale_edit_and_frame_limit_readback_do_not_follow_the_same_output_replacement() {
        let now = Instant::now();
        let a = Scope::new(1, 2, 3, 4).unwrap();
        let b = Scope::new(1, 2, 5, 6).unwrap();
        let reopened = Scope::new(1, 2, 3, 7).unwrap();
        let (worker, old_q) = synthetic_worker(a, 10, target(), now);
        let mut c = Controller { scope: Some(a), worker: Some(worker), generation: 10, ..Default::default() };
        c.worker.as_ref().unwrap().shared.gate.lock().unwrap().version = 3;
        c.expose_readback();
        let old = foreground_readback(a, now).unwrap();
        assert!(render_scope_is_live(2, old.render_scope(), old.render_lease(), now));
        let sent = c.request_selection(a, Mode::Fit, Some(Filter::Nearest), true, now, Some(old)).unwrap();
        let old_command = old_q.try_recv().unwrap();
        assert_eq!(sent, Submission::Sent(old_command.ticket));
        let old_applied = Receipt { filter: FilterReceipt::decode(2, 2, 2), ..receipt(old_command, 9) };
        assert!(c.worker.as_ref().unwrap().shared.gate.lock().unwrap().confirm(old_applied, now));
        assert_eq!(readback_at(a, now), Status::Applied(old_applied));

        for (i, next) in [a, b, reopened].into_iter().enumerate() {
            let generation = 11 + i as u64;
            let (worker, new_q) = synthetic_worker(next, generation, target(), now);
            c.worker = Some(worker);
            c.scope = Some(next);
            c.generation = generation;
            c.worker.as_ref().unwrap().shared.gate.lock().unwrap().version = 3;
            c.expose_readback();
            let current = foreground_readback(next, now).unwrap();
            assert!(!render_scope_is_live(2, old.render_scope(), old.render_lease(), now));
            assert!(matches!(readback_at(next, now), Status::Ready(t) if current.owns_ticket(t)));
            let late = c.request_selection(next, Mode::Fill, Some(Filter::Linear), true, now, Some(old));
            assert_eq!(late, Err(Blocked::NoCurrentProof));
            assert!(new_q.try_recv().is_err());
            let sent = c.request_selection(next, Mode::Fill, Some(Filter::Linear), true, now, Some(current)).unwrap();
            let request = new_q.try_recv().unwrap();
            assert_eq!(sent, Submission::Sent(request.ticket));
            let mut gate = c.worker.as_ref().unwrap().shared.gate.lock().unwrap();
            assert!(!gate.confirm(old_applied, now));
            assert!(gate.confirm(Receipt { filter: FilterReceipt::decode(1, 1, 1), ..receipt(request, 1) }, now));
        }
        c.revoke();
        assert_eq!(readback_at(reopened, now), Status::NoManagedForeground);
    }

    fn assert_failed_lease_reattach(kind: FailureKind) {
        let now = Instant::now();
        let scope = Scope::new(1, 2, 3, 4).unwrap();
        let (worker, commands) = synthetic_worker(scope, 5, target(), now);
        let mut c = Controller { scope: Some(scope), worker: Some(worker), generation: 5, ..Default::default() };
        c.expose_readback();
        assert!(matches!(c.status_at(scope, now), Status::Ready(_)));
        let issued = c.request_at(scope, Mode::Fit, now).unwrap();
        let q = commands.try_recv().unwrap();
        assert_eq!(issued, Submission::Sent(q.ticket));
        assert_eq!(readback_at(scope, now), Status::Pending { ticket: q.ticket, mode: q.mode });
        let failed_at = if kind == FailureKind::TimedOut { q.deadline } else { now };
        {
            let worker = c.worker.as_ref().unwrap();
            let mut gate = worker.shared.gate.lock().unwrap();
            match kind {
                FailureKind::Rejected => assert!(gate.failed(q, kind)),
                FailureKind::TimedOut => {
                    assert!(!gate.confirm(receipt(q, 2), failed_at));
                    assert!(gate.timeout(q, failed_at));
                }
                FailureKind::Unconfirmed => {} // Connection lost with no disposition.
            }
            worker.shared.retire();
        }
        let failure = Failure { ticket: q.ticket, mode: q.mode, kind };
        let unavailable = Status::Failed { failure, retry_ready: None };
        assert_eq!(c.status_at(scope, failed_at), unavailable);
        assert_eq!(readback_at(scope, failed_at), unavailable);
        c.sync_foreground_with(Some(scope), failed_at, |_, _, _, _| panic!("spawned during cooldown"));
        assert!(c.worker.is_none());
        assert_eq!(c.status_at(scope, failed_at), unavailable);
        assert_eq!(readback_at(scope, failed_at), unavailable);
        assert_eq!(c.request_at(scope, q.mode, failed_at), Err(Blocked::NoCurrentProof));

        let when = failed_at + RETRY;
        let rotated = Target { output: 8, epoch: 24, ..target() };
        let (send, next_commands) = mpsc::sync_channel(1);
        c.sync_foreground_with(Some(scope), when, |observed, generation, started, prior| {
            assert_eq!((observed, generation, started, prior), (scope, 6, when, Some(failure)));
            Ok(Worker { shared: Arc::new(Shared::new(started, prior)), send })
        });
        assert_eq!(c.status_at(scope, when), unavailable);
        assert_eq!(readback_at(scope, when), unavailable);
        assert_eq!(c.request_at(scope, q.mode, when), Err(Blocked::NoCurrentProof));
        let worker = c.worker.as_ref().unwrap();
        assert!(worker.shared.gate.lock().unwrap().seal_ready(
            NativeForegroundProof::new(scope, 6, rotated, 71, 123).unwrap(), rotated));
        let ready = Ticket { connection_generation: 6, output_generation: 8, resource_generation: 24, seq: 0 };
        let retry_ready = Status::Failed { failure, retry_ready: Some(ready) };
        assert_eq!(c.status_at(scope, when), retry_ready);
        assert_eq!(readback_at(scope, when), retry_ready);
        assert_eq!(next_commands.try_recv(), Err(mpsc::TryRecvError::Empty));
        let other = Scope::new(1, 3, 3, 4).unwrap();
        assert_eq!(c.status_at(other, when), Status::NoManagedForeground);
        assert_eq!(readback_at(other, when), Status::NoManagedForeground);

        let issued = c.request_at(scope, Mode::Fit, when).unwrap();
        let retried = next_commands.try_recv().unwrap();
        assert_eq!(issued, Submission::Sent(retried.ticket));
        assert_ne!(retried.ticket, q.ticket);
        let pending = Status::Pending { ticket: retried.ticket, mode: retried.mode };
        assert_eq!(c.status_at(scope, when), pending);
        assert_eq!(readback_at(scope, when), pending);
        let worker = c.worker.as_ref().unwrap();
        let mut gate = worker.shared.gate.lock().unwrap();
        assert!(!gate.confirm(receipt(q, 2), when));
        assert!(gate.confirm(receipt(retried, 1), when));
        drop(gate);
        let success = Status::Applied(receipt(retried, 1));
        assert_eq!(c.status_at(scope, when), success);
        assert_eq!(readback_at(scope, when), success);
        c.sync_foreground_with(None, when, |_, _, _, _| panic!("spawned with no foreground"));
        assert_eq!(c.status_at(scope, when), Status::NoManagedForeground);
        assert_eq!(readback_at(scope, when), Status::NoManagedForeground);
        assert!(c.failure.is_none());
    }

    #[test]
    fn w29_scale_failed_lease_reattach_keeps_failure_and_only_new_ticket_can_succeed() {
        assert_failed_lease_reattach(FailureKind::Rejected);
    }

    #[test]
    fn w52_no_ack_scale_feedback_matches_during_cooldown_and_only_recovers_on_new_receipt() {
        assert_failed_lease_reattach(FailureKind::TimedOut);
        assert_failed_lease_reattach(FailureKind::Unconfirmed);
    }

    #[test]
    fn w23_v2_limit_gates_scale_and_requires_same_ticket_refreshed_target() {
        let now = Instant::now();
        let mut gate = Gate::default();
        assert!(gate.ready(target()));
        let cap = ManagedResolutionLimit { width: 480, height: 360, allow_internal: false };
        let q = gate.begin_limit(5, cap, now).unwrap();
        assert_eq!(q.ticket.seq, 1);
        assert_eq!(gate.begin(5, Mode::Fit, now), Err(Blocked::Busy));
        let next = Target { source: (480,360), ..target() };
        let r = LimitResult { ticket: q.ticket, status: 0, width: 480, height: 360, commit: 12 };
        assert!(!gate.confirm_limit(r, None, now));
        assert!(!gate.confirm_limit(LimitResult { width: 481, ..r }, Some(next), now));
        assert!(!gate.confirm_limit(r, Some(Target { output: 9, ..next }), now));
        assert!(!gate.confirm_limit(r, Some(next), q.deadline));
        assert!(gate.confirm_limit(r, Some(next), now));
        assert_eq!(gate.target, Some(next));
        assert!(gate.begin_limit(5, cap, now).is_err());
        let scale = gate.begin(5, Mode::Fit, now).unwrap();
        assert_eq!(scale.ticket.seq, 2);
        let ok = Receipt { source: Rect { x:0,y:0,width:480,height:360 },
            destination: Rect { x:160,y:0,width:960,height:720 }, ..receipt(scale,13) };
        assert!(!gate.confirm(Receipt { commit:12, ..ok }, now));
        assert!(gate.confirm(ok, now));

        let mut refused = Gate::default();
        assert!(refused.ready(target()));
        let q = refused.begin_limit(8, cap, now).unwrap();
        let no = LimitResult { ticket:q.ticket, status:1, width:0, height:0, commit:0 };
        assert!(!refused.confirm_limit(LimitResult { width: 1, ..no }, None, now));
        assert!(refused.confirm_limit(no, None, now));
        assert_eq!(refused.target, Some(target()));
        assert_eq!(refused.begin(8, Mode::Fit, now).unwrap().ticket.seq, 2);
    }

    #[test]
    fn w47_native_root_waits_for_the_resized_buffer_and_uses_current_aspect() {
        let now = Instant::now();
        let scope = Scope::new(1, 2, 3, 4).unwrap();
        let original = target();
        let root = NativeForegroundProof::new(scope, 5, original, 71, 123).unwrap();
        let mut gate = Gate::default();
        assert!(gate.seal_ready(root, original));
        let cap = ManagedResolutionLimit { width: 640, height: 360, allow_internal: false };
        let limit = gate.begin_limit(5, cap, now).unwrap();

        assert!(gate.native_root(scope, 5, now).is_none());
        let next = Target { source: (640, 360), ..original };
        let applied = LimitResult {
            ticket: limit.ticket, status: 0, width: 640, height: 360, commit: 12,
        };
        assert!(!gate.confirm_limit(applied, Some(Target { epoch: 24, ..next }), now));
        assert!(gate.native_root(scope, 5, now).is_none());
        assert!(gate.confirm_limit(applied, Some(next), now));
        assert!(gate.native_root(scope, 5, now) == Some(root));

        let full = Rect { x: 0, y: 0, width: 640, height: 360 };
        let output = Rect { width: 1280, height: 720, ..full };
        for (mode, destination, commit) in [
            (Mode::Fit, output, 13),
            (Mode::Integer, output, 14),
            (Mode::Auto, Rect { x: 320, y: 180, ..full }, 15),
        ] {
            let q = gate.begin(5, mode, now).unwrap();
            assert!(!gate.confirm(receipt(q, commit), now));
            assert!(gate.confirm(Receipt { source: full, destination, ..receipt(q, commit) }, now));
        }
    }

    #[test]
    fn no_root_authority_or_old_connection_negative() {
        let c = Controller::default();
        let s = Scope::new(1,2,3,4).unwrap();
        assert_eq!(c.status(s),Status::NoManagedForeground);
        assert_eq!(Scope::new(0,2,3,4),None);
        let shared = Shared::new(Instant::now(), None);
        shared.retire();
        shared.touch(Instant::now());
        assert!(!shared.available());
    }

    #[test]
    fn w53_m28w_aspect_4_3_16_10_non_divisible_integer_and_inverse_touch_restore() {
        // Mirror the exact Sway accepts()/odin_scaling_layout_to_surface() and
        // odin_scaling_surface_to_layout() affine contracts against committed receipts.
        let layout_to_surface = |r: Receipt, lx: f64, ly: f64| -> Option<(f64, f64)> {
            let rx = lx - f64::from(r.destination.x);
            let ry = ly - f64::from(r.destination.y);
            if rx < 0.0 || ry < 0.0
                || rx >= f64::from(r.destination.width)
                || ry >= f64::from(r.destination.height)
            {
                return None;
            }
            Some((
                f64::from(r.source.x) + rx * f64::from(r.source.width) / f64::from(r.destination.width),
                f64::from(r.source.y) + ry * f64::from(r.source.height) / f64::from(r.destination.height),
            ))
        };
        let surface_to_layout = |r: Receipt, sx: f64, sy: f64| -> (f64, f64) {
            (
                f64::from(r.destination.x) + (sx - f64::from(r.source.x)) * f64::from(r.destination.width) / f64::from(r.source.width),
                f64::from(r.destination.y) + (sy - f64::from(r.source.y)) * f64::from(r.destination.height) / f64::from(r.source.height),
            )
        };
        let check_inverse = |r: Receipt, (tw, th): (u32, u32)| {
            let d = r.destination;
            let s = r.source;
            if d.x > 0 {
                assert!(layout_to_surface(r, f64::from(d.x) - 0.5, f64::from(d.y) + 1.0).is_none());
            }
            if (d.x as u32) + d.width < tw {
                assert!(layout_to_surface(r, f64::from(d.x) + f64::from(d.width), f64::from(d.y) + 1.0).is_none());
            }
            if d.y > 0 {
                assert!(layout_to_surface(r, f64::from(d.x) + 1.0, f64::from(d.y) - 0.5).is_none());
            }
            if (d.y as u32) + d.height < th {
                assert!(layout_to_surface(r, f64::from(d.x) + 1.0, f64::from(d.y) + f64::from(d.height)).is_none());
            }
            for (fx, fy) in [(0.0, 0.0), (0.5, 0.5), (0.25, 0.75), (0.999, 0.999)] {
                let lx = f64::from(d.x) + fx * f64::from(d.width);
                let ly = f64::from(d.y) + fy * f64::from(d.height);
                let (sx, sy) = layout_to_surface(r, lx, ly).expect("interior touch hits video rect");
                assert!(sx >= f64::from(s.x) && sx < f64::from(s.x) + f64::from(s.width));
                assert!(sy >= f64::from(s.y) && sy < f64::from(s.y) + f64::from(s.height));
                let (back_x, back_y) = surface_to_layout(r, sx, sy);
                assert!((back_x - lx).abs() < 1e-9 && (back_y - ly).abs() < 1e-9);
            }
        };

        let now = Instant::now();
        let odin = (1920, 1080);
        // (source, integer_dst, fit_dst, fill_src)
        let cases: &[((u32, u32), Option<Rect>, Rect, Rect)] = &[
            // 4:3
            ((640, 480),
                Some(Rect { x: 320, y: 60, width: 1280, height: 960 }),
                Rect { x: 240, y: 0, width: 1440, height: 1080 },
                Rect { x: 0, y: 60, width: 640, height: 360 }),
            ((800, 600),
                Some(Rect { x: 560, y: 240, width: 800, height: 600 }),
                Rect { x: 240, y: 0, width: 1440, height: 1080 },
                Rect { x: 0, y: 75, width: 800, height: 450 }),
            ((1024, 768),
                Some(Rect { x: 448, y: 156, width: 1024, height: 768 }),
                Rect { x: 240, y: 0, width: 1440, height: 1080 },
                Rect { x: 0, y: 96, width: 1024, height: 576 }),
            // 16:10 (including >1080 height where integer scaling must reject)
            ((1280, 800),
                Some(Rect { x: 320, y: 140, width: 1280, height: 800 }),
                Rect { x: 96, y: 0, width: 1728, height: 1080 },
                Rect { x: 0, y: 40, width: 1280, height: 720 }),
            ((1440, 900),
                Some(Rect { x: 240, y: 90, width: 1440, height: 900 }),
                Rect { x: 96, y: 0, width: 1728, height: 1080 },
                Rect { x: 0, y: 45, width: 1440, height: 810 }),
            ((1920, 1200),
                None,
                Rect { x: 96, y: 0, width: 1728, height: 1080 },
                Rect { x: 0, y: 60, width: 1920, height: 1080 }),
            // Non-divisible (1.5x, width-limited floor rounding, height-limited, ultrawide)
            ((1280, 720),
                Some(Rect { x: 320, y: 180, width: 1280, height: 720 }),
                Rect { x: 0, y: 0, width: 1920, height: 1080 },
                Rect { x: 0, y: 0, width: 1280, height: 720 }),
            ((1366, 768),
                Some(Rect { x: 277, y: 156, width: 1366, height: 768 }),
                Rect { x: 0, y: 0, width: 1920, height: 1079 },
                Rect { x: 0, y: 0, width: 1365, height: 768 }),
            ((854, 480),
                Some(Rect { x: 106, y: 60, width: 1708, height: 960 }),
                Rect { x: 0, y: 0, width: 1920, height: 1079 },
                Rect { x: 0, y: 0, width: 853, height: 480 }),
            ((1000, 700),
                Some(Rect { x: 460, y: 190, width: 1000, height: 700 }),
                Rect { x: 189, y: 0, width: 1542, height: 1080 },
                Rect { x: 0, y: 69, width: 1000, height: 562 }),
            ((2560, 1080),
                None,
                Rect { x: 0, y: 135, width: 1920, height: 810 },
                Rect { x: 320, y: 0, width: 1920, height: 1080 }),
        ];

        for (idx, &(src_size @ (sw, sh), int_dst, fit_dst, fill_src)) in cases.iter().enumerate() {
            let t = Target { epoch: 40 + idx as u32, output: 11, source: src_size, destination: odin };
            let full_src = Rect { x: 0, y: 0, width: sw, height: sh };
            let full_dst = Rect { x: 0, y: 0, width: odin.0, height: odin.1 };
            let mut gate = Gate::default();
            assert!(gate.ready(t));
            let mut commit = 0u32;

            let q_int = gate.begin(7, Mode::Integer, now).unwrap();
            if let Some(dst) = int_dst {
                commit += 1;
                let r = Receipt { ticket: q_int.ticket, mode: Mode::Integer, filter: None,
                    source: full_src, destination: dst, commit };
                assert!(!gate.confirm(Receipt { destination: Rect { x: dst.x + 1, ..dst }, ..r }, now));
                assert!(gate.confirm(r, now));
                check_inverse(r, odin);
            } else {
                let bad = Receipt { ticket: q_int.ticket, mode: Mode::Integer, filter: None,
                    source: full_src, destination: full_dst, commit: commit + 1 };
                assert!(!gate.confirm(bad, now));
                assert!(gate.failed(q_int, FailureKind::Rejected));
            }

            for (mode, src, dst) in [
                (Mode::Fit, full_src, fit_dst),
                (Mode::Stretch, full_src, full_dst),
                (Mode::Fill, fill_src, full_dst),
            ] {
                let q = gate.begin(7, mode, now).unwrap();
                commit += 1;
                let r = Receipt { ticket: q.ticket, mode, filter: None, source: src, destination: dst, commit };
                // Non-divisible rounding must match provider floor arithmetic exactly.
                if mode == Mode::Fit && dst.height < odin.1 {
                    let over = Receipt { destination: Rect { height: dst.height + 1, ..dst }, ..r };
                    assert!(!gate.confirm(over, now));
                }
                if mode == Mode::Fill && src.width < sw {
                    let over = Receipt { source: Rect { width: src.width + 1, ..src }, ..r };
                    assert!(!gate.confirm(over, now));
                }
                assert!(gate.confirm(r, now));
                check_inverse(r, odin);
            }

            // Auto restores native 1:1 surface mapping and rejects stale scaled rects.
            let q_auto = gate.begin(7, Mode::Auto, now).unwrap();
            commit += 1;
            let stale_scaled = Receipt { ticket: q_auto.ticket, mode: Mode::Auto, filter: None,
                source: full_src, destination: fit_dst, commit };
            if fit_dst.width != sw || fit_dst.height != sh {
                assert!(!gate.confirm(stale_scaled, now));
            }
            let rw = sw.min(odin.0);
            let rh = sh.min(odin.1);
            let restored = Receipt {
                ticket: q_auto.ticket,
                mode: Mode::Auto,
                filter: None,
                source: Rect { x: 0, y: 0, width: rw, height: rh },
                destination: Rect { x: ((odin.0 - rw) / 2) as i32, y: ((odin.1 - rh) / 2) as i32, width: rw, height: rh },
                commit,
            };
            assert!(gate.confirm(restored, now));
            let (sx, sy) = layout_to_surface(
                restored,
                f64::from(restored.destination.x) + 12.5,
                f64::from(restored.destination.y) + 7.25,
            ).unwrap();
            assert!((sx - 12.5).abs() < 1e-9 && (sy - 7.25).abs() < 1e-9);
        }
    }


    #[test]
    fn w53_m46d_odd_fit_fill_receipts_reject_stale_layout_after_rotation() {
        // Logical receipts only: the Sway presentation/input cutover belongs
        // to the provider, not this Rust gate. These dimensions need not be
        // integral multiples of the physical output's fractional scale.
        let now = Instant::now();
        let scope = Scope::new(1, 2, 3, 4).unwrap();
        let landscape = Target { epoch: 23, output: 7, source: (641, 479), destination: (1353, 761) };
        let source = Rect { x: 0, y: 0, width: 641, height: 479 };
        let landscape_output = Rect { x: 0, y: 0, width: 1353, height: 761 };
        let landscape_fit = Rect { x: 167, y: 0, width: 1018, height: 761 };
        let landscape_fill = Rect { x: 0, y: 59, width: 641, height: 360 };
        let mut gate = Gate::default();
        assert!(gate.seal_ready(NativeForegroundProof::new(scope, 4, landscape, 71, 123).unwrap(),
            landscape));
        let fit = gate.begin(4, Mode::Fit, now).unwrap();
        let fit_result = Receipt { ticket: fit.ticket, mode: fit.mode, filter: None,
            source, destination: landscape_fit, commit: 31 };
        assert!(!gate.confirm(Receipt {
            destination: Rect { x: 168, ..landscape_fit }, ..fit_result
        }, now), "odd spare pixel belongs to the trailing bar");
        assert!(gate.confirm(fit_result, now));
        let fill = gate.begin(4, Mode::Fill, now).unwrap();
        let fill_result = Receipt { ticket: fill.ticket, mode: fill.mode, source: landscape_fill,
            destination: landscape_output, commit: 32, ..fit_result };
        assert!(!gate.confirm(fit_result, now), "late Fit commit cannot settle Fill");
        assert!(!gate.confirm(Receipt { source, destination: landscape_fit, ..fill_result }, now),
            "current ticket cannot launder stale geometry");
        assert!(!gate.confirm(Receipt { commit: 31, ..fill_result }, now));
        assert!(gate.confirm(fill_result, now));
        let fit = gate.begin(4, Mode::Fit, now).unwrap();
        assert!(!gate.confirm(fill_result, now));
        let fit_result = Receipt { ticket: fit.ticket, commit: 33, ..fit_result };
        assert!(gate.confirm(fit_result, now));

        let portrait = Target { epoch: 24, output: 8, destination: (761, 1353), ..landscape };
        let mut rotated = Gate::default();
        assert!(rotated.seal_ready(NativeForegroundProof::new(scope, 5, portrait, 71, 123).unwrap(),
            portrait));
        let q = rotated.begin(5, Mode::Fill, now).unwrap();
        let portrait_result = Receipt { ticket: q.ticket, mode: q.mode, filter: None,
            source: Rect { x: 186, y: 0, width: 269, height: 479 },
            destination: Rect { x: 0, y: 0, width: 761, height: 1353 }, commit: 34 };
        assert!(!rotated.confirm(Receipt { commit: 34, ..fill_result }, now));
        assert!(!rotated.confirm(Receipt { ticket: Ticket {
            output_generation: 7, ..q.ticket
        }, ..portrait_result }, now), "old output cannot retarget exact new rectangles");
        assert!(!rotated.confirm(Receipt {
            destination: Rect { width: 761, height: 1352, ..portrait_result.destination },
            ..portrait_result
        }, now), "a one-logical-pixel short destination is not Fill");
        assert!(rotated.confirm(portrait_result, now));
        let read = rotated.ready_ticket(5).unwrap();
        assert_eq!(rotated.applied_for(read), Some(portrait_result));
        assert!(gate.applied_for(read).is_none(), "old layout must not publish under new proof");
    }

    #[test]
    fn w53_m48y_extreme_aspects_keep_positive_fits_and_refuse_zero_axis_receipts() {
        let now = Instant::now();
        let rect = |x, y, width, height| Rect { x, y, width, height };
        for transposed in [false, true] {
            let dimensions = |w, h| if transposed { (h, w) } else { (w, h) };
            let orient = |r: Rect| if transposed {
                rect(r.y, r.x, r.height, r.width)
            } else { r };

            // Exact lower boundary at one rendered pixel. Centering must put
            // any indivisible trailing remainder after the visible rectangle.
            let t = Target { epoch: 23, output: 7,
                source: dimensions(32767, 3), destination: dimensions(10923, 5) };
            let mut g = Gate::default();
            assert!(g.ready(t));
            let fit = g.begin(5, Mode::Fit, now).unwrap();
            let r = Receipt { ticket: fit.ticket, mode: fit.mode, filter: None,
                source: orient(rect(0, 0, 32767, 3)), destination: orient(rect(0, 2, 10923, 1)),
                commit: 1 };
            assert!(r.source.within(t.source) && r.destination.within(t.destination));
            assert!(!g.confirm(Receipt { destination: orient(rect(0, 2, 10923, 0)), ..r }, now));
            assert!(!g.confirm(Receipt { destination: orient(rect(0, 2, 10923, 2)), ..r }, now));
            assert!(g.confirm(r, now));

            // Flooring can produce zero in one axis. The provider rejects in
            // that case; a one-pixel clamp is not a valid substitute receipt.
            for (mode, size, viewport, raw_src, raw_dst, clamped_src, clamped_dst) in [
                (Mode::Fit, dimensions(32768, 1), dimensions(32767, 3),
                    rect(0, 0, 32768, 1), rect(0, 1, 32767, 0),
                    rect(0, 0, 32768, 1), rect(0, 1, 32767, 1)),
                (Mode::Fill, dimensions(32767, 1), dimensions(1, 32768),
                    rect(16383, 0, 0, 1), rect(0, 0, 1, 32768),
                    rect(16383, 0, 1, 1), rect(0, 0, 1, 32768)),
            ] {
                let mut g = Gate::default();
                assert!(g.ready(Target { epoch: 24, output: 8, source: size, destination: viewport }));
                let q = g.begin(5, mode, now).unwrap();
                let raw = Receipt { ticket: q.ticket, mode, filter: None,
                    source: orient(raw_src), destination: orient(raw_dst), commit: 1 };
                assert!(!g.confirm(raw, now));
                assert!(orient(clamped_src).within(size) && orient(clamped_dst).within(viewport));
                assert!(!g.confirm(Receipt { source: orient(clamped_src),
                    destination: orient(clamped_dst), ..raw }, now));
                assert_eq!(g.pending, Some(q));
                assert!(g.applied.is_none());
                let rejected = Receipt { source: rect(0, 0, 0, 0), destination: rect(0, 0, 0, 0),
                    commit: 0, ..raw };
                assert!(valid_rejection(q, rejected, 1, now));
                assert!(g.failed(q, FailureKind::Rejected));
                assert_eq!(g.failure.unwrap().kind, FailureKind::Rejected);
            }
        }
    }

    #[test]
    fn w53_m48y_odd_centered_integer_fit_switch_rejects_stale_and_outside_rects() {
        let now = Instant::now();
        let scope = Scope::new(1, 2, 3, 4).unwrap();
        let rect = |x, y, width, height| Rect { x, y, width, height };
        for transposed in [false, true] {
            let dimensions = |w, h| if transposed { (h, w) } else { (w, h) };
            let orient = |r: Rect| if transposed {
                rect(r.y, r.x, r.height, r.width)
            } else { r };
            let t = Target { epoch: 23, output: 7,
                source: dimensions(7, 3), destination: dimensions(24, 11) };
            let mut g = Gate::default();
            assert!(g.seal_ready(NativeForegroundProof::new(scope, 5, t, 71, 123).unwrap(), t));
            let int = g.begin(5, Mode::Integer, now).unwrap();
            let i = Receipt { ticket: int.ticket, mode: int.mode, filter: None,
                source: orient(rect(0, 0, 7, 3)), destination: orient(rect(1, 1, 21, 9)),
                commit: 1 };
            assert!(!g.confirm(Receipt { destination: orient(rect(2, 1, 21, 9)), ..i }, now));
            assert!(g.confirm(i, now));
            assert_eq!(g.applied_for(g.ready_ticket(5).unwrap()), Some(i));

            let fit = g.begin(5, Mode::Fit, now).unwrap();
            let f = Receipt { ticket: fit.ticket, mode: fit.mode, destination: orient(rect(0, 0, 24, 10)),
                commit: 2, ..i };
            assert!(g.ready_ticket(5).is_none());
            assert!(!g.confirm(i, now), "late Integer cannot settle Fit");
            assert!(!g.confirm(Receipt { destination: i.destination, ..f }, now));
            assert!(!g.confirm(Receipt { destination: orient(rect(0, 1, 24, 10)), ..f }, now));
            assert!(!g.confirm(Receipt { destination: orient(rect(1, 0, 24, 10)), ..f }, now));
            assert!(g.confirm(f, now));
            assert_eq!(g.applied_for(g.ready_ticket(5).unwrap()), Some(f));

            let int = g.begin(5, Mode::Integer, now).unwrap();
            assert!(!g.confirm(f, now), "late Fit cannot restore Integer");
            let i = Receipt { ticket: int.ticket, commit: 3, ..i };
            assert!(!g.confirm(Receipt { destination: f.destination, ..i }, now));
            assert!(g.confirm(i, now));
            assert_eq!(g.applied_for(g.ready_ticket(5).unwrap()), Some(i));

            // An actual one-pixel-outside rectangle and arithmetic wrap are
            // both invalid even if a stale caller supplied an absurd origin.
            assert!(!orient(rect(3, 0, 22, 1)).within(t.destination));
            assert!(!orient(rect(i32::MAX, 0, u32::MAX, 1)).within(t.destination));
        }
    }

    #[test]
    fn w53_m28w_per_game_limit_bounds_internal_rejection_and_no_960_half_screen() {
        let now = Instant::now();
        let scope = Scope::new(1, 2, 3, 4).unwrap();
        let native = Target { epoch: 31, output: 9, source: (1920, 1080), destination: (1920, 1080) };

        // Out-of-bounds or zero resolution limits must fail admission without advancing seq.
        let mut gate = Gate::default();
        assert!(gate.ready(native));
        for bad in [
            ManagedResolutionLimit { width: 0, height: 720, allow_internal: true },
            ManagedResolutionLimit { width: 1280, height: 0, allow_internal: true },
            ManagedResolutionLimit { width: 0, height: 0, allow_internal: false },
            ManagedResolutionLimit { width: MAX_LOGICAL_EXTENT + 1, height: 720, allow_internal: true },
            ManagedResolutionLimit { width: 1280, height: MAX_LOGICAL_EXTENT + 1, allow_internal: true },
        ] {
            assert_eq!(gate.begin_limit(5, bad, now), Err(Blocked::NoCurrentProof));
            assert_eq!(gate.seq, 0);
            assert!(gate.limit_pending.is_none());
            let synthetic = LimitCommand {
                ticket: Ticket { connection_generation: 5, output_generation: 9, resource_generation: 31, seq: 1 },
                limit: bad,
                deadline: now + REQUEST_TTL,
            };
            let result = LimitResult { ticket: synthetic.ticket, status: 0, width: 1280, height: 720, commit: 1 };
            assert!(!valid_limit_result(synthetic, native, Some(Target { source: (1280, 720), ..native }), result, 0, now));
        }

        // Built-in panel rejection (allow_internal=false) preserves native 1920x1080 output
        // and keeps subsequent scaling available on the same lease.
        let internal_blocked = ManagedResolutionLimit { width: 1280, height: 800, allow_internal: false };
        let root = NativeForegroundProof::new(scope, 5, native, 71, 123).unwrap();
        let mut internal_gate = Gate::default();
        assert!(internal_gate.seal_ready(root, native));
        let q = internal_gate.begin_limit(5, internal_blocked, now).unwrap();
        assert!(internal_gate.native_root(scope, 5, now).is_none());
        let refused = LimitResult { ticket: q.ticket, status: 1, width: 0, height: 0, commit: 0 };
        assert!(!internal_gate.confirm_limit(refused, Some(Target { source: (1280, 800), ..native }), now));
        assert!(internal_gate.confirm_limit(refused, None, now));
        assert_eq!(internal_gate.target, Some(native));
        assert_eq!(internal_gate.native_root(scope, 5, now), Some(root));
        assert_eq!(internal_gate.begin(5, Mode::Auto, now).unwrap().ticket.seq, 2);

        // Per-game independent resolution (16:10 1280x800 and non-divisible 1366x768) must keep
        // native 1920x1080 destination and reject 960x1080 half-screen refresh or mode receipts.
        for (cap_w, cap_h, fit_dst) in [
            (1280, 800, Rect { x: 96, y: 0, width: 1728, height: 1080 }),
            (1366, 768, Rect { x: 0, y: 0, width: 1920, height: 1079 }),
        ] {
            let mut g = Gate::default();
            assert!(g.seal_ready(root, native));
            let cap = ManagedResolutionLimit { width: cap_w, height: cap_h, allow_internal: true };
            let lq = g.begin_limit(5, cap, now).unwrap();
            let lr = LimitResult { ticket: lq.ticket, status: 0, width: cap_w, height: cap_h, commit: 10 };
            let half_dst = Target { source: (cap_w, cap_h), destination: (960, 1080), ..native };
            let shrunk_dst = Target { source: (cap_w, cap_h), destination: (cap_w, cap_h), ..native };
            let good_refresh = Target { source: (cap_w, cap_h), ..native };
            assert!(!g.confirm_limit(lr, Some(half_dst), now));
            assert!(!g.confirm_limit(lr, Some(shrunk_dst), now));
            assert!(g.confirm_limit(lr, Some(good_refresh), now));
            assert_eq!(g.target, Some(good_refresh));

            let full_src = Rect { x: 0, y: 0, width: cap_w, height: cap_h };
            let sq = g.begin(5, Mode::Fit, now).unwrap();
            for half_x in [0, 960] {
                let half_receipt = Receipt {
                    ticket: sq.ticket, mode: Mode::Fit, filter: None, source: full_src,
                    destination: Rect { x: half_x, y: 0, width: 960, height: 1080 }, commit: 11,
                };
                assert!(!g.confirm(half_receipt, now));
            }
            let good_fit = Receipt {
                ticket: sq.ticket, mode: Mode::Fit, filter: None,
                source: full_src, destination: fit_dst, commit: 11,
            };
            assert!(g.confirm(good_fit, now));

            let aq = g.begin(5, Mode::Auto, now).unwrap();
            // Auto rejects any scaled-down 960x1080 half-screen destination mismatch.
            assert!(!g.confirm(Receipt {
                ticket: aq.ticket, mode: Mode::Auto, filter: None, source: full_src,
                destination: Rect { x: 960, y: 0, width: 960, height: 1080 }, commit: 12,
            }, now));
            assert!(g.confirm(Receipt {
                ticket: aq.ticket, mode: Mode::Auto, filter: None, source: full_src,
                destination: Rect { x: ((1920 - cap_w) / 2) as i32, y: ((1080 - cap_h) / 2) as i32, width: cap_w, height: cap_h },
                commit: 12,
            }, now));
        }

        // Controller cancel/restore after a rejected Integer mode cannot falsely return AlreadyApplied
        // and cleanly restores Auto before revoke clears readback.
        let oversized = Target { epoch: 32, output: 9, source: (1920, 1200), destination: (1920, 1080) };
        let (worker, commands) = synthetic_worker(scope, 8, oversized, now);
        let mut c = Controller { scope: Some(scope), worker: Some(worker), generation: 8, ..Default::default() };
        c.expose_readback();
        let owner = foreground_readback(scope, now).unwrap();
        let sent_fit = c.request_selection(scope, Mode::Fit, None, false, now, Some(owner)).unwrap();
        let q_fit = commands.try_recv().unwrap();
        assert_eq!(sent_fit, Submission::Sent(q_fit.ticket));
        let fit_receipt = Receipt {
            ticket: q_fit.ticket, mode: Mode::Fit, filter: None,
            source: Rect { x: 0, y: 0, width: 1920, height: 1200 },
            destination: Rect { x: 96, y: 0, width: 1728, height: 1080 }, commit: 1,
        };
        assert!(c.worker.as_ref().unwrap().shared.gate.lock().unwrap().confirm(fit_receipt, now));

        let sent_int = c.request_selection(scope, Mode::Integer, None, true, now, Some(owner)).unwrap();
        let q_int = commands.try_recv().unwrap();
        assert_eq!(sent_int, Submission::Sent(q_int.ticket));
        assert!(c.worker.as_ref().unwrap().shared.gate.lock().unwrap().failed(q_int, FailureKind::Rejected));
        assert!(matches!(readback_at(scope, now), Status::Failed { failure, retry_ready: Some(_) } if failure.mode == Mode::Integer));

        // Returning to Fit after a failure still submits a fresh request rather than stale AlreadyApplied.
        let retry_fit = c.request_selection(scope, Mode::Fit, None, false, now, Some(owner)).unwrap();
        let q_fit2 = commands.try_recv().unwrap();
        assert_eq!(retry_fit, Submission::Sent(q_fit2.ticket));
        assert!(c.worker.as_ref().unwrap().shared.gate.lock().unwrap().confirm(
            Receipt { ticket: q_fit2.ticket, commit: 2, ..fit_receipt }, now));

        let sent_auto = c.request_selection(scope, Mode::Auto, None, true, now, Some(owner)).unwrap();
        let q_auto = commands.try_recv().unwrap();
        assert_eq!(sent_auto, Submission::Sent(q_auto.ticket));
        let auto_receipt = Receipt {
            ticket: q_auto.ticket, mode: Mode::Auto, filter: None,
            source: Rect { x: 0, y: 0, width: 1920, height: 1080 },
            destination: Rect { x: 0, y: 0, width: 1920, height: 1080 }, commit: 3,
        };
        assert!(c.worker.as_ref().unwrap().shared.gate.lock().unwrap().confirm(auto_receipt, now));
        assert_eq!(readback_at(scope, now), Status::Applied(auto_receipt));
        c.revoke();
        assert_eq!(readback_at(scope, now), Status::NoManagedForeground);
    }
}
