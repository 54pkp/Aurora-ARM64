//! One explicit screenshot request, bound to the last live ROOT authority.
//! Neither a renderer payload nor a compositor observation grants consent.
use std::sync::{Mutex, OnceLock, MutexGuard};
use std::sync::atomic::{AtomicBool,AtomicU32,AtomicU64,Ordering};
use std::time::{Duration, Instant};

use crate::bigpicture::system::recording::RecordingScope;
use super::{ManagedRenderScope, PerfOverlayLevel};

const ROOT_TTL: Duration = Duration::from_millis(750);
const REQUEST_TTL: Duration = Duration::from_secs(3);
const CAPTURE_TTL: Duration = Duration::from_secs(10);
pub(super) const ROOT_TICK: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    pub(crate) owner: u64,
    pub(crate) login: u64,
    pub(crate) app: u32,
    pub(crate) revision: u64,
    pub(crate) login_generation: u64,
    pub(crate) game_instance: u64,
    pub(crate) include_ui: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Ticket {
    pub(super) identity: Identity,
    pub(super) launch: Instant,
    generation: u64,
    serial: u64,
    requested: Instant,
}

impl Ticket {
    /// The producer's checked nonzero serial, not the Vulkan generation or
    /// AppID. Never assign another serial when the renderer becomes ready.
    pub(super) fn request_id(self) -> u64 { self.serial }
}

/// Match the exact render offer observed after the current sync. Readiness of
/// the *public* protocol is still validated independently by Session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PublicProof {
    pub(super) scope: ManagedRenderScope,
    pub(super) foreground_lease: (u64, u32),
    pub(super) connection: u64,
    pub(super) chain: u64,
    pub(super) level: PerfOverlayLevel,
}

impl PublicProof {
    fn matches(self, id: Identity) -> bool {
        id.include_ui && id.owner != 0 && id.login != 0 && id.app != 0 && id.revision != 0
            && self.scope.owner == id.owner && self.scope.app_id == id.app
            && self.scope.playing_revision == id.revision && self.scope.output_generation != 0
            && self.scope.peer_pid != 0 && self.scope.peer_start_ticks != 0
            && self.foreground_lease.0 != 0 && self.foreground_lease.1 != 0
            && self.connection != 0 && self.chain != 0 && self.level.is_visible()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ActivePath {
    Native,
    Public { proof: PublicProof, saving: bool, synced_at: Instant },
}

/// Opaque producer-bound physical pad edge. The consumer cannot construct or
/// retarget it; a failed queue send never creates a pending capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PadStamp(Ticket);

/// Non-authorizing snapshot of the live ROOT publication captured when the
/// native controller guard enters `TAKING`. Never creates a pending request
/// or extends `ROOT_TTL`, and any route change, revocation, or missed
/// heartbeat (including `A -> None -> A`) invalidates it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
pub(crate) struct GuardHold {
    identity: Identity,
    generation: u64,
}

#[derive(Default)]
struct Route {
    generation: u64,
    serial: u64,
    admitted_serial: u64,
    current: Option<(Identity, Instant)>,
    launch: Option<Instant>,
    pending: Option<Ticket>,
    active: Option<(Ticket, RecordingScope, Instant, ActivePath)>,
}

impl Route {
    fn revoke(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.current = None;
        self.launch = None;
        self.pending = None;
        self.active = None;
    }

    #[cfg(test)]
    fn publish(&mut self, next: Option<Identity>, now: Instant) {
        let original = self.launch.filter(|_| self.current.map(|p| p.0) == next).unwrap_or(now);
        self.publish_witnessed(next.map(|id| (id, original)), now);
    }

    fn publish_witnessed(&mut self, witness: Option<(Identity, Instant)>, now: Instant) {
        let next = witness.map(|w| w.0);
        let launch = witness.map(|w| w.1);
        if self.launch != launch || self.current.map(|(identity, _)| identity) != next
            || self.current.is_some_and(|(_, seen)| now.saturating_duration_since(seen) >= ROOT_TTL)
        {
            self.revoke();
        }
        self.current = next.map(|identity| (identity, now));
        self.launch = launch;
    }

    fn current_at(&self, now: Instant) -> Option<Identity> {
        self.current.filter(|(_, seen)| now.saturating_duration_since(*seen) < ROOT_TTL)
            .map(|(identity, _)| identity)
    }

    fn stamp(&mut self, now: Instant) -> Option<PadStamp> {
        let identity = self.current_at(now)?;
        self.serial = self.serial.checked_add(1)?;
        // A pad message can outlive a genuinely busy worker. Consume that
        // physical press at its producer rather than replaying it when ROOT
        // eventually dequeues it after completion.
        if self.pending.is_some() || self.active.is_some() { self.admitted_serial = self.serial; }
        Some(PadStamp(Ticket { identity, launch: self.launch?, generation: self.generation,
            serial: self.serial, requested: now }))
    }

    #[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
    fn guard_hold(&self, now: Instant) -> Option<GuardHold> {
        let identity = self.current_at(now)?;
        Some(GuardHold { identity, generation: self.generation })
    }

    #[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
    fn stamp_guard_hold(&mut self, hold: GuardHold, now: Instant) -> Option<PadStamp> {
        if hold.generation != self.generation || self.current_at(now) != Some(hold.identity) {
            return None;
        }
        self.stamp(now)
    }

    fn admit(&mut self, stamp: PadStamp, now: Instant) -> bool {
        let ticket = stamp.0;
        if ticket.generation != self.generation || self.current_at(now) != Some(ticket.identity)
            || now.checked_duration_since(ticket.requested).is_none_or(|age| age >= ROOT_TTL)
            || ticket.serial <= self.admitted_serial || ticket.serial > self.serial
        { return false; }
        // Consume even when busy. Replaying the original edge after the
        // earlier job finishes cannot produce another screenshot.
        self.admitted_serial = ticket.serial;
        if self.pending.is_some() || self.active.is_some() { return false; }
        self.pending = Some(ticket);
        true
    }

    fn request(&mut self, now: Instant) -> bool {
        self.stamp(now).is_some_and(|stamp| self.admit(stamp, now))
    }

    fn pending(&self, now: Instant) -> Option<Ticket> {
        self.pending.filter(|ticket| self.current_at(now) == Some(ticket.identity)
            && ticket.generation == self.generation
            && now.saturating_duration_since(ticket.requested) < REQUEST_TTL)
    }

    fn begin(&mut self, ticket: Ticket, scope: RecordingScope, now: Instant) -> bool {
        if ticket.identity.include_ui { return false; } // No silent native fallback.
        self.begin_path(ticket, scope, ActivePath::Native, now)
    }

    fn begin_public(&mut self, ticket: Ticket, scope: RecordingScope, proof: PublicProof, now: Instant) -> bool {
        if !proof.matches(ticket.identity) { return false; }
        self.begin_path(ticket, scope, ActivePath::Public { proof, saving:false, synced_at:now }, now)
    }

    fn begin_path(&mut self, ticket: Ticket, scope: RecordingScope, path: ActivePath, now: Instant) -> bool {
        if self.pending(now) != Some(ticket)
            || scope.account != ticket.identity.owner || scope.app_id != ticket.identity.app
            || scope.session != ticket.identity.revision || scope.output.is_empty()
        { return false; }
        self.pending = None;
        self.active = Some((ticket, scope, now + CAPTURE_TTL, path));
        true
    }

    fn allowed(&self, ticket: Ticket, scope: &RecordingScope, now: Instant) -> bool {
        self.current_at(now) == Some(ticket.identity) && self.generation == ticket.generation
            && self.active.as_ref().is_some_and(|(active, live, expires, path)|
                *active == ticket && live == scope && now < *expires && *path == ActivePath::Native)
    }

    fn refresh_public(&mut self, ticket: Ticket, scope: &RecordingScope, proof: PublicProof, now: Instant) -> bool {
        if self.current_at(now) != Some(ticket.identity) || self.generation != ticket.generation
            || !proof.matches(ticket.identity)
        { return false; }
        let Some((active, live, expires, ActivePath::Public { proof: original, synced_at, .. })) = self.active.as_mut()
            else { return false; };
        if *active != ticket || &*live != scope || now >= *expires || *original != proof { return false; }
        *synced_at = now;
        true
    }

    fn accept_public(&mut self, ticket: Ticket, scope: &RecordingScope, proof: PublicProof, now: Instant) -> bool {
        if !self.refresh_public(ticket, scope, proof, now) { return false; }
        let Some((_, _, _, ActivePath::Public { saving, .. })) = self.active.as_mut() else { return false; };
        if *saving { return false; }
        *saving = true;
        true
    }

    fn public_phase_allowed(&self, ticket: Ticket, proof: PublicProof, saving: bool, now: Instant) -> bool {
        self.current_at(now) == Some(ticket.identity) && self.generation == ticket.generation
            && self.active.as_ref().is_some_and(|(active, _, expires, path)| {
                *active == ticket && now < *expires
                    && matches!(path, ActivePath::Public { proof: p, saving:phase, synced_at }
                        if *p == proof && *phase == saving
                            && now.checked_duration_since(*synced_at).is_some_and(|age| age < ROOT_TTL))
            })
    }

    fn public_saving_allowed(&self, ticket: Ticket, proof: PublicProof, now: Instant) -> bool {
        self.public_phase_allowed(ticket,proof,true,now)
    }

    fn consume_public_receipt(&mut self, ticket: Ticket, proof: PublicProof, now: Instant) -> bool {
        if !self.public_saving_allowed(ticket,proof,now) { return false; }
        self.finish(ticket);
        true
    }

    /// Only the original expired ticket can supply ROOT's terminal. Native
    /// workers report their own outcome (including an already committed save).
    fn expire(&mut self, now: Instant) -> Option<Ticket> {
        if let Some(ticket) = self.pending && self.pending(now).is_none() {
            self.finish(ticket);
            return Some(ticket);
        }
        if let Some((ticket, _, expires, path)) = self.active.as_ref() && now >= *expires {
            let (ticket, path) = (*ticket, *path);
            self.finish(ticket);
            // Native jobs already have a scoped CaptureWorker. Its receipt
            // drain reports success, failure or timeout once even after route
            // expiry. Public receipts instead require a still-live Route.
            return (!matches!(path, ActivePath::Native)).then_some(ticket);
        }
        None
    }

    fn revoke_app(&mut self, stopped: u32) {
        if self.current.is_some_and(|(id, _)| id.app == stopped) { self.revoke(); }
    }

    fn finish(&mut self, ticket: Ticket) {
        if self.pending == Some(ticket) { self.pending = None; }
        if self.active.as_ref().is_some_and(|(active, _, _, _)| *active == ticket) {
            self.active = None;
        }
    }
}

// The final publication holds the ordinary Route lock only while writing
// already encoded bounded buffers. ROOT never waits on this worker. A small
// non-authorizing marker lets ROOT retain a still-saving job, and deferred
// revocations remain visible to the worker even while its Route is sealed.
#[derive(Clone)]
struct PublicationWitness {
    ticket:Ticket,scope:RecordingScope,path:ActivePath,expires:Instant,synced_at:Instant,
}
impl PublicationWitness {
    fn recent(&self,now:Instant)->bool{
        now<self.expires&&now.checked_duration_since(self.synced_at).is_some_and(|age|age<ROOT_TTL)
    }
    fn matches(&self,ticket:Ticket,proof:PublicProof,now:Instant)->bool{
        self.ticket==ticket&&self.recent(now)
            && matches!(self.path,ActivePath::Public{proof:p,saving:true,..} if p==proof)
    }
}
static DEFERRED_REVOKE:AtomicBool=AtomicBool::new(false);
static DEFERRED_FINISH:AtomicU64=AtomicU64::new(0);
fn publication()->&'static Mutex<Option<PublicationWitness>>{
    static PUBLICATION:OnceLock<Mutex<Option<PublicationWitness>>>=OnceLock::new();
    PUBLICATION.get_or_init(Default::default)
}
fn deferred_denies(ticket:Ticket)->bool{
    DEFERRED_REVOKE.load(Ordering::Acquire)||DEFERRED_FINISH.load(Ordering::Acquire)==ticket.serial
}
fn publication_snapshot(now:Instant)->Option<PublicationWitness>{
    let p=publication().try_lock().ok()?.as_ref()?.clone();
    (p.recent(now)&&!deferred_denies(p.ticket)).then_some(p)
}
struct PublicationMarker;
impl Drop for PublicationMarker{
    fn drop(&mut self){
        if let Ok(mut marker)=publication().lock(){*marker=None;}
    }
}

fn route() -> &'static Mutex<Route> {
    static ROUTE: OnceLock<Mutex<Route>> = OnceLock::new();
    ROUTE.get_or_init(Default::default)
}

fn try_route()->Option<MutexGuard<'static,Route>>{
    let mut r=route().try_lock().ok()?;
    if DEFERRED_REVOKE.swap(false,Ordering::AcqRel){r.revoke();}
    let serial=DEFERRED_FINISH.swap(0,Ordering::AcqRel);
    if serial!=0{
        if let Some(t)=r.pending.filter(|t|t.serial==serial){r.finish(t);}
        if let Some(t)=r.active.as_ref().map(|a|a.0).filter(|t|t.serial==serial){r.finish(t);}
    }
    Some(r)
}

pub(super) fn revoke() {
    if let Some(mut r)=try_route(){r.revoke();}
    else{DEFERRED_REVOKE.store(true,Ordering::Release);}
}
// Only ROOT publishes authority and retires game events. This mirror cannot
// grant access: it distinguishes a sealed old writer from a sealed *other*
// game's writer when ROOT is unable to take the nonblocking Route lock.
static PUBLISHED_APP: AtomicU32 = AtomicU32::new(0);
pub(super) fn revoke_stopped_game(stopped: u32) {
    if let Some(mut r) = try_route() {
        r.revoke_app(stopped);
    } else if stopped != 0 && PUBLISHED_APP.load(Ordering::Acquire) == stopped {
        DEFERRED_REVOKE.store(true, Ordering::Release);
    }
}
pub(super) fn publish(witness: Option<(Identity, Instant)>, now: Instant) {
    if let Some(mut r)=try_route(){
        r.publish_witnessed(witness,now);
        PUBLISHED_APP.store(witness.map_or(0, |(id,_)| id.app), Ordering::Release);
    }
    else if !publication_snapshot(now).is_some_and(|p|Some((p.ticket.identity,p.ticket.launch))==witness){
        // Unknown or changed ROOT while busy is revocation, never permission.
        DEFERRED_REVOKE.store(true,Ordering::Release);
    }
}
pub(super) fn request(now: Instant) -> bool {
    try_route().is_some_and(|mut r|r.request(now))
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn capture_pad_stamp() -> Option<PadStamp> {
    if !client::ingame::parent_screenshot_allowed() { return None; }
    try_route()?.stamp(Instant::now())
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn guard_hold_publication() -> Option<GuardHold> {
    if !client::ingame::parent_screenshot_allowed() { return None; }
    try_route()?.guard_hold(Instant::now())
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn capture_guard_pad_stamp(hold: GuardHold) -> Option<PadStamp> {
    if !client::ingame::parent_screenshot_allowed() { return None; }
    try_route()?.stamp_guard_hold(hold, Instant::now())
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn admit_pad_stamp(stamp: PadStamp, now: Instant) -> bool {
    try_route().is_some_and(|mut r|r.admit(stamp,now))
}
pub(super) fn expire(now: Instant) -> Option<Ticket> {
    try_route()?.expire(now)
}
pub(super) fn pending(now: Instant) -> Option<Ticket> {
    try_route()?.pending(now)
}
pub(super) fn active() -> Option<(Ticket, RecordingScope, ActivePath)> {
    if let Some(r)=try_route(){
        return r.active.as_ref().map(|(t,s,_,path)|(*t,s.clone(),*path));
    }
    // For ROOT's saving branch only: this never admits a frame or receipt.
    let p=publication_snapshot(Instant::now())?;
    Some((p.ticket,p.scope,p.path))
}
pub(super) fn begin(ticket: Ticket, scope: RecordingScope, now: Instant) -> bool {
    try_route().is_some_and(|mut r|r.begin(ticket,scope,now))
}
pub(super) fn begin_public(ticket: Ticket, scope: RecordingScope, proof: PublicProof, now: Instant) -> bool {
    try_route().is_some_and(|mut r|r.begin_public(ticket,scope,proof,now))
}
pub(super) fn refresh_public(ticket: Ticket, scope: &RecordingScope, proof: PublicProof, now: Instant) -> bool {
    if let Some(mut r)=try_route(){return r.refresh_public(ticket,scope,proof,now);}
    // A real matching ROOT poll may retain the saving job while the mutex is
    // sealed, but cannot advance the stamp/TTL or grant a new permission.
    publication_snapshot(now).is_some_and(|p|p.matches(ticket,proof,now)&&&p.scope==scope)
}
pub(super) fn accept_public(ticket: Ticket, scope: &RecordingScope, proof: PublicProof, now: Instant) -> bool {
    try_route().is_some_and(|mut r|r.accept_public(ticket,scope,proof,now))
}
pub(super) fn public_awaiting_allowed(ticket: Ticket, proof: PublicProof, now: Instant) -> bool {
    try_route().is_some_and(|r|r.public_phase_allowed(ticket,proof,false,now))
}
pub(super) fn public_saving_allowed(ticket: Ticket, proof: PublicProof, now: Instant) -> bool {
    // Worker only sees the sealed, recently revalidated ROOT proof. It must
    // never read UI state or try to acquire a new render/capture permission.
    try_route().is_some_and(|r|r.public_saving_allowed(ticket,proof,now))
}
pub(super) fn public_receipt_live(ticket: Ticket, proof: PublicProof, now: Instant) -> bool {
    if let Some(r)=try_route(){return r.public_saving_allowed(ticket,proof,now);}
    // Merely retain the pending receiver; consuming a result always needs the
    // actual live Route lock after the worker's final publication.
    publication_snapshot(now).is_some_and(|p|p.matches(ticket,proof,now))
}
pub(super) fn consume_public_receipt(ticket: Ticket, proof: PublicProof, now: Instant) -> bool {
    try_route().is_some_and(|mut r|r.consume_public_receipt(ticket,proof,now))
}
pub(super) fn allowed(ticket: Ticket, scope: &RecordingScope, now: Instant) -> bool {
    // Native capture may ask this while doing IO. Never wait on UI or read it.
    try_route().is_some_and(|r|r.allowed(ticket,scope,now))
}
pub(super) fn finish(ticket: Ticket) {
    if let Some(mut r)=try_route(){r.finish(ticket);}
    else{DEFERRED_FINISH.fetch_max(ticket.serial,Ordering::AcqRel);}
}

// Only fixed message classes may leave a game screenshot publication worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CommitFailure {
    Revoked,
    Unavailable,
    Encode,
    Publish,
}

impl CommitFailure {
    pub(super) fn message(self) -> String {
        self.message_for(i18n::language()).into()
    }

    fn message_for(self, language: i18n::Lang) -> &'static str {
        let key = match self {
            Self::Revoked => "Game screenshot permission missing or expired.",
            Self::Unavailable => "Game frame unavailable or recording busy.",
            Self::Encode => "Could not encode the game screenshot.",
            Self::Publish => "Screenshot save worker stopped.",
        };
        i18n::tr_for_language(language, key)
    }

    pub(super) fn discard_detail<T, E>(self, result: Result<T, E>) -> Result<T, Self> {
        result.map_err(|_| self)
    }
}

fn public_commit_proven(r:&Route,ticket:Ticket,proof:PublicProof,now:Instant,parent:bool,deferred:bool)->bool{
    parent&&!deferred&&r.public_saving_allowed(ticket,proof,now)
}

/// Only the final bounded publication runs while the exact Route is sealed.
/// The worker has already completed all memory encoding. The predicate is
/// rechecked at each write/publish boundary without trying to relock Route.
pub(super) fn commit_public_save<T>(ticket:Ticket,proof:PublicProof,
    commit:impl FnOnce(&dyn Fn()->bool)->Result<T,CommitFailure>)->Result<T,CommitFailure>{
    let r=try_route().ok_or(CommitFailure::Unavailable)?;
    let now=Instant::now();
    if !public_commit_proven(&r,ticket,proof,now,client::ingame::parent_screenshot_allowed(),deferred_denies(ticket)){
        return Err(CommitFailure::Revoked);
    }
    let Some((_,scope,expires,ActivePath::Public{saving:true,synced_at,..}))=r.active.as_ref()else{
        return Err(CommitFailure::Unavailable);
    };
    {
        let mut marker=publication().try_lock().map_err(|_|CommitFailure::Unavailable)?;
        if marker.is_some(){return Err(CommitFailure::Unavailable);}
        *marker=Some(PublicationWitness{ticket,scope:scope.clone(),
            path:ActivePath::Public{proof,saving:true,synced_at:*synced_at},expires:*expires,synced_at:*synced_at});
    }
    let _marker=PublicationMarker;
    let allowed=||public_commit_proven(&r,ticket,proof,Instant::now(),
        client::ingame::parent_screenshot_allowed(),deferred_denies(ticket));
    if !allowed(){return Err(CommitFailure::Revoked);}
    commit(&allowed)
}

fn native_commit_proven(r:&Route,ticket:Ticket,scope:&RecordingScope,
    now:Instant,parent:bool,deferred:bool)->bool{
    parent&&!deferred&&r.allowed(ticket,scope,now)
}

/// Bounded, already prepared lossless game frame publication. ROOT never
/// blocks on this lock; changed identity/scope or a cover can set deferred
/// revoke/finish while the writer is active. The actual same-surface
/// snapshot and receiver deadline are additionally checked by its caller.
pub(super) fn commit_native_save<T>(ticket:Ticket,scope:&RecordingScope,
    commit:impl FnOnce(&dyn Fn()->bool)->Result<T,CommitFailure>)->Result<T,CommitFailure>{
    let r=try_route().ok_or(CommitFailure::Unavailable)?;
    let now=Instant::now();
    if !native_commit_proven(&r,ticket,scope,now,client::ingame::parent_screenshot_allowed(),deferred_denies(ticket)){
        return Err(CommitFailure::Revoked);
    }
    let Some((_,live,expires,ActivePath::Native))=r.active.as_ref()else{
        return Err(CommitFailure::Unavailable);
    };
    let Some((_,synced_at))=r.current else{return Err(CommitFailure::Unavailable);};
    {
        let mut marker=publication().try_lock().map_err(|_|CommitFailure::Unavailable)?;
        if marker.is_some(){return Err(CommitFailure::Unavailable);}
        *marker=Some(PublicationWitness{ticket,scope:live.clone(),path:ActivePath::Native,expires:*expires,synced_at});
    }
    let _marker=PublicationMarker;
    let allowed=||native_commit_proven(&r,ticket,scope,Instant::now(),
        client::ingame::parent_screenshot_allowed(),deferred_denies(ticket));
    if !allowed(){return Err(CommitFailure::Revoked);}
    commit(&allowed)
}

#[cfg(test)]
pub(crate) fn synthetic_pad_stamp(now: Instant) -> PadStamp {
    let mut route = Route::default();
    route.publish(Some(Identity {
        owner: 11, login: 12, app: 13, revision: 14,
        login_generation: 15, game_instance: 16, include_ui: false,
    }), now);
    route.stamp(now).unwrap()
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
pub(crate) struct TestRoute(Route);

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
impl TestRoute {
    pub(crate) const ROOT_TTL: Duration = ROOT_TTL;
    pub(crate) fn new() -> Self { Self(Route::default()) }
    pub(crate) fn publish(&mut self, next: Option<Identity>, now: Instant) { self.0.publish(next, now); }
    pub(crate) fn guard_hold(&self, now: Instant) -> Option<GuardHold> { self.0.guard_hold(now) }
    pub(crate) fn stamp_guard_hold(&mut self, hold: GuardHold, now: Instant) -> Option<PadStamp> {
        self.0.stamp_guard_hold(hold, now)
    }
    pub(crate) fn admit(&mut self, stamp: PadStamp, now: Instant) -> bool { self.0.admit(stamp, now) }
    pub(crate) fn pending(&self, now: Instant) -> Option<Identity> { self.0.pending(now).map(|t| t.identity) }
    pub(crate) fn finish_pending(&mut self, now: Instant) {
        if let Some(ticket) = self.0.pending(now) { self.0.finish(ticket); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn identity() -> Identity {
        Identity { owner: 11, login: 12, app: 13, revision: 14, login_generation: 15, game_instance: 16, include_ui: false }
    }
    fn scope() -> RecordingScope { RecordingScope { account: 11, app_id: 13, session: 14, output: "synthetic".into() } }

    #[test]
    fn explicit_once_only_current_scope_no_renewal_after_revoke() {
        let t = Instant::now();
        let mut route = Route::default();
        assert!(!route.request(t));
        route.publish(Some(identity()), t);
        assert!(route.request(t));
        assert!(!route.request(t));
        let ticket = route.pending(t).unwrap();
        let mut wrong = scope(); wrong.session += 1;
        assert!(!route.begin(ticket, wrong, t));
        assert!(route.begin(ticket, scope(), t));
        assert!(route.allowed(ticket, &scope(), t));
        assert!(!route.request(t));
        assert!(!route.begin(ticket, scope(), t));
        route.revoke();
        route.publish(Some(identity()), t);
        assert!(!route.allowed(ticket, &scope(), t));
        assert!(route.request(t));
        assert_ne!(route.pending(t), Some(ticket));
        route.finish(ticket);
        assert!(route.pending(t).is_some());
    }

    #[test]
    fn owner_login_focus_game_scope_and_preference_changes_kill_ticket() {
        let t = Instant::now();
        let mut routes = [identity(); 7];
        routes[0].owner += 1; routes[1].login += 1; routes[2].app += 1;
        routes[3].revision += 1; routes[4].login_generation += 1;
        routes[5].game_instance += 1; routes[6].include_ui = true;
        for changed in routes.into_iter().map(Some).chain([None]) {
            let mut route = Route::default();
            route.publish(Some(identity()), t); assert!(route.request(t));
            let ticket = route.pending(t).unwrap();
            assert!(route.begin(ticket, scope(), t));
            route.publish(changed, t);
            route.publish(Some(identity()), t);
            assert!(!route.allowed(ticket, &scope(), t));
            assert!(route.active.is_none());
        }
    }

    #[test]
    fn pad_stamp_is_bound_at_enqueue_and_cannot_be_replayed_or_restamped() {
        let t = Instant::now();
        let mut route = Route::default();
        route.publish(Some(identity()), t);
        let old = route.stamp(t).unwrap();
        assert!(route.pending(t).is_none()); // failed queue send is inert
        route.revoke();
        route.publish(Some(identity()), t);
        assert!(!route.admit(old, t));
        let fresh = route.stamp(t).unwrap();
        assert!(route.admit(fresh, t));
        let ticket = route.pending(t).unwrap();
        route.finish(ticket);
        assert!(!route.admit(fresh, t));
        let delayed = route.stamp(t).unwrap();
        route.publish(Some(identity()), t + ROOT_TTL / 2);
        assert!(!route.admit(delayed, t + ROOT_TTL));
        assert!(route.pending(t + ROOT_TTL).is_none());
    }

    #[test]
    fn w52_busy_shortcut_is_consumed_and_old_completion_cannot_cancel_new_launch() {
        let t = Instant::now();
        let later = t + Duration::from_millis(10);
        let mut route = Route::default();
        route.publish(Some(identity()), t);
        assert!(route.request(t));
        let original = route.pending(t).unwrap();
        assert!(route.begin(original, scope(), t));

        let held_edge = route.stamp(later).unwrap();
        assert!(!route.admit(held_edge, later));
        route.finish(original);
        assert!(!route.admit(held_edge, later));
        assert!(route.request(later)); // a new physical edge, not a replay
        let pending = route.pending(later).unwrap();
        assert!(route.begin(pending, scope(), later));

        let restarted = Identity {
            revision: identity().revision + 1,
            game_instance: identity().game_instance + 1,
            ..identity()
        };
        let restarted_scope = RecordingScope { session: restarted.revision, ..scope() };
        route.publish(Some(restarted), later);
        assert!(!route.allowed(pending, &scope(), later));
        assert!(route.request(later));
        let next = route.pending(later).unwrap();
        assert!(route.begin(next, restarted_scope.clone(), later));
        route.finish(pending);
        assert!(route.allowed(next, &restarted_scope, later));
    }

    #[test]
    fn w53_shot_handoff_keeps_admitted_second_ticket() {
        use crate::overlay::{claim_admitted_shot, drain_shot_workers, ShotClaim, ShotOrigin};
        use crate::overlay::screenshot_receipts::{CaptureGate, CaptureKey, CaptureWorker};
        let t = Instant::now();
        let later = t + Duration::from_millis(375);
        let id = identity();
        let key = CaptureKey::for_game(id.app, model::account_id(id.owner), Some((id.app,t))).unwrap();
        let mut route = Route::default();
        let mut gate = CaptureGate::default();
        let ctx = egui::Context::default();
        let mut jobs = Vec::new();
        route.publish_witnessed(Some((id,t)), t);
        assert!(route.request(t));
        let a = route.pending(t).unwrap();
        assert_eq!(claim_admitted_shot(&mut gate,&jobs,a,key,t), ShotClaim::Ready);
        assert!(route.begin(a,scope(),t));
        let busy_press = route.stamp(t).unwrap(); // delivered to ROOT only after A sends
        let (first, send_a) = CaptureWorker::new(key,t);
        jobs.push((first,ShotOrigin::NativeGameFrame { ticket:a }));
        assert!(drain_shot_workers(&mut jobs,&ctx,false,t,|old| route.finish(old)).is_empty());
        assert_eq!(jobs.len(),1);
        // No file is created, opened or persisted. The actual ROOT oneshot
        // polled empty above, then the publisher produced its result.
        let a_path = std::path::PathBuf::from("fixture-A.png");
        send_a.send(Ok(a_path.clone())).unwrap();
        route.finish(a);
        assert!(!route.admit(busy_press,later)); // a delayed busy key is not a queue
        let fresh = route.stamp(later).unwrap();
        assert!(route.admit(fresh,later));
        let b = route.pending(later).unwrap();
        assert_ne!(b.request_id(),a.request_id());
        assert_eq!(claim_admitted_shot(&mut gate,&jobs,b,key,later), ShotClaim::AwaitReceipt);
        assert_eq!(route.pending(later),Some(b)); // original time/serial unchanged
        let received = drain_shot_workers(&mut jobs,&ctx,false,later,|old| route.finish(old));
        assert_eq!(received,vec![(key,ShotOrigin::NativeGameFrame { ticket:a },Ok(a_path))]);
        assert_eq!(route.pending(later),Some(b));
        assert_eq!(claim_admitted_shot(&mut gate,&jobs,b,key,later), ShotClaim::Ready);
        assert!(route.begin(b,scope(),later));
        let (second,send_b) = CaptureWorker::new(key,later);
        jobs.push((second,ShotOrigin::NativeGameFrame { ticket:b }));
        let b_path = std::path::PathBuf::from("fixture-B.png");
        send_b.send(Ok(b_path.clone())).unwrap();
        let received = drain_shot_workers(&mut jobs,&ctx,false,later,|old| route.finish(old));
        assert_eq!(received,vec![(key,ShotOrigin::NativeGameFrame { ticket:b },Ok(b_path))]);
        assert!(jobs.is_empty() && route.active.is_none());
        assert!(!route.admit(fresh,later));
        assert!(drain_shot_workers(&mut jobs,&ctx,false,later,|old| route.finish(old)).is_empty());
        assert!(route.request(later));
        let limited = route.pending(later).unwrap();
        assert_eq!(claim_admitted_shot(&mut gate,&jobs,limited,key,later), ShotClaim::Unavailable);
        for i in 1..=12 { route.publish_witnessed(Some((id,t)),later+ROOT_TICK*i); }
        assert_eq!(route.expire(later+REQUEST_TTL), Some(limited)); // exactly once, not a new B
        assert_eq!(route.expire(later+REQUEST_TTL), None);
    }

    #[test]
    fn w53_shot_same_app_relaunch_does_not_adopt_busy_edge_or_old_worker() {
        use crate::overlay::{claim_admitted_shot, drain_shot_workers, ShotClaim, ShotOrigin};
        use crate::overlay::screenshot_receipts::{CaptureGate, CaptureKey, CaptureWorker};

        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let a_id = identity();
        let b_id = Identity {
            revision: a_id.revision + 1,
            game_instance: a_id.game_instance + 1,
            ..a_id
        };
        let b_launch = at(50);
        let owner = model::account_id(a_id.owner);
        let a_key = CaptureKey::for_game(a_id.app, owner, Some((a_id.app, start))).unwrap();
        let b_game = Some((b_id.app, b_launch));
        let b_key = CaptureKey::for_game(b_id.app, owner, b_game).unwrap();
        let b_scope = RecordingScope { session: b_id.revision, ..scope() };
        let ctx = egui::Context::default();

        for saved_a in [
            Ok(std::path::PathBuf::from("fixture-old-already-committed.png")),
            Err("fixture-old-cancelled".to_owned()),
        ] {
            let mut route = Route::default();
            let mut gate = CaptureGate::default();
            let mut workers = Vec::new();

            route.publish_witnessed(Some((a_id, start)), start);
            assert!(route.request(start));
            let a = route.pending(start).unwrap();
            assert_eq!(claim_admitted_shot(&mut gate, &workers, a, a_key, start), ShotClaim::Ready);
            assert!(route.begin(a, scope(), start));
            let (a_worker, a_send) = CaptureWorker::new(a_key, start);
            let a_source = ShotOrigin::NativeGameFrame { ticket: a };
            workers.push((a_worker, a_source));
            assert!(drain_shot_workers(&mut workers, &ctx, false, at(10), |old| route.finish(old)).is_empty());
            let held = route.guard_hold(at(15)).unwrap();
            let delayed = route.stamp(at(20)).unwrap();
            assert!(!route.request(at(25)));

            route.publish_witnessed(None, at(35));
            assert!(!route.request(at(36)));
            assert!(!native_commit_proven(&route, a, &scope(), at(36), true, false));

            // Same visible game, but a new launch within the old 300 ms
            // debounce. Neither an old guard hold nor a delayed edge can arm it.
            route.publish_witnessed(Some((b_id, b_launch)), b_launch);
            assert!(route.stamp_guard_hold(held, at(55)).is_none());
            assert!(!route.admit(delayed, at(55)));
            assert_eq!(claim_admitted_shot(&mut gate, &workers, a, b_key, at(55)),
                ShotClaim::Unavailable, "old ticket must not claim the new launch");
            assert!(route.request(at(60)));
            let b = route.pending(at(60)).unwrap();
            assert!(b.request_id() > a.request_id());
            assert_eq!(b.launch, b_launch);
            assert_eq!(claim_admitted_shot(&mut gate, &workers, b, b_key, at(60)),
                ShotClaim::Ready, "the old worker and debounce cannot block a fresh launch");
            assert!(route.begin(b, b_scope.clone(), at(60)));
            let (b_worker, b_send) = CaptureWorker::new(b_key, at(60));
            let b_source = ShotOrigin::NativeGameFrame { ticket: b };
            workers.push((b_worker, b_source));
            assert!(!route.request(at(61)));

            // Synthetic oneshot only: even an already committed result must
            // be observed as A, not attributed to B. No path is read or written.
            a_send.send(saved_a.clone()).unwrap();
            assert_eq!(drain_shot_workers(&mut workers, &ctx, false, at(62), |old| route.finish(old)),
                vec![(a_key, a_source, saved_a)]);
            assert!(!a_key.native_receipt_context(a.identity, b_id.owner, b_id.login,
                b_id.login_generation, a_key.is_current(owner, b_game), false,
                Some(b_id.app), b_id.revision, b_id.game_instance));
            assert!(native_commit_proven(&route, b, &b_scope, at(62), true, false),
                "draining the previous launch must not retire the new capture");
            assert!(!native_commit_proven(&route, a, &scope(), at(62), true, false));

            let saved_b = Err("fixture-new-terminal".to_owned());
            b_send.send(saved_b.clone()).unwrap();
            assert_eq!(drain_shot_workers(&mut workers, &ctx, false, at(63), |old| route.finish(old)),
                vec![(b_key, b_source, saved_b)]);
            assert!(b_key.native_receipt_context(b.identity, b_id.owner, b_id.login,
                b_id.login_generation, b_key.is_current(owner, b_game), false,
                Some(b_id.app), b_id.revision, b_id.game_instance));
            assert!(workers.is_empty());
            assert!(drain_shot_workers(&mut workers, &ctx, false, at(64), |old| route.finish(old)).is_empty());
            assert!(route.pending(at(64)).is_none() && route.active.is_none());
        }
    }

    #[test]
    fn w53_shot_late_stop_and_terminal_notice_keep_original_scope() {
        use crate::app::{ScreenshotFailureScope, Toast};
        use crate::overlay::{HudQuiet, RootShotFeedback, ToastPlacement, accepts_stop, render_toasts_hud_view};
        use crate::bigpicture::system::notif_rules::ToastCorner;
        let start = Instant::now();
        let id = identity();
        let mut route = Route::default();
        route.publish_witnessed(Some((id,start)),start);
        assert!(route.request(start));
        let a = route.pending(start).unwrap();
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = id.owner;
        state.launch_epoch = id.login;
        state.playing = Some(id.app);
        state.playing_revision = id.revision;
        let game_a = Some((id.app,start));
        let epochs = (id.login_generation,id.game_instance);
        let proof = ScreenshotFailureScope::from_ticket(a.identity,a.request_id(),a.launch,&state,game_a,epochs).unwrap();
        assert!(ScreenshotFailureScope::from_ticket(a.identity,0,a.launch,&state,game_a,epochs).is_none());
        let next_start = start+Duration::from_millis(100);
        assert!(ScreenshotFailureScope::from_ticket(a.identity,a.request_id(),a.launch,&state,Some((id.app,next_start)),epochs).is_none());
        let b_app = id.app+1;
        let id_b = Identity {app:b_app,revision:id.revision+1,game_instance:id.game_instance+1,..id};
        let game_b = Some((b_app,next_start));
        let b_epochs = (epochs.0,epochs.1+1);
        fn has_text(s:&egui::Shape,title:&str)->bool {
            match s {
                egui::Shape::Text(t) => t.galley.job.text.contains(title),
                egui::Shape::Vec(v) => v.iter().any(|s| has_text(s,title)),
                _=>false,
            }
        }
        for lang in [i18n::Lang::SimplifiedChinese,i18n::Lang::English] {
            for zoom in [1.0,1.5] { for root in [true,false] {
                state.playing=Some(id.app); state.playing_revision=id.revision;
                let ctx = egui::Context::default();
                ui::theme::install_fonts(&ctx);
                ctx.set_zoom_factor(zoom);
                let screen=egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1400.0,840.0));
                let make = |time| Toast::scoped_root_shot_for_test(proof,RootShotFeedback::CancelledAfterDispatch,lang,time);
                let mut cards=vec![make(1.0),make(1.1)];
                let title=cards[0].title.clone();
                crate::shell::coalesce_feedback(&mut cards,2.0);
                assert_eq!(cards.len(),1); assert_eq!(cards[0].until,6.0);
                assert!(cards[0].display_parts(true).1.is_empty());
                let paint = |cards:&mut Vec<Toast>,time| {
                    let mut out=ctx.run_ui(egui::RawInput { time:Some(time), screen_rect:Some(screen), focused:true,..Default::default() }, |ui| {
                        if root {
                            crate::shell::render_controller_view_toasts_for_test(cards,ui.ctx(),1.0,true,time);
                        } else {
                            let hud=ToastPlacement::from_policy(ui.ctx().content_rect(),ToastCorner::TopRight,false);
                            render_toasts_hud_view(HudQuiet::default().allowed(cards),true,true,ui.ctx(),
                                &crate::overlay::Theme::default(),time,true,hud,true,false);
                        }
                    });
                    crate::test_textures::finish_frame(&ctx,&mut out);
                    assert!(ctx.memory(|m| m.focused()).is_none());
                    out.shapes.iter().any(|s| has_text(&s.shape,&title))
                };
                cards.retain(|c| c.screenshot_scope_current(&state,game_a,epochs));
                let _=paint(&mut cards,2.0); // actual Area measurement
                assert!(paint(&mut cards,2.1));
                state.playing=Some(b_app);state.playing_revision=id_b.revision;
                state.apply(&client::Event::GameStopped {app_id:id.app});
                assert_eq!(state.playing,Some(b_app));
                assert!(!accepts_stop(Some(b_app),Some(id.app),id.app));
                cards.retain(|c| c.screenshot_scope_current(&state,game_b,b_epochs));
                assert!(cards.is_empty()); // before deadline, neither surface can select its image/card
                assert!(!paint(&mut cards,2.2));
                // Neither a same-ID new launch nor a new login can adopt the
                // old card, even when every other witness still looks right.
                state.playing=Some(id.app);state.playing_revision=id.revision;
                for (game,ep) in [(Some((id.app,next_start)),epochs),(game_a,(epochs.0+1,epochs.1)),
                    (game_a,(epochs.0,epochs.1+1)),(None,epochs)] {
                    assert!(!make(1.0).screenshot_scope_current(&state,game,ep));
                }
                state.steam_id = id.owner+1;
                assert!(!make(1.0).screenshot_scope_current(&state,game_a,epochs));
                state.steam_id = id.owner;
                assert!(!paint(&mut cards,2.3));
            }}
        }
        for public in [false,true] {
            let b = Identity {include_ui:public,..id_b};
            route.publish_witnessed(Some((b,next_start)),next_start);
            assert!(route.request(next_start));
            let ticket = route.pending(next_start).unwrap();
            let s = RecordingScope {account:b.owner,app_id:b.app,session:b.revision,output:"fixture".into()};
            let mut p=self::proof();
            p.scope.app_id=b.app;p.scope.playing_revision=b.revision;
            if public {assert!(route.begin_public(ticket,s,p,next_start));}
            else {assert!(route.begin(ticket,s.clone(),next_start));}
            route.revoke_app(id.app);
            route.finish(a);
            assert_eq!(route.active.as_ref().map(|a|a.0),Some(ticket));
            if public {
                assert!(route.accept_public(ticket,&RecordingScope {account:b.owner,app_id:b.app,session:b.revision,output:"fixture".into()},p,next_start));
                assert!(route.consume_public_receipt(ticket,p,next_start));
            } else {
                assert!(route.allowed(ticket,&RecordingScope {account:b.owner,app_id:b.app,session:b.revision,output:"fixture".into()},next_start));
            }
            route.revoke_app(b.app);
            assert!(route.active.is_none() && route.pending.is_none());
        }
    }

    fn public_identity() -> Identity { Identity { include_ui:true, ..identity() } }
    fn proof() -> PublicProof {
        PublicProof {
            scope: ManagedRenderScope { owner:11, app_id:13, playing_revision:14,
                output_generation:17, peer_pid:18, peer_start_ticks:19 },
            foreground_lease:(20,21), connection:22, chain:23, level:PerfOverlayLevel::FpsOnly,
        }
    }

    #[test]
    fn public_shot_has_no_native_fallback_and_only_one_same_proof_receipt() {
        let t = Instant::now();
        let mut route = Route::default();
        route.publish(Some(public_identity()), t);
        assert!(route.request(t));
        let ticket = route.pending(t).unwrap();
        assert_ne!(ticket.request_id(), 0);
        assert!(!route.begin(ticket, scope(), t));
        assert!(!route.begin_public(ticket, scope(), PublicProof { chain:0, ..proof() }, t));
        assert!(route.begin_public(ticket, scope(), proof(), t));
        assert!(!route.allowed(ticket, &scope(), t));
        assert!(!route.public_saving_allowed(ticket, proof(), t));
        assert!(!route.accept_public(ticket, &scope(), PublicProof { connection:24, ..proof() }, t));
        assert!(route.accept_public(ticket, &scope(), proof(), t));
        assert!(!route.accept_public(ticket, &scope(), proof(), t));
        assert!(route.public_saving_allowed(ticket, proof(), t));
        assert!(!route.public_saving_allowed(ticket, PublicProof { chain:24, ..proof() }, t));
        assert!(!route.request(t));
        assert!(route.consume_public_receipt(ticket,proof(),t));
        assert!(!route.consume_public_receipt(ticket,proof(),t));
        assert!(!route.public_saving_allowed(ticket, proof(), t));
        assert!(route.request(t));
        assert!(route.pending(t).unwrap().request_id() > ticket.request_id());
    }

    #[test]
    fn w52_native_publication_requires_exact_live_scope_and_no_deferred_revoke(){
        let t=Instant::now();
        let mut r=Route::default();
        r.publish(Some(identity()),t);
        assert!(r.request(t));
        let ticket=r.pending(t).unwrap();
        assert!(r.begin(ticket,scope(),t));
        let marker=PublicationWitness{ticket,scope:scope(),path:ActivePath::Native,
            expires:t+CAPTURE_TTL,synced_at:t};
        assert!(marker.recent(t));
        assert!(!marker.matches(ticket,proof(),t)); // native cannot prove public
        assert!(native_commit_proven(&r,ticket,&scope(),t,true,false));
        assert!(!native_commit_proven(&r,ticket,&scope(),t,false,false));
        assert!(!native_commit_proven(&r,ticket,&scope(),t,true,true));
        let mut other=scope();other.output="other".into();
        assert!(!native_commit_proven(&r,ticket,&other,t,true,false));
        assert!(!native_commit_proven(&r,ticket,&scope(),t+ROOT_TTL,true,false));
        // Guide/QAM or lost foreground retires the original request; returning
        // to the same app/viewport cannot re-authorize the held frame.
        r.publish(None,t+Duration::from_millis(1));
        r.publish(Some(identity()),t+Duration::from_millis(2));
        assert!(!native_commit_proven(&r,ticket,&scope(),t+Duration::from_millis(2),true,false));
        assert!(r.request(t+Duration::from_millis(2)));
        let fresh=r.pending(t+Duration::from_millis(2)).unwrap();
        assert_ne!(fresh,ticket);
        assert!(r.begin(fresh,scope(),t+Duration::from_millis(2)));
        assert!(native_commit_proven(&r,fresh,&scope(),t+Duration::from_millis(2),true,false));
        assert!(!native_commit_proven(&r,ticket,&scope(),t+Duration::from_millis(2),true,false));
    }

    #[test]
    fn final_public_saving_marker_is_non_authorizing_and_exact(){
        let t=Instant::now();
        let mut r=Route::default();
        r.publish(Some(public_identity()),t);
        assert!(r.request(t));
        let ticket=r.pending(t).unwrap();
        assert!(r.begin_public(ticket,scope(),proof(),t));
        assert!(r.accept_public(ticket,&scope(),proof(),t));
        let marker=PublicationWitness{ticket,scope:scope(),path:ActivePath::Public{proof:proof(),saving:true,synced_at:t},expires:t+CAPTURE_TTL,synced_at:t};
        assert!(marker.matches(ticket,proof(),t));
        assert!(public_commit_proven(&r,ticket,proof(),t,true,false));
        assert!(!public_commit_proven(&r,ticket,proof(),t,false,false));
        assert!(!public_commit_proven(&r,ticket,proof(),t,true,true));
        assert!(!public_commit_proven(&r,ticket,proof(),t+ROOT_TTL,true,false));
        assert!(!marker.matches(ticket,PublicProof{chain:99,..proof()},t));
        assert!(!marker.matches(ticket,proof(),t+ROOT_TTL));
        let other=Ticket{serial:ticket.serial+1,..ticket};
        assert!(!marker.matches(other,proof(),t));
        r.revoke();
        // Marker itself can never grant final publication after this active
        // Route is revoked; only a matching actual saving Route can.
        assert!(!r.public_saving_allowed(ticket,proof(),t));
        assert!(!public_commit_proven(&r,ticket,proof(),t,true,false));
        r.publish(Some(public_identity()),t);
        assert!(r.request(t));
        assert!(r.pending(t).unwrap().serial>ticket.serial);
    }

    #[test]
    fn public_pending_and_save_retire_on_private_focus_generation_and_hud_loss() {
        let t = Instant::now();
        for p in [
            PublicProof { foreground_lease:(99,21), ..proof() },
            PublicProof { chain:99, ..proof() },
            PublicProof { level:PerfOverlayLevel::Off, ..proof() },
            PublicProof { scope:ManagedRenderScope { output_generation:99, ..proof().scope }, ..proof() },
        ] {
            let mut route=Route::default();
            route.publish(Some(public_identity()), t);
            assert!(route.request(t));
            let ticket=route.pending(t).unwrap();
            assert!(route.begin_public(ticket,scope(),proof(),t));
            assert!(!route.refresh_public(ticket,&scope(),p,t));
            assert!(route.accept_public(ticket,&scope(),proof(),t));
            route.publish(None,t);
            route.publish(Some(public_identity()),t);
            assert!(!route.public_saving_allowed(ticket,proof(),t));
        }
        let mut route=Route::default();
        route.publish(Some(public_identity()),t);
        assert!(route.request(t));
        let ticket=route.pending(t).unwrap();
        assert!(route.begin_public(ticket,scope(),proof(),t));
        assert!(route.accept_public(ticket,&scope(),proof(),t));
        route.publish(Some(public_identity()),t+ROOT_TTL/2);
        assert!(!route.public_saving_allowed(ticket,proof(),t+ROOT_TTL));
        assert!(route.refresh_public(ticket,&scope(),proof(),t+ROOT_TTL));
        assert!(route.public_saving_allowed(ticket,proof(),t+ROOT_TTL));
    }

    #[test]
    fn w53_public_shot_late_first_completion_cannot_use_refocused_second_ticket() {
        let t = Instant::now();
        let transition = t + ROOT_TICK;
        let id = public_identity();
        // The renderer may look identical after focus comes back. The ROOT
        // publication, not the equal-looking renderer proof, owns the request.
        for next in [id, Identity {
            app: id.app + 1,
            revision: id.revision + 1,
            game_instance: id.game_instance + 1,
            ..id
        }] {
            let mut route = Route::default();
            route.publish_witnessed(Some((id, t)), t);
            assert!(route.request(t));
            let a = route.pending(t).unwrap();
            let old_scope = scope();
            let old_proof = proof();
            assert!(route.begin_public(a, old_scope.clone(), old_proof, t));
            assert!(route.accept_public(a, &old_scope, old_proof, t));

            // Losing ROOT authority hides/cancels A's session even if its
            // worker already has a result. No late result is a save receipt.
            route.publish_witnessed(None, transition);
            assert!(!public_commit_proven(&route, a, old_proof, transition, true, false));
            assert!(!route.consume_public_receipt(a, old_proof, transition));
            assert!(!route.request(transition));

            let next_launch = if next == id { t } else { transition };
            route.publish_witnessed(Some((next, next_launch)), transition);
            assert!(route.request(transition));
            let b = route.pending(transition).unwrap();
            assert_ne!(a.request_id(), b.request_id());
            assert_eq!(b.launch, next_launch);
            let next_scope = RecordingScope {
                app_id: next.app,
                session: next.revision,
                ..scope()
            };
            let next_proof = PublicProof {
                scope: ManagedRenderScope {
                    app_id: next.app,
                    playing_revision: next.revision,
                    ..old_proof.scope
                },
                ..old_proof
            };
            assert!(route.begin_public(b, next_scope.clone(), next_proof, transition));
            assert!(!route.consume_public_receipt(b, next_proof, transition)); // no accepted frame yet
            assert!(route.accept_public(b, &next_scope, next_proof, transition));

            // A's delayed first frame, success receipt, and retirement each
            // fail without consuming or reassigning B (even with B's proof).
            assert!(!route.accept_public(a, &next_scope, next_proof, transition));
            assert!(!route.consume_public_receipt(a, next_proof, transition));
            route.finish(a);
            assert!(!public_commit_proven(&route, b, next_proof, transition, false, false));
            assert!(!public_commit_proven(&route, b, next_proof, transition, true, true));
            assert!(public_commit_proven(&route, b, next_proof, transition, true, false));
            assert!(route.consume_public_receipt(b, next_proof, transition));
            assert!(!route.consume_public_receipt(b, next_proof, transition));
        }
    }

    #[test]
    fn w53_shot_commit_errors_use_localized_safe_messages_without_raw_paths() {
        let cases = [
            (CommitFailure::Revoked, "Game screenshot permission missing or expired."),
            (CommitFailure::Unavailable, "Game frame unavailable or recording busy."),
            (CommitFailure::Encode, "Could not encode the game screenshot."),
            (CommitFailure::Publish, "Screenshot save worker stopped."),
        ];
        for locale in ["en", "zh-CN", "fr", "ru"] {
            let lang = i18n::Lang::from_code(locale).unwrap();
            let mut distinct = std::collections::BTreeSet::new();
            for (category, english) in cases {
                let raw = r"public screenshot route busy: H:\fixture\private\capture.png";
                let safe = category.discard_detail::<(), _>(Err(raw)).unwrap_err().message_for(lang);
                assert_eq!(safe, i18n::tr_for_language(lang, english));
                assert_eq!(safe == english, locale == "en");
                assert!(!safe.contains("fixture") && !safe.contains("route busy"));
                assert!(distinct.insert(safe));
                assert_eq!(category.discard_detail::<_, &str>(Ok(7)), Ok(7));
            }
        }
    }

    #[test]
    fn w51_native_route_expiry_leaves_terminal_feedback_to_the_save_worker() {
        let t = Instant::now();
        let expires = t + CAPTURE_TTL;
        let mut route = Route::default();
        route.publish(Some(identity()), t);
        assert!(route.request(t));
        let ticket = route.pending(t).unwrap();
        assert!(route.begin(ticket, scope(), t));
        let mut now = t + ROOT_TICK;
        while now < expires {
            route.publish(Some(identity()), now);
            now += ROOT_TICK;
        }
        let before = expires - Duration::from_millis(1);
        assert!(route.expire(before).is_none());
        assert!(route.allowed(ticket, &scope(), before));

        assert!(route.expire(expires).is_none()); // No competing ROOT failure toast.
        assert!(route.active.is_none());
        assert!(!route.allowed(ticket, &scope(), expires));
        assert!(route.request(expires));
        let next = route.pending(expires).unwrap();
        route.finish(ticket); // A late old worker cannot clear the retry.
        assert_eq!(route.pending(expires), Some(next));
    }

    #[test]
    fn w51_pending_and_public_expiry_still_request_one_root_notice() {
        let t = Instant::now();
        let mut pending = Route::default();
        pending.publish(Some(identity()), t);
        assert!(pending.request(t));
        let mut now = t + ROOT_TICK;
        while now < t + REQUEST_TTL {
            pending.publish(Some(identity()), now);
            now += ROOT_TICK;
        }
        assert!(pending.expire(t + REQUEST_TTL).is_some());
        assert!(pending.expire(t + REQUEST_TTL).is_none());

        for saving in [false, true] {
            let mut public = Route::default();
            public.publish(Some(public_identity()), t);
            assert!(public.request(t));
            let ticket = public.pending(t).unwrap();
            assert!(public.begin_public(ticket, scope(), proof(), t));
            if saving {
                assert!(public.accept_public(ticket, &scope(), proof(), t));
            }
            let mut now = t + ROOT_TICK;
            while now < t + CAPTURE_TTL {
                public.publish(Some(public_identity()), now);
                assert!(public.refresh_public(ticket, &scope(), proof(), now));
                now += ROOT_TICK;
            }
            assert!(public.expire(t + CAPTURE_TTL).is_some());
            assert!(public.expire(t + CAPTURE_TTL).is_none());
        }
    }

    #[test]
    fn lost_root_heartbeat_does_not_rearm_old_request() {
        let t = Instant::now();
        let mut route = Route::default();
        route.publish(Some(identity()), t); assert!(route.request(t));
        let ticket = route.pending(t).unwrap();
        assert!(route.begin(ticket, scope(), t));
        assert!(!route.allowed(ticket, &scope(), t + ROOT_TTL));
        route.publish(Some(identity()), t + ROOT_TTL);
        assert!(!route.allowed(ticket, &scope(), t + ROOT_TTL));
    }

    #[test]
    fn m43j_shot_route_competing_edges_do_not_cross_menu_or_swallow_a_fresh_press() {
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);

        for include_ui in [false, true] {
            let id = Identity { include_ui, ..identity() };
            for pad_first in [false, true] {
                let mut route = Route::default();
                route.publish_witnessed(Some((id, start)), at(0));
                let hold = route.guard_hold(at(1)).unwrap();
                let pad = route.stamp_guard_hold(hold, at(2)).unwrap();
                assert!(route.pending(at(2)).is_none(), "enqueue is not admission");

                // request is the immediate producer path used by F12/Sway.
                // A queued pad edge and a competing system request must not
                // create parallel work, in either order at ROOT.
                if pad_first {
                    assert!(route.admit(pad, at(3)));
                    assert!(!route.request(at(3)));
                } else {
                    assert!(route.request(at(3)));
                    assert!(!route.admit(pad, at(3)));
                }
                let first = route.pending(at(3)).unwrap();
                assert_eq!(first.identity, id);
                assert_eq!(first.requested, at(if pad_first { 2 } else { 3 }));
                assert_eq!(first.request_id() == pad.0.request_id(), pad_first);
                if include_ui {
                    assert!(!route.begin(first, scope(), at(3)));
                    assert!(route.begin_public(first, scope(), proof(), at(3)));
                } else {
                    assert!(route.begin(first, scope(), at(3)));
                }

                // A pad edge produced during active capture cannot become
                // eligible just because ROOT drains it after the worker.
                let busy_pad = route.stamp(at(4)).unwrap();
                assert!(!route.request(at(4)));
                assert!(!route.admit(pad, at(4)));
                if include_ui {
                    assert!(route.accept_public(first, &scope(), proof(), at(5)));
                    assert!(route.consume_public_receipt(first, proof(), at(5)));
                    assert!(!route.consume_public_receipt(first, proof(), at(5)));
                } else {
                    assert!(route.allowed(first, &scope(), at(5)));
                    route.finish(first);
                }
                assert!(!route.admit(busy_pad, at(5)));
                assert!(!route.admit(pad, at(5)));
                assert!(route.pending(at(5)).is_none());

                // A genuinely new explicit action may follow immediately;
                // elapsed time alone must not serve as a dedupe key.
                assert!(route.request(at(5)));
                let next = route.pending(at(5)).unwrap();
                assert!(next.request_id() > busy_pad.0.request_id());
                route.finish(first);
                assert_eq!(route.pending(at(5)), Some(next));
                route.finish(next);

                // The menu removes ROOT authority; closing it restores the
                // same game/launch, but cannot restore an old hold or stamp.
                let crossing = route.guard_hold(at(6)).unwrap();
                let late = route.stamp(at(7)).unwrap();
                route.publish_witnessed(None, at(8));
                assert!(!route.request(at(8)));
                assert!(route.stamp_guard_hold(crossing, at(8)).is_none());
                route.publish_witnessed(Some((id, start)), at(9));
                assert!(route.stamp_guard_hold(crossing, at(9)).is_none());
                assert!(!route.admit(late, at(9)));

                // Model the guard's released/repressed edge by taking a
                // fresh hold. Both paths keep the new game's exact ticket.
                let repressed = route.guard_hold(at(10)).unwrap();
                let fresh = route.stamp_guard_hold(repressed, at(11)).unwrap();
                assert!(route.admit(fresh, at(11)));
                let current = route.pending(at(11)).unwrap();
                assert_eq!(current.identity, id);
                assert_eq!(current.launch, start);
                assert!(current.request_id() > next.request_id());
                route.finish(current);
                assert!(!route.admit(fresh, at(11)));
                assert!(route.pending(at(11)).is_none());
            }
        }
    }


    #[test]
    fn m49s_competing_native_edges_then_public_other_game_late_error() {
        use crate::overlay::{claim_admitted_shot, drain_shot_workers, ShotClaim, ShotOrigin};
        use crate::overlay::screenshot_receipts::{CaptureGate, CaptureKey, CaptureWorker,
            PostGameShots, ManagedTerminalOrder};

        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let old = identity();
        let new = Identity { app: old.app + 1, revision: old.revision + 1,
            game_instance: old.game_instance + 1, include_ui: true, ..old };
        let owner = model::account_id(old.owner);
        let old_key = CaptureKey::for_game(old.app, owner, Some((old.app, start))).unwrap();
        let new_launch = at(40);
        let new_key = CaptureKey::for_game(new.app, owner, Some((new.app, new_launch))).unwrap();
        let new_scope = RecordingScope { app_id: new.app, session: new.revision, ..scope() };
        let new_proof = PublicProof { scope: ManagedRenderScope { app_id: new.app,
            playing_revision: new.revision, ..proof().scope }, ..proof() };
        for pad_first in [false, true] {
            for error_before_public_receipt in [false, true] {
                let mut route = Route::default();
                let mut gate = CaptureGate::default();
                let mut feedback = PostGameShots::default();
                let mut jobs = Vec::new();
                let ctx = egui::Context::default();

                // Pad and menu/system request arrive on the same native game.
                route.publish_witnessed(Some((old, start)), start);
                let pad = route.stamp(at(1)).unwrap();
                if pad_first {
                    assert!(route.admit(pad, at(2)));
                    assert!(!route.request(at(2)));
                } else {
                    assert!(route.request(at(2)));
                    assert!(!route.admit(pad, at(2)));
                }
                let a = route.pending(at(2)).unwrap();
                assert_eq!(claim_admitted_shot(&mut gate, &jobs, a, old_key, at(2)), ShotClaim::Ready);
                assert!(route.begin(a, scope(), at(2)));
                let (worker, tx) = CaptureWorker::new(old_key, at(2));
                let origin = ShotOrigin::NativeGameFrame { ticket: a };
                jobs.push((worker, origin));
                let delayed = route.stamp(at(3)).unwrap();
                assert!(!route.request(at(4)));

                // Switch games, now to a public-renderer offer. The old native
                // worker is still pending, but only the new exact key can claim.
                route.publish_witnessed(Some((new, new_launch)), new_launch);
                assert!(!route.admit(delayed, at(41)));
                assert!(!native_commit_proven(&route, a, &scope(), at(41), true, false));
                assert!(route.request(at(42)));
                let b = route.pending(at(42)).unwrap();
                assert!(b.request_id() > a.request_id());
                assert_eq!(claim_admitted_shot(&mut gate, &jobs, b, new_key, at(42)), ShotClaim::Ready);
                assert!(!route.begin(b, new_scope.clone(), at(42)));
                assert!(route.begin_public(b, new_scope.clone(), new_proof, at(42)));
                assert!(!route.request(at(43)));
                assert!(route.accept_public(b, &new_scope, new_proof, at(43)));

                let accept_b = |route: &mut Route, feedback: &mut PostGameShots, now| {
                    assert!(route.consume_public_receipt(b, new_proof, now));
                    assert_eq!(feedback.managed_terminal(new_key, b.request_id()), ManagedTerminalOrder::Fresh);
                    assert!(!route.consume_public_receipt(b, new_proof, now));
                };
                if !error_before_public_receipt { accept_b(&mut route, &mut feedback, at(44)); }
                let late = Err("synthetic-old-window-failure".to_owned());
                tx.send(late.clone()).unwrap();
                assert_eq!(drain_shot_workers(&mut jobs, &ctx, false, at(45), |ticket| route.finish(ticket)),
                    vec![(old_key, origin, late)]);
                assert!(jobs.is_empty());
                assert!(drain_shot_workers(&mut jobs, &ctx, false, at(45), |ticket| route.finish(ticket)).is_empty());
                assert!(!old_key.native_receipt_context(old, new.owner, new.login, new.login_generation,
                    old_key.is_current(owner, Some((new.app, new_launch))), false,
                    Some(new.app), new.revision, new.game_instance));
                if error_before_public_receipt {
                    assert!(public_commit_proven(&route, b, new_proof, at(45), true, false));
                    accept_b(&mut route, &mut feedback, at(46));
                }
                // The current admitted public terminal is unchanged; neither
                // a stale native producer nor a second public receipt can arm.
                assert_eq!(feedback.managed_terminal(new_key, b.request_id()), ManagedTerminalOrder::Replay);
                assert!(!route.consume_public_receipt(b, new_proof, at(47)));
                assert!(!route.admit(delayed, at(47)));
                assert!(route.pending(at(47)).is_none());
                assert!(route.active.is_none());
            }
        }
    }
    #[test]
    fn w53_shot_route_guard_hold_never_retargets_or_extends_ttl() {
        let t = Instant::now();
        let game_a = identity();
        let game_b = Identity { app: game_a.app + 1, revision: game_a.revision + 1, game_instance: game_a.game_instance + 1, ..game_a };
        let mut route = Route::default();

        // No initial route at TAKING.
        assert!(route.guard_hold(t).is_none());

        // A -> A succeeds once; replay cannot re-admit.
        route.publish(Some(game_a), t);
        let hold_a = route.guard_hold(t).unwrap();
        assert!(route.pending(t).is_none(), "TAKING snapshot is non-authorizing");
        let stamp_a = route.stamp_guard_hold(hold_a, t + Duration::from_millis(50)).unwrap();
        assert!(route.admit(stamp_a, t + Duration::from_millis(50)));
        assert_eq!(route.pending(t + Duration::from_millis(50)).map(|tk| tk.identity), Some(game_a));
        let tk = route.pending(t + Duration::from_millis(50)).unwrap();
        route.finish(tk);
        assert!(!route.admit(stamp_a, t + Duration::from_millis(50)));

        // A -> B and A -> None -> A and A -> B -> A reject the old hold.
        let hold_switch = route.guard_hold(t + Duration::from_millis(60)).unwrap();
        route.publish(Some(game_b), t + Duration::from_millis(70));
        assert!(route.stamp_guard_hold(hold_switch, t + Duration::from_millis(80)).is_none());
        route.publish(Some(game_a), t + Duration::from_millis(90));
        assert!(route.stamp_guard_hold(hold_switch, t + Duration::from_millis(95)).is_none());

        let hold_gap = route.guard_hold(t + Duration::from_millis(100)).unwrap();
        route.publish(None, t + Duration::from_millis(105));
        route.publish(Some(game_a), t + Duration::from_millis(110));
        assert!(route.stamp_guard_hold(hold_gap, t + Duration::from_millis(115)).is_none());

        // TAKING snapshot never extends ROOT_TTL.
        let t_ttl = t + Duration::from_millis(200);
        route.publish(Some(game_a), t_ttl);
        let hold_ttl = route.guard_hold(t_ttl + Duration::from_millis(300)).unwrap();
        assert!(route.stamp_guard_hold(hold_ttl, t_ttl + ROOT_TTL).is_none());

        // Fresh complete gesture on B succeeds once.
        let t_b = t_ttl + ROOT_TTL + Duration::from_millis(10);
        route.publish(Some(game_b), t_b);
        let hold_b = route.guard_hold(t_b).unwrap();
        let stamp_b = route.stamp_guard_hold(hold_b, t_b + Duration::from_millis(10)).unwrap();
        assert!(route.admit(stamp_b, t_b + Duration::from_millis(10)));
        assert_eq!(route.pending(t_b + Duration::from_millis(10)).map(|tk| tk.identity), Some(game_b));
    }
}
