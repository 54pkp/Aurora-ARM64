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

    // Both recoveries return to Beta under the same authority and provider version.
    // Only a new service instance may start a new revision history.
    fn managed_timeout_and_outage_recovery(restarted: bool) {
        let mut reads = Readbacks::default();
        let mut port = FakePort::default();
        let (os, client) = (Target::Os, Target::Client);
        let start = Instant::now();
        reads.drive(&mut port, start);
        let original = port.reads[0].clone();
        let client_original = port.reads[1].clone();
        let mut old = status(&original, 40, start);
        old.candidate.value = Some("7.0.1".into());
        reply(&mut port, &original, old);
        reply(&mut port, &client_original, status(&client_original, 1, start));
        reads.drive(&mut port, start);
        assert_eq!(reads.status(os).unwrap().candidate.value.as_deref(), Some("7.0.1"));

        let refresh = start + REFRESH;
        reads.drive(&mut port, refresh);
        let timed_out = port.reads[2].clone();
        let client_refresh = port.reads[3].clone();
        reply(&mut port, &client_refresh, status(&client_refresh, 2, refresh));
        reads.drive(&mut port, refresh);

        let deadline = refresh + TIMEOUT;
        // Observations look new, but delivery at the ticket deadline is too late.
        reply(&mut port, &timed_out, status(&timed_out, 41, deadline));
        reads.drive(&mut port, deadline);
        assert_eq!(reads.lookup(os), Lookup::TimedOut);
        assert!(reads.status(os).is_none());
        assert!(reads.lanes[os.index()].can_recheck(false));
        assert_eq!(port.reads.len(), 4);

        let outage = deadline + Duration::from_millis(1);
        port.contacts[os.index()] = Contact::Unavailable(Lookup::ProviderGone);
        port.replies[os.index()].push_back(Readback::Denied { ticket: timed_out.clone() });
        reads.drive(&mut port, outage);
        assert_eq!(reads.lookup(os), Lookup::ProviderGone);
        assert!(reads.status(os).is_none());
        assert_eq!(port.reads.len(), 4);

        let recovered_at = outage + Duration::from_millis(1);
        let mut recovered_peer = original.peer.clone();
        if restarted {
            recovered_peer.instance += 1;
        }
        port.contacts[os.index()] = Contact::Bound(recovered_peer.clone());
        reads.drive(&mut port, recovered_at);
        let recovered = port.reads[4].clone();
        assert_eq!(recovered.peer, recovered_peer);
        assert_ne!(recovered.id, timed_out.id);
        assert_eq!(recovered.issued, recovered_at);
        assert_eq!(reads.lookup(os), Lookup::Checking);
        assert!(reads.status(os).is_none());

        // The old owner/ticket can still deliver after the new request is issued.
        reply(&mut port, &timed_out, status(&timed_out, 42, recovered_at));
        reads.drive(&mut port, recovered_at);
        assert_eq!(reads.lookup(os), Lookup::Checking);
        assert!(reads.status(os).is_none());

        let mut answer = status(&recovered, 1, recovered_at);
        answer.candidate.value = Some("8.0.0".into());
        reply(&mut port, &recovered, answer);
        reads.drive(&mut port, recovered_at);
        if restarted {
            let live = reads.status(os).unwrap();
            assert_eq!(live.peer, recovered_peer);
            assert_eq!(live.current.value, Some(Channel::Beta));
            assert_eq!(live.revision, 1);
            assert_eq!(live.candidate.value.as_deref(), Some("8.0.0"));
            port.replies[os.index()].push_back(Readback::Denied { ticket: timed_out });
            reads.drive(&mut port, recovered_at);
            assert_eq!(reads.status(os).unwrap().candidate.value.as_deref(), Some("8.0.0"));
        } else {
            assert_eq!(reads.lookup(os), Lookup::Invalid);
            assert!(reads.status(os).is_none());
            assert!(reads.lanes[os.index()].can_recheck(false));
            let retry_at = recovered_at + RETRY;
            reads.drive(&mut port, retry_at);
            let retry = port.reads[5].clone();
            assert_eq!(retry.peer, recovered_peer);
            assert_ne!(retry.id, recovered.id);
            assert_eq!(retry.issued, retry_at);
            reply(&mut port, &retry, status(&retry, 43, retry_at));
            reads.drive(&mut port, retry_at);
            assert_eq!(reads.status(os).map(|s| s.revision), Some(43));
        }
        assert_eq!(reads.lookup(os), Lookup::Ready);
        assert_eq!(reads.status(client).map(|s| s.revision), Some(2));
    }

    #[test]
    fn m43n_same_channel_restart_only_adopts_the_new_instances_fresh_readback() {
        managed_timeout_and_outage_recovery(true);
    }

    #[test]
    fn m43n_same_instance_after_outage_rejects_rollback_and_can_retry() {
        managed_timeout_and_outage_recovery(false);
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
    fn m46l_os_update_rows_distinguish_refused_offline_and_retired_success_from_no_report() {
        use super::super::{
            os_lookup_note, os_update_rows, no_verified_candidate, Row, Shared,
            OS_CHECK_ROW, OS_REVIEW_ROW,
        };

        let target = Target::Os;
        let mut reads = Readbacks::default();
        let mut port = FakePort::default();
        port.contacts[1] = Contact::Unavailable(Lookup::ManualArchive);
        let shared = Shared::default();
        let start = Instant::now();
        let rows_at = |reads: &Readbacks, now| {
            os_update_rows(&shared, now, reads.status(target), 1, reads.lookup(target),
                reads.lanes[target.index()].can_recheck(false))
        };
        let assert_result = |rows: &[Row], verdict: &str, retry_label: Option<&str>| {
            assert_eq!(rows.len(), 2);
            match retry_label {
                Some(expected) => assert!(matches!(&rows[0],
                    Row::Button { key, label, .. } if key == OS_CHECK_ROW && label == expected)),
                None => assert!(matches!(&rows[0], Row::Info { .. })),
            }
            assert!(matches!(&rows[1], Row::Info { value, .. } if value == verdict));
        };

        // Begin with a real projected candidate; this catches stale actions
        // as well as stale verdict text. Never invoke the projected action.
        reads.drive(&mut port, start);
        let first = port.reads.last().unwrap().clone();
        reply(&mut port, &first, status(&first, 10, start));
        reads.drive(&mut port, start);
        let initial_rows = rows_at(&reads, start);
        assert!(matches!(&initial_rows[0], Row::Button { key, .. } if key == OS_REVIEW_ROW));
        assert!(matches!(&initial_rows[1], Row::Info { value, .. } if value == "1.2.3"));

        let refresh = start + REFRESH;
        reads.drive(&mut port, refresh);
        let denied = port.reads.last().unwrap().clone();
        assert_result(&rows_at(&reads, refresh), os_lookup_note(Lookup::Checking), None);
        port.replies[0].push_back(Readback::Denied { ticket: denied.clone() });
        reads.drive(&mut port, refresh);
        assert!(reads.status(target).is_none());
        assert_result(&rows_at(&reads, refresh), os_lookup_note(Lookup::Refused), Some(super::super::t!("Retry")));

        let offline = refresh + Duration::from_millis(1);
        port.contacts[0] = Contact::Unavailable(Lookup::ProviderGone);
        // A successful reply delivered late on the retired ticket must not
        // resurrect the candidate or turn a read error into "no update".
        let mut delayed = status(&denied, 11, offline);
        delayed.candidate.value = None;
        reply(&mut port, &denied, delayed);
        reads.drive(&mut port, offline);
        assert!(reads.status(target).is_none());
        assert_result(&rows_at(&reads, offline), os_lookup_note(Lookup::ProviderGone), Some(super::super::t!("Retry")));

        let online = offline + Duration::from_millis(1);
        port.contacts[0] = Contact::Bound(first.peer.clone());
        reads.drive(&mut port, online);
        let current = port.reads.last().unwrap().clone();
        assert_ne!(current, denied);
        assert_result(&rows_at(&reads, online), os_lookup_note(Lookup::Checking), None);

        // Even a reply tagged with the current request cannot make old
        // observations fresh; a failure isn't a successful empty result.
        let mut stale = status(&current, 12, online);
        stale.candidate.value = None;
        stale.candidate.seen = offline;
        reply(&mut port, &current, stale);
        reads.drive(&mut port, online);
        assert!(reads.status(target).is_none());
        assert_result(&rows_at(&reads, online), os_lookup_note(Lookup::Invalid), Some(super::super::t!("Retry")));

        let recovered = online + RETRY;
        reads.drive(&mut port, recovered);
        let retry = port.reads.last().unwrap().clone();
        let mut no_candidate = status(&retry, 13, recovered);
        no_candidate.candidate.value = None;
        reply(&mut port, &retry, no_candidate);
        reads.drive(&mut port, recovered);
        assert_eq!(reads.lookup(target), Lookup::Ready);
        assert_result(&rows_at(&reads, recovered), no_verified_candidate(), Some(super::super::t!("Check for updates")));

        // Leaving the page retires even a successful read; a late copy
        // cannot become the new visit's verdict or expose a preview action.
        reads.clear_visit();
        let revisit = recovered + Duration::from_millis(1);
        reply(&mut port, &retry, status(&retry, 14, revisit));
        reads.drive(&mut port, revisit);
        assert!(reads.status(target).is_none());
        assert_result(&rows_at(&reads, revisit), os_lookup_note(Lookup::Checking), None);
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
    fn m56w_unknown_channel_recheck_and_reentry_preserve_other_lane_and_ignore_retired_denials() {
        use super::super::{managed_update_readout, Operation, UpdateReadout};

        // Exercise both roles. Unknown is a verified observation of no recognized
        // channel, not a successful "no updates" or permission to select a track.
        for target in [Target::Os, Target::Client] {
            let other = if target == Target::Os { Target::Client } else { Target::Os };
            let mut reads = Readbacks::default();
            let mut port = FakePort::default();
            let start = Instant::now();
            reads.drive(&mut port, start);
            let old = port.reads[target.index()].clone();
            let independent = port.reads[other.index()].clone();
            reply(&mut port, &old, status(&old, 7, start));
            let mut other_status = status(&independent, 99, start);
            other_status.current.value = Some(Channel::Preview);
            reply(&mut port, &independent, other_status);
            reads.drive(&mut port, start);

            // Exact per-lane retirement used by explicit recheck. It may not
            // retire the independent confirmed selection or its watermark.
            let refresh = start + Duration::from_millis(1);
            assert!(reads.lanes[target.index()].can_recheck(false));
            reads.lanes[target.index()].clear_visit();
            reads.drive(&mut port, refresh);
            let unknown = port.reads.last().unwrap().clone();
            assert_eq!(unknown.target, target);
            assert_ne!(unknown.id, old.id);
            assert_eq!(reads.status(other).unwrap().current(refresh), Some(Channel::Preview));
            let mut answer = status(&unknown, 8, refresh);
            answer.current.value = Some(Channel::Unknown);
            answer.allowed.value = vec![Channel::Beta, Channel::Preview];
            answer.candidate.value = None;
            reply(&mut port, &unknown, answer);
            reads.drive(&mut port, refresh);
            let observed = reads.status(target).unwrap();
            assert_eq!(observed.current(refresh), None);
            assert!(!observed.permits(&Operation::Switch(Channel::Preview), refresh));
            assert_eq!(observed.badge_deadline(target, refresh, None), None);
            assert!(matches!(managed_update_readout(target, Some(observed), reads.lookup(target), refresh),
                UpdateReadout::Unavailable(Lookup::Invalid)));
            assert!(reads.lanes[target.index()].can_recheck(false));

            // Service disappears during the same visit. A queued old failure
            // is not the current contact's verdict, even after reconnect.
            let offline = refresh + Duration::from_millis(1);
            port.contacts[target.index()] = Contact::Unavailable(Lookup::ProviderGone);
            port.replies[target.index()].push_back(Readback::Denied { ticket: unknown.clone() });
            reads.drive(&mut port, offline);
            assert_eq!(reads.lookup(target), Lookup::ProviderGone);
            assert!(reads.status(target).is_none());
            assert!(reads.lanes[target.index()].can_recheck(false));
            assert_eq!(reads.status(other).unwrap().current(offline), Some(Channel::Preview));
            assert!(matches!(managed_update_readout(target, reads.status(target), reads.lookup(target), offline),
                UpdateReadout::Unavailable(Lookup::ProviderGone)));

            // Leaving/re-entering retires both presented receipts. Reconnect
            // re-observes both; neither lane may inherit the retired ticket.
            reads.clear_visit();
            let revisit = offline + Duration::from_millis(1);
            port.contacts[target.index()] = Contact::Bound(old.peer.clone());
            reads.drive(&mut port, revisit);
            let new = port.reads.iter().rev().find(|ticket| ticket.target == target).unwrap().clone();
            let new_other = port.reads.iter().rev().find(|ticket| ticket.target == other).unwrap().clone();
            assert_ne!(new.id, unknown.id);
            assert_ne!(new_other.id, independent.id);
            assert_eq!(reads.lookup(target), Lookup::Checking);
            assert!(reads.status(target).is_none());
            port.replies[target.index()].push_back(Readback::Denied { ticket: unknown.clone() });
            let mut restored_other = status(&new_other, 99, revisit);
            restored_other.current.value = Some(Channel::Preview);
            reply(&mut port, &new_other, restored_other);
            reads.drive(&mut port, revisit);
            assert_eq!(reads.lookup(target), Lookup::Checking);
            assert_eq!(reads.status(other).unwrap().current(revisit), Some(Channel::Preview));
            let mut restored = status(&new, 9, revisit);
            restored.candidate.value = None;
            reply(&mut port, &new, restored);
            reads.drive(&mut port, revisit);
            assert_eq!(reads.status(target).unwrap().current(revisit), Some(Channel::Beta));
            assert!(matches!(managed_update_readout(target, reads.status(target), reads.lookup(target), revisit),
                UpdateReadout::NoUpdateReported));

            port.replies[target.index()].push_back(Readback::Denied { ticket: old.clone() });
            reads.drive(&mut port, revisit);
            assert_eq!(reads.lookup(target), Lookup::Ready);
            assert_eq!(reads.status(target).unwrap().revision, 9);
            assert_eq!(reads.status(other).unwrap().revision, 99);
            assert!(matches!(managed_update_readout(target, reads.status(target), reads.lookup(target), revisit),
                UpdateReadout::NoUpdateReported));
        }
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
