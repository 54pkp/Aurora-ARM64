//! Defensive, explicit, current-owner QAM group-reading admission.
//! No automatic query, URL/navigation action, account mutation or secret projection.
use crate::{State, state::Phase};
use model::SteamId;
use net::{Connection, Packet, emsg, eresult};
use prost::encoding::{self, WireType, DecodeContext};
use std::{sync::{Arc, Mutex, Weak, atomic::{AtomicBool, AtomicU64, Ordering}},
    time::{Duration, Instant, SystemTime}};
use tokio::sync::oneshot;

const READ: &str = "Parental.GetParentalSettings#1";
const MAX_BODY: usize = 64 * 1024;
const REQUEST_TTL: Duration = Duration::from_secs(12);
const READBACK_TTL: Duration = Duration::from_secs(5);
const URL_PROOF_TTL: Duration = Duration::from_secs(2);
const COMMUNITY: u32 = 1 << 2; // public Community feature qR=2

// Deliberately declare only the current owner: no other protocol fields.
#[derive(Clone, PartialEq, prost::Message)]
struct ReadOwnSettings {
    #[prost(fixed64, optional, tag="10")]
    steamid: Option<u64>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct GroupReadScope {
    owner: SteamId,
    login_epoch: u64,
    connection_floor: u64,
    visit: u64,
}
impl std::fmt::Debug for GroupReadScope {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {f.write_str("GroupReadScope(<current visit>)")}
}
impl GroupReadScope {
    pub fn owner(self) -> SteamId { self.owner }
    pub fn login_epoch(self) -> u64 { self.login_epoch }
    pub fn visit(self) -> u64 { self.visit }
    fn valid(self) -> bool { self.owner != 0 && self.login_epoch != 0 && self.visit != 0 }
    pub(super) fn current(self, state: &State, visit: u64) -> bool {
        self.valid() && self.visit == visit && self.owner == state.steam_id
            && self.login_epoch == state.launch_epoch
            && self.connection_floor == state.connection_attempt_floor
            && state.phase == Phase::LoggedIn && state.online()
            && state.connection_attempt.is_none() && state.catalog_license_epoch == self.login_epoch
            && state.account != "demo" && !state.account.is_empty()
            && !crate::offline::is_ephemeral(self.owner)
    }
    pub fn capture(state: &State, visit: u64) -> Option<Self> {
        let scope = Self { owner: state.steam_id, login_epoch: state.launch_epoch,
            connection_floor: state.connection_attempt_floor, visit };
        scope.current(state, visit).then_some(scope)
    }
}

/// Status is a report, not permission to navigate. Only the one-shot consumer
/// below can use a current observation with independent local and URL guards.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GroupReadStatus {
    NotRequested, Pending, UnrestrictedReported, CommunityReported,
    Restricted, Unknown, Offline, SessionChanged, Expired, Busy, Failed, Consumed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Projection {
    Unrestricted,
    Community { features: u32 },
}
impl Projection {
    fn status(self) -> GroupReadStatus {
        match self {
            Self::Unrestricted => GroupReadStatus::UnrestrictedReported,
            Self::Community { .. } => GroupReadStatus::CommunityReported,
        }
    }
    fn permits(self, feature: u8) -> bool {
        // Current independent URL classification is mandatory. Zero/unknown
        // and the public generic-block feature (15) are not evidence.
        if !(1..=16).contains(&feature) || feature == 15 { return false; }
        match self {
            Self::Unrestricted => true,
            Self::Community { features } => features & COMMUNITY != 0
                && features & (1u32 << feature) != 0,
        }
    }
}

fn invalid() -> GroupReadStatus { GroupReadStatus::Unknown }
fn take_message<'a>(rest: &mut &'a [u8], ty: WireType) -> Result<&'a [u8], GroupReadStatus> {
    if ty != WireType::LengthDelimited { return Err(invalid()); }
    let n = encoding::decode_varint(rest).map_err(|_| invalid())?;
    let len = usize::try_from(n).map_err(|_| invalid())?;
    if len > rest.len() { return Err(invalid()); }
    let (value, tail) = (*rest).split_at(len);
    *rest = tail;
    Ok(value)
}
fn fixed64(rest: &mut &[u8], ty: WireType) -> Result<u64, GroupReadStatus> {
    if ty != WireType::SixtyFourBit || rest.len() < 8 { return Err(invalid()); }
    let (value, tail) = (*rest).split_at(8);
    *rest = tail;
    Ok(u64::from_le_bytes(value.try_into().map_err(|_| invalid())?))
}
fn varint(rest: &mut &[u8], ty: WireType) -> Result<u64, GroupReadStatus> {
    if ty != WireType::Varint { return Err(invalid()); }
    encoding::decode_varint(rest).map_err(|_| invalid())
}
fn boolean(rest: &mut &[u8], ty: WireType) -> Result<bool, GroupReadStatus> {
    match varint(rest, ty)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(invalid()),
    }
}
fn skip(rest: &mut &[u8], tag: u32, ty: WireType) -> Result<(), GroupReadStatus> {
    // Unknown fields remain wire-opaque; never de/serialize, retain or log
    // their values. Reject groups rather than walk nested unknown fields.
    match ty {
        WireType::StartGroup | WireType::EndGroup => Err(invalid()),
        _ => encoding::skip_field(ty, tag, rest, DecodeContext::default()).map_err(|_| invalid()),
    }
}

fn decode_settings(mut body: &[u8], owner: SteamId) -> Result<Projection, GroupReadStatus> {
    if owner == 0 || body.len() > MAX_BODY { return Err(invalid()); }
    let mut settings = None;
    while !body.is_empty() {
        let (tag, ty) = encoding::decode_key(&mut body).map_err(|_| invalid())?;
        if tag == 1 {
            if settings.is_some() { return Err(invalid()); }
            settings = Some(take_message(&mut body, ty)?);
        } else { return Err(invalid()); } // response schema only has the settings message
    }
    let Some(mut body) = settings else { return Err(invalid()); };
    let (mut id, mut enabled, mut features, mut site_lock) = (None, None, None, None);
    while !body.is_empty() {
        let (tag, ty) = encoding::decode_key(&mut body).map_err(|_| invalid())?;
        match tag {
            1 if id.is_none() => id = Some(fixed64(&mut body, ty)?),
            9 if enabled.is_none() => enabled = Some(boolean(&mut body, ty)?),
            10 if features.is_none() => features = Some(u32::try_from(varint(&mut body, ty)?).map_err(|_| invalid())?),
            12 if site_lock.is_none() => site_lock = Some(boolean(&mut body, ty)?),
            1 | 9 | 10 | 12 => return Err(invalid()), // duplicates cannot substitute authority
            _ => skip(&mut body, tag, ty)?,
        }
    }
    let (Some(id), Some(enabled), Some(features), Some(site_lock)) = (id, enabled, features, site_lock)
        else { return Err(invalid()); };
    if id != owner { return Err(GroupReadStatus::SessionChanged); }
    if site_lock { return Err(GroupReadStatus::Restricted); }
    if !enabled { return Ok(Projection::Unrestricted); }
    if features & COMMUNITY == 0 { return Err(GroupReadStatus::Restricted); }
    // No temporary unlock, role, password or other settings are consulted.
    // Community alone still is not URL permission or a navigation grant.
    Ok(Projection::Community { features })
}

fn reply_policy(packet: &Packet, owner: SteamId) -> Result<Projection, GroupReadStatus> {
    if packet.header.steamid.is_some_and(|id| id != 0 && id != owner) {
        return Err(GroupReadStatus::SessionChanged);
    }
    if packet.emsg != emsg::SERVICE_METHOD_RESPONSE
        || !packet.header.jobid_target.is_some_and(|job| job != 0 && job != u64::MAX)
        || packet.header.target_job_name.as_ref().is_some_and(|name| !name.is_empty() && name != READ) {
        return Err(invalid());
    }
    match packet.header.eresult {
        Some(eresult::OK) => decode_settings(&packet.body, owner),
        Some(eresult::ACCESS_DENIED | eresult::ACCOUNT_LOGON_DENIED) => Err(GroupReadStatus::Restricted),
        Some(eresult::EXPIRED | eresult::LOGGED_IN_ELSEWHERE | eresult::LOGON_SESSION_REPLACED) => Err(GroupReadStatus::SessionChanged),
        Some(_) => Err(GroupReadStatus::Failed),
        None => Err(invalid()),
    }
}
fn live(conn: &Connection, owner: SteamId) -> bool {
    owner != 0 && conn.steam_id() == owner && conn.is_logged_on() && !conn.is_closed()
}

/// Any authenticated parental change notification revokes only. Its raw body
/// is never inspected; future versions cannot grant or trigger another read.
pub(super) fn changed_hint(packet: &Packet, owner: SteamId) -> bool {
    owner != 0 && packet.emsg == emsg::SERVICE_METHOD
        && packet.header.target_job_name().starts_with("ParentalClient.Notify")
        && packet.header.steamid.is_none_or(|id| id == 0 || id == owner)
}

#[derive(Clone, Copy)]
struct Clock { mono: Instant, wall: SystemTime }
impl Clock {
    fn now() -> Self { Self { mono: Instant::now(), wall: SystemTime::now() } }
    fn remaining(self, earlier: Self, ttl: Duration) -> Option<Duration> {
        let elapsed = self.mono.checked_duration_since(earlier.mono)?
            .max(self.wall.duration_since(earlier.wall).ok()?);
        ttl.checked_sub(elapsed).filter(|left| !left.is_zero())
    }
    fn fresh(self, earlier: Self, ttl: Duration) -> bool { self.remaining(earlier, ttl).is_some() }
}
pub(crate) type Wake = dyn Fn() + Send + Sync + 'static;
type Transport = dyn Fn() -> bool + Send + Sync + 'static;
struct Inner {
    generation: AtomicU64,
    active: AtomicBool,
    wake: Mutex<Option<Weak<Wake>>>,
}
impl Inner {
    fn notify(&self) {
        let wake = self.wake.lock().ok().and_then(|slot| slot.as_ref().and_then(Weak::upgrade));
        if let Some(wake) = wake { wake(); }
    }
}
/// Owned by an actual authenticated Online transport, not a global cache.
pub(super) struct Lane(Arc<Inner>);
impl Default for Lane {
    fn default() -> Self {
        Self(Arc::new(Inner { generation: AtomicU64::new(1), active: AtomicBool::new(false), wake: Mutex::new(None) }))
    }
}
#[derive(Clone)]
struct Admission { lane: Arc<Inner>, generation: u64, transport: Arc<Transport> }
impl Admission {
    fn current(&self) -> bool {
        self.generation != 0 && self.lane.generation.load(Ordering::Acquire) == self.generation
            && (self.transport)()
    }
}
struct Permit { admission: Admission }
impl Drop for Permit {
    fn drop(&mut self) { self.admission.lane.active.store(false, Ordering::Release); }
}
impl Drop for Lane {
    fn drop(&mut self) {
        self.0.generation.store(0, Ordering::Release);
        self.0.notify();
    }
}
impl Lane {
    fn advance(&self) -> Option<u64> {
        let previous = self.0.generation.fetch_update(Ordering::AcqRel, Ordering::Acquire,
            |old| if old == 0 { None } else { Some(old.checked_add(1).unwrap_or(0)) }).ok()?;
        previous.checked_add(1)
    }
    pub(super) fn changed(&self) { let _ = self.advance(); self.0.notify(); }
    pub(super) fn retire(&mut self) { *self = Self::default(); }
    fn admit(&self, wake: &Arc<Wake>, transport: Arc<Transport>) -> Option<Permit> {
        if !transport() { return None; }
        if self.0.active.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return None;
        }
        // An explicit new read invalidates every prior decision. Do not
        // reserve a second flight or wait for a pending worker.
        let generation = self.advance();
        self.0.notify();
        let Some(generation) = generation else {
            self.0.active.store(false, Ordering::Release);
            return None;
        };
        if let Ok(mut slot) = self.0.wake.lock() { *slot = Some(Arc::downgrade(wake)); }
        Some(Permit { admission: Admission { lane: self.0.clone(), generation, transport } })
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Ticket { scope: GroupReadScope, sequence: u64 }
struct Reply {
    ticket: Ticket,
    started: Clock,
    observed: Clock,
    result: Result<Projection, GroupReadStatus>,
    admission: Option<Admission>,
}
type ReplyTx = oneshot::Sender<Reply>;
/// Constructed only by the explicit visit read path. Future actor command
/// wiring may clone it, but only the first claimant can obtain its sender.
#[derive(Clone)]
pub struct GroupReadRequest {
    ticket: Ticket,
    started: Clock,
    lifetime: Weak<()>,
    reply: Arc<Mutex<Option<ReplyTx>>>,
    wake: Arc<Wake>,
}
impl std::fmt::Debug for GroupReadRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GroupReadRequest(<scoped readonly>)")
    }
}
impl GroupReadRequest {
    fn claim(&self) -> Option<ReplyTx> { self.reply.lock().ok()?.take() }
    fn current(&self, now: Clock) -> bool {
        self.ticket.scope.valid() && self.ticket.sequence != 0 && self.lifetime.strong_count() != 0
            && now.fresh(self.started, REQUEST_TTL)
    }
    fn finish(&self, tx: ReplyTx, result: Result<Projection, GroupReadStatus>, admission: Option<Admission>) {
        if tx.send(Reply { ticket: self.ticket, started: self.started, observed: Clock::now(),
            result, admission }).is_ok() { (self.wake)(); }
    }
    pub(crate) fn reject(&self, reason: GroupReadStatus) {
        if let Some(tx) = self.claim() { self.finish(tx, Err(reason), None); }
    }
}

fn current(request: &GroupReadRequest, admission: &Admission, conn: &Connection) -> bool {
    request.current(Clock::now()) && admission.current() && live(conn, request.ticket.scope.owner)
}
/// Sole dormant actor-side submission seam. The later explicit user command
/// must pass the current Online owner's identity/epoch and this Online lane.
/// No call site, timer, poll, startup or parental notification submits it here.
pub(super) fn submit(conn: Connection, lane: &Lane, request: GroupReadRequest,
    owner: SteamId, epoch: u64, online: bool, allowed: bool) {
    let Some(tx) = request.claim() else { return; };
    let scope = request.ticket.scope;
    let rejection = if !scope.valid() || scope.owner != owner || scope.login_epoch != epoch {
        Some(GroupReadStatus::SessionChanged)
    } else if !allowed || crate::offline::is_ephemeral(owner) {
        Some(GroupReadStatus::Restricted)
    } else if !online || !live(&conn, owner) { Some(GroupReadStatus::Offline) }
    else if !request.current(Clock::now()) || tx.is_closed() { Some(GroupReadStatus::Expired) }
    else { None };
    if let Some(reason) = rejection { request.finish(tx, Err(reason), None); return; }
    let bound_conn = conn.clone();
    let transport: Arc<Transport> = Arc::new(move || live(&bound_conn, owner));
    let Some(permit) = lane.admit(&request.wake, transport) else {
        request.finish(tx, Err(GroupReadStatus::Busy), None);
        return;
    };
    tokio::spawn(async move {
        let admission = permit.admission.clone();
        let remaining = Clock::now().remaining(request.started, REQUEST_TTL);
        let result = if !current(&request, &admission, &conn) || tx.is_closed() || remaining.is_none() {
            Err(GroupReadStatus::Expired)
        } else {
            // request_with is the authenticated job path used by chat_policy.
            // call_packet can select a non-authenticated method on logoff;
            // never permit that fallback or any arbitrary method/owner.
            let result = tokio::time::timeout(remaining.unwrap(), async {
                let header = proto::CMsgProtoBufHeader {
                    target_job_name: Some(READ.into()), steamid: Some(owner), ..Default::default()
                };
                conn.request_with(emsg::SERVICE_METHOD_CALL_FROM_CLIENT, header,
                    &ReadOwnSettings { steamid: Some(owner) }).await
            }).await;
            if !current(&request, &admission, &conn) || tx.is_closed() { Err(GroupReadStatus::Expired) }
            else { match result {
                Ok(Ok(packet)) => reply_policy(&packet, owner),
                Ok(Err(net::Error::Disconnected)) => Err(GroupReadStatus::Offline),
                Ok(Err(net::Error::Timeout)) | Err(_) => Err(GroupReadStatus::Expired),
                Ok(Err(_)) => Err(GroupReadStatus::Failed),
            } }
        };
        drop(permit); // releases flight before waking exact visit
        request.finish(tx, result, Some(admission));
    });
}

// Strict normal/unrestricted path is distinct from the existing classified
// feature consumer. CommunityReported is NOT enough and no feature number,
// anonymous URL fallback, or temporary unlock is ever manufactured here.
fn require_unrestricted(projection: Projection) -> Result<(),GroupReadStatus> {
    match projection {
        Projection::Unrestricted=>Ok(()),
        Projection::Community{..}=>Err(GroupReadStatus::Restricted),
    }
}

/// Independently confirmed fixed URL plus actual unrestricted/no-site-lock
/// report for this owner. Fields are private to the signed policy module;
/// transport cannot mint permission from a Read, another feature or a bool.
pub(crate) struct UnrestrictedBoardPermission {
    owner: SteamId,
    endpoint: crate::market::big_picture_reader::FixedBoardUrl,
}
impl UnrestrictedBoardPermission {
    pub(crate) fn into_endpoint(self,owner:SteamId)
        ->Option<crate::market::big_picture_reader::FixedBoardUrl> {
        (owner!=0 && self.owner==owner).then_some(self.endpoint)
    }
}

/// Exact explicit current GroupReadVisit request, sharing its one-shot claim,
/// signed wire policy and Online lane. Local admission is represented by the
/// actual visit lifetime; native caller must revoke it immediately on loss.
pub(super) fn submit_board(conn:Connection,lane:&Lane,request:super::group_board::Request,
    owner:SteamId,epoch:u64,online:bool,allowed:bool,cache:crate::market::WebCache,
    refresh:String) {
    use super::group_board::{BoardFailure, Live, Ready};
    use crate::market::big_picture_reader as reader;
    let Some(tx)=request.claim() else{return;};
    let policy=&request.policy;
    let Some(policy_tx)=policy.claim() else {
        request.finish(tx,Err(BoardFailure::Admission(GroupReadStatus::Expired)));return;
    };
    let scope=policy.ticket.scope;
    let rejection=if !scope.valid() || scope.owner!=owner || scope.login_epoch!=epoch {
        Some(GroupReadStatus::SessionChanged)
    } else if !allowed || crate::offline::is_ephemeral(owner) {
        Some(GroupReadStatus::Restricted)
    } else if !online || !live(&conn,owner) {
        Some(GroupReadStatus::Offline)
    } else if !policy.current(Clock::now()) || tx.is_closed() || policy_tx.is_closed() {
        Some(GroupReadStatus::Expired)
    } else {None};
    if let Some(reason)=rejection {
        policy.finish(policy_tx,Err(reason),None);
        request.finish(tx,Err(BoardFailure::Admission(reason)));return;
    }
    // Positive endpoint evidence is separately checked from the parent policy.
    let Some(endpoint)=reader::FixedBoardUrl::new(request.read) else {
        policy.finish(policy_tx,Err(GroupReadStatus::Restricted),None);
        request.finish(tx,Err(BoardFailure::Admission(GroupReadStatus::Restricted)));return;
    };
    let bound_conn=conn.clone();
    let transport:Arc<Transport>=Arc::new(move||live(&bound_conn,owner));
    let Some(permit)=lane.admit(&policy.wake,transport) else {
        policy.finish(policy_tx,Err(GroupReadStatus::Busy),None);
        request.finish(tx,Err(BoardFailure::Admission(GroupReadStatus::Busy)));return;
    };
    tokio::spawn(async move {
        let policy=&request.policy;
        let admission=permit.admission.clone();
        let valid=||current(policy,&admission,&conn) && !tx.is_closed() && !policy_tx.is_closed();
        // A revocation drops the actual request future (including any awaited
        // body) at the next short cancellation check, not merely its UI result.
        // No timer initiates I/O, retry, or a new parental read.
        let result={
        let cancelled=async {
            while valid() {tokio::time::sleep(Duration::from_millis(25)).await;}
        };
        let work=async {
            if !valid(){return Err(BoardFailure::Unavailable);}
            let header=proto::CMsgProtoBufHeader{target_job_name:Some(READ.into()),steamid:Some(owner),
                ..Default::default()};
            let packet=conn.request_with(emsg::SERVICE_METHOD_CALL_FROM_CLIENT,header,
                &ReadOwnSettings{steamid:Some(owner)}).await.map_err(|e|BoardFailure::Admission(match e {
                    net::Error::Disconnected=>GroupReadStatus::Offline,
                    net::Error::Timeout=>GroupReadStatus::Expired,
                    _=>GroupReadStatus::Failed,
                }))?;
            if !valid(){return Err(BoardFailure::Unavailable);}
            let projection=reply_policy(&packet,owner).map_err(BoardFailure::Admission)?;
            require_unrestricted(projection).map_err(BoardFailure::Admission)?;
            let permission=UnrestrictedBoardPermission{owner,endpoint};
            let observed=Clock::now();
            let fresh=||valid() && Clock::now().fresh(observed,READBACK_TTL);
            // Only this fresh explicit unrestricted route may acquire the
            // existing managed authenticated Web; no credential parsing,
            // new sign-in flow, anonymous fallback or retry is provided.
            if !fresh(){return Err(BoardFailure::Unavailable);}
            let web=crate::market::web(&conn,owner,&refresh,&cache).await
                .map_err(|_|BoardFailure::Unavailable)?;
            let request_live=||fresh() && reader::current(&cache,owner,&web);
            if !request_live(){return Err(BoardFailure::Unavailable);}
            let page=reader::fetch(&web,permission,&request_live).await.map_err(BoardFailure::Endpoint)?;
            if !request_live(){return Err(BoardFailure::Unavailable);}
            let used=Arc::downgrade(&web);
            let cache=cache.clone();let admission=admission.clone();
            let proof:Arc<Live>=Arc::new(move||admission.current()
                && used.upgrade().is_some_and(|web|reader::current(&cache,owner,&web)));
            let proof_for_first=proof.clone();
            let fresh:Arc<Live>=Arc::new(move||proof_for_first() && Clock::now().fresh(observed,READBACK_TTL));
            Ok(Ready{page,current:proof,fresh})
        };
        match Clock::now().remaining(policy.started,REQUEST_TTL) {
            Some(left)=>tokio::select! {
                biased;
                _=cancelled=>Err(BoardFailure::Unavailable),
                result=tokio::time::timeout(left,work)=>result.unwrap_or(Err(BoardFailure::Unavailable)),
            },
            None=>Err(BoardFailure::Unavailable),
        }
        };
        let result=match result {
            Ok(ready) if valid() && (ready.fresh)()=>Ok(ready),
            Ok(_)=>Err(BoardFailure::Unavailable),
            Err(reason)=>Err(reason),
        };
        let scope_result=match &result {
            Ok(_)=>Ok(Projection::Unrestricted),
            Err(BoardFailure::Admission(reason))=>Err(*reason),
            _=>Err(GroupReadStatus::Failed),
        };
        drop(permit);
        // No raw policy or body in either receipt; only inert typed Page.
        // Send the original signed-scope receipt before the dependent board.
        policy.finish(policy_tx,scope_result,Some(admission));
        request.finish(tx,result);
    });
}

struct Pending { ticket: Ticket, started: Clock, _lifetime: Arc<()>, rx: oneshot::Receiver<Reply> }

/// The independent URL owner must produce an exact matching feature
/// classification *and* a positive current URL permission. No such producer
/// is connected by this module. A raw URL, Community bit, or role is not proof.
#[derive(Clone, Copy)]
pub struct VerifiedGroupUrl { scope: GroupReadScope, feature: u8, observed: Clock }
impl VerifiedGroupUrl {
    /// Only the future trusted client URL permission path may mint this
    /// after its independent actual admission. No UI/default constructor.
    pub(crate) fn from_verified_current_url(scope: GroupReadScope, feature: u8) -> Option<Self> {
        Self::from_verified_current_url_at(scope, feature, Clock::now())
    }
    fn from_verified_current_url_at(scope: GroupReadScope, feature: u8, observed: Clock) -> Option<Self> {
        (scope.valid() && (1..=16).contains(&feature) && feature != 15).then_some(Self { scope, feature, observed })
    }
}

/// Short-lived one-shot observation for exactly one currently authenticated
/// visit. Creation/status/revoke/Drop never send a packet.
pub struct GroupReadVisit {
    scope: GroupReadScope,
    sequence: u64,
    pending: Option<Pending>,
    cached: Option<Reply>,
    last: GroupReadStatus,
    retired: bool,
    wake: Option<Arc<Wake>>,
}
impl GroupReadVisit {
    pub fn new(state: &State, visit: u64) -> Option<Self> {
        let scope = GroupReadScope::capture(state, visit)?;
        Some(Self { scope, sequence: 0, pending: None, cached: None, last: GroupReadStatus::NotRequested,
            retired: false, wake: None })
    }
    pub fn scope(&self) -> GroupReadScope { self.scope }
    pub fn revoke(&mut self) {
        self.pending = None; self.cached = None; self.wake = None;
        self.retired = true; self.last = GroupReadStatus::SessionChanged;
    }
    fn begin_at(&mut self, state: &State, visit: u64, wake: Arc<Wake>, now: Clock) -> Option<GroupReadRequest> {
        if self.status_at(state, visit, now) == GroupReadStatus::Pending || self.retired
            || !self.scope.current(state, visit) { return None; }
        let sequence = self.sequence.checked_add(1)?;
        let ticket = Ticket { scope: self.scope, sequence };
        let (tx, rx) = oneshot::channel();
        let owner = Arc::new(());
        let request = GroupReadRequest { ticket, started: now, lifetime: Arc::downgrade(&owner),
            reply: Arc::new(Mutex::new(Some(tx))), wake: wake.clone() };
        self.sequence = sequence; self.cached = None; self.last = GroupReadStatus::Pending;
        self.wake = Some(wake);
        self.pending = Some(Pending { ticket, started: now, _lifetime: owner, rx });
        Some(request)
    }
    /// The later Client command may call this only on an explicit gesture.
    pub(crate) fn begin(&mut self, state: &State, visit: u64, wake: Arc<Wake>) -> Option<GroupReadRequest> {
        self.begin_at(state, visit, wake, Clock::now())
    }
    fn reply_live(&self, reply: &Reply, now: Clock) -> bool {
        reply.ticket == (Ticket { scope: self.scope, sequence: self.sequence })
            && reply.admission.as_ref().is_some_and(Admission::current)
            && now.fresh(reply.started, REQUEST_TTL) && now.fresh(reply.observed, READBACK_TTL)
    }
    fn status_at(&mut self, state: &State, visit: u64, now: Clock) -> GroupReadStatus {
        if self.retired { return self.last; }
        if !self.scope.current(state, visit) { self.revoke(); return self.last; }
        if let Some(pending) = self.pending.as_mut() {
            if !now.fresh(pending.started, REQUEST_TTL) {
                self.pending = None; self.last = GroupReadStatus::Expired;
            } else {
                match pending.rx.try_recv() {
                    Ok(reply) => {
                        let same = pending.ticket == reply.ticket;
                        self.pending = None;
                        if same {
                            match reply.result {
                                Ok(_) => self.cached = Some(reply),
                                Err(reason) => self.last = reason,
                            }
                        } else { self.last = GroupReadStatus::SessionChanged; }
                    },
                    Err(oneshot::error::TryRecvError::Empty) => return GroupReadStatus::Pending,
                    Err(oneshot::error::TryRecvError::Closed) => {
                        self.pending = None; self.last = GroupReadStatus::Failed;
                    }
                }
            }
        }
        if let Some(reply) = self.cached.as_ref() {
            if self.reply_live(reply, now) {
                if let Ok(projection) = reply.result { return projection.status(); }
            }
            self.cached = None; self.last = GroupReadStatus::Expired;
        }
        self.last
    }
    pub fn status(&mut self, state: &State, visit: u64) -> GroupReadStatus {
        self.status_at(state, visit, Clock::now())
    }
    /// A later explicit same-visit read entry must invoke actual current local
    /// family/PIN and independent fixed-group URL guards here, not reuse a
    /// reported status. Missing/blocked URL proof consumes the observation
    /// and denies. This never itself opens, fetches or sends anything.
    pub fn consume(&mut self, state: &State, visit: u64,
        local_family_pin_allowed: impl FnOnce(GroupReadScope) -> bool,
        current_url: impl FnOnce(GroupReadScope) -> Option<VerifiedGroupUrl>) -> bool {
        self.consume_at(state, visit, local_family_pin_allowed, current_url, Clock::now)
    }
    fn consume_at(&mut self, state: &State, visit: u64,
        local: impl FnOnce(GroupReadScope) -> bool,
        url: impl FnOnce(GroupReadScope) -> Option<VerifiedGroupUrl>,
        clock: impl Fn() -> Clock) -> bool {
        if !matches!(self.status_at(state, visit, clock()),
            GroupReadStatus::UnrestrictedReported | GroupReadStatus::CommunityReported) { return false; }
        let Some(reply) = self.cached.take() else { return false; };
        let Ok(projection) = reply.result else { return false; };
        let scope = self.scope;
        self.retired = true; self.last = GroupReadStatus::Consumed; self.wake = None;
        // Both checks run without any admission/actor mutex. Validate the
        // exact live lane again after the independent checks, before grant.
        if !local(scope) || !self.reply_live(&reply, clock()) { return false; }
        let Some(proof) = url(scope) else { return false; };
        let now = clock();
        proof.scope == scope && projection.permits(proof.feature)
            && proof.observed.fresh(reply.observed, REQUEST_TTL)
            && now.fresh(proof.observed, URL_PROOF_TTL)
            && scope.current(state, visit) && self.reply_live(&reply, now)
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;
    use crate::{Event, Link};

    fn wrap(fields: &[u8]) -> Vec<u8> {
        assert!(fields.len() < 128);
        let mut out = vec![0x0a, fields.len() as u8];
        out.extend_from_slice(fields);
        out
    }
    fn fields(owner: u64, enabled: u8, features: u8, site_lock: u8) -> Vec<u8> {
        let mut out = vec![0x09];
        out.extend(owner.to_le_bytes());
        out.extend([0x48, enabled, 0x50, features, 0x60, site_lock]);
        out
    }
    fn clock_after(now: Clock, seconds: u64) -> Clock {
        Clock { mono: now.mono + Duration::from_secs(seconds),
            wall: now.wall + Duration::from_secs(seconds) }
    }
    const TEST_OWNER: SteamId = 76_561_198_000_074_217;
    fn state() -> State {
        let mut state = State::default();
        state.apply(&Event::ConnectingScoped { attempt: 9 });
        state.apply(&Event::LoggedIn { steam_id: TEST_OWNER, account: "synthetic".into() });
        state.apply(&Event::LaunchEpoch { owner: TEST_OWNER, epoch: 3 });
        state.apply(&Event::Link(Link::Online));
        assert!(state.connection_attempt.is_none());
        assert_eq!(state.connection_attempt_floor, 9);
        assert_eq!(state.catalog_license_epoch, 3);
        state
    }
    fn completed(state: &State, lane: &Lane, projection: Projection, now: Clock) -> GroupReadVisit {
        completed_with_transport(state,lane,projection,now,Arc::new(||true))
    }
    fn completed_with_transport(state:&State,lane:&Lane,projection:Projection,now:Clock,transport:Arc<Transport>)->GroupReadVisit {
        let mut visit = GroupReadVisit::new(state, 11).unwrap();
        let req = visit.begin_at(state, 11, Arc::new(|| {}), now).unwrap();
        let permit = lane.admit(&req.wake,transport).unwrap();
        let admission = permit.admission.clone();
        let tx = req.claim().unwrap();
        assert!(req.clone().claim().is_none());
        drop(permit);
        assert!(tx.send(Reply { ticket: req.ticket, started: now, observed: now,
            result: Ok(projection), admission: Some(admission) }).is_ok());
        visit
    }

    #[test]
    fn w52_group_board_positive_reply_requires_exact_live_policy_and_web_witness() {
        use crate::session::group_board::{GroupBoardVisit,LocalAccess,LocalGate,BoardStatus,Ready,Live};
        use crate::hub::big_picture_topics::{Read,Language,Page,TopicPage};
        let s=state();let now=Clock::now();let lane=Lane::default();
        let a=LocalAccess{normal_visible_entry:LocalGate::Clear,family:LocalGate::Clear,pin:LocalGate::Clear,
            oobe:LocalGate::Clear,kiosk:LocalGate::Clear,remote_lock:LocalGate::Clear};
        let read=Read::root(Language::from_steam("english").unwrap());
        let mut visit=GroupBoardVisit::new(&s,11,a).unwrap();
        let req=visit.begin(&s,11,read,a,Arc::new(||{})).unwrap();
        let permit=lane.admit(&req.policy.wake,Arc::new(||true)).unwrap();
        let admission=permit.admission.clone();
        let policy_tx=req.policy.claim().unwrap();
        let board_tx=req.claim().unwrap();
        let web_live=Arc::new(AtomicBool::new(true));let witness=web_live.clone();
        let proof:Arc<Live>=Arc::new(move||admission.current() && witness.load(Ordering::Acquire));
        let fresh=proof.clone();
        let page=Page::Topics(TopicPage{read,total:0,rows:vec![],next:None,has_more:false});
        assert!(policy_tx.send(Reply{ticket:req.policy.ticket,started:now,observed:now,
            result:Ok(Projection::Unrestricted),admission:Some(permit.admission.clone())}).is_ok());
        req.finish(board_tx,Ok(Ready{page,current:proof,fresh}));
        drop(permit);
        assert!(matches!(visit.poll(&s,11,read,a),BoardStatus::Ready(Page::Topics(p)) if p.total==0));
        web_live.store(false,Ordering::Release);
        assert!(matches!(visit.poll(&s,11,read,a),BoardStatus::Failed(_)));
        assert!(visit.begin(&s,11,read,a,Arc::new(||{})).is_none());
    }

    #[test]
    fn w52_group_board_only_unrestricted_is_permission_candidate() {
        assert!(require_unrestricted(Projection::Unrestricted).is_ok());
        assert_eq!(require_unrestricted(Projection::Community{features:u32::MAX}),
            Err(GroupReadStatus::Restricted));
        assert_eq!(decode_settings(&wrap(&fields(7,0,0,1)),7),Err(GroupReadStatus::Restricted));
    }

    #[test]
    fn w52_group_read_exact_wire_minimal_projection_never_defaults() {
        let owner=7u64;
        let req=ReadOwnSettings { steamid: Some(owner) };
        let mut wire=vec![0x51];wire.extend(owner.to_le_bytes());
        assert_eq!(req.encode_to_vec(),wire);

        let unrestricted=fields(owner,0,0,0);
        assert_eq!(decode_settings(&wrap(&unrestricted),owner),Ok(Projection::Unrestricted));
        assert_eq!(decode_settings(&wrap(&fields(owner,1,4,0)),owner),
            Ok(Projection::Community{features:4}));
        for denied in [fields(owner,1,0,0),fields(owner,1,8,0),
            fields(owner,1,4,1),fields(owner,0,4,1)] {
            assert_eq!(decode_settings(&wrap(&denied),owner),Err(GroupReadStatus::Restricted));
        }
        assert_eq!(decode_settings(&wrap(&fields(8,0,0,0)),owner),Err(GroupReadStatus::SessionChanged));
        assert_eq!(decode_settings(&wrap(&fields(0,0,0,0)),owner),Err(GroupReadStatus::SessionChanged));
        assert_eq!(decode_settings(&wrap(&unrestricted),0),Err(GroupReadStatus::Unknown));
        assert_eq!(decode_settings(&[],owner),Err(GroupReadStatus::Unknown));
        assert_eq!(decode_settings(&wrap(&[]),owner),Err(GroupReadStatus::Unknown));

        // All four fields are explicitly present, not inferred from proto defaults.
        for (start,end) in [(0,9),(9,11),(11,13),(13,15)] {
            let mut missing=unrestricted.clone();
            missing.drain(start..end);
            assert_eq!(decode_settings(&wrap(&missing),owner),Err(GroupReadStatus::Unknown));
        }
        for (start,end) in [(0,9),(9,11),(11,13),(13,15)] {
            let mut duplicate=unrestricted.clone();
            duplicate.extend_from_slice(&unrestricted[start..end]);
            assert_eq!(decode_settings(&wrap(&duplicate),owner),Err(GroupReadStatus::Unknown));
        }
        for invalid_fields in [fields(owner,2,4,0),fields(owner,0,4,2)] {
            assert_eq!(decode_settings(&wrap(&invalid_fields),owner),Err(GroupReadStatus::Unknown));
        }
        let mut bad=unrestricted.clone();bad[0]=0x08;
        assert_eq!(decode_settings(&wrap(&bad),owner),Err(GroupReadStatus::Unknown));
        let mut bad=unrestricted.clone();bad[11]=0x52; // wrong wire type
        assert_eq!(decode_settings(&wrap(&bad),owner),Err(GroupReadStatus::Unknown));
        let mut wide=unrestricted[..11].to_vec();wide.extend([0x50,0x80,0x80,0x80,0x80,0x10,0x60,0]);
        assert_eq!(decode_settings(&wrap(&wide),owner),Err(GroupReadStatus::Unknown));
        let mut duplicate_container=wrap(&unrestricted);duplicate_container.extend([0x0a,0]);
        assert_eq!(decode_settings(&duplicate_container,owner),Err(GroupReadStatus::Unknown));
        let mut unknown_outer=wrap(&unrestricted);unknown_outer.extend([0x10,1]);
        assert_eq!(decode_settings(&unknown_outer,owner),Err(GroupReadStatus::Unknown));
        assert_eq!(decode_settings(&[0x0a,0x7f,0],owner),Err(GroupReadStatus::Unknown));
        assert_eq!(decode_settings(&vec![0;MAX_BODY+1],owner),Err(GroupReadStatus::Unknown));

        // Unknown length-delimited bytes skipped without interpreting contents.
        let mut opaque=unrestricted.clone();opaque.extend([0x3a,3,0xff,0x80,0xff]);
        assert_eq!(decode_settings(&wrap(&opaque),owner),Ok(Projection::Unrestricted));
        opaque.extend([0x43,0x44]); // unknown group wire is refused
        assert_eq!(decode_settings(&wrap(&opaque),owner),Err(GroupReadStatus::Unknown));
    }

    #[test]
    fn w52_group_read_envelope_and_parental_hints_are_only_revocation() {
        let mut p=Packet{emsg:emsg::SERVICE_METHOD_RESPONSE,
            header:proto::CMsgProtoBufHeader{steamid:Some(7),eresult:Some(eresult::OK),
                target_job_name:Some(READ.into()),jobid_target:Some(5),..Default::default()},
            body:wrap(&fields(7,0,0,0))};
        assert_eq!(reply_policy(&p,7),Ok(Projection::Unrestricted));
        p.header.jobid_target=None;
        assert_eq!(reply_policy(&p,7),Err(GroupReadStatus::Unknown));
        p.header.jobid_target=Some(5);p.header.steamid=Some(8);
        assert_eq!(reply_policy(&p,7),Err(GroupReadStatus::SessionChanged));
        p.header.steamid=Some(7);p.header.eresult=Some(eresult::ACCESS_DENIED);
        assert_eq!(reply_policy(&p,7),Err(GroupReadStatus::Restricted));
        p.header.eresult=None;
        assert_eq!(reply_policy(&p,7),Err(GroupReadStatus::Unknown));
        p.header.eresult=Some(eresult::OK);p.header.target_job_name=Some("Other.Read#1".into());
        assert_eq!(reply_policy(&p,7),Err(GroupReadStatus::Unknown));
        p.emsg=emsg::SERVICE_METHOD;p.body=vec![0xff,0xff];
        for method in ["ParentalClient.NotifySettingsChange#1","ParentalClient.NotifyLock#1",
            "ParentalClient.NotifyUnlock#1","ParentalClient.NotifyPlaytimeUsed#1",
            "ParentalClient.NotifySettingsChange#2"] {
            p.header.target_job_name=Some(method.into());
            assert!(changed_hint(&p,7));
            assert!(!changed_hint(&p,8));
            assert!(reply_policy(&p,7).is_err());
        }
        p.header.target_job_name=Some("Parental.GetParentalSettings#1".into());
        assert!(!changed_hint(&p,7));

        let wake:Arc<Wake>=Arc::new(||{});
        let mut lane=Lane::default();
        let permit=lane.admit(&wake,Arc::new(||true)).unwrap();
        assert!(permit.admission.current());
        assert!(lane.admit(&wake,Arc::new(||true)).is_none());
        lane.changed();
        assert!(!permit.admission.current());
        assert!(lane.admit(&wake,Arc::new(||true)).is_none(),"no overlap on a notification");
        drop(permit);
        let next=lane.admit(&wake,Arc::new(||true)).unwrap();
        lane.retire();
        assert!(!next.admission.current(),"same-account connection reset revokes old lane");
        let new=lane.admit(&wake,Arc::new(||true)).unwrap();
        drop(lane);
        assert!(!new.admission.current(),"Online owner drop revokes outstanding decisions");
    }

    #[test]
    fn w52_group_read_explicit_one_shot_same_visit_url_and_local_gates() {
        let state=state();let now=Clock::now();let lane=Lane::default();
        let mut inert=GroupReadVisit::new(&state,11).unwrap();
        assert_eq!(inert.status_at(&state,11,now),GroupReadStatus::NotRequested);
        assert!(!inert.consume_at(&state,11,|_|panic!("no read"),|_|panic!("no read"),||now));
        let mut pending=GroupReadVisit::new(&state,11).unwrap();
        let request=pending.begin_at(&state,11,Arc::new(||{}),now).unwrap();
        assert!(request.current(now));
        assert!(pending.begin_at(&state,11,Arc::new(||{}),now).is_none());
        pending.revoke();
        assert!(!request.current(now));
        assert!(pending.begin_at(&state,11,Arc::new(||{}),now).is_none());

        let verified=|s|VerifiedGroupUrl::from_verified_current_url_at(s,2,now);
        let mut valid=completed(&state,&lane,Projection::Unrestricted,now);
        assert_eq!(valid.status_at(&state,11,now),GroupReadStatus::UnrestrictedReported);
        assert!(valid.consume_at(&state,11,|_|true,verified,||now));
        assert!(!valid.consume_at(&state,11,|_|true,verified,||now));
        assert_eq!(valid.status_at(&state,11,now),GroupReadStatus::Consumed);
        let mut no_local=completed(&state,&lane,Projection::Unrestricted,now);
        assert!(!no_local.consume_at(&state,11,|_|false,|_|panic!("local denied"),||now));
        let mut no_url=completed(&state,&lane,Projection::Community{features:COMMUNITY},now);
        assert!(!no_url.consume_at(&state,11,|_|true,|_|None,||now));
        let mut unknown_feature=completed(&state,&lane,Projection::Community{features:u32::MAX},now);
        assert!(!unknown_feature.consume_at(&state,11,|_|true,|s|VerifiedGroupUrl::from_verified_current_url_at(s,15,now),||now));
        let mut wrong_feature=completed(&state,&lane,Projection::Community{features:COMMUNITY},now);
        assert!(!wrong_feature.consume_at(&state,11,|_|true,|s|VerifiedGroupUrl::from_verified_current_url_at(s,3,now),||now));
        let mut both=completed(&state,&lane,Projection::Community{features:COMMUNITY | (1<<3)},now);
        assert!(both.consume_at(&state,11,|_|true,|s|VerifiedGroupUrl::from_verified_current_url_at(s,3,now),||now));
        let mut wrong_visit=completed(&state,&lane,Projection::Unrestricted,now);
        assert!(!wrong_visit.consume_at(&state,11,|_|true,|mut s|{s.visit=12;verified(s)},||now));
        let mut stale_url=completed(&state,&lane,Projection::Unrestricted,now);
        assert!(!stale_url.consume_at(&state,11,|_|true,verified,||clock_after(now,2)));
        let mut mid_check=completed(&state,&lane,Projection::Unrestricted,now);
        assert!(!mid_check.consume_at(&state,11,|_|{lane.changed();true},verified,||now));
    }

    #[test]
    fn w52_group_read_clock_reconnect_and_revoked_receipts_fail_closed() {
        let mut state=state();let now=Clock::now();let lane=Lane::default();
        let mut waiting=GroupReadVisit::new(&state,11).unwrap();
        let pending=waiting.begin_at(&state,11,Arc::new(||{}),now).unwrap();
        assert_eq!(waiting.status_at(&state,11,clock_after(now,12)),GroupReadStatus::Expired);
        assert!(!pending.current(clock_after(now,12)));
        let mut expiry=completed(&state,&lane,Projection::Unrestricted,now);
        assert_eq!(expiry.status_at(&state,11,clock_after(now,5)),GroupReadStatus::Expired);
        let mut rollback=completed(&state,&lane,Projection::Unrestricted,now);
        let backwards=Clock{mono:now.mono,wall:now.wall-Duration::from_secs(1)};
        assert_eq!(rollback.status_at(&state,11,backwards),GroupReadStatus::Expired);
        let connected=Arc::new(AtomicBool::new(true));let proof=connected.clone();
        let mut socket_lost=completed_with_transport(&state,&lane,Projection::Unrestricted,now,
            Arc::new(move||proof.load(Ordering::Acquire)));
        connected.store(false,Ordering::Release);
        assert_eq!(socket_lost.status_at(&state,11,now),GroupReadStatus::Expired);
        let mut old=completed(&state,&lane,Projection::Unrestricted,now);
        lane.changed();
        assert_eq!(old.status_at(&state,11,now),GroupReadStatus::Expired);
        let mut older=completed(&state,&lane,Projection::Unrestricted,now);
        let mut new=completed(&state,&lane,Projection::Unrestricted,now);
        assert_eq!(older.status_at(&state,11,now),GroupReadStatus::Expired);
        assert_eq!(new.status_at(&state,12,now),GroupReadStatus::SessionChanged);

        let mut prior=completed(&state,&lane,Projection::Unrestricted,now);
        state.apply(&Event::LoggedIn{steam_id:TEST_OWNER,account:"synthetic".into()});
        assert!(GroupReadScope::capture(&state,11).is_none());
        state.apply(&Event::Link(Link::Online));
        assert!(GroupReadScope::capture(&state,11).is_none());
        assert_eq!(prior.status_at(&state,11,now),GroupReadStatus::SessionChanged);
        state.apply(&Event::LaunchEpoch{owner:TEST_OWNER,epoch:4});
        assert!(GroupReadScope::capture(&state,12).is_some());
        assert!(!prior.consume_at(&state,11,|_|true,|s|VerifiedGroupUrl::from_verified_current_url_at(s,2,now),||now));
        state.account="demo".into();
        assert!(GroupReadScope::capture(&state,12).is_none());
        state.account.clear();
        assert!(GroupReadScope::capture(&state,12).is_none());
    }
}
