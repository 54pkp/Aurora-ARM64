//! Steam's local-network transfer setting controls who may receive files *from*
//! this computer. It is never authorization to receive chunks from a peer.
//! The official clientSettings field is optional. Do not substitute preferences,
//! process presence, a CM packet or a locally echoed write for its readback.

use model::SteamId;
use std::{sync::{Arc, Mutex}, time::Duration};
use tokio::sync::{mpsc, oneshot};

#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerContentMode { Off = 0, SameUser = 1, Friends = 2, AnyUser = 3 }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerContentOp { Read, Set(PeerContentMode) }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerContentReason {
    SessionChanged, Offline, StaleRequest, Busy, ManagedHostUnavailable, ReadOnly,
    MissingField, UnknownValue(i32), NoConfirmation, ReadbackMismatch,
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

#[derive(Clone)]
pub struct PeerContentRequest {
    ticket: Ticket,
    reply: Arc<Mutex<Option<oneshot::Sender<PeerContentReceipt>>>>,
}

impl PeerContentRequest {
    pub(super) fn new(owner: SteamId, epoch: u64, id: u64, op: PeerContentOp) -> Option<(Self, oneshot::Receiver<PeerContentReceipt>)> {
        if owner == 0 || epoch == 0 || id == 0 { return None; }
        let (reply, rx) = oneshot::channel();
        Some((Self { ticket: Ticket { owner, epoch, id, op }, reply: Arc::new(Mutex::new(Some(reply))) }, rx))
    }

    fn abandoned(&self) -> bool {
        self.reply.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_none_or(|tx| tx.is_closed())
    }

    fn finish(&self, result: PeerContentResult) {
        if let Some(tx) = self.reply.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let Ticket { owner, epoch, id, op } = self.ticket;
            let _ = tx.send(PeerContentReceipt { owner, login_epoch: epoch, request_id: id, op, result });
        }
    }

    pub(super) fn reject(&self, why: PeerContentReason) { self.finish(PeerContentResult::Unavailable(why)); }
}

// Private transport seam, not a command reachable from extensions. A binding is
// valid only for an authenticated host belonging to this actor and CM generation.
// No such transport exists in this checkout: production starts and stays unbound.
// Never infer one from a filename, nearby device, remote packet or UI preference.
type Origin = (SteamId, u64, u64);
struct Host {
    origin: Origin,
    writable: bool,
    tx: mpsc::Sender<HostCall>,
}
struct HostCall {
    origin: Origin,
    ticket: Ticket,
    // Dedicated one-shot for this call. A generic settings change is not a write ACK.
    reply: oneshot::Sender<HostReply>,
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
}

impl Drop for Gate {
    fn drop(&mut self) { self.retire(); }
}

impl Gate {
    pub(super) fn retire(&mut self) {
        if let Some(p) = self.pending.take() { p.request.reject(PeerContentReason::SessionChanged); }
        self.host = None;
        self.floor = None;
    }

    pub(super) fn submit(&mut self, req: PeerContentRequest, owner: SteamId, epoch: u64, cm_generation: u64, live: bool) {
        use PeerContentReason as R;
        let origin = (owner, epoch, cm_generation);
        let ticket = req.ticket;
        if req.abandoned() { return; }
        if ticket.owner != owner || ticket.epoch != epoch { return req.reject(R::SessionChanged); }
        if !live { self.retire(); return req.reject(R::Offline); }
        if self.floor.is_some_and(|(last, _)| last != origin) { self.retire(); }
        if self.floor.is_some_and(|(_, id)| ticket.id <= id) { return req.reject(R::StaleRequest); }
        self.floor = Some((origin, ticket.id));
        if self.pending.is_some() { return req.reject(R::Busy); }
        let Some(host) = self.host.as_ref().filter(|h| h.origin == origin) else { return req.reject(R::ManagedHostUnavailable); };
        if matches!(ticket.op, PeerContentOp::Set(_)) && !host.writable { return req.reject(R::ReadOnly); }
        let (tx, reply) = oneshot::channel();
        match host.tx.try_send(HostCall { origin, ticket, reply: tx }) {
            Ok(()) => self.pending = Some(Pending { origin, request: req, reply,
                deadline: tokio::time::Instant::now() + Duration::from_secs(5) }),
            Err(mpsc::error::TrySendError::Full(_)) => req.reject(R::Busy),
            Err(mpsc::error::TrySendError::Closed(_)) => req.reject(R::ManagedHostUnavailable),
        }
    }

    pub(super) async fn next(&mut self) -> HostReply {
        let Some(p) = self.pending.as_mut() else { return std::future::pending().await; };
        match tokio::time::timeout_at(p.deadline, &mut p.reply).await {
            Ok(Ok(reply)) => reply, _ => HostReply::Failed,
        }
    }

    pub(super) fn complete(&mut self, reply: HostReply, owner: SteamId, epoch: u64, cm_generation: u64, live: bool) {
        use PeerContentReason as R;
        let Some(p) = self.pending.take() else { return; };
        if !live || (owner, epoch, cm_generation) != p.origin { return p.request.reject(R::SessionChanged); }
        let result = match (p.request.ticket.op, reply) {
            (PeerContentOp::Read, HostReply::Read(s)) => s.mode().map(PeerContentResult::Observed),
            (PeerContentOp::Set(want), HostReply::ConfirmedThenRead(s)) => s.mode()
                .and_then(|actual| if actual == want { Ok(PeerContentResult::Applied(actual)) } else { Err(R::ReadbackMismatch) }),
            _ => Err(R::NoConfirmation),
        };
        p.request.finish(result.unwrap_or_else(PeerContentResult::Unavailable));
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
}
