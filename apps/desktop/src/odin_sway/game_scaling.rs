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
use client::perf_profile::ScalingFilter;
use protocol::aurora_game_sampling_v1::{AuroraGameSamplingV1 as Sampler, Event as SamplerEvent,
    Request as SamplerRequest};

const ROOT_TTL: Duration = crate::overlay::MANAGED_RENDER_ROOT_TTL;
const REQUEST_TTL: Duration = Duration::from_millis(500);
const SETUP_TTL: Duration = Duration::from_secs(1);
const RETRY: Duration = Duration::from_secs(1);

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Submission { Sent(Ticket), AlreadyApplied(Receipt) }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Blocked { NotCurrent, NoCurrentProof, Busy, TransportFailed }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Target { epoch:u32, output:u32, source:(u32,u32), destination:(u32,u32) }

// Opaque exact native root proof. Process identity is solely for the
// authenticated render transport, not UI, logging or an estimated FPS.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct NativeForegroundProof {
    scope: Scope,
    pub(crate) connection_generation: u64,
    pub(crate) output_generation: u32,
    pub(crate) resource_generation: u32,
    pub(crate) peer_pid: u32,
    pub(crate) peer_start_ticks: u64,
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
        self.epoch != 0 && self.output != 0 && self.source.0 != 0 && self.source.1 != 0
            && self.destination.0 != 0 && self.destination.1 != 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Command { ticket:Ticket, mode:Mode, deadline:Instant }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LimitCommand { ticket: Ticket, limit: ManagedResolutionLimit, deadline: Instant }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LimitResult { ticket: Ticket, status: u32, width: u32, height: u32, commit: u32 }

// The refresh is a new logical source from the same server object/output.
// The receipt's dimensions describe the actual transformed committed buffer.
fn valid_limit_result(request: LimitCommand, original: Target, refresh: Option<Target>,
    result: LimitResult, last_commit: u32, now: Instant) -> bool
{
    if request.ticket != result.ticket || now >= request.deadline { return false; }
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

    fn begin(&mut self, generation:u64, mode:Mode, now:Instant) -> Result<Command, Blocked> {
        let target = self.target.ok_or(Blocked::NoCurrentProof)?;
        if self.pending.is_some() || self.limit_pending.is_some() { return Err(Blocked::Busy); }
        self.seq = self.seq.checked_add(1).ok_or(Blocked::TransportFailed)?;
        let ticket = Ticket { connection_generation:generation, output_generation:target.output,
            resource_generation:target.epoch, seq:self.seq };
        let command = Command { ticket, mode, deadline:now.checked_add(REQUEST_TTL).ok_or(Blocked::TransportFailed)? };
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
    status == 1 && receipt.ticket == request.ticket && receipt.mode == request.mode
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
    // Match the compositor's admitted logical extent, not physical pixel ratio.
    if [sw, sh, tw, th].into_iter().any(|d| d > 32_768) { return false; }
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
fn valid_receipt(request:Command, target:Target, last_commit:u32, receipt:Receipt, now:Instant) -> bool {
    receipt.ticket == request.ticket && receipt.mode == request.mode && now < request.deadline
        && request.ticket.seq != 0 && request.ticket.resource_generation == target.epoch
        && request.ticket.output_generation == target.output
        && receipt.commit > last_commit && matches_geometry(target, receipt)
}

// One optional sampler per authenticated scaling connection. Geometry, cap and
// sampling sequence spaces are independent. Neither QAM selections nor launch
// variables can fill evidence. A->B->A is a fresh request even before a flush.
#[derive(Default)]
struct SamplerLane {
    wanted: u32,
    seq: u32,
    selected_at: Option<Instant>,
    evidence: Option<(u32, Instant)>,
    last_frame: u32,
}

impl SamplerLane {
    fn select(&mut self, value: u32, now: Instant) {
        let expired = self.selected_at.is_some_and(|t| now.saturating_duration_since(t) >= ROOT_TTL);
        if value != self.wanted || (value != 0 && expired) {
            self.evidence = None;
            if let Some(next) = self.seq.checked_add(1) {
                self.seq = next;
                self.wanted = value;
            } else {
                // The worker drops the sampler connection, never reuses a serial.
                self.wanted = 0;
            }
        }
        self.selected_at = (value != 0).then_some(now);
    }
    fn outgoing(&mut self, now: Instant) -> (u32, u32) {
        if self.selected_at.is_some_and(|t| now.saturating_duration_since(t) >= ROOT_TTL) {
            self.select(0, now);
        }
        (self.seq, self.wanted)
    }
    fn frame(&mut self, seq: u32, filter: u32, observed: u32, commit: u32, now: Instant) {
        if (seq, filter) != self.outgoing(now) || seq == 0 || !(1..=2).contains(&filter) { return; }
        if observed > 1 || commit == 0 || commit <= self.last_frame { self.evidence = None; return; }
        self.last_frame = commit;
        self.evidence = (observed == 1).then_some((commit, now));
    }
    fn read(&self, wanted: u32, now: Instant) -> Option<(u32, u32)> {
        if wanted == 0 || wanted != self.wanted ||
            !self.selected_at.is_some_and(|at| now.saturating_duration_since(at) < ROOT_TTL) { return None; }
        let (commit, at) = self.evidence?;
        (now.saturating_duration_since(at) < ROOT_TTL).then_some((self.seq, commit))
    }
}

struct Shared {
    live:AtomicBool, last_root:Mutex<Instant>, gate:Mutex<Gate>,
    resolution: Mutex<Option<ManagedResolutionObserver>>,
    sampler: Mutex<SamplerLane>,
}

impl Shared {
    fn new(now:Instant) -> Self {
        Self { live:AtomicBool::new(true), last_root:Mutex::new(now), gate:Mutex::default(), resolution: Mutex::new(None), sampler: Mutex::default() }
    }

    fn available(&self) -> bool { self.available_at(Instant::now()) }

    fn available_at(&self, now: Instant) -> bool {
        if !self.live.load(Acquire) { return false; }
        let recent = self.last_root.lock().ok()
            .is_some_and(|at| now.saturating_duration_since(*at) < ROOT_TTL);
        recent && self.live.load(Acquire)
    }

    fn scale_status(&self, generation: u64, previous_failure: Option<Failure>, now: Instant) -> Status {
        let failed = |failure| Status::Failed { failure, retry_ready: None };
        let unavailable = |failure: Option<Failure>| {
            failure.or(previous_failure).map_or(Status::ProviderUnavailable, failed)
        };
        let Ok(gate) = self.gate.try_lock() else {
            // Checking preserves the last host UI state; never return it for
            // a dead/expired lease just because the wire still owns the gate.
            return if self.available_at(now) { Status::Checking } else { unavailable(None) };
        };
        if !self.available_at(now) { return unavailable(gate.retiring_failure()); }
        if let Some(p) = gate.pending {
            // Only the wire that actually sent this command may declare a
            // response timeout. Until that disposition arrives, stay checking.
            return if now < p.deadline { Status::Pending { ticket: p.ticket, mode: p.mode } }
                else { Status::Checking };
        }
        let ready = gate.ready_ticket(generation);
        if let Some(failure) = gate.failure.or(previous_failure) {
            return Status::Failed { failure, retry_ready: ready };
        }
        if gate.limit_pending.is_some() { return Status::ResolutionPending; }
        let Some(ready) = ready else { return Status::Checking; };
        let status = gate.applied_for(ready).map_or(Status::Ready(ready), Status::Applied);
        // A revoke/transport loss can race the geometry read itself.
        if self.available_at(now) { status } else { unavailable(gate.retiring_failure()) }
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
// temporarily moved out of BigPicture. Expose a weak, exact-scope read view
// of the *existing* worker; never cache receipts, keep a worker alive, poll
// another provider, or confer control authority to the renderer.
struct ScaleReadback {
    scope: Scope,
    generation: u64,
    shared: Weak<Shared>,
}

thread_local! {
    static SCALE_READBACK: RefCell<Option<ScaleReadback>> = const { RefCell::new(None) };
}

pub(crate) fn current_readback(scope: Scope) -> Status {
    readback_at(scope, Instant::now())
}

/// QAM read-only: a recent composited frame for this exact selected filter
/// on the original current root. No round-trip, selection, or runtime write.
pub(crate) fn current_filter_readback(scope: Scope, desired: ScalingFilter) -> Option<(u32, u32)> {
    let wanted = desired.native_scene_sampler()?;
    let now = Instant::now();
    SCALE_READBACK.with(|slot| {
        let source = slot.borrow();
        let view = source.as_ref().filter(|v| v.scope == scope)?;
        let shared = view.shared.upgrade().filter(|s| s.available_at(now))?;
        let gate = shared.gate.try_lock().ok()?;
        gate.native_root(scope, view.generation, now)?;
        let r = shared.sampler.try_lock().ok()?.read(wanted, now)?;
        shared.available().then_some(r)
    })
}

fn readback_at(scope: Scope, now: Instant) -> Status {
    SCALE_READBACK.with(|slot| {
        let source = slot.borrow();
        let Some(view) = source.as_ref().filter(|view| view.scope == scope) else {
            return Status::NoManagedForeground;
        };
        view.shared.upgrade().map_or(Status::ProviderUnavailable, |shared| {
            shared.scale_status(view.generation, None, now)
        })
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
    let i = intent.scope;
    let Some(scope) = Scope::new(i.owner, login, i.app_id, i.playing_revision) else { return false };
    SCALE_READBACK.with(|slot| {
        let source = slot.borrow();
        let Some(view) = source.as_ref().filter(|v| {
            v.scope == scope && v.generation == intent.foreground_lease.0
        }) else { return false };
        let Some(shared) = view.shared.upgrade().filter(|s| s.available_at(now))
            else { return false };
        let Ok(gate) = shared.gate.lock() else { return false };
        gate.native_root(scope, view.generation, now).is_some_and(|root| {
            root.render_scope() == i && root.render_lease() == intent.foreground_lease
        }) && shared.available()
    })
}

struct Worker { shared:Arc<Shared>, send:mpsc::SyncSender<Command> }

impl Drop for Worker {
    fn drop(&mut self) { self.shared.retire(); }
}

impl Worker {
    fn expose_readback(&self, scope: Scope, generation: u64) {
        SCALE_READBACK.with(|slot| {
            *slot.borrow_mut() = Some(ScaleReadback {
                scope, generation, shared: Arc::downgrade(&self.shared),
            });
        });
    }

    fn spawn(scope:Scope, generation:u64, now:Instant) -> io::Result<Self> {
        let shared = Arc::new(Shared::new(now));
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
    failure: Option<Failure>,
}

impl Controller {
    pub(crate) fn sync_foreground(&mut self, scope:Option<Scope>, now:Instant) {
        if self.scope != scope {
            self.worker = None;
            self.scope = scope;
            self.next = None;
            self.failure = None;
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
        }
        if self.next.is_some_and(|n| n > now) { return; }
        self.next = now.checked_add(RETRY);
        let Some(generation) = self.generation.checked_add(1) else { return; };
        self.generation = generation;
        self.worker = Worker::spawn(scope, generation, now).ok();
        if let Some(worker) = &self.worker {
            worker.expose_readback(scope, generation);
        }
    }

    pub(crate) fn revoke(&mut self) { self.sync_foreground(None, Instant::now()); }

    pub(crate) fn status(&self, scope:Scope) -> Status {
        self.status_at(scope, Instant::now())
    }

    fn status_at(&self, scope: Scope, now: Instant) -> Status {
        if self.scope != Some(scope) { return Status::NoManagedForeground; }
        let Some(w) = self.worker.as_ref() else {
            return self.failure.map_or(Status::ProviderUnavailable, |failure| {
                Status::Failed { failure, retry_ready: None }
            });
        };
        w.shared.scale_status(self.generation, self.failure, now)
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

    pub(crate) fn managed_render_intent(
        &self,
        scope: Scope,
        profile: &client::perf_profile::PerformanceProfile,
    ) -> Option<crate::overlay::ManagedRenderIntent> {
        let root = self.native_foreground(scope)?;
        let intent = root.managed_render_intent(profile);
        // This is SteamGameMode's live authenticated ROOT selection, not launch
        // env evidence. Unknown/externally owned/FG paths and shader-only
        // choices withdraw only the sampler; leave geometry and HDR alone.
        let worker = self.worker.as_ref()?;
        let now = Instant::now();
        let current = self.native_foreground(scope) == Some(root);
        let wanted = intent.filter(|i| current && i.no_frame_generation && i.no_external_limiter)
            .and_then(|_| profile.scaling_filter.native_scene_sampler()).unwrap_or(0);
        if let Ok(mut lane) = worker.shared.sampler.lock() { lane.select(wanted, now); }
        current.then_some(intent).flatten()
    }

    pub(crate) fn request(&mut self, scope:Scope, mode:Mode) -> Result<Submission, Blocked> {
        self.request_at(scope, mode, Instant::now())
    }

    fn request_at(&mut self, scope: Scope, mode: Mode, now: Instant) -> Result<Submission, Blocked> {
        if self.scope != Some(scope) { return Err(Blocked::NotCurrent); }
        let w = self.worker.as_ref().filter(|w| w.shared.available_at(now)).ok_or(Blocked::NoCurrentProof)?;
        let mut gate = w.shared.gate.try_lock().map_err(|_| Blocked::Busy)?;
        if gate.pending.is_some() || gate.limit_pending.is_some() { return Err(Blocked::Busy); }
        let ready = gate.ready_ticket(self.generation).ok_or(Blocked::NoCurrentProof)?;
        if !w.shared.available_at(now) { return Err(Blocked::NoCurrentProof); }
        if gate.failure.is_none() && self.failure.is_none()
            && let Some(a) = gate.applied_for(ready).filter(|a| a.mode == mode)
        {
            return if w.shared.available_at(now) { Ok(Submission::AlreadyApplied(a)) }
                else { Err(Blocked::NoCurrentProof) };
        }
        let request = gate.begin(self.generation, mode, now)?;
        self.failure = None;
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
    sampler_global: Option<u32>, sampler: Option<Sampler>, sent_filter: (u32, u32),
    sampler_last_commit: u32,
    filter_frame: Option<(u32, u32, u32, u32, Instant)>,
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
                if version < 1 || s.global.is_some() { s.shared.retire(); return; }
                s.global = Some(name);
                s.proxy = Some(registry.bind(name,version.min(2),q,()));
            }
            wl_registry::Event::Global { name, interface, version } if interface=="aurora_game_sampling_v1"
                && version >= 1 && s.sampler_global.is_none() => {
                s.sampler_global = Some(name);
                s.sampler = Some(registry.bind(name, 1, q, ()));
            }
            wl_registry::Event::GlobalRemove { name } if s.sampler_global == Some(name) => {
                s.sampler = None;
                s.filter_frame = None;
                if let Ok(mut lane) = s.shared.sampler.lock() { lane.evidence = None; }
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

impl Dispatch<Sampler, ()> for Wire {
    fn event(s: &mut Self, proxy: &Sampler, event: SamplerEvent, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let SamplerEvent::Frame { epoch, output_generation, seq, filter, observed, commit } = event
            else { return; };
        if !s.shared.available() || s.sampler.as_ref() != Some(proxy)
            || !s.target.is_some_and(|t| t.epoch == epoch && t.output == output_generation)
            || (seq, filter) != s.sent_filter { return; }
        // Keep only the final outcome of the dispatch batch. Never transiently
        // publish a sample followed by a bypass or resource loss in that batch.
        let now = Instant::now();
        if observed > 1 || commit == 0 || commit <= s.sampler_last_commit {
            // Wire order matters even if several messages land before settle().
            s.filter_frame = Some((seq, filter, 2, 0, now));
        } else {
            s.sampler_last_commit = commit;
            s.filter_frame = Some((seq, filter, observed, commit, now));
        }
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
                let ticket = Ticket { connection_generation:s.generation, output_generation,
                    resource_generation:epoch, seq };
                let Some(request) = s.pending.filter(|q| q.ticket == ticket) else { return; };
                let (Some(target), Some(mode)) = (s.target, Mode::from_wire(mode)) else {
                    s.retire_wire(); return;
                };
                let r = Receipt { ticket, mode, commit,
                    source:Rect { x:src_x, y:src_y, width:src_width, height:src_height },
                    destination:Rect { x:dst_x, y:dst_y, width:dst_width, height:dst_height } };
                let now = Instant::now();
                if now >= request.deadline {
                    // The actual sent request has expired; settle it once,
                    // regardless of a late positive or negative reply.
                    return;
                }
                if valid_rejection(request, r, status, now) {
                    s.pending = None;
                    s.rejected = Some(request);
                } else if status == 0 && valid_receipt(request, target, s.last_commit, r, now) {
                    s.pending = None;
                    s.last_commit = commit;
                    s.applied = Some(r);
                } else {
                    // Malformed/unknown response: do not invent its reason.
                    s.retire_wire();
                }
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
        if let (Some(target), Some(sampler), Some(lease)) = (self.target, &self.sampler, &self.proxy) {
            let mut lane = self.shared.sampler.lock().map_err(|_| invalid())?;
            if let Some((seq, filter, observed, commit, ingress)) = self.filter_frame.take() {
                lane.frame(seq, filter, observed, commit, ingress);
            }
            let (seq, filter) = lane.outgoing(now);
            if (seq, filter) != self.sent_filter {
                if seq == self.sent_filter.0 { return Err(invalid()); } // impossible serial wrap
                sampler.send_request(SamplerRequest::Select { lease: lease.clone(),
                    epoch: target.epoch, output_generation: target.output, seq, filter })
                    .map_err(|_| invalid())?;
                self.sent_filter = (seq, filter);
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
        self.proxy.as_ref().ok_or_else(invalid)?.send_request(WireRequest::Apply {
            epoch:t.epoch, output_generation:t.output, seq:q.ticket.seq, mode:q.mode as u32,
        }).map_err(|_| invalid())?;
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
    let mut queue = conn.new_event_queue::<Wire>();
    let q = queue.handle();
    let _registry = conn.display().get_registry(&q,());
    conn.display().sync(&q,());
    let mut wire = Wire { shared:shared.clone(), scope, pid, birth:candidate.scene.started, instance, generation, registry_done:false,
        global:None, proxy:None, observing:false, target:None, pending:None, pending_flushed:false,
        sampler_global:None, sampler:None, sent_filter:(0, 0), sampler_last_commit:0, filter_frame:None,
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

    #[test]
    fn w49_sampler_only_live_same_selection_composited_commit_is_evidence() {
        let t = Instant::now();
        let mut lane = SamplerLane::default();
        lane.select(2, t);
        assert_eq!(lane.read(2, t), None);
        lane.frame(1, 2, 1, 100, t);
        assert_eq!(lane.read(2, t), Some((1,100)));
        lane.frame(1, 2, 0, 101, t); // direct scanout or no root sample
        assert_eq!(lane.read(2, t), None);
        lane.select(1, t);
        lane.select(2, t);
        lane.frame(1, 2, 1, 102, t); // superseded A after A->B->A
        lane.frame(3, 1, 1, 103, t); // wrong real filter
        lane.frame(3, 2, 1, 101, t); // old commit
        assert_eq!(lane.read(2, t), None);
        lane.frame(3, 2, 1, 104, t);
        assert_eq!(lane.read(2, t), Some((3,104)));
        assert_eq!(lane.read(1, t), None);
        assert_eq!(lane.read(2, t + ROOT_TTL), None);
        assert_eq!(lane.outgoing(t + ROOT_TTL), (4,0));
        lane.select(1, t + ROOT_TTL);
        lane.frame(5,1,1,105,t + ROOT_TTL);
        assert_eq!(lane.read(1, t + ROOT_TTL), Some((5,105)));
        assert_eq!(ScalingFilter::Fsr.native_scene_sampler(), None);
        assert_eq!(ScalingFilter::Integer.native_scene_sampler(), None);
    }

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
        Receipt { ticket: q.ticket, mode: q.mode, commit, source, destination }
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
        Receipt { ticket: q.ticket, mode: q.mode, source: empty, destination: empty, commit: 0 }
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
        let shared = Arc::new(Shared::new(now));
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
        first.expose_readback(scope, 5);
        let intent = snapshot(5, t);
        assert!(render_owner_is_live(2, intent, now));
        assert!(!render_owner_is_live(3, intent, now));
        assert!(!render_owner_is_live(2, snapshot(5, Target { epoch: t.epoch + 1, ..t }), now));
        assert!(!render_owner_is_live(2, intent, now + ROOT_TTL));

        first.shared.retire();
        assert!(!render_owner_is_live(2, intent, now));
        let (replacement, _replacement_rx) = synthetic_worker(scope, 6, t, now);
        replacement.expose_readback(scope, 6);
        assert!(!render_owner_is_live(2, intent, now));
        assert!(render_owner_is_live(2, snapshot(6, t), now));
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
        worker.expose_readback(scope, 5);
        let mut c = Controller { scope: Some(scope), worker: Some(worker), generation: 5,
            next: None, failure: None };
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
        new.expose_readback(scope, 6);
        c.worker = Some(new);
        c.generation = 6;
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
    fn w29_scale_failed_lease_reattach_keeps_failure_and_only_new_ticket_can_succeed() {
        let now = Instant::now();
        let scope = Scope::new(1, 2, 3, 4).unwrap();
        let (worker, commands) = synthetic_worker(scope, 5, target(), now);
        let mut c = Controller { scope: Some(scope), worker: Some(worker), generation: 5,
            next: None, failure: None };
        assert!(matches!(c.status_at(scope, now), Status::Ready(_)));
        let issued = c.request_at(scope, Mode::Fit, now).unwrap();
        let q = commands.try_recv().unwrap();
        assert_eq!(issued, Submission::Sent(q.ticket));
        {
            let worker = c.worker.as_ref().unwrap();
            assert!(worker.shared.gate.lock().unwrap().failed(q, FailureKind::Rejected));
            worker.shared.retire();
        }
        assert!(matches!(c.status_at(scope, now), Status::Failed { retry_ready: None, .. }));
        // Old worker retired and cooldown prevents spawning. Explicitly install
        // a second synthetic worker to model authenticated Ready on new output.
        c.sync_foreground(Some(scope), now);
        let rotated = Target { output: 8, epoch: 24, ..target() };
        let (worker, next_commands) = synthetic_worker(scope, 6, rotated, now);
        c.generation = 6;
        c.worker = Some(worker);
        let Status::Failed { failure, retry_ready: Some(ready) } = c.status_at(scope, now) else { panic!("lost failure") };
        assert_eq!(failure.ticket, q.ticket);
        assert_eq!(failure.kind, FailureKind::Rejected);
        assert_eq!((ready.connection_generation, ready.output_generation, ready.resource_generation, ready.seq),
            (6, 8, 24, 0));
        assert!(next_commands.try_recv().is_err());
        assert_eq!(c.status_at(Scope::new(1, 3, 3, 4).unwrap(), now), Status::NoManagedForeground);
        let issued = c.request_at(scope, Mode::Fit, now).unwrap();
        let retried = next_commands.try_recv().unwrap();
        assert_eq!(issued, Submission::Sent(retried.ticket));
        assert_ne!(retried.ticket, q.ticket);
        let worker = c.worker.as_ref().unwrap();
        let mut gate = worker.shared.gate.lock().unwrap();
        assert!(!gate.confirm(receipt(q, 2), now));
        assert!(gate.confirm(receipt(retried, 1), now));
        drop(gate);
        assert_eq!(c.status_at(scope, now), Status::Applied(receipt(retried, 1)));
        c.sync_foreground(None, now);
        assert_eq!(c.status_at(scope, now), Status::NoManagedForeground);
        assert!(c.failure.is_none());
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
        let shared = Shared::new(Instant::now());
        shared.retire();
        shared.touch(Instant::now());
        assert!(!shared.available());
    }
}
