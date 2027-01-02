//! Scoped decisions over an authenticated friend's-list observation.
//! No protocol I/O here: the owning actor admits and sends exactly once.
use model::{Relationship, SteamId};
use std::{collections::{HashMap, HashSet}, sync::{Arc, atomic::{AtomicBool, AtomicU8, Ordering}}, time::{Duration, Instant}};

const DEADLINE: Duration = Duration::from_secs(20);
const MAX_ATTEMPTS: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum FriendRequestDecision { Accept, Ignore, Cancel }

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
enum Direction { Incoming, Outgoing }

impl Direction {
    fn from_relation(relation: Relationship) -> Option<Self> {
        match relation {
            Relationship::RequestRecipient => Some(Self::Incoming),
            Relationship::RequestInitiator => Some(Self::Outgoing),
            _ => None,
        }
    }

    fn permits(self, decision: FriendRequestDecision) -> bool {
        matches!((self, decision), (Self::Incoming, FriendRequestDecision::Accept | FriendRequestDecision::Ignore)
            | (Self::Outgoing, FriendRequestDecision::Cancel))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) struct FriendRequestScope {
    pub owner: SteamId,
    pub login: u64,
    pub generation: u64,
}

impl FriendRequestScope {
    pub(crate) fn live(owner: SteamId, login: u64, generation: u64, live: bool) -> Option<Self> {
        (owner != 0 && login != 0 && live).then_some(Self { owner, login, generation })
    }
}

/// The exact direction and observation revision of one request, not merely
/// its Steam ID. A same-number ABA retires this ticket.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct FriendRequestWitness {
    scope: FriendRequestScope,
    target: SteamId,
    revision: u64,
    direction: Direction,
}

impl FriendRequestWitness {
    pub fn target(self) -> SteamId { self.target }
    pub fn matches_login(self, owner: SteamId, login: u64) -> bool {
        self.scope.owner == owner && self.scope.login == login
    }

    pub fn permits(self, decision: FriendRequestDecision) -> bool {
        self.direction.permits(decision)
    }

    pub(crate) fn matches_relation(self, relation: Option<Relationship>) -> bool {
        relation.and_then(Direction::from_relation) == Some(self.direction)
    }
}

/// Published only by the authenticated actor after a full list; incremental
/// messages replace observations for touched peers, including identical
/// numbers. Raw cached Friends events do not grant this authority.
#[derive(Clone)]
pub struct FriendRequestRoster {
    pub(crate) scope: FriendRequestScope,
    pub(crate) revision: u64,
    witnesses: HashMap<SteamId, FriendRequestWitness>,
}

impl std::fmt::Debug for FriendRequestRoster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FriendRequestRoster").field("revision", &self.revision)
            .field("request_count", &self.witnesses.len()).finish_non_exhaustive()
    }
}

impl FriendRequestRoster {
    pub(crate) fn witness(&self, target: SteamId) -> Option<FriendRequestWitness> {
        self.witnesses.get(&target).copied()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum FriendRequestStatus {
    Queued, Submitted, Confirmed, Rejected, TransportFailed, Unconfirmed,
}

impl FriendRequestStatus {
    pub fn pending(self) -> bool { matches!(self, Self::Queued | Self::Submitted) }

    fn load(value: u8) -> Self {
        match value {
            0 => Self::Queued, 1 => Self::Submitted, 2 => Self::Confirmed,
            3 => Self::Rejected, 4 => Self::TransportFailed, _ => Self::Unconfirmed,
        }
    }
}

#[derive(Clone, Debug)]
pub struct FriendRequestReceipt {
    witness: FriendRequestWitness,
    decision: FriendRequestDecision,
    deadline: Instant,
    status: Arc<AtomicU8>,
}

impl FriendRequestReceipt {
    pub fn witness(&self) -> FriendRequestWitness { self.witness }
    pub fn decision(&self) -> FriendRequestDecision { self.decision }

    fn observed(&self) -> FriendRequestStatus {
        FriendRequestStatus::load(self.status.load(Ordering::Acquire))
    }

    pub fn status(&self) -> FriendRequestStatus {
        let status = self.observed();
        if status.pending() && Instant::now() >= self.deadline { FriendRequestStatus::Unconfirmed } else { status }
    }

    // Terminal receipts cannot be replaced by a duplicate or late readback.
    fn set(&self, from: FriendRequestStatus, to: FriendRequestStatus) {
        let _ = self.status.compare_exchange(from as u8, to as u8, Ordering::AcqRel, Ordering::Acquire);
    }
}

#[derive(Clone, Debug)]
pub struct FriendRequestAction {
    receipt: FriendRequestReceipt,
    claimed: Arc<AtomicBool>,
}

impl FriendRequestAction {
    pub(crate) fn new(witness: FriendRequestWitness, decision: FriendRequestDecision, now: Instant)
        -> (Self, FriendRequestReceipt)
    {
        let receipt = FriendRequestReceipt { witness, decision, deadline: now + DEADLINE,
            status: Arc::new(AtomicU8::new(FriendRequestStatus::Queued as u8)) };
        (Self { receipt: receipt.clone(), claimed: Arc::new(AtomicBool::new(false)) }, receipt)
    }

    pub(crate) fn witness(&self) -> FriendRequestWitness { self.receipt.witness }
    pub(crate) fn decision(&self) -> FriendRequestDecision { self.receipt.decision }

    fn claim(&self) -> bool {
        !self.claimed.swap(true, Ordering::AcqRel)
    }

    pub(crate) fn reject(&self) {
        self.receipt.set(FriendRequestStatus::Queued, FriendRequestStatus::Rejected);
    }

    pub(crate) fn submitted(&self, queued: bool) {
        self.receipt.set(FriendRequestStatus::Queued,
            if queued { FriendRequestStatus::Submitted } else { FriendRequestStatus::TransportFailed });
    }
}

// Preserve the command's original immutable receipt separately from the
// last observed peer witness which still cannot authorize another attempt.
struct Attempt {
    receipt: FriendRequestReceipt,
    retry_fence: FriendRequestWitness,
}

#[derive(Default)]
pub(super) struct FriendRequestBook {
    // A failed list can withdraw the roster without ending this login's
    // already submitted decisions. A real scope change still retires both.
    scope: Option<FriendRequestScope>,
    roster: Option<FriendRequestRoster>,
    attempts: HashMap<SteamId, Attempt>,
    next_revision: u64,
}

impl FriendRequestBook {
    pub(super) fn retire(&mut self) {
        self.scope = None;
        self.roster = None;
        for receipt in self.attempts.drain().map(|(_, attempt)| attempt.receipt) {
            receipt.set(FriendRequestStatus::Submitted, FriendRequestStatus::Unconfirmed);
            receipt.set(FriendRequestStatus::Queued, FriendRequestStatus::Rejected);
        }
    }

    fn enter_scope(&mut self, scope: Option<FriendRequestScope>) {
        if self.scope != scope {
            self.retire();
            self.scope = scope;
        }
    }

    /// The legacy display map may have changed. Do not admit a new action
    /// on that basis, but do not turn a transient read error into a result.
    pub(super) fn withhold(&mut self, scope: Option<FriendRequestScope>, now: Instant) {
        self.enter_scope(scope);
        self.roster = None;
        self.expire(now);
    }

    /// A full authenticated roster in exactly this login and transport is
    /// required by other friend actions too. A bare cached relationship or
    /// an incremental packet after retirement cannot authorize a join.
    pub(super) fn ready_for(&self, scope: Option<FriendRequestScope>) -> bool {
        scope.is_some_and(|scope| self.roster.as_ref().is_some_and(|r| r.scope == scope))
    }

    pub(super) fn waiting(&self) -> bool {
        self.attempts.values().any(|attempt| attempt.receipt.observed().pending())
    }

    pub(super) fn expire(&mut self, now: Instant) {
        let roster = self.roster.as_ref();
        for (&target, attempt) in &mut self.attempts {
            let receipt = &attempt.receipt;
            if now < receipt.deadline || !receipt.observed().pending() { continue; }
            // Repeated same-direction observations during an in-flight
            // command are not post-timeout evidence. Retire the latest such
            // witness when the decision expires; a future real peer read can
            // permit a fresh decision, without relabelling this receipt.
            if let Some(witness) = roster.and_then(|r| r.witness(target)) {
                attempt.retry_fence = witness;
            }
            receipt.set(FriendRequestStatus::Submitted, FriendRequestStatus::Unconfirmed);
            receipt.set(FriendRequestStatus::Queued, FriendRequestStatus::Rejected);
        }
        self.prune();
    }

    fn prune(&mut self) {
        self.attempts.retain(|id, attempt| attempt.receipt.observed().pending()
            || self.roster.as_ref().and_then(|r| r.witness(*id)) == Some(attempt.retry_fence));
    }

    pub(super) fn observe(&mut self, scope: Option<FriendRequestScope>, full: bool,
        touched: &HashSet<SteamId>, friends: &HashMap<SteamId, Relationship>, now: Instant)
        -> Option<FriendRequestRoster>
    {
        self.enter_scope(scope);
        let scope = scope?;
        self.expire(now);
        if !full && self.roster.is_none() {
            // A verified delta can settle a previously submitted decision for
            // its own peer. It cannot reconstruct a full roster from the cache.
            self.settle(false, touched, friends);
            self.prune();
            return None;
        }
        let Some(revision) = self.next_revision.checked_add(1) else { self.retire(); return None };
        self.next_revision = revision;
        let mut roster = if full {
            FriendRequestRoster { scope, revision, witnesses: HashMap::new() }
        } else {
            self.roster.take()?
        };
        roster.revision = revision;
        // Each real observation of a peer creates a fresh direction witness.
        // For incremental packets, untouched peers retain their previous one.
        let ids: Vec<_> = if full { friends.keys().copied().collect() } else { touched.iter().copied().collect() };
        for target in ids {
            roster.witnesses.remove(&target);
            if target != 0 && target != scope.owner
                && let Some(direction) = friends.get(&target).copied().and_then(Direction::from_relation)
            {
                roster.witnesses.insert(target, FriendRequestWitness { scope, target, revision, direction });
            }
        }
        self.settle(full, touched, friends);
        self.roster = Some(roster.clone());
        self.prune();
        Some(roster)
    }

    fn settle(&self, full: bool, touched: &HashSet<SteamId>, friends: &HashMap<SteamId, Relationship>) {
        for (&target, attempt) in &self.attempts {
            let receipt = &attempt.receipt;
            if !(full || touched.contains(&target)) || receipt.observed() != FriendRequestStatus::Submitted { continue; }
            let relation = friends.get(&target).copied();
            if receipt.witness.matches_relation(relation) { continue; }
            let confirmed = match receipt.decision {
                FriendRequestDecision::Accept => relation == Some(Relationship::Friend),
                FriendRequestDecision::Ignore | FriendRequestDecision::Cancel =>
                    matches!(relation, None | Some(Relationship::None)),
            };
            // Only the later actual roster can confirm the requested terminal
            // relationship. An unrelated/mismatched transition is not success.
            receipt.set(FriendRequestStatus::Submitted,
                if confirmed { FriendRequestStatus::Confirmed } else { FriendRequestStatus::Rejected });
        }
    }

    pub(super) fn admit(&mut self, action: &FriendRequestAction, scope: Option<FriendRequestScope>,
        friends: &HashMap<SteamId, Relationship>, now: Instant) -> bool
    {
        if !action.claim() { return false; }
        self.expire(now);
        let witness = action.witness();
        let target = witness.target();
        let allowed = now < action.receipt.deadline && scope == Some(witness.scope)
            && witness.permits(action.decision()) && witness.matches_relation(friends.get(&target).copied())
            && self.roster.as_ref().and_then(|r| r.witness(target)) == Some(witness)
            && !self.attempts.contains_key(&target) && self.attempts.len() < MAX_ATTEMPTS;
        if !allowed {
            action.reject();
            return false;
        }
        self.attempts.insert(target, Attempt { receipt: action.receipt.clone(), retry_fence: witness });
        true
    }
}

impl Drop for FriendRequestBook { fn drop(&mut self) { self.retire(); } }

#[cfg(test)]
mod tests {
    use super::*;
    fn scope(login: u64, generation: u64) -> Option<FriendRequestScope> {
        FriendRequestScope::live(7, login, generation, true)
    }
    fn map(relation: Relationship) -> HashMap<SteamId, Relationship> { HashMap::from([(8, relation)]) }
    fn full(book: &mut FriendRequestBook, relation: Relationship, now: Instant) -> FriendRequestWitness {
        book.observe(scope(12, 0), true, &HashSet::new(), &map(relation), now).unwrap().witness(8).unwrap()
    }

    #[test]
    fn m28z_friend_roster_authority_needs_current_full_observation_after_retire() {
        let now = Instant::now();
        let mut book = FriendRequestBook::default();
        let friends = map(Relationship::Friend);
        let touched = HashSet::from([8]);
        assert!(!book.ready_for(scope(12, 0))); // cached Friend alone grants nothing
        assert!(book.observe(scope(12, 0), false, &touched, &friends, now).is_none());
        assert!(!book.ready_for(scope(12, 0)));
        assert!(book.observe(scope(12, 0), true, &touched, &friends, now).is_some());
        assert!(book.ready_for(scope(12, 0))); // even with no request witnesses
        assert!(!book.ready_for(None)); // unauthenticated/invalid packet
        assert!(!book.ready_for(scope(12, 1)));
        assert!(!book.ready_for(scope(13, 0)));
        assert!(!book.ready_for(FriendRequestScope::live(9, 12, 0, true)));
        assert!(book.observe(None, false, &touched, &friends, now).is_none());
        assert!(!book.ready_for(scope(12, 0)));
        assert!(book.observe(scope(13, 1), false, &touched, &friends, now).is_none());
        assert!(!book.ready_for(scope(13, 1)));
        assert!(book.observe(scope(13, 1), true, &touched, &friends, now).is_some());
        assert!(book.ready_for(scope(13, 1)));
        assert!(!book.ready_for(scope(12, 0)));
    }

    #[test]
    fn friend_request_decision_aba_and_direction_never_remove_confirmed_friend() {
        let now = Instant::now();
        let mut book = FriendRequestBook::default();
        let former = full(&mut book, Relationship::RequestRecipient, now);
        let (ignore, receipt) = FriendRequestAction::new(former, FriendRequestDecision::Ignore, now);
        let touched = HashSet::from([8]);
        book.observe(scope(12, 0), false, &touched, &map(Relationship::Friend), now);
        assert!(!book.admit(&ignore, scope(12, 0), &map(Relationship::Friend), now));
        assert_eq!(receipt.observed(), FriendRequestStatus::Rejected);
        book.observe(scope(12, 0), false, &touched, &map(Relationship::RequestRecipient), now);
        let (old, _) = FriendRequestAction::new(former, FriendRequestDecision::Ignore, now);
        assert!(!book.admit(&old, scope(12, 0), &map(Relationship::RequestRecipient), now));
        let current = book.roster.as_ref().unwrap().witness(8).unwrap();
        let (bad, _) = FriendRequestAction::new(current, FriendRequestDecision::Cancel, now);
        assert!(!book.admit(&bad, scope(12, 0), &map(Relationship::RequestRecipient), now));
    }

    #[test]
    fn friend_request_decision_submit_once_and_wait_for_real_matching_roster() {
        let now = Instant::now();
        let mut book = FriendRequestBook::default();
        let w = full(&mut book, Relationship::RequestRecipient, now);
        let (accept, receipt) = FriendRequestAction::new(w, FriendRequestDecision::Accept, now);
        assert!(book.admit(&accept, scope(12, 0), &map(Relationship::RequestRecipient), now));
        assert!(!book.admit(&accept.clone(), scope(12, 0), &map(Relationship::RequestRecipient), now));
        assert_eq!(receipt.observed(), FriendRequestStatus::Queued);
        accept.submitted(true);
        assert_eq!(receipt.observed(), FriendRequestStatus::Submitted);
        book.observe(scope(12, 0), false, &HashSet::from([9]), &map(Relationship::RequestRecipient), now);
        assert_eq!(receipt.observed(), FriendRequestStatus::Submitted);
        let (duplicate, _) = FriendRequestAction::new(w, FriendRequestDecision::Ignore, now);
        assert!(!book.admit(&duplicate, scope(12, 0), &map(Relationship::RequestRecipient), now));
        book.observe(scope(12, 0), false, &HashSet::from([8]), &map(Relationship::Friend), now);
        assert_eq!(receipt.observed(), FriendRequestStatus::Confirmed);
        accept.reject();
        assert_eq!(receipt.observed(), FriendRequestStatus::Confirmed);
    }

    #[test]
    fn friend_request_decision_failure_timeout_and_reconnect_never_retry_or_reconfirm() {
        let now = Instant::now();
        let mut book = FriendRequestBook::default();
        assert!(book.observe(scope(12, 0), false, &HashSet::from([8]), &map(Relationship::RequestInitiator), now).is_none());
        let w = full(&mut book, Relationship::RequestInitiator, now);
        let (cancel, receipt) = FriendRequestAction::new(w, FriendRequestDecision::Cancel, now);
        assert!(book.admit(&cancel, scope(12, 0), &map(Relationship::RequestInitiator), now));
        cancel.submitted(false);
        assert_eq!(receipt.observed(), FriendRequestStatus::TransportFailed);
        let (same, _) = FriendRequestAction::new(w, FriendRequestDecision::Cancel, now);
        assert!(!book.admit(&same, scope(12, 0), &map(Relationship::RequestInitiator), now));
        let w = full(&mut book, Relationship::RequestInitiator, now);
        let (fresh, pending) = FriendRequestAction::new(w, FriendRequestDecision::Cancel, now);
        assert!(book.admit(&fresh, scope(12, 0), &map(Relationship::RequestInitiator), now));
        fresh.submitted(true);
        book.expire(now + DEADLINE);
        book.observe(scope(12, 0), true, &HashSet::new(), &HashMap::new(), now + DEADLINE);
        assert_eq!(pending.observed(), FriendRequestStatus::Unconfirmed);
        book.retire();
        book.observe(scope(13, 1), true, &HashSet::new(), &map(Relationship::RequestInitiator), now + DEADLINE);
        let (old, _) = FriendRequestAction::new(w, FriendRequestDecision::Cancel, now + DEADLINE);
        assert!(!book.admit(&old, scope(13, 1), &map(Relationship::RequestInitiator), now + DEADLINE));
    }

    #[test]
    fn friend_request_decision_ignoring_then_friend_is_not_confirmed_and_cancel_needs_real_removal() {
        let now = Instant::now();
        let mut book = FriendRequestBook::default();
        let w = full(&mut book, Relationship::RequestRecipient, now);
        let (ignore, receipt) = FriendRequestAction::new(w, FriendRequestDecision::Ignore, now);
        assert!(book.admit(&ignore, scope(12, 0), &map(Relationship::RequestRecipient), now));
        ignore.submitted(true);
        book.observe(scope(12, 0), true, &HashSet::new(), &map(Relationship::Friend), now);
        assert_eq!(receipt.observed(), FriendRequestStatus::Rejected);
        let w = full(&mut book, Relationship::RequestInitiator, now);
        let (cancel, receipt) = FriendRequestAction::new(w, FriendRequestDecision::Cancel, now);
        assert!(book.admit(&cancel, scope(12, 0), &map(Relationship::RequestInitiator), now));
        cancel.submitted(true);
        book.observe(scope(12, 0), false, &HashSet::from([9]), &map(Relationship::RequestInitiator), now);
        assert_eq!(receipt.observed(), FriendRequestStatus::Submitted);
        book.observe(scope(12, 0), false, &HashSet::from([8]), &HashMap::new(), now);
        assert_eq!(receipt.observed(), FriendRequestStatus::Confirmed);
        let w = full(&mut book, Relationship::RequestInitiator, now);
        let (cancel, receipt) = FriendRequestAction::new(w, FriendRequestDecision::Cancel, now);
        assert!(book.admit(&cancel, scope(12, 0), &map(Relationship::RequestInitiator), now));
        cancel.submitted(true);
        assert!(book.observe(None, true, &HashSet::new(), &HashMap::new(), now).is_none());
        assert_eq!(receipt.observed(), FriendRequestStatus::Unconfirmed);
        assert!(book.observe(scope(12, 0), false, &HashSet::from([8]), &HashMap::new(), now).is_none());
    }

    #[test]
    fn m40v_withdrawn_roster_does_not_extend_deadline_or_cross_logins() {
        let now = Instant::now();
        let touched = HashSet::from([8]);
        let original_scope = scope(12, 0);
        for (next_scope, when) in [(original_scope, now + DEADLINE), (scope(13, 0), now),
            (scope(12, 1), now), (None, now)]
        {
            let mut book = FriendRequestBook::default();
            let w = full(&mut book, Relationship::RequestInitiator, now);
            let (cancel, receipt) = FriendRequestAction::new(w, FriendRequestDecision::Cancel, now);
            assert!(book.admit(&cancel, original_scope, &map(Relationship::RequestInitiator), now));
            cancel.submitted(true);
            book.withhold(original_scope, now);
            assert_eq!(receipt.observed(), FriendRequestStatus::Submitted);
            assert!(book.observe(next_scope, false, &touched, &HashMap::new(), when).is_none());
            assert_eq!(receipt.observed(), FriendRequestStatus::Unconfirmed);
            book.observe(scope(13, 1), true, &touched, &HashMap::new(), when);
            assert_eq!(receipt.observed(), FriendRequestStatus::Unconfirmed);
        }
    }

    #[test]
    fn m44g_pending_request_refreshes_do_not_consume_a_direction_reversal() {
        let now = Instant::now();
        let scope = scope(12, 0);
        let touched = HashSet::from([8]);
        for (old_rel, old_decision, new_rel, new_decision) in [
            (Relationship::RequestRecipient, FriendRequestDecision::Ignore,
                Relationship::RequestInitiator, FriendRequestDecision::Cancel),
            (Relationship::RequestInitiator, FriendRequestDecision::Cancel,
                Relationship::RequestRecipient, FriendRequestDecision::Accept),
        ] {
            let mut book = FriendRequestBook::default();
            let old = full(&mut book, old_rel, now);
            let (first, old_receipt) = FriendRequestAction::new(old, old_decision, now);
            assert!(book.admit(&first, scope, &map(old_rel), now));
            first.submitted(true);

            for refreshed_full in [true, false, true] {
                let repeated = book.observe(scope, refreshed_full, &touched, &map(old_rel), now)
                    .unwrap().witness(8).unwrap();
                assert_ne!(repeated, old);
                let (duplicate, denied) = FriendRequestAction::new(repeated, old_decision, now);
                assert!(!book.admit(&duplicate, scope, &map(old_rel), now));
                assert_eq!(denied.observed(), FriendRequestStatus::Rejected);
                assert_eq!(old_receipt.observed(), FriendRequestStatus::Submitted);
            }

            let current = book.observe(scope, false, &touched, &map(new_rel), now)
                .unwrap().witness(8).unwrap();
            assert_eq!(old_receipt.observed(), FriendRequestStatus::Rejected);
            let (stale, _) = FriendRequestAction::new(old, old_decision, now);
            assert!(!book.admit(&stale, scope, &map(new_rel), now));
            let (next, next_receipt) = FriendRequestAction::new(current, new_decision, now);
            assert!(book.admit(&next, scope, &map(new_rel), now));
            assert!(!book.admit(&next.clone(), scope, &map(new_rel), now));
            next.submitted(true);

            let resolved = match new_decision {
                FriendRequestDecision::Accept => map(Relationship::Friend),
                _ => HashMap::new(),
            };
            book.observe(scope, false, &touched, &resolved, now);
            assert_eq!(next_receipt.observed(), FriendRequestStatus::Confirmed);
            assert_eq!(old_receipt.observed(), FriendRequestStatus::Rejected);
        }
    }

    #[test]
    fn m44g_first_same_peer_reinvite_is_actionable_after_verified_ignore_removal() {
        let now = Instant::now();
        let scope = scope(12, 0);
        let touched = HashSet::from([8]);
        let incoming = map(Relationship::RequestRecipient);
        for (full_removal, withheld_before_removal) in [(false, false), (true, false), (false, true)] {
            let mut book = FriendRequestBook::default();
            let old = full(&mut book, Relationship::RequestRecipient, now);
            let (ignore, ignored) = FriendRequestAction::new(old, FriendRequestDecision::Ignore, now);
            assert!(book.admit(&ignore, scope, &incoming, now));
            ignore.submitted(true);

            if withheld_before_removal {
                book.withhold(scope, now);
                assert!(book.observe(scope, false, &HashSet::from([9]), &HashMap::new(), now).is_none());
                assert_eq!(ignored.observed(), FriendRequestStatus::Submitted);
            }
            let empty = book.observe(scope, full_removal, &touched, &HashMap::new(), now);
            assert!(empty.as_ref().and_then(|roster| roster.witness(8)).is_none());
            assert_eq!(ignored.observed(), FriendRequestStatus::Confirmed);

            // The removal and renewed invite may both land before the UI
            // reports the first receipt. No timer or extra refresh is needed.
            let current = book.observe(scope, withheld_before_removal, &touched, &incoming, now)
                .unwrap().witness(8).unwrap();
            assert_ne!(current, old);
            let (stale, _) = FriendRequestAction::new(old, FriendRequestDecision::Ignore, now);
            assert!(!book.admit(&stale, scope, &incoming, now));
            let (accept, accepted) = FriendRequestAction::new(current, FriendRequestDecision::Accept, now);
            assert!(book.admit(&accept, scope, &incoming, now));
            accept.submitted(true);
            book.observe(scope, true, &touched, &incoming, now);
            assert_eq!(accepted.observed(), FriendRequestStatus::Submitted);
            book.observe(scope, false, &touched, &map(Relationship::Friend), now);
            assert_eq!(accepted.observed(), FriendRequestStatus::Confirmed);
            assert_eq!(ignored.observed(), FriendRequestStatus::Confirmed);
        }
    }

    #[test]
    fn m46v_reinvite_before_receipt_poll_does_not_relabel_either_decision() {
        use FriendRequestDecision::{Accept, Ignore};
        use FriendRequestStatus::{Confirmed, Rejected, Submitted};

        let now = Instant::now();
        let scope = scope(12, 0);
        let touched = HashSet::from([8]);
        let incoming = map(Relationship::RequestRecipient);
        for (first_decision, second_decision) in [(Accept, Ignore), (Ignore, Accept)] {
            for full_resolution in [false, true] {
                let mut book = FriendRequestBook::default();
                let first_witness = full(&mut book, Relationship::RequestRecipient, now);
                let (first, first_receipt) = FriendRequestAction::new(first_witness, first_decision, now);
                assert!(book.admit(&first, scope, &incoming, now));
                first.submitted(true); // Same local send boundary used by the actor, no transport.
                let first_relation = match first_decision {
                    Accept => map(Relationship::Friend),
                    Ignore => HashMap::new(),
                    _ => unreachable!(),
                };
                let second_relation = match second_decision {
                    Accept => map(Relationship::Friend),
                    Ignore => HashMap::new(),
                    _ => unreachable!(),
                };

                // Deliver the first authenticated relationship and its duplicate
                // before anyone reads the shared command receipt.
                for delay_ms in [1, 2] {
                    let updated = book.observe(scope, full_resolution, &touched, &first_relation,
                        now + Duration::from_millis(delay_ms)).unwrap();
                    assert!(updated.witness(8).is_none());
                }
                let t = now + Duration::from_millis(3);
                let current = book.observe(scope, false, &touched, &incoming, t)
                    .unwrap().witness(8).unwrap();
                assert_ne!(current, first_witness);
                assert!(!book.admit(&first.clone(), scope, &incoming, t));
                let (stale, stale_receipt) = FriendRequestAction::new(first_witness, first_decision, t);
                assert!(!book.admit(&stale, scope, &incoming, t));
                assert_eq!(stale_receipt.status(), Rejected);

                let (second, second_receipt) = FriendRequestAction::new(current, second_decision, t);
                assert!(book.admit(&second, scope, &incoming, t));
                second.submitted(true);
                let duplicate_witness = book.observe(scope, false, &touched, &incoming,
                    now + Duration::from_millis(4)).unwrap().witness(8).unwrap();
                let (repeat, repeat_receipt) = FriendRequestAction::new(duplicate_witness, second_decision, t);
                assert!(!book.admit(&repeat, scope, &incoming, t));
                assert_eq!(repeat_receipt.status(), Rejected);
                assert_eq!(second_receipt.status(), Submitted);

                // Resolve the second decision before polling the old one. Repeated
                // verified frames cannot confirm twice or recreate either request.
                for delay_ms in [5, 6] {
                    let updated = book.observe(scope, !full_resolution, &touched, &second_relation,
                        now + Duration::from_millis(delay_ms)).unwrap();
                    assert!(updated.witness(8).is_none());
                    assert!(!book.waiting());
                    assert_eq!(first_receipt.status(), Confirmed);
                    assert_eq!(first_receipt.decision(), first_decision);
                    assert_eq!(second_receipt.status(), Confirmed);
                    assert_eq!(second_receipt.decision(), second_decision);
                }
            }
        }
    }

    #[test]
    fn m48u_transport_retry_needs_a_fresh_peer_observation_and_keeps_other_receipts() {
        use FriendRequestDecision::{Accept, Cancel, Ignore};
        use FriendRequestStatus::{Confirmed, Rejected, Submitted, TransportFailed};

        let now = Instant::now();
        let scope = scope(12, 0);
        let primary = 8;
        let other = 9;
        for (relation, decision, resolved) in [
            (Relationship::RequestRecipient, Accept, Some(Relationship::Friend)),
            (Relationship::RequestRecipient, Ignore, None),
            (Relationship::RequestInitiator, Cancel, Some(Relationship::None)),
        ] {
            let mut book = FriendRequestBook::default();
            let mut friends = HashMap::from([
                (primary, relation),
                (other, Relationship::RequestRecipient),
            ]);
            let roster = book.observe(scope, true, &HashSet::new(), &friends, now).unwrap();
            let original_witness = roster.witness(primary).unwrap();
            let (first, first_receipt) = FriendRequestAction::new(original_witness, decision, now);
            assert!(book.admit(&first, scope, &friends, now));
            first.submitted(false); // Local transport did not queue the action.
            assert_eq!(first_receipt.status(), TransportFailed);

            let (other_action, other_receipt) =
                FriendRequestAction::new(roster.witness(other).unwrap(), Accept, now);
            assert!(book.admit(&other_action, scope, &friends, now));
            other_action.submitted(true);

            let roster = book.observe(scope, false, &HashSet::from([other]), &friends, now).unwrap();
            assert_eq!(roster.witness(primary), Some(original_witness));
            let (repeat, rejected) = FriendRequestAction::new(original_witness, decision, now);
            assert!(!book.admit(&repeat, scope, &friends, now));
            assert_eq!(rejected.status(), Rejected);
            assert_eq!(other_receipt.status(), Submitted);

            let refreshed = book.observe(scope, false, &HashSet::from([primary]), &friends, now).unwrap();
            let fresh_witness = refreshed.witness(primary).unwrap();
            assert_ne!(fresh_witness, original_witness);
            let (retry, retried) = FriendRequestAction::new(fresh_witness, decision, now);
            assert!(book.admit(&retry, scope, &friends, now));
            assert!(!book.admit(&retry.clone(), scope, &friends, now));
            retry.submitted(true);
            assert_eq!(retried.status(), Submitted);

            friends.insert(other, Relationship::Friend);
            book.observe(scope, false, &HashSet::from([other]), &friends, now);
            assert_eq!(other_receipt.status(), Confirmed);
            assert_eq!(retried.status(), Submitted);
            assert!(book.waiting());

            if let Some(relation) = resolved { friends.insert(primary, relation); }
            else { friends.remove(&primary); }
            let result = book.observe(scope, false, &HashSet::from([primary]), &friends, now).unwrap();
            assert!(result.witness(primary).is_none());
            assert_eq!(retried.status(), Confirmed);
            assert_eq!(first_receipt.status(), TransportFailed);
            assert_eq!(other_receipt.status(), Confirmed);
            assert!(!book.waiting());
        }
    }

    #[test]
    fn m48u_cancel_confirmation_and_new_outgoing_request_keep_distinct_receipts() {
        use FriendRequestDecision::Cancel;
        use FriendRequestStatus::{Confirmed, Rejected, Submitted, TransportFailed};

        let now = Instant::now();
        let scope = scope(12, 0);
        let touched = HashSet::from([8]);
        let outgoing = map(Relationship::RequestInitiator);
        for full_removal in [false, true] {
            let mut book = FriendRequestBook::default();
            let old = full(&mut book, Relationship::RequestInitiator, now);
            let (cancel, cancelled) = FriendRequestAction::new(old, Cancel, now);
            assert!(book.admit(&cancel, scope, &outgoing, now));
            cancel.submitted(true);

            let cleared = book.observe(scope, full_removal, &touched, &HashMap::new(), now).unwrap();
            assert!(cleared.witness(8).is_none());
            let next = book.observe(scope, false, &touched, &outgoing, now).unwrap().witness(8).unwrap();
            assert_ne!(old, next);
            let (stale, denied) = FriendRequestAction::new(old, Cancel, now);
            assert!(!book.admit(&stale, scope, &outgoing, now));
            assert_eq!(denied.status(), Rejected);

            let (second, failed) = FriendRequestAction::new(next, Cancel, now);
            assert!(book.admit(&second, scope, &outgoing, now));
            second.submitted(false);
            assert_eq!(failed.status(), TransportFailed);
            assert_eq!(cancelled.status(), Confirmed);

            let current = full(&mut book, Relationship::RequestInitiator, now);
            let (retry, finished) = FriendRequestAction::new(current, Cancel, now);
            assert!(book.admit(&retry, scope, &outgoing, now));
            retry.submitted(true);
            book.observe(scope, false, &HashSet::from([9]), &outgoing, now);
            assert_eq!(finished.status(), Submitted);
            book.observe(scope, !full_removal, &touched, &map(Relationship::None), now);
            assert_eq!(finished.status(), Confirmed);
            assert_eq!(cancelled.status(), Confirmed);
            assert_eq!(failed.status(), TransportFailed);
            assert!(!book.waiting());
        }
    }

    #[test]
    fn friend_request_decision_state_rejects_raw_cache_late_roster_and_same_owner_relogin() {
        use crate::{Event, Link, State};
        let now = Instant::now();
        let mut book = FriendRequestBook::default();
        let mut state = State::default();
        let login = Event::LoggedIn { steam_id: 7, account: "fixture".into() };
        let incoming = Event::Friends(vec![(8, Relationship::RequestRecipient)]);
        state.apply(&Event::Link(Link::Online));
        state.apply(&login);
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 12 });
        state.apply(&incoming);
        assert!(!state.friend_request_roster_ready());
        assert!(state.friend_request_witness(8).is_none());
        let old = book.observe(scope(12, 0), true, &HashSet::new(),
            &map(Relationship::RequestRecipient), now).unwrap();
        state.apply(&Event::FriendRequestRoster(old.clone()));
        let first = state.friend_request_witness(8).unwrap();
        assert!(first.permits(FriendRequestDecision::Accept));
        assert!(!first.permits(FriendRequestDecision::Cancel));
        state.apply(&Event::Friends(vec![(8, Relationship::Friend)]));
        assert!(state.friend_request_witness(8).is_none());
        state.apply(&incoming);
        state.apply(&Event::FriendRequestRoster(old.clone()));
        assert!(state.friend_request_witness(8).is_none());
        let new = book.observe(scope(12, 0), true, &HashSet::new(),
            &map(Relationship::RequestRecipient), now).unwrap();
        state.apply(&Event::FriendRequestRoster(new.clone()));
        assert_ne!(state.friend_request_witness(8), Some(first));
        state.apply(&Event::FriendRequestRoster(old.clone()));
        assert_eq!(state.friend_request_witness(8), new.witness(8));
        state.apply(&login);
        state.apply(&Event::FriendRequestRoster(new.clone()));
        assert!(state.friend_request_witness(8).is_none());
        state.apply(&Event::Link(Link::Offline));
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LoggedOut { reason: "fixture".into() });
        state.apply(&login);
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 12 });
        state.apply(&incoming);
        state.apply(&Event::FriendRequestRoster(new));
        assert!(state.friend_request_witness(8).is_none());
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 13 });
        let fresh = book.observe(scope(13, 1), true, &HashSet::new(),
            &map(Relationship::RequestRecipient), now).unwrap();
        state.apply(&incoming);
        state.apply(&Event::FriendRequestRoster(fresh));
        assert!(state.friend_request_witness(8).is_some());
        assert!(!state.friend_request_login_current(first));
    }

    #[test]
    fn m50p_expired_attempt_requires_post_expiry_peer_observation() {
        use FriendRequestDecision::{Accept, Ignore, Cancel};
        use FriendRequestStatus::{Confirmed, Rejected, Submitted, Unconfirmed};
        let now = Instant::now();
        let scope = scope(12, 0);
        for (relation, decision, resolved) in [
            (Relationship::RequestRecipient, Accept, Some(Relationship::Friend)),
            (Relationship::RequestRecipient, Ignore, None),
            (Relationship::RequestInitiator, Cancel, Some(Relationship::None)),
        ] {
            for refreshed_full in [false, true] {
                let mut book = FriendRequestBook::default();
                let roster = HashMap::from([(8, relation), (9, Relationship::RequestRecipient)]);
                let first = book.observe(scope, true, &HashSet::new(), &roster, now).unwrap();
                let (action, expired) = FriendRequestAction::new(first.witness(8).unwrap(), decision, now);
                assert!(book.admit(&action, scope, &roster, now));
                action.submitted(true);
                let peer = first.witness(9).unwrap();
                let (other, other_receipt) = FriendRequestAction::new(peer, Accept, now + Duration::from_secs(10));
                assert!(book.admit(&other, scope, &roster, now + Duration::from_secs(10)));
                other.submitted(true);
                let refreshed = book.observe(scope, refreshed_full, &HashSet::from([8]), &roster,
                    now + Duration::from_secs(15)).unwrap().witness(8).unwrap();
                assert_ne!(refreshed, action.witness());
                let (pending_duplicate, _) = FriendRequestAction::new(refreshed, decision, now + Duration::from_secs(15));
                assert!(!book.admit(&pending_duplicate, scope, &roster, now + Duration::from_secs(15)));
                let t = now + DEADLINE;
                book.expire(t);
                assert_eq!(expired.observed(), Unconfirmed);
                assert_eq!(other_receipt.observed(), Submitted);
                // A refreshed witness obtained while the prior command was
                // pending is not post-expiry evidence that it is safe to retry.
                let (stale, denied) = FriendRequestAction::new(refreshed, decision, t);
                assert!(!book.admit(&stale, scope, &roster, t), "pre-expiry refresh must not authorize another action");
                assert_eq!(denied.observed(), Rejected);
                let still_stale = book.observe(scope, false, &HashSet::from([9]), &roster, t).unwrap().witness(8).unwrap();
                assert_eq!(still_stale, refreshed);
                let (unrelated, _) = FriendRequestAction::new(still_stale, decision, t);
                assert!(!book.admit(&unrelated, scope, &roster, t));
                // A new actual peer observation after expiry permits a fresh
                // user action, preserves the other peer, and cannot relabel the old receipt.
                let fresh = book.observe(scope, refreshed_full, &HashSet::from([8]), &roster, t).unwrap().witness(8).unwrap();
                let (retry, retried) = FriendRequestAction::new(fresh, decision, t);
                assert!(book.admit(&retry, scope, &roster, t));
                assert!(!book.admit(&retry.clone(), scope, &roster, t));
                retry.submitted(true);
                let mut resolved_roster = roster.clone();
                if let Some(relation) = resolved { resolved_roster.insert(8, relation); }
                else { resolved_roster.remove(&8); }
                book.observe(scope, false, &HashSet::from([8]), &resolved_roster, t);
                assert_eq!(retried.observed(), Confirmed);
                assert_eq!(expired.observed(), Unconfirmed);
                assert_eq!(other_receipt.observed(), Submitted);
            }
        }
    }

    #[test]
    fn m50p_group_projection_and_request_confirmation_keep_separate_authority() {
        use crate::friend_groups::{Scope, FriendGroup, FriendGroupsReceipt, ReadState};
        let now = Instant::now();
        let scope = scope(12, 0);
        let group_scope = Scope::current(7, 12, 0, true).unwrap();
        let groups = |turn| FriendGroupsReceipt::observed(group_scope, turn,
            Some(vec![FriendGroup { id: 1, name: "fixture".into(), members: vec![8] }]));
        let mut book = FriendRequestBook::default();
        let mut read = ReadState::default();
        let incoming = map(Relationship::RequestRecipient);
        read.receive(&FriendGroupsReceipt::bound(group_scope), 7, 12, true, &incoming);
        read.receive(&groups(1), 7, 12, true, &incoming);
        assert!(read.current(7, 12, true).is_none());
        let incoming_witness = book.observe(scope, true, &HashSet::new(), &incoming, now).unwrap().witness(8).unwrap();
        let (accept, receipt) = FriendRequestAction::new(incoming_witness, FriendRequestDecision::Accept, now);
        assert!(book.admit(&accept, scope, &incoming, now));
        accept.submitted(true);

        // Authenticated roster changes before caller reads command receipt.
        // Group classification still needs its own later observed turn.
        let accepted = map(Relationship::Friend);
        let updated = book.observe(scope, false, &HashSet::from([8]), &accepted, now).unwrap();
        assert!(updated.witness(8).is_none());
        read.prune(&accepted);
        read.receive(&groups(1), 7, 12, true, &accepted);
        assert!(read.current(7, 12, true).is_none());
        read.receive(&groups(2), 7, 12, true, &accepted);
        let projected = read.current(7, 12, true).unwrap();
        assert_eq!(projected.classified_members(), &[8]);
        assert_eq!(receipt.observed(), FriendRequestStatus::Confirmed);
        assert!(!book.admit(&accept.clone(), scope, &accepted, now));

        // Request ABA: later roster is independent of prior acceptance, and
        // the old group receipt cannot resurrect a classified request.
        read.prune(&incoming);
        read.receive(&groups(2), 7, 12, true, &incoming);
        assert!(read.current(7, 12, true).unwrap().classified_members().is_empty());
        let new = book.observe(scope, true, &HashSet::new(), &incoming, now).unwrap().witness(8).unwrap();
        assert_ne!(incoming_witness, new);
        let (old, denied) = FriendRequestAction::new(incoming_witness, FriendRequestDecision::Ignore, now);
        assert!(!book.admit(&old, scope, &incoming, now));
        assert_eq!(denied.observed(), FriendRequestStatus::Rejected);
        assert_eq!(receipt.observed(), FriendRequestStatus::Confirmed);
    }

    #[test]
    fn m53z_expired_queued_click_does_not_consume_reinvite_or_relabel_ignore() {
        use FriendRequestDecision::{Accept, Ignore};
        use FriendRequestStatus::{Confirmed, Queued, Rejected, Submitted};

        let now = Instant::now();
        let scope = scope(12, 0);
        let touched = HashSet::from([8]);
        let incoming = map(Relationship::RequestRecipient);
        let mut book = FriendRequestBook::default();
        let old = full(&mut book, Relationship::RequestRecipient, now);
        let (ignore, ignored) = FriendRequestAction::new(old, Ignore, now);
        assert!(book.admit(&ignore, scope, &incoming, now));
        ignore.submitted(true);
        let cleared = book.observe(scope, false, &touched, &HashMap::new(),
            now + Duration::from_secs(1)).unwrap();
        assert!(cleared.witness(8).is_none());
        assert_eq!(ignored.observed(), Confirmed);

        // The same friend sends a new request. This click waits locally
        // until its own deadline, before ever reaching the send boundary.
        let shown = now + Duration::from_secs(2);
        let roster = book.observe(scope, false, &touched, &incoming, shown).unwrap();
        let fresh = roster.witness(8).unwrap();
        assert_ne!(old, fresh);
        let (delayed, delay_result) = FriendRequestAction::new(fresh, Accept, shown);
        assert_eq!(delay_result.observed(), Queued);
        assert!(!book.waiting());
        let deadline = shown + DEADLINE;
        assert!(!book.admit(&delayed, scope, &incoming, deadline));
        assert_eq!(delay_result.observed(), Rejected);
        assert!(!book.waiting());

        // Expiry without admission must not consume the still-current request.
        // Only this fresh explicit click can reach the synthetic send sink.
        let roster = book.observe(scope, false, &HashSet::from([9]), &incoming, deadline).unwrap();
        assert_eq!(roster.witness(8), Some(fresh));
        let (accept, accepted) = FriendRequestAction::new(fresh, Accept, deadline);
        let mut submissions = 0;
        for click in [&accept, &accept.clone(), &delayed] {
            if book.admit(click, scope, &incoming, deadline) {
                submissions += 1;
                click.submitted(true);
            }
        }
        assert_eq!(submissions, 1);
        assert_eq!(accepted.observed(), Submitted);

        ignore.submitted(false); // delayed local completion cannot rewrite the old receipt
        assert_eq!(ignored.decision(), Ignore);
        assert_eq!(ignored.observed(), Confirmed);
        assert_eq!(accepted.observed(), Submitted);
        let settled = book.observe(scope, false, &touched, &map(Relationship::Friend), deadline)
            .unwrap();
        assert!(settled.witness(8).is_none());
        assert_eq!(accepted.decision(), Accept);
        assert_eq!(accepted.observed(), Confirmed);
        assert_eq!(delay_result.observed(), Rejected);
        assert!(!book.waiting());
    }

    #[test]
    fn m53z_late_previous_account_roster_leaves_current_reinvite_selectable() {
        use crate::{Event, Link, State};
        use FriendRequestDecision::{Accept, Ignore};
        use FriendRequestStatus::{Confirmed, Submitted};

        let now = Instant::now();
        let touched = HashSet::from([8]);
        let incoming = map(Relationship::RequestRecipient);
        let mut former_book = FriendRequestBook::default();
        let prior_scope = scope(12, 0);
        let old = full(&mut former_book, Relationship::RequestRecipient, now);
        let (ignore, ignored) = FriendRequestAction::new(old, Ignore, now);
        assert!(former_book.admit(&ignore, prior_scope, &incoming, now));
        ignore.submitted(true);
        former_book.observe(prior_scope, false, &touched, &HashMap::new(), now);
        assert_eq!(ignored.observed(), Confirmed);
        let previous = former_book.observe(prior_scope, false, &touched, &incoming, now).unwrap();

        // The same peer appears in a new account's first roster. The previous
        // account's later observation number is not a measure of freshness.
        let current_scope = FriendRequestScope::live(9, 13, 1, true);
        let mut book = FriendRequestBook::default();
        let current = book.observe(current_scope, true, &touched, &incoming, now).unwrap();
        assert!(previous.revision > current.revision);
        let fresh = current.witness(8).unwrap();
        let mut state = State::default();
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LoggedIn { steam_id: 9, account: "new-fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 9, epoch: 13 });
        state.apply(&Event::Friends(vec![(8, Relationship::RequestRecipient)]));
        state.apply(&Event::FriendRequestRoster(current));
        assert_eq!(state.friend_request_witness(8), Some(fresh));
        state.apply(&Event::FriendRequestRoster(previous));
        assert_eq!(state.friend_request_witness(8), Some(fresh));

        let (accept, accepted) = FriendRequestAction::new(state.friend_request_witness(8).unwrap(), Accept, now);
        assert!(book.admit(&accept, current_scope, &incoming, now));
        accept.submitted(true);
        assert!(!book.admit(&accept.clone(), current_scope, &incoming, now));
        assert_eq!(accepted.observed(), Submitted);
        assert_eq!(ignored.observed(), Confirmed);
        book.observe(current_scope, false, &touched, &map(Relationship::Friend), now);
        assert_eq!(accepted.observed(), Confirmed);
    }

}
