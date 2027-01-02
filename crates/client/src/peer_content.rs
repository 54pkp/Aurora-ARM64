//! Steam's local-network transfer setting controls who may receive files *from*
//! this computer. It is never authorization to receive chunks from a peer.
//! The official clientSettings field is optional. Do not substitute preferences,
//! process presence, a CM packet or a locally echoed write for its readback.

use model::SteamId;
use std::{sync::{Arc, Mutex, Weak}, time::Duration};
use tokio::sync::{mpsc, oneshot, watch};

#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerContentMode { Off = 0, SameUser = 1, Friends = 2, AnyUser = 3 }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerContentOp { Read, Set(PeerContentMode) }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerContentReason {
    SessionChanged, Offline, StaleRequest, Busy, ManagedHostUnavailable, ReadOnly,
    MissingField, UnknownValue(i32), NoConfirmation, ReadbackMismatch, ReviewedSourceRequired,
}

impl PeerContentMode {
    /// Decode field 8004, not a receipt or a grant. Missing is not Off.
    pub fn from_client_settings(settings: &proto::webui::CMsgClientSettings) -> Result<Self, PeerContentReason> {
        OutboundField::observe(settings).mode()
    }
}

// Keep only this field across the actor/host boundary, never the rest of the client's settings.
#[derive(Clone, Copy)]
pub(super) struct OutboundField(Option<i32>);
impl OutboundField {
    pub(super) fn observe(settings: &proto::webui::CMsgClientSettings) -> Self { Self(settings.download_peer_content) }
    fn mode(self) -> Result<PeerContentMode, PeerContentReason> {
        match self.0 {
            Some(0) => Ok(PeerContentMode::Off), Some(1) => Ok(PeerContentMode::SameUser),
            Some(2) => Ok(PeerContentMode::Friends), Some(3) => Ok(PeerContentMode::AnyUser),
            Some(n) => Err(PeerContentReason::UnknownValue(n)),
            None => Err(PeerContentReason::MissingField),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerContentResult {
    /// Value read from the managed host, not a write confirmation.
    Observed(PeerContentMode),
    /// Same authenticated request was acknowledged and its subsequent readback matched.
    Applied(PeerContentMode),
    Unavailable(PeerContentReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerContentReceipt {
    pub owner: SteamId,
    pub login_epoch: u64,
    pub request_id: u64,
    pub op: PeerContentOp,
    pub result: PeerContentResult,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ticket { owner: SteamId, epoch: u64, id: u64, op: PeerContentOp }

/// Actor-produced evidence for an actual managed read. Cloning it for a
/// visible choice does not duplicate write authority: the Gate consumes the
/// single newest read ID and pins it to both revocable leases.
#[derive(Clone)]
pub struct PeerContentObservation {
    origin: Origin,
    read_id: u64,
    mode: PeerContentMode,
    writable: bool,
    actor: Weak<()>,
    source: Weak<()>,
}
impl PeerContentObservation {
    pub fn mode(&self) -> PeerContentMode { self.mode }
    pub fn current(&self) -> bool {
        self.actor.strong_count() != 0 && self.source.strong_count() != 0
    }
    pub fn writable(&self) -> bool { self.writable && self.current() }
}

pub struct PeerContentViewReceipt {
    pub receipt: PeerContentReceipt,
    pub observation: Option<PeerContentObservation>,
}

enum Reply {
    Legacy(oneshot::Sender<PeerContentReceipt>),
    View(oneshot::Sender<PeerContentViewReceipt>),
}
impl Reply {
    fn closed(&self) -> bool {
        match self { Self::Legacy(tx) => tx.is_closed(), Self::View(tx) => tx.is_closed() }
    }
}

#[derive(Clone)]
pub struct PeerContentRequest {
    ticket: Ticket,
    reply: Arc<Mutex<Option<Reply>>>,
    reviewed: Option<PeerContentObservation>,
}

impl PeerContentRequest {
    pub(super) fn new(owner: SteamId, epoch: u64, id: u64, op: PeerContentOp) -> Option<(Self, oneshot::Receiver<PeerContentReceipt>)> {
        if owner == 0 || epoch == 0 || id == 0 { return None; }
        let (reply, rx) = oneshot::channel();
        Some((Self { ticket: Ticket { owner, epoch, id, op }, reply: Arc::new(Mutex::new(Some(Reply::Legacy(reply)))), reviewed: None }, rx))
    }

    pub(super) fn new_view(owner: SteamId, epoch: u64, id: u64, op: PeerContentOp,
        reviewed: Option<PeerContentObservation>) -> Option<(Self, oneshot::Receiver<PeerContentViewReceipt>)> {
        if owner == 0 || epoch == 0 || id == 0 { return None; }
        match op {
            PeerContentOp::Read if reviewed.is_some() => return None,
            PeerContentOp::Set(_) if reviewed.as_ref().is_none_or(|r|
                !r.writable() || (r.origin.0, r.origin.1) != (owner, epoch)) => return None,
            _ => {}
        }
        let (reply, rx) = oneshot::channel();
        Some((Self { ticket: Ticket { owner, epoch, id, op },
            reply: Arc::new(Mutex::new(Some(Reply::View(reply)))), reviewed }, rx))
    }

    fn abandoned(&self) -> bool {
        self.reply.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_none_or(Reply::closed)
    }

    fn finish(&self, result: PeerContentResult, observation: Option<PeerContentObservation>) {
        if let Some(tx) = self.reply.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let Ticket { owner, epoch, id, op } = self.ticket;
            let receipt = PeerContentReceipt { owner, login_epoch: epoch, request_id: id, op, result };
            match tx {
                Reply::Legacy(tx) => { let _ = tx.send(receipt); }
                Reply::View(tx) => { let _ = tx.send(PeerContentViewReceipt { receipt, observation }); }
            }
        }
    }

    pub(super) fn reject(&self, why: PeerContentReason) { self.finish(PeerContentResult::Unavailable(why), None); }
}

// Startup-only transport seam, never a Client command or an extension
// capability. No authenticated provider ships in this checkout. An embedding
// host must independently authenticate the actual local clientSettings source
// and verify the exact actor request before binding it; the request itself is
// NOT a permission grant. The default Client starts and stays unbound.
type Origin = (SteamId, u64, u64);

#[derive(Clone)]
pub struct ManagedHostRequest {
    origin: Origin,
    actor: Weak<()>,
}
impl ManagedHostRequest {
    pub fn owner(&self) -> SteamId { self.origin.0 }
    pub fn login_epoch(&self) -> u64 { self.origin.1 }
    pub fn cm_generation(&self) -> u64 { self.origin.2 }
    pub fn current(&self) -> bool { self.actor.strong_count() != 0 }
}

struct ManagedBinding {
    request: ManagedHostRequest,
    source: Arc<()>,
    host: Host,
}

pub struct ManagedPeerContentSource {
    request: watch::Sender<Option<ManagedHostRequest>>,
    binding: watch::Receiver<Option<ManagedBinding>>,
}

/// Held only by the independently authorized host integration, not by Client
/// clones. No environment variable, local preference or CM hint can bind it.
pub struct ManagedPeerContentHost {
    request: watch::Receiver<Option<ManagedHostRequest>>,
    binding: watch::Sender<Option<ManagedBinding>>,
}
impl ManagedPeerContentSource {
    // Only the one owning engine may forward this source to a successor
    // login; the embedding code consumes the source at startup.
    pub(super) fn for_login(&self) -> Self {
        Self { request: self.request.clone(), binding: self.binding.clone() }
    }
    pub fn pair() -> (Self, ManagedPeerContentHost) {
        let (request, requests) = watch::channel(None);
        let (binding, bindings) = watch::channel(None);
        (Self { request, binding: bindings }, ManagedPeerContentHost { request: requests, binding })
    }
}
impl ManagedPeerContentHost {
    pub fn requested_scope(&self) -> Option<ManagedHostRequest> {
        self.request.borrow().clone().filter(ManagedHostRequest::current)
    }

    /// The trusted integration calls this only after establishing real
    /// authorized access for this exact owner/login/transport. A new binding
    /// replaces and revokes the prior one even at the same numeric origin.
    pub fn bind(&mut self, request: &ManagedHostRequest, writable: bool) -> Option<mpsc::Receiver<HostCall>> {
        let current = self.requested_scope()?;
        if current.origin != request.origin || !current.actor.ptr_eq(&request.actor) { return None; }
        let (tx, rx) = mpsc::channel(1);
        self.binding.send_replace(Some(ManagedBinding { request: current, source: Arc::new(()),
            host: Host { origin: request.origin, writable, tx } }));
        Some(rx)
    }
    pub fn revoke(&mut self) { self.binding.send_replace(None); }
}
impl Drop for ManagedPeerContentHost { fn drop(&mut self) { self.revoke(); } }

struct Host {
    origin: Origin,
    writable: bool,
    tx: mpsc::Sender<HostCall>,
}
pub struct HostCall {
    origin: Origin,
    ticket: Ticket,
    // Dedicated one-shot for this call. A generic settings change is not a write ACK.
    reply: oneshot::Sender<HostReply>,
    request: PeerContentRequest,
    actor: Weak<()>,
    source: Weak<()>,
}
impl HostCall {
    pub fn owner(&self) -> SteamId { self.origin.0 }
    pub fn login_epoch(&self) -> u64 { self.origin.1 }
    pub fn cm_generation(&self) -> u64 { self.origin.2 }
    pub fn request_id(&self) -> u64 { self.ticket.id }
    pub fn operation(&self) -> PeerContentOp { self.ticket.op }

    /// Recheck immediately before touching the real provider, including before
    /// a mutation and its separate post-confirmation read. A canceled receiver
    /// or either revoked lease makes this request unusable.
    pub fn current(&self) -> bool {
        !self.reply.is_closed() && !self.request.abandoned()
            && self.actor.strong_count() != 0 && self.source.strong_count() != 0
    }

    /// Supply only an actual authenticated read after this specific request.
    pub fn observed(self, settings: &proto::webui::CMsgClientSettings) -> bool {
        self.current() && self.ticket.op == PeerContentOp::Read
            && self.reply.send(HostReply::Read(OutboundField::observe(settings))).is_ok()
    }
    /// Called only after the actual host independently acknowledged this
    /// mutation AND a subsequent authenticated read. Sending a command,
    /// echoing the requested value, or a generic notification is not an ACK.
    pub fn confirmed_then_read(self, settings: &proto::webui::CMsgClientSettings) -> bool {
        self.current() && matches!(self.ticket.op, PeerContentOp::Set(_))
            && self.reply.send(HostReply::ConfirmedThenRead(OutboundField::observe(settings))).is_ok()
    }
    pub fn failed(self) { let _ = self.reply.send(HostReply::Failed); }
}
pub(super) enum HostReply {
    /// Authenticated read after this query, or after an independently confirmed mutation.
    Read(OutboundField),
    ConfirmedThenRead(OutboundField),
    Failed,
}
struct Pending {
    origin: Origin,
    request: PeerContentRequest,
    reply: oneshot::Receiver<HostReply>,
    deadline: tokio::time::Instant,
}

#[derive(Default)]
pub(super) struct Gate {
    floor: Option<(Origin, u64)>,
    host: Option<Host>,
    pending: Option<Pending>,
    managed: Option<ManagedPeerContentSource>,
    actor: Option<(Origin, Arc<()>)>,
    source_lease: Weak<()>,
    binding_token: Option<Arc<()>>,
    latest_read: Option<u64>,
}

impl Drop for Gate {
    fn drop(&mut self) { self.retire(); }
}

impl Gate {
    pub(super) fn with_managed(source: Option<ManagedPeerContentSource>) -> Self {
        let mut gate = Self::default();
        gate.managed = source;
        gate
    }

    fn retire_binding(&mut self) {
        if let Some(p) = self.pending.take() { p.request.reject(PeerContentReason::SessionChanged); }
        self.host = None;
        self.source_lease = Weak::new();
        self.binding_token = None;
        self.latest_read = None;
    }
    pub(super) fn retire(&mut self) {
        self.retire_binding();
        self.actor = None;
        if let Some(source) = &self.managed { source.request.send_replace(None); }
        self.floor = None;
    }

    fn sync_managed(&mut self, origin: Origin, live: bool) {
        if self.managed.is_none() { return; }
        if !live || origin.0 == 0 || origin.1 == 0 { self.retire(); return; }
        if self.actor.as_ref().is_none_or(|(old,_)| *old != origin) {
            self.retire();
            let actor = Arc::new(());
            self.managed.as_ref().unwrap().request.send_replace(Some(ManagedHostRequest {
                origin, actor: Arc::downgrade(&actor),
            }));
            self.actor = Some((origin, actor));
        }
        let actor = Arc::downgrade(&self.actor.as_ref().unwrap().1);
        let next = self.managed.as_mut().unwrap().binding.borrow_and_update().as_ref()
            .filter(|b| b.host.origin == origin && b.request.actor.ptr_eq(&actor) && !b.host.tx.is_closed())
            .map(|b| (Arc::downgrade(&b.source), Host {
                origin, writable: b.host.writable, tx: b.host.tx.clone(),
            }));
        if let Some((lease, host)) = next {
            if self.host.is_none() || !lease.ptr_eq(&self.source_lease) {
                self.retire_binding();
                self.source_lease = lease;
                self.binding_token = Some(Arc::new(()));
                self.host = Some(host);
            }
        } else {
            self.retire_binding();
        }
    }

    pub(super) fn submit(&mut self, req: PeerContentRequest, owner: SteamId, epoch: u64, cm_generation: u64, live: bool) {
        use PeerContentReason as R;
        let origin = (owner, epoch, cm_generation);
        let ticket = req.ticket;
        if req.abandoned() { return; }
        if ticket.owner != owner || ticket.epoch != epoch { return req.reject(R::SessionChanged); }
        if !live { self.retire(); return req.reject(R::Offline); }
        if self.floor.is_some_and(|(last, _)| last != origin) { self.retire(); }
        self.sync_managed(origin, live);
        if self.floor.is_some_and(|(_, id)| ticket.id <= id) { return req.reject(R::StaleRequest); }
        self.floor = Some((origin, ticket.id));
        if self.pending.is_some() { return req.reject(R::Busy); }
        let Some(host) = self.host.as_ref().filter(|h| h.origin == origin) else { return req.reject(R::ManagedHostUnavailable); };
        if matches!(ticket.op, PeerContentOp::Set(_)) && !host.writable { return req.reject(R::ReadOnly); }
        let actor = self.binding_token.as_ref().map_or_else(Weak::new, Arc::downgrade);
        if self.managed.is_some() && matches!(ticket.op, PeerContentOp::Set(_)) {
            let valid = req.reviewed.as_ref().is_some_and(|r| r.writable()
                && r.origin == origin && self.latest_read == Some(r.read_id)
                && r.actor.ptr_eq(&actor) && r.source.ptr_eq(&self.source_lease));
            if !valid { return req.reject(R::ReviewedSourceRequired); }
        }
        self.latest_read = None;
        let (tx, reply) = oneshot::channel();
        match host.tx.try_send(HostCall { origin, ticket, reply: tx, request: req.clone(),
            actor, source: self.source_lease.clone() }) {
            Ok(()) => self.pending = Some(Pending { origin, request: req, reply,
                deadline: tokio::time::Instant::now() + Duration::from_secs(5) }),
            Err(mpsc::error::TrySendError::Full(_)) => req.reject(R::Busy),
            Err(mpsc::error::TrySendError::Closed(_)) => req.reject(R::ManagedHostUnavailable),
        }
    }

    pub(super) async fn next(&mut self) -> HostReply {
        let Some(p) = self.pending.as_mut() else { return std::future::pending().await; };
        let wait = tokio::time::timeout_at(p.deadline, &mut p.reply);
        let received = if let Some(source) = &mut self.managed {
            tokio::select! {
                reply = wait => Some(reply),
                _ = source.binding.changed() => None,
            }
        } else { Some(wait.await) };
        match received {
            Some(Ok(Ok(reply))) => reply, _ => HostReply::Failed,
        }
    }

    pub(super) fn complete(&mut self, reply: HostReply, owner: SteamId, epoch: u64, cm_generation: u64, live: bool) {
        use PeerContentReason as R;
        let origin = (owner, epoch, cm_generation);
        self.sync_managed(origin, live);
        let Some(p) = self.pending.take() else { return; };
        if !live || origin != p.origin { return p.request.reject(R::SessionChanged); }
        if p.request.abandoned() { return; }
        let result = match (p.request.ticket.op, reply) {
            (PeerContentOp::Read, HostReply::Read(s)) => s.mode().map(PeerContentResult::Observed),
            (PeerContentOp::Set(want), HostReply::ConfirmedThenRead(s)) => s.mode()
                .and_then(|actual| if actual == want { Ok(PeerContentResult::Applied(actual)) } else { Err(R::ReadbackMismatch) }),
            _ => Err(R::NoConfirmation),
        };
        let result = result.unwrap_or_else(PeerContentResult::Unavailable);
        let observation = if let PeerContentResult::Observed(mode) = result
            && let (Some(actor), Some(host)) = (&self.binding_token, &self.host)
            && self.source_lease.strong_count() != 0
        {
            self.latest_read = Some(p.request.ticket.id);
            Some(PeerContentObservation { origin, read_id: p.request.ticket.id, mode,
                writable: host.writable, actor: Arc::downgrade(actor), source: self.source_lease.clone() })
        } else { None };
        p.request.finish(result, observation);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PeerContentMode::*;
    use PeerContentOp::{Read, Set};
    use PeerContentReason as R;
    use PeerContentResult::{Applied, Observed, Unavailable};

    fn message(n: Option<i32>) -> Box<proto::webui::CMsgClientSettings> {
        Box::new(proto::webui::CMsgClientSettings { download_peer_content: n, ..Default::default() })
    }
    fn field(n: Option<i32>) -> OutboundField { OutboundField::observe(&message(n)) }
    fn user(id: u64, op: PeerContentOp) -> (PeerContentRequest, oneshot::Receiver<PeerContentReceipt>) {
        PeerContentRequest::new(7, 13, id, op).unwrap()
    }
    // The sole host constructor is a synthetic, in-memory test fixture.
    fn bound(writable: bool) -> (Gate, mpsc::Receiver<HostCall>) {
        let (tx, rx) = mpsc::channel(1);
        let mut gate = Gate::default();
        gate.host = Some(Host { origin: (7, 13, 0), writable, tx });
        (gate, rx)
    }
    #[test]
    fn official_outbound_values_preserve_absent_and_unknown() {
        for (i, m) in [(0, Off), (1, SameUser), (2, Friends), (3, AnyUser)] {
            assert_eq!(PeerContentMode::from_client_settings(&message(Some(i))), Ok(m));
        }
        assert_eq!(PeerContentMode::from_client_settings(&message(None)), Err(R::MissingField));
        assert_eq!(PeerContentMode::from_client_settings(&message(Some(5))), Err(R::UnknownValue(5)));
    }
    #[test]
    fn no_host_never_reads_or_writes_even_for_a_valid_login() {
        let mut g = Gate::default();
        for (id, op, owner, epoch, live, why) in [
            (50, Set(Off), 99, 13, true, R::SessionChanged), (50, Read, 7, 12, true, R::SessionChanged),
            (1, Read, 7, 13, false, R::Offline), (1, Read, 7, 13, true, R::ManagedHostUnavailable),
            (1, Set(Friends), 7, 13, true, R::StaleRequest), (2, Set(Off), 7, 13, true, R::ManagedHostUnavailable),
        ] {
            let (req, mut rx) = user(id, op);
            g.submit(req, owner, epoch, 0, live);
            assert_eq!(rx.try_recv().unwrap(), PeerContentReceipt { owner: 7, login_epoch: 13,
                request_id: id, op, result: Unavailable(why) });
        }
    }
    #[tokio::test]
    async fn verified_read_and_confirmed_write_are_different() {
        let (mut g, mut host) = bound(true);
        for (id, op, observed, expected) in [
            (1, Read, HostReply::Read(field(Some(1))), Observed(SameUser)),
            (2, Set(Friends), HostReply::Read(field(Some(2))), Unavailable(R::NoConfirmation)),
            (3, Set(AnyUser), HostReply::ConfirmedThenRead(field(Some(1))), Unavailable(R::ReadbackMismatch)),
            (4, Set(Off), HostReply::ConfirmedThenRead(field(None)), Unavailable(R::MissingField)),
            (5, Set(Off), HostReply::ConfirmedThenRead(field(Some(0))), Applied(Off)),
        ] {
            let (req, mut rx) = user(id, op);
            g.submit(req, 7, 13, 0, true);
            let call = host.try_recv().unwrap();
            assert_eq!((call.origin, call.ticket.id, call.ticket.op), ((7,13,0),id,op));
            assert!(matches!(rx.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
            assert!(call.reply.send(observed).is_ok());
            let reply = g.next().await;
            g.complete(reply, 7, 13, 0, true);
            assert_eq!(rx.try_recv().unwrap().result, expected);
        }
    }
    #[tokio::test]
    async fn revocation_or_read_only_host_cannot_apply() {
        let (mut g, mut host) = bound(false);
        let (r, mut original) = user(1, Set(AnyUser));
        g.submit(r, 7, 13, 0, true);
        assert_eq!(original.try_recv().unwrap().result, Unavailable(R::ReadOnly));
        assert!(host.try_recv().is_err());
        let (r, mut old) = user(2, Read);
        g.submit(r, 7, 13, 0, true);
        let call = host.try_recv().unwrap();
        assert!(call.reply.send(HostReply::Read(field(Some(3)))).is_ok());
        let reply = g.next().await;
        g.complete(reply, 7, 13, 1, true);
        assert_eq!(old.try_recv().unwrap().result, Unavailable(R::SessionChanged));
        let (r, mut old) = user(3, Read);
        g.submit(r, 7, 13, 0, true);
        let call = host.try_recv().unwrap();
        g.retire();
        assert!(call.reply.send(HostReply::Read(field(Some(3)))).is_err());
        assert_eq!(old.try_recv().unwrap().result, Unavailable(R::SessionChanged));
    }

    // This is only the outbound-settings boundary, never a transfer-progress
    // projection. A disconnected host or another owner's receipt cannot be
    // treated as evidence of the current authenticated client's settings.
    #[tokio::test]
    async fn retired_outbound_host_cannot_supply_reconnected_session() {
        let (mut g, mut old_host) = bound(true);
        let (old, mut old_rx) = user(9, Read);
        g.submit(old, 7, 13, 0, true);
        let old_call = old_host.try_recv().unwrap();
        assert_eq!((old_call.origin, old_call.ticket.id), ((7, 13, 0), 9));

        // An unrelated owner can reuse the same numeric request identifier.
        // It must not affect the locally pending request or its receipt.
        let (other, mut other_rx) = PeerContentRequest::new(8, 13, 9, Read).unwrap();
        g.submit(other, 7, 13, 0, true);
        assert_eq!(other_rx.try_recv().unwrap(), PeerContentReceipt {
            owner: 8, login_epoch: 13, request_id: 9, op: Read,
            result: Unavailable(R::SessionChanged),
        });
        assert!(matches!(old_rx.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
        assert!(old_host.try_recv().is_err());

        // On disconnect the original receiver must become unavailable now,
        // not after an old source supplies an otherwise valid field.
        let (off, mut off_rx) = user(10, Read);
        g.submit(off, 7, 13, 0, false);
        assert_eq!(off_rx.try_recv().unwrap().result, Unavailable(R::Offline));
        assert_eq!(old_rx.try_recv().unwrap().result, Unavailable(R::SessionChanged));
        assert!(old_call.reply.send(HostReply::Read(field(Some(3)))).is_err());

        let (reconnect, mut reconnect_rx) = user(1, Read);
        g.submit(reconnect, 7, 13, 1, true);
        assert_eq!(reconnect_rx.try_recv().unwrap().result, Unavailable(R::ManagedHostUnavailable));

        // A synthetic new host, not the old one, can answer a new request.
        // This constructor remains test-only, as in bound().
        let (tx, mut fresh_host) = mpsc::channel(1);
        g.host = Some(Host { origin: (7, 13, 1), writable: false, tx });
        let (fresh, mut fresh_rx) = user(2, Read);
        g.submit(fresh, 7, 13, 1, true);
        let fresh_call = fresh_host.try_recv().unwrap();
        assert_eq!((fresh_call.origin, fresh_call.ticket.id), ((7, 13, 1), 2));
        assert!(fresh_call.reply.send(HostReply::Read(field(Some(1)))).is_ok());
        let reply = g.next().await;
        g.complete(reply, 7, 13, 1, true);
        assert_eq!(fresh_rx.try_recv().unwrap(), PeerContentReceipt {
            owner: 7, login_epoch: 13, request_id: 2, op: Read,
            result: Observed(SameUser),
        });
    }

    fn view(id:u64, op:PeerContentOp, review:Option<PeerContentObservation>) ->
        (PeerContentRequest,oneshot::Receiver<PeerContentViewReceipt>) {
        PeerContentRequest::new_view(7,13,id,op,review).unwrap()
    }

    #[tokio::test]
    async fn managed_scope_read_confirm_write_refresh_and_legacy_denial() {
        let (source,mut adapter)=ManagedPeerContentSource::pair();
        let mut gate=Gate::with_managed(Some(source));
        let (first,mut result)=view(1,Read,None);
        gate.submit(first,7,13,0,true);
        assert_eq!(result.try_recv().unwrap().receipt.result,Unavailable(R::ManagedHostUnavailable));
        let offer=adapter.requested_scope().unwrap();
        assert_eq!((offer.owner(),offer.login_epoch(),offer.cm_generation()),(7,13,0));
        let mut host=adapter.bind(&offer,true).unwrap();
        let (legacy,mut rx)=user(2,Set(AnyUser));
        gate.submit(legacy,7,13,0,true);
        assert_eq!(rx.try_recv().unwrap().result,Unavailable(R::ReviewedSourceRequired));
        assert!(host.try_recv().is_err());
        let (read,mut rx)=view(3,Read,None);
        gate.submit(read,7,13,0,true);
        let call=host.try_recv().unwrap();
        assert!(call.current());
        assert_eq!((call.owner(),call.login_epoch(),call.cm_generation(),call.request_id(),call.operation()),(7,13,0,3,Read));
        assert!(call.observed(&message(Some(1))));
        let r=gate.next().await;gate.complete(r,7,13,0,true);
        let receipt=rx.try_recv().unwrap();
        assert_eq!(receipt.receipt.result,Observed(SameUser));
        let reviewed=receipt.observation.unwrap();
        assert!(reviewed.current()&&reviewed.writable());
        assert_eq!(reviewed.mode(),SameUser);
        let (write,mut rx)=view(4,Set(Friends),Some(reviewed.clone()));
        gate.submit(write,7,13,0,true);
        let call=host.try_recv().unwrap();
        // Sending a read-only/echo receipt never confirms a mutation.
        assert!(!call.observed(&message(Some(2))));
        let r=gate.next().await;gate.complete(r,7,13,0,true);
        assert_eq!(rx.try_recv().unwrap().receipt.result,Unavailable(R::NoConfirmation));
        let (repeat,mut rx)=view(5,Set(Friends),Some(reviewed));
        gate.submit(repeat,7,13,0,true);
        assert_eq!(rx.try_recv().unwrap().receipt.result,Unavailable(R::ReviewedSourceRequired));
        assert!(host.try_recv().is_err());
        let (read,mut rx)=view(6,Read,None);
        gate.submit(read,7,13,0,true);
        assert!(host.try_recv().unwrap().observed(&message(Some(1))));
        let r=gate.next().await;gate.complete(r,7,13,0,true);
        let reviewed=rx.try_recv().unwrap().observation.unwrap();
        let (write,mut rx)=view(7,Set(Friends),Some(reviewed));
        gate.submit(write,7,13,0,true);
        assert!(host.try_recv().unwrap().confirmed_then_read(&message(Some(2))));
        let r=gate.next().await;gate.complete(r,7,13,0,true);
        let receipt=rx.try_recv().unwrap();
        assert_eq!(receipt.receipt.result,Applied(Friends));
        assert!(receipt.observation.is_none(),"write confirmation is not a new selection grant");
        let (refresh,mut rx)=view(8,Read,None);
        gate.submit(refresh,7,13,0,true);
        assert!(host.try_recv().unwrap().observed(&message(Some(2))));
        let r=gate.next().await;gate.complete(r,7,13,0,true);
        assert_eq!(rx.try_recv().unwrap().observation.unwrap().mode(),Friends);
    }

    #[tokio::test]
    async fn managed_revoke_old_generation_and_read_only_are_fail_closed() {
        let (source,mut adapter)=ManagedPeerContentSource::pair();
        let mut gate=Gate::with_managed(Some(source));
        let (req,mut rx)=view(1,Read,None);gate.submit(req,7,13,0,true);
        assert_eq!(rx.try_recv().unwrap().receipt.result,Unavailable(R::ManagedHostUnavailable));
        let old=adapter.requested_scope().unwrap();
        let mut host=adapter.bind(&old,true).unwrap();
        let (req,mut rx)=view(2,Read,None);gate.submit(req,7,13,0,true);
        let call=host.try_recv().unwrap();
        assert!(call.observed(&message(Some(2))));
        let r=gate.next().await;gate.complete(r,7,13,0,true);
        let reviewed=rx.try_recv().unwrap().observation.unwrap();
        let (write,mut rx)=view(3,Set(Off),Some(reviewed.clone()));
        gate.submit(write,7,13,0,true);
        let stale=host.try_recv().unwrap();
        adapter.revoke();
        assert!(!reviewed.current() && !stale.current());
        assert!(!stale.confirmed_then_read(&message(Some(0))));
        let r=gate.next().await;gate.complete(r,7,13,0,true);
        assert_eq!(rx.try_recv().unwrap().receipt.result,Unavailable(R::SessionChanged));
        gate.retire();
        assert!(!old.current() && adapter.bind(&old,true).is_none());
        let (req,mut rx)=view(1,Read,None);
        gate.submit(req,7,13,1,true);
        assert_eq!(rx.try_recv().unwrap().receipt.result,Unavailable(R::ManagedHostUnavailable));
        let new=adapter.requested_scope().unwrap();
        assert_eq!(new.cm_generation(),1);
        assert!(adapter.bind(&old,true).is_none());
        let mut host=adapter.bind(&new,false).unwrap();
        let (req,mut rx)=view(2,Read,None);gate.submit(req,7,13,1,true);
        assert!(host.try_recv().unwrap().observed(&message(Some(1))));
        let r=gate.next().await;gate.complete(r,7,13,1,true);
        let observation=rx.try_recv().unwrap().observation.unwrap();
        assert!(observation.current()&&!observation.writable());
        assert!(PeerContentRequest::new_view(7,13,3,Set(AnyUser),Some(observation.clone())).is_none());
        let (raw,mut rx)=user(3,Set(AnyUser));gate.submit(raw,7,13,1,true);
        assert_eq!(rx.try_recv().unwrap().result,Unavailable(R::ReadOnly));
        assert!(host.try_recv().is_err());
        // Same-origin rebind invalidates an otherwise current observation.
        let mut fresh=adapter.bind(&new,true).unwrap();
        assert!(!observation.current());
        let (req,mut rx)=view(4,Read,None);gate.submit(req,7,13,1,true);
        let pending=fresh.try_recv().unwrap();
        drop(rx);
        assert!(!pending.current());
        assert!(!pending.observed(&message(Some(3))));
        let r=gate.next().await;gate.complete(r,7,13,1,true);
        // After a revoked read, a new explicit request still works.
        let (req,mut rx)=view(5,Read,None);gate.submit(req,7,13,1,true);
        assert!(fresh.try_recv().unwrap().observed(&message(Some(1))));
        let r=gate.next().await;gate.complete(r,7,13,1,true);
        assert_eq!(rx.try_recv().unwrap().receipt.result,Observed(SameUser));
    }

    #[tokio::test]
    async fn managed_provider_readback_mismatch_and_same_origin_rebind() {
        let (source,mut adapter)=ManagedPeerContentSource::pair();
        let mut gate=Gate::with_managed(Some(source));
        let (req,mut rx)=view(1,Read,None);gate.submit(req,7,13,0,true);
        assert_eq!(rx.try_recv().unwrap().receipt.result,Unavailable(R::ManagedHostUnavailable));
        let offer=adapter.requested_scope().unwrap();
        let mut host=adapter.bind(&offer,true).unwrap();
        let (req,mut rx)=view(2,Read,None);gate.submit(req,7,13,0,true);
        assert!(host.try_recv().unwrap().observed(&message(Some(1))));
        let r=gate.next().await;gate.complete(r,7,13,0,true);
        let review=rx.try_recv().unwrap().observation.unwrap();
        let (req,mut rx)=view(3,Set(AnyUser),Some(review));
        gate.submit(req,7,13,0,true);
        assert!(host.try_recv().unwrap().confirmed_then_read(&message(Some(1))));
        let r=gate.next().await;gate.complete(r,7,13,0,true);
        assert_eq!(rx.try_recv().unwrap().receipt.result,Unavailable(R::ReadbackMismatch));
        let (req,mut rx)=view(4,Read,None);gate.submit(req,7,13,0,true);
        let old=host.try_recv().unwrap();
        let _new=adapter.bind(&offer,true).unwrap();
        assert!(!old.current());
        assert!(!old.observed(&message(Some(3))));
        let r=gate.next().await;gate.complete(r,7,13,0,true);
        assert_eq!(rx.try_recv().unwrap().receipt.result,Unavailable(R::SessionChanged));
    }
}
