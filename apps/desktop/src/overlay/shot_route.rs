//! One explicit screenshot request, bound to the last live ROOT authority.
//! Neither a renderer payload nor a compositor observation grants consent.
use std::sync::{Mutex, OnceLock, MutexGuard};
use std::sync::atomic::{AtomicBool,AtomicU64,Ordering};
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
    pending: Option<Ticket>,
    active: Option<(Ticket, RecordingScope, Instant, ActivePath)>,
}

impl Route {
    fn revoke(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.current = None;
        self.pending = None;
        self.active = None;
    }

    fn publish(&mut self, next: Option<Identity>, now: Instant) {
        if self.current.map(|(identity, _)| identity) != next
            || self.current.is_some_and(|(_, seen)| now.saturating_duration_since(seen) >= ROOT_TTL)
        {
            self.revoke();
        }
        self.current = next.map(|identity| (identity, now));
    }

    fn current_at(&self, now: Instant) -> Option<Identity> {
        self.current.filter(|(_, seen)| now.saturating_duration_since(*seen) < ROOT_TTL)
            .map(|(identity, _)| identity)
    }

    fn stamp(&mut self, now: Instant) -> Option<PadStamp> {
        let identity = self.current_at(now)?;
        self.serial = self.serial.checked_add(1)?;
        Some(PadStamp(Ticket { identity, generation: self.generation, serial: self.serial, requested: now }))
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

    /// Retire expired authority. True means ROOT must show "unavailable"
    /// rather than relying on the ordinary save worker to report the result.
    fn expire(&mut self, now: Instant) -> bool {
        if let Some(ticket) = self.pending && self.pending(now).is_none() {
            self.finish(ticket);
            return true;
        }
        if let Some((ticket, _, expires, path)) = self.active.as_ref() && now >= *expires {
            let (ticket, path) = (*ticket, *path);
            self.finish(ticket);
            // Native jobs already have a scoped CaptureWorker. Its receipt
            // drain reports success, failure or timeout once even after route
            // expiry. Public receipts instead require a still-live Route.
            return !matches!(path, ActivePath::Native);
        }
        false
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
pub(super) fn publish(identity: Option<Identity>, now: Instant) {
    if let Some(mut r)=try_route(){r.publish(identity,now);}
    else if !publication_snapshot(now).is_some_and(|p|Some(p.ticket.identity)==identity){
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
pub(super) fn expire(now: Instant) -> bool {
    try_route().is_some_and(|mut r| r.expire(now))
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
        assert!(!route.expire(before));
        assert!(route.allowed(ticket, &scope(), before));

        assert!(!route.expire(expires)); // No competing ROOT failure toast.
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
        assert!(pending.expire(t + REQUEST_TTL));
        assert!(!pending.expire(t + REQUEST_TTL));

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
            assert!(public.expire(t + CAPTURE_TTL));
            assert!(!public.expire(t + CAPTURE_TTL));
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
