//! Read-only managed-channel receipt consumer. A protocol-shaped result is
//! not authority: a real adapter must establish the peer independently of
//! its payload. This module never discovers services by guessed name, reads
//! an untrusted release cache as a feed, or exposes a write operation.
use super::{fresh, valid_version, ManagedStatus, Origin, Target, TIMEOUT};
use super::providers::NativePort;
use std::time::{Duration, Instant};

pub(super) const READER_CONTRACT: u32 = 1;
const REFRESH: Duration = Duration::from_secs(20);
const RETRY: Duration = Duration::from_secs(5);

/// Binding produced by a trusted local service/release-verification adapter,
/// never by a serialized response. The authority fingerprint and instance
/// must distinguish the authenticated principal AND its live transport.
/// Interface version is that of the normalized reader contract; the adapter
/// must separately recognize and authenticate the actual provider version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Peer {
    pub(super) origin: Origin,
    pub(super) authority: [u8; 32],
    pub(super) instance: u64,
    pub(super) contract_version: u32,
    pub(super) provider_version: String,
}

impl Peer {
    pub(super) fn valid_for(&self, target: Target) -> bool {
        self.origin == target.origin() && self.authority.iter().any(|b| *b != 0)
            && self.instance != 0 && self.contract_version == READER_CONTRACT
            && valid_version(&self.provider_version)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lookup {
    NoOsAdapter,
    ManualArchive,
    MissingTrust,
    ProviderGone,
    Platform,
    Paused,
    Checking,
    WaitingForReader,
    Refused,
    TimedOut,
    Invalid,
    Expired,
    Ready,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Contact {
    Unavailable(Lookup),
    Bound(Peer),
}

/// The ticket is local, not derived from a provider's revision. A response
/// must be delivered on the same authenticated route and echo this ticket
/// through the adapter. Even a valid response from an older request is inert.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Ticket {
    pub(super) target: Target,
    id: u64,
    pub(super) peer: Peer,
    pub(super) issued: Instant,
}

pub(super) enum Readback {
    Snapshot { ticket: Ticket, status: ManagedStatus },
    Denied { ticket: Ticket },
}

impl Readback {
    fn ticket(&self) -> &Ticket {
        match self {
            Self::Snapshot { ticket, .. } | Self::Denied { ticket } => ticket,
        }
    }
}

/// Nonblocking reader interface. Contact observes the adapter's already
/// authenticated peer/generation, not a system-bus activation or a file probe.
/// A real adapter must repaint on peer replacement, connection loss, and
/// received replies. Requests are read-only; no update/channel write API.
pub(super) trait ReadPort {
    fn contact(&self, target: Target) -> Contact;
    fn begin_read(&mut self, ticket: Ticket) -> Result<(), Lookup>;
    fn take_readback(&mut self, target: Target) -> Option<Readback>;
}

struct Lane {
    contact: Option<Contact>,
    pending: Option<Ticket>,
    accepted: Option<ManagedStatus>,
    // Retain revision witness even when the same peer disconnects/reconnects
    // or a view is closed. A distinct authenticated peer gets a new domain.
    watermark: Option<ManagedStatus>,
    lookup: Lookup,
    next_due: Option<Instant>,
}

impl Default for Lane {
    fn default() -> Self {
        Self {
            contact: None, pending: None, accepted: None, watermark: None,
            lookup: Lookup::Platform, next_due: None,
        }
    }
}

impl Lane {
    fn can_recheck(&self, discovery_pending: bool) -> bool {
        !discovery_pending && self.pending.is_none() && matches!(self.lookup,
            Lookup::Ready | Lookup::NoOsAdapter | Lookup::ManualArchive | Lookup::MissingTrust
            | Lookup::ProviderGone | Lookup::Refused | Lookup::TimedOut | Lookup::Invalid | Lookup::Expired)
    }

    fn clear_visit(&mut self) {
        self.pending = None;
        self.accepted = None;
        self.next_due = None;
        self.contact = None;
        self.lookup = Lookup::Paused;
    }

    fn bind(&mut self, contact: Contact) {
        if self.contact.as_ref() == Some(&contact) { return; }
        self.pending = None;
        self.accepted = None;
        self.next_due = None;
        self.lookup = match &contact {
            Contact::Unavailable(Lookup::Ready | Lookup::Checking) => Lookup::Invalid,
            Contact::Unavailable(reason) => *reason,
            Contact::Bound(peer) => {
                if self.watermark.as_ref().is_some_and(|last| &last.peer != peer) {
                    self.watermark = None;
                }
                Lookup::Checking
            }
        };
        self.contact = Some(contact);
    }

    fn fail(&mut self, reason: Lookup, now: Instant) {
        self.pending = None;
        self.accepted = None;
        self.lookup = reason;
        self.next_due = now.checked_add(RETRY);
    }

    fn accept(&mut self, target: Target, reply: Readback, now: Instant) {
        let Some(expected) = self.pending.as_ref() else { return };
        // A retired/different request must not clear a newer receipt.
        if reply.ticket() != expected { return; }
        if !fresh(now, expected.issued, TIMEOUT) {
            self.fail(Lookup::TimedOut, now);
            return;
        }
        let Readback::Snapshot { ticket, status } = reply else {
            self.fail(Lookup::Refused, now);
            return;
        };
        let valid = status.valid_receipt(target, &ticket.peer, ticket.issued, now)
            && self.contact.as_ref() == Some(&Contact::Bound(ticket.peer))
            && self.watermark.as_ref().is_none_or(|previous| {
                previous.peer == status.peer
                    && (status.revision > previous.revision
                        || status.revision == previous.revision && status.same_facts(previous))
            });
        if !valid {
            self.fail(Lookup::Invalid, now);
            return;
        }
        self.next_due = Some(now.checked_add(REFRESH).unwrap_or(status.expires).min(status.expires));
        self.lookup = Lookup::Ready;
        self.pending = None;
        self.watermark = Some(status.clone());
        self.accepted = Some(status);
    }

    fn drive(&mut self, target: Target, next_id: &mut u64, port: &mut impl ReadPort, now: Instant) {
        let contact = match port.contact(target) {
            Contact::Bound(peer) if !peer.valid_for(target) => Contact::Unavailable(Lookup::Invalid),
            actual => actual,
        };
        self.bind(contact);
        let Some(Contact::Bound(peer)) = self.contact.clone() else { return };

        if self.accepted.as_ref().is_some_and(|status| !status.live(now)) {
            self.accepted = None;
            self.lookup = Lookup::Expired;
        }
        if self.pending.as_ref().is_some_and(|ticket| !fresh(now, ticket.issued, TIMEOUT)) {
            self.fail(Lookup::TimedOut, now);
        }
        if let Some(reply) = port.take_readback(target) {
            self.accept(target, reply, now);
        }
        if self.pending.is_some() || self.next_due.is_some_and(|due| now < due) {
            return;
        }
        let Some(id) = next_id.checked_add(1) else {
            self.fail(Lookup::Invalid, now);
            return;
        };
        *next_id = id;
        let ticket = Ticket { target, peer, id, issued: now };
        match port.begin_read(ticket.clone()) {
            Ok(()) => {
                self.pending = Some(ticket);
                self.lookup = Lookup::Checking;
                self.next_due = None;
            }
            Err(reason) => self.fail(reason, now),
        }
    }

    fn next_wake(&self, now: Instant) -> Option<Duration> {
        if !matches!(&self.contact, Some(Contact::Bound(_))) { return None; }
        let read = if self.pending.is_some() {
            Some(Duration::from_millis(200))
        } else {
            self.next_due.map(|due| due.saturating_duration_since(now))
        };
        let expiry = self.accepted.as_ref().map(|status| status.expires.saturating_duration_since(now));
        read.into_iter().chain(expiry).min()
    }
}

#[derive(Default)]
pub(super) struct Readbacks {
    lanes: [Lane; 2],
    next_id: u64,
}

impl Readbacks {
    pub(super) fn drive_native(&mut self, port: &mut NativePort, now: Instant) {
        port.refresh(now);
        for target in [Target::Os, Target::Client] {
            let lane = &mut self.lanes[target.index()];
            if lane.accepted.as_ref().is_some_and(|status| !port.still_observed(target, status)) {
                lane.accepted = None;
                lane.next_due = Some(now);
            }
        }
        self.drive(port, now);
    }

    fn drive(&mut self, port: &mut impl ReadPort, now: Instant) {
        for target in [Target::Os, Target::Client] {
            self.lanes[target.index()].drive(target, &mut self.next_id, port, now);
        }
    }

    pub(super) fn clear_visit(&mut self) {
        for lane in &mut self.lanes { lane.clear_visit(); }
    }

    pub(super) fn suspend_native(&mut self, port: &mut NativePort) {
        self.clear_visit();
        port.suspend();
        for target in [Target::Os, Target::Client] {
            let lane = &mut self.lanes[target.index()];
            // No active provider state is presented on the unfocused page.
            // The next focused visit must obtain a new observation.
            lane.lookup = match port.contact(target) {
                Contact::Unavailable(reason) => reason,
                Contact::Bound(_) => Lookup::Paused,
            };
        }
    }

    pub(super) fn can_recheck(&self, port: &NativePort, target: Target) -> bool {
        self.lanes[target.index()].can_recheck(port.pending_phase(target).is_some())
    }

    pub(super) fn recheck_native(&mut self, port: &mut NativePort, target: Target, now: Instant) {
        if self.can_recheck(port, target) {
            // An explicit recheck starts a new observation, not a re-use of
            // this target's currently presented channel/candidate. Keep its
            // anti-rollback watermark and leave the other lane alone.
            self.lanes[target.index()].clear_visit();
            port.reprobe(target, now);
            self.drive_native(port, now);
        }
    }

    pub(super) fn status(&self, target: Target) -> Option<&ManagedStatus> {
        let lane = &self.lanes[target.index()];
        lane.accepted.as_ref().filter(|s| s.belongs_to(target))
    }

    pub(super) fn lookup(&self, target: Target) -> Lookup {
        self.lanes[target.index()].lookup
    }

    pub(super) fn next_wake(&self, now: Instant) -> Option<Duration> {
        self.lanes.iter().filter_map(|lane| lane.next_wake(now)).min()
    }

    #[cfg(test)]
    pub(super) fn drive_fixture(&mut self, port: &mut impl ReadPort, now: Instant) {
        self.drive(port, now);
    }

    #[cfg(test)]
    pub(super) fn seed_fixture(&mut self, target: Target, status: ManagedStatus) {
        self.lanes[target.index()].accepted = Some(status);
    }

    #[cfg(test)]
    pub(super) fn fixture_mut(&mut self, target: Target) -> Option<&mut ManagedStatus> {
        self.lanes[target.index()].accepted.as_mut()
    }
}

#[cfg(test)]
pub(super) fn fake_peer(target: Target, instance: u64) -> Peer {
    Peer {
        origin: target.origin(), authority: [target.index() as u8 + 1; 32],
        instance, contract_version: READER_CONTRACT, provider_version: "7.0.1".into(),
    }
}

#[cfg(test)]
pub(super) fn fake_ticket(target: Target, id: u64, issued: Instant) -> Ticket {
    Ticket { target, id, issued, peer: fake_peer(target, 1) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{Channel, Observation};
    use std::collections::VecDeque;

    struct FakePort {
        contacts: [Contact; 2],
        reads: Vec<Ticket>,
        replies: [VecDeque<Readback>; 2],
    }

    impl Default for FakePort {
        fn default() -> Self {
            Self {
                contacts: [
                    Contact::Bound(fake_peer(Target::Os, 1)),
                    Contact::Bound(fake_peer(Target::Client, 1)),
                ],
                reads: Vec::new(), replies: Default::default(),
            }
        }
    }

    impl ReadPort for FakePort {
        fn contact(&self, target: Target) -> Contact { self.contacts[target.index()].clone() }
        fn begin_read(&mut self, ticket: Ticket) -> Result<(), Lookup> {
            self.reads.push(ticket); Ok(())
        }
        fn take_readback(&mut self, target: Target) -> Option<Readback> {
            self.replies[target.index()].pop_front()
        }
    }

    fn status(ticket: &Ticket, revision: u64, now: Instant) -> ManagedStatus {
        ManagedStatus {
            origin: ticket.target.origin(), peer: ticket.peer.clone(), revision,
            expires: now + Duration::from_secs(60),
            current: Observation { seen: now, value: Some(Channel::Beta) },
            allowed: Observation { seen: now, value: vec![Channel::Beta, Channel::Preview] },
            candidate: Observation { seen: now, value: Some("1.2.3".into()) },
            deployment: None,
            source: None,
        }
    }

    fn reply(port: &mut FakePort, ticket: &Ticket, status: ManagedStatus) {
        port.replies[ticket.target.index()].push_back(Readback::Snapshot { ticket: ticket.clone(), status });
    }

    #[test]
    fn w50_managed_primary_read_admission_rejects_busy_and_keeps_independent_lanes() {
        let mut reads = Readbacks::default();
        let mut port = FakePort::default();
        let now = Instant::now();
        assert!(!reads.lanes[Target::Os.index()].can_recheck(false));
        reads.drive(&mut port, now);
        let os = port.reads[0].clone();
        let client = port.reads[1].clone();
        assert!(!reads.lanes[Target::Os.index()].can_recheck(false));
        assert!(!reads.lanes[Target::Client.index()].can_recheck(false));
        reply(&mut port, &os, status(&os, 3, now));
        reads.drive(&mut port, now);
        assert!(reads.lanes[Target::Os.index()].can_recheck(false));
        assert!(!reads.lanes[Target::Os.index()].can_recheck(true));
        assert!(!reads.lanes[Target::Client.index()].can_recheck(false));
        reply(&mut port, &client, status(&client, 1, now));
        reads.drive(&mut port, now);
        assert!(reads.lanes[Target::Client.index()].can_recheck(false));
        reads.lanes[Target::Os.index()].clear_visit();
        assert!(!reads.lanes[Target::Os.index()].can_recheck(false));
        assert!(reads.status(Target::Os).is_none());
        assert!(reads.status(Target::Client).is_some());
        assert!(reads.lanes[Target::Client.index()].can_recheck(false));
    }

    #[test]
    fn w14_managed_channels_native_port_does_not_invent_authority() {
        let mut state = Readbacks::default();
        let mut port = NativePort::default();
        let now = Instant::now();
        state.drive_native(&mut port, now);
        assert!(state.status(Target::Os).is_none());
        assert!(state.status(Target::Client).is_none());
        assert_eq!(state.next_id, 0);
        assert!(state.next_wake(now).is_none());
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        assert_eq!((state.lookup(Target::Os), state.lookup(Target::Client)),
            (Lookup::NoOsAdapter, Lookup::ManualArchive));
    }

    #[test]
    fn w14_managed_channels_reader_identity_replacement_retires_previous_ticket() {
        let mut reads = Readbacks::default();
        let mut port = FakePort::default();
        let now = Instant::now();
        reads.drive(&mut port, now);
        let old = port.reads[0].clone();
        let client = port.reads[1].clone();
        assert_ne!(old.id, client.id);
        reply(&mut port, &old, status(&old, 3, now));
        reply(&mut port, &client, status(&client, 1, now));
        reads.drive(&mut port, now);
        assert!(reads.status(Target::Os).is_some());
        assert!(reads.status(Target::Client).is_some());
        port.contacts[0] = Contact::Bound(fake_peer(Target::Os, 2));
        reply(&mut port, &old, status(&old, 4, now));
        reads.drive(&mut port, now);
        assert!(reads.status(Target::Os).is_none());
        assert!(reads.status(Target::Client).is_some());
        let fresh = port.reads.last().unwrap().clone();
        assert_ne!(old.id, fresh.id);
        reply(&mut port, &fresh, status(&fresh, 1, now));
        reads.drive(&mut port, now);
        assert_eq!(reads.status(Target::Os).unwrap().peer.instance, 2);
    }

    #[test]
    fn w14_managed_channels_wrong_version_expiry_decline_and_late_replies_do_not_advance() {
        let mut reads = Readbacks::default();
        let mut port = FakePort::default();
        let now = Instant::now();
        let mut peer = fake_peer(Target::Os, 1);
        peer.contract_version += 1;
        port.contacts[0] = Contact::Bound(peer);
        reads.drive(&mut port, now);
        assert_eq!(reads.lookup(Target::Os), Lookup::Invalid);
        assert_eq!(port.reads.len(), 1);
        let ticket = port.reads[0].clone();
        let mut expired = status(&ticket, 1, now);
        expired.expires = now;
        reply(&mut port, &ticket, expired);
        reads.drive(&mut port, now);
        assert_eq!(reads.lookup(Target::Client), Lookup::Invalid);
        reads.drive(&mut port, now + RETRY);
        let second = port.reads.last().unwrap().clone();
        port.replies[1].push_back(Readback::Denied { ticket: second.clone() });
        reads.drive(&mut port, now + RETRY);
        assert_eq!(reads.lookup(Target::Client), Lookup::Refused);
        let later = now + RETRY + RETRY;
        reads.drive(&mut port, later);
        let third = port.reads.last().unwrap().clone();
        reply(&mut port, &second, status(&second, 2, later));
        reads.drive(&mut port, later);
        assert_eq!(reads.lookup(Target::Client), Lookup::Checking);
        assert!(reads.status(Target::Client).is_none());
        reply(&mut port, &third, status(&third, 3, later));
        reads.drive(&mut port, later + TIMEOUT);
        assert_eq!(reads.lookup(Target::Client), Lookup::TimedOut);
        assert!(reads.status(Target::Client).is_none());
    }

    #[test]
    fn m25d_retagged_past_observations_do_not_satisfy_a_new_ticket() {
        let start = Instant::now();
        let mut port = FakePort::default();
        port.contacts[1] = Contact::Unavailable(Lookup::ManualArchive);
        let mut reads = Readbacks::default();
        reads.drive(&mut port, start);
        let old = port.reads[0].clone();
        reply(&mut port, &old, status(&old, 1, start));
        reads.drive(&mut port, start);

        let now = start + REFRESH;
        reads.drive(&mut port, now);
        let current = port.reads.last().unwrap().clone();
        assert_ne!(old.id, current.id);
        port.replies[0].push_back(Readback::Denied { ticket: old });
        reads.drive(&mut port, now);
        assert_eq!(reads.lookup(Target::Os), Lookup::Checking);

        let mut replay = status(&current, 2, now);
        replay.candidate.seen = now - Duration::from_millis(1);
        reply(&mut port, &current, replay);
        reads.drive(&mut port, now);
        assert_eq!(reads.lookup(Target::Os), Lookup::Invalid);
        assert!(reads.status(Target::Os).is_none());

        let next = now + RETRY;
        reads.drive(&mut port, next);
        let retry = port.reads.last().unwrap().clone();
        reply(&mut port, &retry, status(&retry, 3, next));
        reads.drive(&mut port, next);
        assert_eq!(reads.status(Target::Os).map(|s| s.revision), Some(3));
    }

    #[test]
    fn w14_managed_channels_revision_rollback_and_equivocation_fail_closed() {
        let mut reads = Readbacks::default();
        let mut port = FakePort::default();
        port.contacts[1] = Contact::Unavailable(Lookup::ManualArchive);
        let now = Instant::now();
        reads.drive(&mut port, now);
        let first = port.reads[0].clone();
        reply(&mut port, &first, status(&first, 10, now));
        reads.drive(&mut port, now);
        assert!(reads.status(Target::Os).is_some());
        let later = now + REFRESH;
        reads.drive(&mut port, later);
        let second = port.reads.last().unwrap().clone();
        reply(&mut port, &second, status(&second, 9, later));
        reads.drive(&mut port, later);
        assert_eq!(reads.lookup(Target::Os), Lookup::Invalid);
        let later = later + RETRY;
        reads.drive(&mut port, later);
        let third = port.reads.last().unwrap().clone();
        let mut conflict = status(&third, 10, later);
        conflict.candidate.value = Some("9.9.9".into());
        reply(&mut port, &third, conflict);
        reads.drive(&mut port, later);
        assert_eq!(reads.lookup(Target::Os), Lookup::Invalid);
        assert!(reads.status(Target::Os).is_none());
    }

    #[test]
    fn w14_managed_channels_replaced_source_revokes_preview_before_confirm() {
        use super::super::{Operation, Resolution, UpdateState};
        let mut model = UpdateState::default();
        let mut port = FakePort::default();
        port.contacts[1] = Contact::Unavailable(Lookup::ManualArchive);
        let now = Instant::now();
        model.managed.drive(&mut port, now);
        let first = port.reads[0].clone();
        reply(&mut port, &first, status(&first, 4, now));
        model.managed.drive(&mut port, now);
        let reviewed = model.status(Target::Os).unwrap().clone();
        model.preview(Target::Os, &reviewed, Operation::Switch(Channel::Preview), now);
        let request = model.preview.as_ref().unwrap().request;
        port.contacts[0] = Contact::Bound(fake_peer(Target::Os, 2));
        model.managed.drive(&mut port, now);
        model.poll(now);
        assert!(model.preview.is_none());
        assert_eq!(model.resolution.as_ref().map(|notice| (notice.target, notice.kind)),
            Some((Target::Os, Resolution::Invalidated)));
        model.confirm(request, now, |_| panic!("retired service preview dispatched"));
        assert!(model.status(Target::Os).is_none());
    }

    #[test]
    fn w14_managed_channels_clear_visit_and_source_loss_revoke_the_authorized_state() {
        let mut reads = Readbacks::default();
        let mut port = FakePort::default();
        port.contacts[1] = Contact::Unavailable(Lookup::ManualArchive);
        let now = Instant::now();
        reads.drive(&mut port, now);
        let first = port.reads[0].clone();
        reply(&mut port, &first, status(&first, 4, now));
        reads.drive(&mut port, now);
        assert!(reads.status(Target::Os).is_some());
        port.contacts[0] = Contact::Unavailable(Lookup::NoOsAdapter);
        reads.drive(&mut port, now);
        assert!(reads.status(Target::Os).is_none());
        reads.clear_visit();
        port.contacts[0] = Contact::Bound(first.peer.clone());
        reads.drive(&mut port, now);
        let again = port.reads.last().unwrap().clone();
        assert_ne!(first.id, again.id);
        reply(&mut port, &first, status(&first, 4, now));
        reads.drive(&mut port, now);
        assert!(reads.status(Target::Os).is_none());
        reply(&mut port, &again, status(&again, 3, now));
        reads.drive(&mut port, now);
        assert_eq!(reads.lookup(Target::Os), Lookup::Invalid);
        assert!(reads.status(Target::Os).is_none());
    }
}
