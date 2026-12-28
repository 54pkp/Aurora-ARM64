//! Per-peer privacy receipts for the existing legacy transports.
//! A receipt is tied to the authorized current app/owner/session and can be
//! retired locally before queues are discarded. Permission alone is not a
//! transport grant, and a peer's relay advertisement is not a privacy-safe
//! local relay allocation.

use std::collections::HashMap;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

pub(crate) type Scope = (u32, u64, u64);

#[derive(Clone)]
pub(crate) struct Ticket {
    peer: u64,
    scope: Scope,
    live: Arc<AtomicBool>,
}

impl Ticket {
    fn new(peer: u64, scope: Scope) -> Self {
        Self { peer, scope, live: Arc::new(AtomicBool::new(true)) }
    }

    fn retire(&self) {
        self.live.store(false, Ordering::Release);
    }

    // Fail closed on a missing/mismatched source, including an owner/epoch
    // change. A later allowed policy cannot revive an observed retired ticket.
    pub(crate) fn valid_for(&self, peer: u64, now: Option<Scope>) -> bool {
        if self.peer != peer || now != Some(self.scope) {
            self.retire();
            return false;
        }
        self.live.load(Ordering::Acquire)
    }
}

#[derive(Default)]
pub(super) struct Tickets {
    // None marks cleanup in flight; no concurrent admission can claim that
    // peer until the previous sockets and outgoing receipts are discarded.
    peers: HashMap<u64, Option<Ticket>>,
}

impl Tickets {
    pub(super) fn admit(&mut self, peer: u64, scope: Scope) -> Option<Ticket> {
        if peer == 0 || scope.1 == 0 || peer == scope.1 { return None; }
        match self.peers.get(&peer) {
            Some(Some(ticket)) => ticket.valid_for(peer, Some(scope)).then(|| ticket.clone()),
            Some(None) => None,
            None => {
                let ticket = Ticket::new(peer, scope);
                self.peers.insert(peer, Some(ticket.clone()));
                Some(ticket)
            }
        }
    }

    pub(super) fn ticket(&self, peer: u64) -> Option<Ticket> {
        self.peers.get(&peer)?.clone()
    }

    pub(super) fn begin_retire(&mut self, peer: u64) -> bool {
        let Some(slot) = self.peers.get_mut(&peer) else { return false };
        let Some(ticket) = slot.take() else { return false };
        ticket.retire();
        true
    }

    pub(super) fn finish_retire(&mut self, peer: u64) {
        if matches!(self.peers.get(&peer), Some(None)) {
            self.peers.remove(&peer);
        }
    }

    pub(super) fn peers(&self) -> Vec<u64> {
        self.peers.iter().filter_map(|(peer, ticket)| ticket.as_ref().map(|_| *peer)).collect()
    }

    pub(super) fn snapshot(&self) -> HashMap<u64, Ticket> {
        self.peers.iter().filter_map(|(peer, ticket)| Some((*peer, ticket.as_ref()?.clone()))).collect()
    }
}

pub(super) fn discard_peer_output(out: &mut crate::jingle::Out, peer: u64) {
    out.datagrams.retain(|(id, _, _)| *id != peer);
    out.signals.retain(|(id, _)| *id != peer);
    out.delivered.retain(|(id, _, _)| *id != peer);
    out.requests.retain(|id| *id != peer);
    out.opened.retain(|id| *id != peer);
    out.closed.retain(|id| *id != peer);
}

// Only the pre-existing test fixtures can use this fully artificial authority;
// production Outside must obtain its scope from state::direct_peer_scope.
#[cfg(test)]
pub(super) fn synthetic_scope(me: u64, peer: u64) -> Option<Scope> {
    (me != 0 && peer != 0 && me != peer).then_some((1, me, 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn privacy_ticket_denies_unknown_scope_and_old_async_work_after_reauthorization() {
        let mut receipts = Tickets::default();
        let scope = (42, 1001, 7);
        assert!(receipts.admit(0, scope).is_none());
        assert!(receipts.admit(1001, scope).is_none());
        let ticket = receipts.admit(2002, scope).unwrap();
        let sent = Cell::new(0);
        let fake_effect = |t: &Ticket, current| {
            if t.valid_for(2002, current) { sent.set(sent.get() + 1); }
        };
        fake_effect(&ticket, Some(scope));
        assert_eq!(sent.get(), 1);
        fake_effect(&ticket, None);
        fake_effect(&ticket, Some(scope));
        assert_eq!(sent.get(), 1);
        assert!(receipts.admit(2002, scope).is_none());
        assert!(receipts.begin_retire(2002));
        assert!(receipts.admit(2002, scope).is_none());
        receipts.finish_retire(2002);
        let fresh = receipts.admit(2002, scope).unwrap();
        fake_effect(&ticket, Some(scope)); // queued before retirement
        fake_effect(&fresh, Some(scope));
        assert_eq!(sent.get(), 2);
    }

    #[test]
    fn privacy_ticket_rejects_scope_change_and_cross_peer_even_if_owner_is_same() {
        let mut receipts = Tickets::default();
        let scope = (42, 1001, 7);
        let t = receipts.admit(2002, scope).unwrap();
        assert!(!t.valid_for(2002, Some((42, 1001, 8))));
        assert!(!t.valid_for(2002, Some(scope)));
        assert!(receipts.begin_retire(2002));
        receipts.finish_retire(2002);
        let next = receipts.admit(2002, (42, 1001, 8)).unwrap();
        assert!(!next.valid_for(2003, Some((42, 1001, 8))));
        assert!(!next.valid_for(2002, Some((42, 1001, 8))));
    }

    #[test]
    fn privacy_revocation_discards_every_queued_effect_for_only_the_retired_peer() {
        let mut out = crate::jingle::Out::default();
        let peer = 2002;
        let other = 2003;
        // In-memory, documentation-only fake endpoint, no socket or IO.
        let dummy = std::net::SocketAddr::from(([192, 0, 2, 1], 9));
        for id in [peer, other] {
            out.datagrams.push((id, dummy, vec![1]));
            out.signals.push((id, vec![2]));
            out.delivered.push((id, 0, vec![3]));
            out.requests.push(id);
            out.opened.push(id);
            out.closed.push(id);
        }
        discard_peer_output(&mut out, peer);
        assert_eq!(out.datagrams.iter().map(|(id, _, _)| *id).collect::<Vec<_>>(), [other]);
        assert_eq!(out.signals.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [other]);
        assert_eq!(out.delivered.iter().map(|(id, _, _)| *id).collect::<Vec<_>>(), [other]);
        assert_eq!(out.requests, [other]);
        assert_eq!(out.opened, [other]);
        assert_eq!(out.closed, [other]);
        let mut tickets = Tickets::default();
        let mut queue = std::collections::VecDeque::new();
        let scope = (42, 1001, 7);
        for id in [other, peer, other] {
            let t = tickets.admit(id, scope).unwrap();
            queue.push_back((id, t));
        }
        assert!(tickets.begin_retire(peer));
        tickets.finish_retire(peer);
        let _fresh = tickets.admit(peer, scope).unwrap();
        // Same validity gate as available/read, old receipt never revived.
        let accepted: Vec<_> = queue.into_iter()
            .filter_map(|(id, t)| t.valid_for(id, Some(scope)).then_some(id)).collect();
        assert_eq!(accepted, [other, other]);
    }
}
