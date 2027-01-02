//! Steam Family borrowed-library ownership, copy availability, lender active/busy
//! conflict detection, and account-scoped isolation helpers.
//!
//! The catalogue may prove a copy source before Steam proves live occupancy.
//! Offline, cross-account, or ambiguous data never proves a live copy count or
//! conflict; even a verified catalogue needs a current connection and app row.

use crate::state::{Phase, State};
use model::{AppId, Family, FamilyPlayingMember, FamilyRole, FamilyRunningApp, FamilyStatus, PreferredCopyState, SharedApp, SteamId};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

// Local-only revision for exact AppID reports. It is not persisted or sent.
static NEXT_RUNNING_REPORT: AtomicU64 = AtomicU64::new(1);

/// Connection-local launch evidence for the actor and its queued workers.
/// Family updates and authenticated same-account device updates have separate
/// ingress paths. The sparse state carries neither credentials nor any launch
/// permission, and is never populated from a UI decision.
#[derive(Clone, Default)]
pub(crate) struct FamilyLaunchSnapshot(std::sync::Arc<std::sync::Mutex<LaunchFamilyEvidence>>);

/// Negative-only, connection-local provenance. A failed catalogue refresh
/// may retire the whole index; do not turn a previously known borrowed or
/// occupied app into an unrelated never-seen app in the queued actor.
#[derive(Default)]
struct LaunchFamilyEvidence {
    state: State,
    affected: BTreeSet<AppId>,
}

impl LaunchFamilyEvidence {
    fn remember(&mut self, event: &crate::Event) {
        let Some(index) = current_index(&self.state) else { return };
        match event {
            crate::Event::Family { .. } => {
                self.affected.extend(index.apps.iter().filter_map(|(&app, row)|
                    (!row.excluded && !row.owned_by_viewer).then_some(app)));
            }
            crate::Event::FamilyRunningApps { apps, .. } => {
                for app in apps {
                    let status = inspect(&self.state, app.app_id);
                    if status.is_busy() || index.missing_fenced.contains(&app.app_id) {
                        self.affected.insert(app.app_id);
                    }
                }
            }
            crate::Event::PreferredCopyChanged { steam_id, family_id, app_id, .. }
                if *steam_id == self.state.steam_id && *family_id == index.scope.family_id =>
            {
                if index.missing_fenced.contains(app_id) {
                    self.affected.insert(*app_id);
                }
            }
            _ => {}
        }
    }

    fn block_reason(&self, app: AppId) -> Option<&'static str> {
        known_family_play_block(&self.state, app).or_else(||
            (self.affected.contains(&app)
                && inspect(&self.state, app).availability == Availability::Unknown)
                .then_some("Game is unavailable"))
    }
}

impl FamilyLaunchSnapshot {
    pub(crate) fn connected(owner: SteamId, epoch: u64) -> Self {
        if owner == 0 || epoch == 0 { return Self::default(); }
        let mut state = State::default();
        state.steam_id = owner;
        state.launch_epoch = epoch;
        state.phase = Phase::LoggedIn;
        state.link = crate::Link::Online;
        state.account = "family-actor".into();
        // This is a local incarnation marker, not an inventory grant.
        state.inventory_access = Some(std::sync::Arc::new(()));
        Self(std::sync::Arc::new(std::sync::Mutex::new(LaunchFamilyEvidence {
            state, affected: BTreeSet::new(),
        })))
    }

    pub(crate) fn retire(&self) {
        if let Ok(mut cache) = self.0.lock() { *cache = LaunchFamilyEvidence::default(); }
    }

    pub(crate) fn observe(&self, event: &crate::Event) {
        if !matches!(event, crate::Event::Family { .. } | crate::Event::FamilyRunningApps { .. }
            | crate::Event::FamilyAction(_) | crate::Event::PreferredCopyChanged { .. }) { return; }
        if let Ok(mut cache) = self.0.lock() {
            cache.state.apply(event);
            cache.remember(event);
        }
    }

    /// Called only for the session actor's authenticated device observation.
    /// Do not let the family event sink populate this separate busy reason.
    pub(crate) fn observe_other_device(&self, event: &crate::Event) {
        if !matches!(event, crate::Event::OtherDevicePlaying { .. }) {
            return;
        }
        if let Ok(mut cache) = self.0.lock() {
            cache.state.apply(event);
        }
    }

    fn matches_transport(state: &State, owner: SteamId, epoch: u64) -> bool {
        owner != 0 && epoch != 0 && state.steam_id == owner
            && state.launch_epoch == epoch && state.online()
    }

    fn device_busy(state: &State) -> bool {
        let sample = state.other_device_playing.map(|(blocked, _, at)| (blocked, at));
        crate::session::other_device_blocks_play_at(state.link, sample, std::time::Instant::now())
    }

    pub(crate) fn other_device_blocks_play(&self, owner: SteamId, epoch: u64) -> bool {
        self.0.lock().is_ok_and(|cache| Self::matches_transport(&cache.state, owner, epoch)
            && Self::device_busy(&cache.state))
    }

    /// Wrap only the existing family login event source. Reconnection replaces
    /// the whole snapshot and revokes the old sink; a late retired clone
    /// cannot populate the replacement. Never hold a mutex while forwarding.
    pub(crate) fn sink(&self, output: &crate::Sink) -> crate::Sink {
        let snapshot = self.clone();
        let output = output.clone();
        std::sync::Arc::new(move |event| { snapshot.observe(&event); output(event); })
    }

    /// An already queued online launch worker must not use a retired
    /// connection, including a same-account reconnect. A live unknown
    /// family catalogue is still not evidence of busy.
    pub(crate) fn worker_block_reason(&self, owner: SteamId, epoch: u64, app_id: AppId) -> Option<&'static str> {
        let Ok(cache) = self.0.lock() else { return Some("Game is unavailable"); };
        if !Self::matches_transport(&cache.state, owner, epoch) {
            return Some("Game is unavailable");
        }
        if Self::device_busy(&cache.state) {
            return Some(crate::session::OTHER_DEVICE_PLAYING_REASON);
        }
        cache.block_reason(app_id)
    }

    /// A proven conflict names the exact busy copy. A known family-dependent
    /// but unresolved or revoked observation denies without inventing busy.
    /// Other apps and the narrow initial personal-copy exception are unchanged.
    pub(crate) fn block_reason(&self, owner: SteamId, epoch: u64, app_id: AppId) -> Option<&'static str> {
        let cache = self.0.lock().ok()?;
        if owner == 0 || epoch == 0 || app_id == 0
            || cache.state.steam_id != owner || cache.state.launch_epoch != epoch {
            return None;
        }
        cache.block_reason(app_id)
    }
}

/// The sparse actor cache is a negative-only gate, not license authority.
/// An unrelated/never-known app is not evidence of family occupation. But
/// a known borrowed or retired/ambiguous exact row must not turn Unknown
/// into permission when an already queued launch reaches the actor/worker.
fn known_family_play_block(state: &State, app_id: AppId) -> Option<&'static str> {
    known_family_play_block_at(state, app_id, RunningReportStamp::now())
}

fn known_family_play_block_at(state: &State, app_id: AppId, now: RunningReportStamp) -> Option<&'static str> {
    let status = inspect(state, app_id);
    if let Some(conflict) = status.conflict() {
        // A retained negative still blocks the worker after the display witness
        // expires. It no longer says who is occupying a particular copy now.
        let fresh = current_index(state).and_then(|index| app_running_report(state, index, app_id))
            .is_some_and(|(_, witness)| witness.received.display_remaining(now).is_some());
        return Some(match conflict {
            _ if !fresh => "Game is unavailable",
            LenderConflict::AllCopiesInUse { .. } => "All family copies in use",
            LenderConflict::PreferredLenderBusy { lender, .. }
                if status.is_owned_by_viewer() && *lender == state.steam_id => "Your copy is in use",
            LenderConflict::PreferredLenderBusy { lender, .. }
                if status.is_borrowed() && status.source == CopySource::Preferred(*lender) => "Preferred copy in use",
            _ => "Game is unavailable",
        });
    }
    let unresolved = matches!(&status.availability, Availability::Unknown)
        && match &status.ownership {
            Ownership::Borrowed { .. } => true,
            Ownership::Owned { .. } => !owned_app_missing_running_row(state, app_id),
            Ownership::Unknown => current_index(state).is_some_and(|index| index.missing_fenced.contains(&app_id)),
            _ => false,
        };
    unresolved.then_some("Game is unavailable")
}

// Like the Family settings catalogue, a displayed observation is bounded.
// This clock is for presentation only. Expiry neither proves idle nor retires
// the actor's negative launch evidence.
const COPY_DISPLAY_AGE: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RunningReportStamp {
    monotonic: Instant,
    wall: SystemTime,
}

impl RunningReportStamp {
    fn now() -> Self {
        Self { monotonic: Instant::now(), wall: SystemTime::now() }
    }

    fn display_remaining(self, now: Self) -> Option<Duration> {
        let age = now.monotonic.checked_duration_since(self.monotonic)?
            .max(now.wall.duration_since(self.wall).ok()?);
        COPY_DISPLAY_AGE.checked_sub(age).filter(|left| !left.is_zero())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RunningReportWitness {
    revision: u64,
    received: RunningReportStamp,
}

/// Connection-scoped snapshot of currently running apps inside one Steam Family.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningSnapshot {
    pub family_id: u64,
    pub apps: BTreeMap<AppId, Vec<FamilyPlayingMember>>,
    steam_id: SteamId,
    connection: Generation,
    // Per-app identity distinguishes a fresh report from identical values
    // that return after a contradictory row or retired catalogue.
    witnesses: BTreeMap<AppId, RunningReportWitness>,
    // Local-only negative revision: an unknown row after a contradictory
    // report cannot resurrect an earlier missing-row gesture.
    retired: BTreeMap<AppId, u64>,
}

impl RunningSnapshot {
    fn belongs_to(&self, scope: &FamilyGuardScope) -> bool {
        self.steam_id == scope.steam_id && self.family_id == scope.family_id
            && scope.generation.as_ref() == Some(&self.connection)
    }
}

/// Verified account and optional Steam Family identity used to isolate cached
/// UI state, notices, and projections across account switches and disconnects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AccountScope {
    pub steam_id: SteamId,
    pub family_id: Option<u64>,
}

impl AccountScope {
    /// Current verified account scope, or `None` when logged out, `steam_id == 0`,
    /// or in demo mode. `family_id` is populated only when online with a verified
    /// family snapshot.
    pub fn current(state: &State) -> Option<Self> {
        let steam_id = viewer(state)?;
        let family_id = verified_family(state).map(|(_, group)| group.id);
        Some(Self { steam_id, family_id })
    }

    /// True if `state` is still logged in as the same non-demo account.
    pub fn matches_viewer(self, state: &State) -> bool {
        viewer(state) == Some(self.steam_id)
    }

    /// True if `state` still matches both the same viewer and the same verified
    /// live family identity.
    pub fn matches_live(self, state: &State) -> bool {
        state.online() && Self::current(state) == Some(self)
    }
}

// Reuse the worker-issued connection identity without extending the lifetime
// of the authority that owns it. Account ID alone cannot distinguish relogin.
#[derive(Debug, Clone)]
struct Generation(std::sync::Weak<()>);
impl PartialEq for Generation {
    fn eq(&self, other: &Self) -> bool { self.0.ptr_eq(&other.0) }
}
impl Eq for Generation {}

/// Binds a cached projection or UI notice to a single [`AccountScope`].
/// Reading the value after an account switch, logout, offline transition, or
/// family change fails closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedValue<T> {
    scope: AccountScope,
    generation: Generation,
    role: Option<FamilyRole>,
    mutation_revision: Option<u64>,
    revision: Option<Generation>,
    value: T,
}

impl<T> ScopedValue<T> {
    pub fn new(state: &State, value: T) -> Option<Self> {
        state.online().then_some(())?;
        Some(Self {
            scope: AccountScope::current(state)?,
            generation: generation(state)?,
            mutation_revision: state.family_action.as_ref().map(|(seq, _)| *seq),
            role: verified_family(state).and_then(|(me, group)| group.members.iter().find(|m| m.steam_id == me).map(|m| m.role)),
            revision: authority_revision(state),
            value,
        })
    }

    fn matches(&self, state: &State) -> bool {
        self.scope.matches_live(state)
            && self.mutation_revision == state.family_action.as_ref().map(|(seq, _)| *seq)
            && self.revision == authority_revision(state)
            && self.role == verified_family(state).and_then(|(me, group)| group.members.iter().find(|m| m.steam_id == me).map(|m| m.role))
            && generation(state).as_ref() == Some(&self.generation)
    }

    pub fn scope(&self) -> AccountScope {
        self.scope
    }

    /// Borrow the value only while `state` matches the exact scope it was bound to.
    pub fn get(&self, state: &State) -> Option<&T> {
        self.matches(state).then_some(&self.value)
    }

    /// Consume the value only if `state` still matches its bound scope.
    pub fn into_if_current(self, state: &State) -> Option<T> {
        self.matches(state).then_some(self.value)
    }

    /// Clear `slot` if its bound scope is no longer current, otherwise return a
    /// reference to its inner value.
    pub fn retain_current<'a>(slot: &'a mut Option<Self>, state: &State) -> Option<&'a T> {
        if slot.as_ref().is_some_and(|entry| !entry.matches(state)) {
            *slot = None;
        }
        slot.as_ref().map(|entry| &entry.value)
    }
}

/// Verified copy source for one app inside the viewer's Steam Family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CopySource {
    Offline,
    Unknown,
    NoFamily,
    Excluded,
    Multiple,
    Sole(SteamId),
    Preferred(SteamId),
}

/// Borrowed-library ownership classification for an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ownership {
    /// Offline or reconnecting: family ownership cannot be confirmed.
    Offline,
    /// Verified as not belonging to any Steam Family.
    NoFamily,
    /// Missing, failed, demo, logged-out, or ambiguous family snapshot.
    Unknown,
    /// Steam explicitly marks this app as excluded from family sharing.
    Excluded {
        /// Whether the viewer is listed as owning a personal copy.
        owned_by_viewer: bool,
    },
    /// The viewer directly owns a copy of the app.
    Owned {
        family_copies: usize,
        preferred_lender: Option<SteamId>,
    },
    /// The viewer does not own a copy and borrows it through Steam Family.
    Borrowed {
        /// Catalogue lender (`Sole` or `Preferred`), or `None` when multiple copies
        /// exist without a confirmed preferred lender.
        lender: Option<SteamId>,
        /// Verified family members who own copies of this app.
        owners: Vec<SteamId>,
        /// True when `lender` came from an explicit preferred-copy selection.
        preferred_selected: bool,
    },
}

/// Active/busy lender conflict when another family member is using a copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LenderConflict {
    /// Every copy in the Steam Family is currently in use by other members.
    AllCopiesInUse {
        /// Active sole/preferred lender if one is known.
        lender: Option<SteamId>,
        /// Sorted, deduplicated SteamIDs of other members currently playing.
        active_players: Vec<SteamId>,
        total_copies: usize,
    },
    /// The required personal or preferred lender's copy is in use while another copy is free.
    PreferredLenderBusy {
        lender: SteamId,
        active_player: SteamId,
        free_copies: usize,
        total_copies: usize,
    },
}

/// Live copy availability for an app in the current Steam Family.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// Playable right now (`free_copies >= 1` and active preferred copy is free).
    Available {
        free_copies: usize,
        total_copies: usize,
    },
    /// Another family member is currently occupying the required/preferred copy.
    Conflict(LenderConflict),
    /// Excluded from Steam Family sharing.
    Excluded,
    /// Offline or reconnecting: copy availability cannot be checked.
    Offline,
    /// Viewer is not in a Steam Family.
    NoFamily,
    /// Family state is missing, errored, demo, or ambiguous.
    Unknown,
}

/// Complete borrowed-library ownership and availability snapshot for one app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppFamilyStatus {
    pub scope: Option<AccountScope>,
    pub source: CopySource,
    pub ownership: Ownership,
    pub availability: Availability,
}

impl AppFamilyStatus {
    /// True only when the app is verified as borrowed from another family member
    /// (never true for directly owned, excluded, offline, demo, or ambiguous apps).
    pub fn is_borrowed(&self) -> bool {
        matches!(self.ownership, Ownership::Borrowed { .. })
    }

    /// True when the verified family snapshot confirms the viewer owns a copy.
    pub fn is_owned_by_viewer(&self) -> bool {
        matches!(self.ownership, Ownership::Owned { .. } | Ownership::Excluded { owned_by_viewer: true })
    }

    /// The sole or preferred catalogue lender, not a currently playing member.
    pub fn active_lender(&self) -> Option<SteamId> {
        match self.source {
            CopySource::Sole(id) | CopySource::Preferred(id) => Some(id),
            _ => None,
        }
    }

    /// Active lender/copy conflict, if any.
    pub fn conflict(&self) -> Option<&LenderConflict> {
        match &self.availability {
            Availability::Conflict(conflict) => Some(conflict),
            _ => None,
        }
    }

    /// True when a lender/copy conflict is currently active.
    pub fn is_busy(&self) -> bool {
        self.conflict().is_some()
    }

    /// `(free_copies, total_copies)` when the family copy pool is verified.
    pub fn copy_counts(&self) -> Option<(usize, usize)> {
        match &self.availability {
            Availability::Available { free_copies, total_copies } => Some((*free_copies, *total_copies)),
            Availability::Conflict(LenderConflict::AllCopiesInUse { total_copies, .. }) => Some((0, *total_copies)),
            Availability::Conflict(LenderConflict::PreferredLenderBusy { free_copies, total_copies, .. }) => {
                Some((*free_copies, *total_copies))
            }
            _ => None,
        }
    }
}

/// Apply a session event, retiring *all* family-derived state across boundaries.
/// Call at the reducer entry, including when the next login has the same SteamID.
pub fn apply_scoped_event(state: &mut State, event: &crate::Event) {
    use crate::Event;
    let reset = matches!(event, Event::Connecting | Event::LoggedIn { .. } |
        Event::LoggedOut { .. } | Event::LoginCancelled | Event::LoginFailed(_) |
        Event::ConnectionError { .. }) || matches!(event, Event::Link(link) if *link != crate::Link::Online);
    if reset {
        state.family = None;
        state.family_running = None;
        state.family_copy_index = None;
        state.family_action = None;
    }
    if matches!(event, Event::Family { .. } | Event::FamilyRunningApps { .. } | Event::FamilyAction(_))
        && (!state.online() || viewer(state).is_none()) {
        return;
    }
    state.apply(event);
}

/// Active non-demo logged-in SteamID, or `None`.
pub fn viewer(state: &State) -> Option<SteamId> {
    (state.phase == Phase::LoggedIn && state.steam_id != 0 && state.account != "demo").then_some(state.steam_id)
}

/// True if `candidate` appears exactly once in `group.members` with a known role
/// (and matching `viewer_role` when `candidate == viewer_id`).
pub fn is_verified_member(group: &Family, viewer_role: FamilyRole, viewer_id: SteamId, candidate: SteamId) -> bool {
    if candidate == 0 {
        return false;
    }
    let mut rows = group.members.iter().filter(|m| m.steam_id == candidate);
    rows.next()
        .is_some_and(|m| m.role != FamilyRole::Unknown && (candidate != viewer_id || m.role == viewer_role))
        && rows.next().is_none()
}

/// Validate a FamilyGroups reply before exposing roster rows or enabling account actions.
/// Names and local persona caches never establish membership.
pub fn status_matches_viewer(me: SteamId, status: &FamilyStatus) -> bool {
    let mut invites = std::collections::BTreeSet::new();
    if me == 0 || status.invites.iter().any(|i| i.family_id == 0 || i.inviter == 0 || i.inviter == me
        || i.role == FamilyRole::Unknown || !invites.insert(i.family_id)) {
        return false;
    }
    let Some(group) = &status.family else { return status.role == FamilyRole::Unknown };
    let mut members = std::collections::BTreeSet::new();
    group.id != 0 && is_verified_member(group, status.role, me, me)
        && group.members.iter().all(|m| m.steam_id != 0 && m.role != FamilyRole::Unknown && members.insert(m.steam_id))
}

fn membership_ended(state: &State) -> bool {
    matches!(&state.family_action, Some((_, Ok(model::FamilyActionDone::Left | model::FamilyActionDone::Deleted))))
}

/// Returns `(viewer_id, group)` only when `state` is online, non-demo, and holds
/// a self-consistent Steam Family snapshot with `shared_available == true`.
pub fn verified_family(state: &State) -> Option<(SteamId, &Family)> {
    let me = viewer(state)?;
    if !state.online() || membership_ended(state) {
        return None;
    }
    let status = state.family.as_ref()?.as_ref().ok()?;
    if !status_matches_viewer(me, status) {
        return None;
    }
    let group = status.family.as_ref()?;
    if group.id == 0 || !group.shared_available || !is_verified_member(group, status.role, me, me) {
        return None;
    }
    Some((me, group))
}

/// A negative-only UI scope. It may keep a launch gate while this signed-in
/// roster temporarily lacks a catalogue; it never grants use of a copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FamilyGuardScope {
    steam_id: SteamId,
    family_id: u64,
    generation: Option<Generation>,
}

impl FamilyGuardScope {
    pub fn has_connection_identity(&self) -> bool { self.generation.is_some() }
}

fn generation(state: &State) -> Option<Generation> {
    state.inventory_access.as_ref().map(|key| Generation(std::sync::Arc::downgrade(key)))
}

pub fn family_guard_scope(state: &State) -> Option<FamilyGuardScope> {
    let steam_id = viewer(state)?;
    if !state.online() || membership_ended(state) {
        return None;
    }
    let status = state.family.as_ref()?.as_ref().ok()?;
    if !status_matches_viewer(steam_id, status) {
        return None;
    }
    Some(FamilyGuardScope {
        steam_id,
        family_id: status.family.as_ref()?.id,
        generation: generation(state),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IndexedCopy {
    owned_by_viewer: bool,
    excluded: bool,
    owners: Vec<SteamId>,
    preferred: PreferredCopyState,
    // Previously a rejected catalogue row: keep it out of actionable ownership
    // projections even though we can now retain its independent copy-use report.
    rejected_selection: bool,
}

impl IndexedCopy {
    /// Losing preference authority does not invalidate a report about the
    /// same owners. It can still prove occupation, never permission to borrow.
    /// Restoring/changing a borrowed selection requires fresh running evidence.
    fn same_occupancy_basis(&self, next: &Self) -> bool {
        self == next || (!self.excluded && !next.excluded && self.owners == next.owners
            && self.owned_by_viewer == next.owned_by_viewer
            && (self.owned_by_viewer || next.preferred == PreferredCopyState::Unverified))
    }
}

type MemberIncarnations = BTreeMap<SteamId, (FamilyRole, u64)>;

/// Reducer-owned index of one coherent, signed-in roster and copy snapshot.
/// Different family, role, member, catalogue or preference retires authority.
/// Borrowed reports and changed owner pools retire affected occupancy too;
/// a metadata-only personal preference cannot erase an unchanged owner report.
#[derive(Clone, Debug)]
pub struct TrustedCopyIndex {
    scope: FamilyGuardScope,
    revision: std::sync::Arc<()>,
    // A same-ID, same-role rejoin is a different membership incarnation.
    members: std::sync::Arc<MemberIncarnations>,
    apps: BTreeMap<AppId, IndexedCopy>,
    // Negative-only provenance: a reported or retired app is not a never-seen row.
    missing_fenced: BTreeSet<AppId>,
}

impl TrustedCopyIndex {
    fn from_state(state: &State) -> Option<Self> {
        let (me, group) = verified_family(state)?;
        let scope = family_guard_scope(state)?;
        let members: MemberIncarnations = group.members.iter()
            .map(|m| (m.steam_id, (m.role, m.joined))).collect();
        // Index the preferred reply once rather than scanning the catalogue for each app.
        let verified = group.preferred_lenders_verified();
        let mut preferred = BTreeMap::new();
        for &(id, lender) in &group.preferred {
            preferred.entry(id).and_modify(|v| *v = None).or_insert(Some(lender));
        }
        let mut observed: BTreeMap<AppId, Option<IndexedCopy>> = BTreeMap::new();
        for SharedApp { app_id, excluded, owners, .. } in &group.shared {
            if *app_id == 0 { continue; }
            let mut exact = owners.clone();
            exact.sort_unstable();
            let valid = (*excluded || !exact.is_empty())
                && exact.windows(2).all(|p| p[0] != p[1])
                && exact.iter().all(|id| members.contains_key(id));
            // A failed reply or a malformed selection cannot select a lender,
            // but it is not evidence against the independently verified owner pool.
            let raw = match preferred.get(app_id) {
                None => PreferredCopyState::Absent,
                Some(Some(lender)) if exact.binary_search(lender).is_ok() => PreferredCopyState::Owner(*lender),
                _ => PreferredCopyState::Unverified,
            };
            let row = valid.then(|| IndexedCopy {
                owned_by_viewer: exact.binary_search(&me).is_ok(), excluded: *excluded,
                owners: exact,
                preferred: if verified && !*excluded { raw } else { PreferredCopyState::Unverified },
                rejected_selection: !*excluded && raw == PreferredCopyState::Unverified,
            });
            observed.entry(*app_id).and_modify(|v| *v = None).or_insert(row);
        }
        let missing_fenced = observed.iter().filter_map(|(&id, row)|
            row.as_ref().is_none_or(|copy| copy.rejected_selection).then_some(id)).collect();
        let apps = observed.into_iter().filter_map(|(id, row)| row.map(|row| (id, row))).collect();
        Some(Self { scope, revision: std::sync::Arc::new(()), members: members.into(), apps, missing_fenced })
    }
}

// A dropped family snapshot cannot erase negative provenance and turn a
// later Unknown into an initial omission on this same connection. The
// sentinel is deliberately negative-only and does not retain any app data.
pub(crate) fn fence_missing_rows(state: &mut State) {
    if let (Some(steam_id), Some(generation)) = (viewer(state), generation(state)) {
        state.family_missing_row_fence = Some(FamilyGuardScope {
            steam_id, family_id: 0, generation: Some(generation),
        });
    }
}

// An exact current preferred-copy refusal is negative evidence for this app.
// It must not turn a missing running row into a usable personal exception.
pub(crate) fn fence_missing_row(state: &mut State, app: AppId) {
    if app == 0 { return; }
    if current_index(state).is_some_and(|index| index.scope.has_connection_identity()) {
        if let Some(index) = state.family_copy_index.as_mut() {
            index.missing_fenced.insert(app);
        }
    } else {
        fence_missing_rows(state);
    }
}

/// Call after an accepted catalogue/roster/preference update and on generation
/// change. A refresh of the same data is not a new revision.
pub fn refresh_trusted_copies(state: &mut State) {
    let mut next = TrustedCopyIndex::from_state(state);
    if next.is_none() && state.family_copy_index.as_ref().is_some_and(|old|
        old.scope.generation.is_some() && old.scope.generation == generation(state))
    {
        fence_missing_rows(state);
    }
    match (&state.family_copy_index, &mut next) {
        (Some(old), Some(new)) if old.scope == new.scope => {
            new.missing_fenced.extend(old.missing_fenced.iter().copied());
            if old.members == new.members {
                if old.apps == new.apps {
                    if old.missing_fenced == new.missing_fenced { return; }
                    // Same authority; retain the revision but remember newly rejected rows.
                    new.revision = old.revision.clone();
                } else {
                    // Use one definition for retained evidence and missing-row provenance.
                    // Changing only the preference of an unchanged personal pool does not
                    // turn a never-observed row into a retired (or available) one.
                    let same_basis = |id: &AppId| old.apps.get(id).zip(new.apps.get(id))
                        .is_some_and(|(prior, next)| prior.same_occupancy_basis(next));
                    new.missing_fenced.extend(old.apps.keys().filter(|id| !same_basis(id)).copied());
                    // Revoke reports only for the affected app revision.
                    if let Some(running) = state.family_running.as_mut().filter(|r| r.belongs_to(&new.scope)) {
                        running.apps.retain(|id, _| same_basis(id));
                        let apps = &running.apps;
                        running.witnesses.retain(|id, _| apps.contains_key(id));
                        running.retired.retain(|id, _| same_basis(id));
                    }
                }
            } else {
                // A roster revision invalidates interpretation of prior copies.
                new.missing_fenced.extend(old.apps.keys().copied());
                new.missing_fenced.extend(new.apps.keys().copied());
                state.family_running = None;
            }
        }
        _ => state.family_running = None,
    }
    state.family_copy_index = next;
}

fn current_index(state: &State) -> Option<&TrustedCopyIndex> {
    let index = state.family_copy_index.as_ref()?;
    // Static catalogue evidence may arrive before the connection credential.
    // Even when both optional credentials are absent, this only verifies the
    // copy source; current_running separately requires a real connection.
    if viewer(state) != Some(index.scope.steam_id) || !state.online()
        || membership_ended(state) || generation(state) != index.scope.generation
    {
        return None;
    }
    // The live roster is bounded; never reuse an index across a stale role or
    // member change while avoiding any catalogue scan at paint time.
    let (me, group) = verified_family(state)?;
    if me != index.scope.steam_id || group.id != index.scope.family_id
        || group.members.len() != index.members.len()
        || !group.members.iter().all(|member|
            index.members.get(&member.steam_id) == Some(&(member.role, member.joined)))
    {
        return None;
    }
    Some(index)
}

fn current_running<'a>(state: &'a State, index: &TrustedCopyIndex) -> Option<&'a RunningSnapshot> {
    state.family_running.as_ref().filter(|report| report.belongs_to(&index.scope))
}

fn authority_revision(state: &State) -> Option<Generation> {
    current_index(state).map(|index| Generation(std::sync::Arc::downgrade(&index.revision)))
}

/// Apply only app-specific evidence within the verified current scope. An
/// omitted app (including an entirely empty notification) never means idle.
/// Inconsistent rows retire the affected app's observation only.
pub fn apply_running_report(state: &mut State, steam_id: SteamId, family_id: u64, apps: &[FamilyRunningApp]) {
    apply_running_report_at(state, steam_id, family_id, apps, RunningReportStamp::now());
}

fn apply_running_report_at(
    state: &mut State,
    steam_id: SteamId,
    family_id: u64,
    apps: &[FamilyRunningApp],
    stamp: RunningReportStamp,
) {
    if viewer(state) != Some(steam_id) || !state.online() || family_id == 0 {
        return;
    }
    // Family notifications reach this reducer through the login-scoped
    // transport. No credential yet means unknown, not an observed empty row.
    let Some(connection) = generation(state) else { return };
    // An inventory generation can be issued after the first catalogue reply.
    if current_index(state).is_none() {
        refresh_trusted_copies(state);
    }
    let Some(index) = current_index(state).filter(|i| i.scope.family_id == family_id) else { return };
    let mut updates = BTreeMap::new();
    for row in apps {
        let Some(copy) = index.apps.get(&row.app_id).filter(|copy| !copy.excluded) else { continue };
        let mut by_player = BTreeMap::new();
        let mut bound_owners = std::collections::BTreeSet::new();
        let mut consistent = true;
        for &player in &row.playing_members {
            let owner = if player.owner == 0 && copy.owners.len() == 1 { copy.owners[0] } else { player.owner };
            if player.member == 0 || !index.members.contains_key(&player.member)
                || (owner != 0 && copy.owners.binary_search(&owner).is_err())
            {
                consistent = false;
                break;
            }
            match by_player.entry(player.member) {
                std::collections::btree_map::Entry::Occupied(_) => {
                    consistent = false;
                    break;
                }
                std::collections::btree_map::Entry::Vacant(slot) => {
                    if owner != 0 && !bound_owners.insert(owner) { consistent = false; break; }
                    slot.insert(owner);
                }
            }
        }
        let members: Option<Vec<_>> = (consistent && by_player.len() <= copy.owners.len()).then(|| {
            by_player.into_iter().filter(|&(member, _)| member != steam_id)
                .map(|(member, owner)| FamilyPlayingMember { member, owner }).collect()
        });
        updates.entry(row.app_id).and_modify(|prior| *prior = None).or_insert(members);
    }
    if updates.is_empty() { return; }
    if current_running(state, index).is_none() {
        state.family_running = Some(RunningSnapshot {
            family_id,
            apps: BTreeMap::new(),
            steam_id,
            connection,
            witnesses: BTreeMap::new(),
            retired: BTreeMap::new(),
        });
    }
    let Some(snapshot) = state.family_running.as_mut() else { return };
    let Some(index) = state.family_copy_index.as_mut() else { return };
    for (id, value) in updates {
        // Invalid/contradictory rows arrived too: retiring their occupancy
        // must never make them look like an omitted AppID.
        index.missing_fenced.insert(id);
        match value {
            Some(members) => {
                snapshot.retired.remove(&id);
                // An equivalent fresh row renews the readout without disturbing
                // an armed review. If it went stale, an equal row is new evidence
                // and may not resurrect the old review across that gap.
                let revision = snapshot.witnesses.get(&id)
                    .filter(|prior| snapshot.apps.get(&id) == Some(&members)
                        && prior.received.display_remaining(stamp).is_some())
                    .map_or_else(|| NEXT_RUNNING_REPORT.fetch_add(1, Ordering::Relaxed), |prior| prior.revision);
                snapshot.witnesses.insert(id, RunningReportWitness { revision, received: stamp });
                if snapshot.apps.get(&id) != Some(&members) {
                    snapshot.apps.insert(id, members);
                }
            }
            None => {
                snapshot.apps.remove(&id);
                snapshot.witnesses.remove(&id);
                snapshot.retired.insert(id, NEXT_RUNNING_REPORT.fetch_add(1, Ordering::Relaxed));
            }
        }
    }
}

fn indexed_copy_source(row: &IndexedCopy) -> CopySource {
    if row.excluded { return CopySource::Excluded; }
    match (row.preferred, row.owners.as_slice()) {
        (PreferredCopyState::Unverified, _) => CopySource::Unknown,
        (_, [id]) => CopySource::Sole(*id),
        (PreferredCopyState::Owner(id), _) => CopySource::Preferred(id),
        (PreferredCopyState::Absent, _) => CopySource::Multiple,
    }
}

/// Verified copy source for one AppID inside the current Steam Family.
pub fn copy_source(state: &State, app_id: AppId) -> CopySource {
    let Some(me) = viewer(state) else { return CopySource::Unknown };
    if !state.online() { return CopySource::Offline; }
    if membership_ended(state) { return CopySource::NoFamily; }
    if let Some(Ok(status)) = &state.family
        && status.family.is_none() && status_matches_viewer(me, status)
    {
        return CopySource::NoFamily;
    }
    current_index(state).and_then(|i| i.apps.get(&app_id))
        .map_or(CopySource::Unknown, indexed_copy_source)
}

/// True only for an explicitly self-owned, unexcluded app whose row has not
/// been reported or retired under this current, connected family index.
/// This is a narrow reason for Unknown, not a license, launch authorization,
/// evidence of a free copy, or a substitute for a current report.
pub fn owned_app_missing_running_row(state: &State, app_id: AppId) -> bool {
    if app_id == 0 || state.family_action.as_ref().is_some_and(|(_, result)| result.is_err()) {
        return false;
    }
    let Some(index) = current_index(state).filter(|i| i.scope.has_connection_identity()) else { return false };
    if family_guard_scope(state).as_ref() != Some(&index.scope)
        || state.family_missing_row_fence.as_ref().is_some_and(|fence|
            fence.steam_id == index.scope.steam_id)
        || !index.apps.get(&app_id).is_some_and(|row| row.owned_by_viewer && !row.excluded
            && row.preferred != PreferredCopyState::Unverified)
        || index.missing_fenced.contains(&app_id)
    {
        return false;
    }
    // Refuse stale snapshots. An ambiguous row with owner=0 remains present.
    match &state.family_running {
        Some(report) => report.belongs_to(&index.scope) && !report.apps.contains_key(&app_id),
        None => true,
    }
}

/// One verified copy's use by another family member, not launch authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyUse {
    InUse,
    NotInUseByOther,
    Unknown,
}

/// An exact AppID report from the current, verified family copy index.
/// Opaque, with report-specific equality so a cached view can reject a
/// replacement even when it happens to show the same copies and players.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyOccupancy {
    revision: u64,
    owners: Vec<SteamId>,
    sessions: Vec<FamilyPlayingMember>,
}

impl CopyOccupancy {
    /// Compare against the sorted, verified owner IDs of the displayed row.
    pub fn matches_owners(&self, owners: &[SteamId]) -> bool {
        self.owners.as_slice() == owners
    }

    /// Number of observed copies in use by other members, independent of
    /// whether the current account may play or change its preferred copy.
    pub fn in_use_by_others(&self) -> usize {
        self.sessions.len()
    }

    /// The other member bound to this exact copy by the current report.
    /// A full pool can prove occupation without proving which member uses
    /// each copy; unassigned (owner zero) rows never supply attribution.
    pub fn reported_holder(&self, owner: SteamId) -> Option<SteamId> {
        if self.owners.binary_search(&owner).is_err() {
            return None;
        }
        self.sessions.iter().find(|session| session.owner == owner).map(|session| session.member)
    }

    pub fn copy_use(&self, owner: SteamId) -> CopyUse {
        if self.owners.binary_search(&owner).is_err() {
            CopyUse::Unknown
        } else if self.sessions.len() == self.owners.len()
            || self.reported_holder(owner).is_some()
        {
            CopyUse::InUse
        } else if self.sessions.iter().any(|session| session.owner == 0) {
            // Pool capacity is known, but which remaining copy is used is not.
            CopyUse::Unknown
        } else {
            CopyUse::NotInUseByOther
        }
    }
}

fn app_running_report<'a>(
    state: &'a State,
    index: &TrustedCopyIndex,
    app_id: AppId,
) -> Option<(&'a [FamilyPlayingMember], &'a RunningReportWitness)> {
    let running = current_running(state, index)?;
    Some((running.apps.get(&app_id)?.as_slice(), running.witnesses.get(&app_id)?))
}

/// Project a recent read-only observation, not permission to launch or borrow.
pub fn copy_occupancy(state: &State, app_id: AppId) -> Option<CopyOccupancy> {
    copy_occupancy_with_lifetime(state, app_id).map(|(report, _)| report)
}

/// A UI can repaint at expiry even if no more input or report arrives.
pub fn copy_occupancy_with_lifetime(state: &State, app_id: AppId) -> Option<(CopyOccupancy, Duration)> {
    copy_occupancy_at(state, app_id, RunningReportStamp::now())
}

fn copy_occupancy_at(
    state: &State, app_id: AppId, now: RunningReportStamp,
) -> Option<(CopyOccupancy, Duration)> {
    let index = current_index(state)?;
    let copy = index.apps.get(&app_id).filter(|copy| !copy.excluded)?;
    let (sessions, witness) = app_running_report(state, index, app_id)?;
    let remaining = witness.received.display_remaining(now)?;
    Some((CopyOccupancy {
        revision: witness.revision,
        owners: copy.owners.clone(),
        sessions: sessions.to_vec(),
    }, remaining))
}

/// Exact local read identity for a family borrowing conflict or a currently
/// scoped catalogue whose app occupancy cannot be verified. Neither is a
/// launch grant, and the existing RPC sends only the verified group ID.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RecheckKind { BorrowedBusy, Availability }

#[derive(Clone, PartialEq, Eq)]
struct FamilyRecheckKey {
    kind: RecheckKind,
    owner: SteamId,
    epoch: u64,
    group: u64,
    app: AppId,
    source: CopySource,
    // Compare the verified roster by value: actor and UI reduce it independently.
    // A repeat of the same owner/holder IDs after a rejoin is not the old read.
    members: std::sync::Arc<MemberIncarnations>,
    owners: Vec<SteamId>,
    // None is an omitted/retired app row, never an observed empty row.
    holders: Option<Vec<FamilyPlayingMember>>,
}

impl FamilyRecheckKey {
    fn current(state: &State, app: AppId, kind: RecheckKind) -> Option<Self> {
        let index = current_index(state)?;
        let row = index.apps.get(&app).filter(|row| !row.excluded)?;
        if app == 0 || !state.online() || state.launch_epoch == 0
            || !index.scope.has_connection_identity() { return None; }
        let status = inspect(state, app);
        let report = app_running_report(state, index, app);
        match kind {
            RecheckKind::BorrowedBusy => {
                if row.owned_by_viewer || !status.is_borrowed() || !status.is_busy()
                    || report.is_none() { return None; }
            }
            RecheckKind::Availability => {
                // Static verified ownership is not occupancy. Only an actual
                // present catalogue row whose availability is unresolved, whose
                // display report expired, or whose fresh report leaves any
                // copy's use unknown (e.g. anonymous owner==0 in a multi-copy
                // pool) may request a read. Explicit owner busy stays
                // BorrowedBusy only; no absent licence, excluded app, offline
                // or unknown family is admitted.
                let unresolved_copy_use = copy_occupancy_with_lifetime(state, app)
                    .is_none_or(|(pool, _)| row.owners.iter().any(|&owner| pool.copy_use(owner) == CopyUse::Unknown));
                if !(status.is_owned_by_viewer() || status.is_borrowed())
                    || (!matches!(&status.availability, Availability::Unknown) && !unresolved_copy_use) {
                    return None;
                }
            }
        }
        Some(Self { kind, owner: index.scope.steam_id, epoch: state.launch_epoch,
            group: index.scope.family_id, app, source: status.source,
            members: index.members.clone(), owners: row.owners.clone(), holders: report.map(|(rows, _)| rows.to_vec()) })
    }
}

// Local read identity only: a late RPC ACK/failure for the old Detail face
// must not survive an intervening licence publication, including an ABA
// where the title is unresolved again before the next frame. Never sent to
// the actor and never evidence of a free copy or a launch permission.
#[derive(Clone, Copy, PartialEq, Eq)]
struct DetailLicenseRead {
    turn: u64,
    published: bool,
    retired: bool,
    app_current: bool,
}

impl DetailLicenseRead {
    fn current(state: &State, app: AppId) -> Option<Self> {
        let read = state.current_catalog_license.as_ref()?;
        if read.owner != state.steam_id || read.epoch != state.launch_epoch
            || read.epoch != state.catalog_license_epoch || read.turn == 0 { return None; }
        Some(Self { turn: read.turn, published: read.apps.is_some(),
            retired: read.turn == state.catalog_license_retired_turn,
            app_current: state.has_current_catalog_license(app) })
    }
}

/// UI witness additionally binds the real local connection/catalogue edition
/// and this AppID's continuous running-report revision.
/// The actor has its own independently-reduced copy of the same facts; the
/// local report revision must never become part of FamilyRecheckKey or RPC.
#[derive(Clone)]
pub struct FamilyRecheckOffer {
    key: FamilyRecheckKey,
    scope: FamilyGuardScope,
    revision: Generation,
    running_revision: u64,
    received: RunningReportStamp,
    detail_license_read: Option<DetailLicenseRead>,
}
// A repeated identical live row renews the same offer, without clearing
// the current focus/lease. Its arrival is separate from the RPC outcome.
impl PartialEq for FamilyRecheckOffer {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key && self.scope == other.scope && self.revision == other.revision
            && self.running_revision == other.running_revision
            && self.detail_license_read == other.detail_license_read
    }
}
impl Eq for FamilyRecheckOffer {}
impl FamilyRecheckOffer {
    pub fn current(state: &State, app: AppId) -> Option<Self> {
        Self::for_kind(state, app, RecheckKind::BorrowedBusy)
    }

    /// Explicit detail-side read only for a current known family catalogue
    /// with unavailable occupancy. Preserve the older busy-popup offer.
    pub fn current_availability(state: &State, app: AppId) -> Option<Self> {
        Self::for_kind(state, app, RecheckKind::Availability)
    }

    fn for_kind(state: &State, app: AppId, kind: RecheckKind) -> Option<Self> {
        let key = FamilyRecheckKey::current(state, app, kind)?;
        let scope = family_guard_scope(state)?;
        if !scope.has_connection_identity() { return None; }
        let index = current_index(state)?;
        let witness = app_running_report(state, index, app).map(|(_, witness)| witness);
        // Missing versus exact empty is part of the key. A contradictory
        // row also carries a new local-only negative revision, so an ABA
        // of unresolved values cannot resurrect a former presentation.
        let missing_revision = current_running(state, index)
            .and_then(|running| running.retired.get(&app)).copied().unwrap_or(0);
        let (running_revision, received) = witness.map_or_else(
            || (missing_revision, RunningReportStamp::now()), |w| (w.revision, w.received));
        let detail_license_read = match kind {
            RecheckKind::Availability => DetailLicenseRead::current(state, app),
            RecheckKind::BorrowedBusy => None,
        };
        Some(Self { key, scope, revision: authority_revision(state)?,
            running_revision, received, detail_license_read })
    }
    pub fn matches(&self, state: &State) -> bool {
        Self::for_kind(state, self.key.app, self.key.kind).as_ref() == Some(self)
    }
    /// An independently delivered, exact matching live row arrived since
    /// this offer. It is NOT an identified response to our request.
    pub fn observed_again(&self, state: &State) -> bool {
        self.key.holders.is_some()
            && Self::for_kind(state, self.key.app, self.key.kind).is_some_and(|now| now == *self
                && now.received.monotonic > self.received.monotonic
                && now.received.wall >= self.received.wall)
    }
}

/// The initial read is driven by admitted catalogue/transport events, never by
/// paint, a poll timer, an ACK, or the arrival of a running notification.
#[derive(Clone, Debug, Default)]
pub struct InitialRunningReads {
    login: (SteamId, u64),
    groups: BTreeMap<u64, InitialRunningTurn>,
}

#[derive(Clone, Debug)]
struct InitialRunningTurn {
    catalogue: Generation,
    connection: Generation,
    issued: std::sync::Arc<std::sync::atomic::AtomicBool>,
    live: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl InitialRunningReads {
    pub(crate) fn retire(&mut self) {
        for turn in self.groups.values() { turn.live.store(false, Ordering::Release); }
        *self = Self::default();
    }
}

#[derive(Clone, Debug)]
pub struct InitialFamilyRunningRead {
    owner: SteamId,
    epoch: u64,
    group: u64,
    turn: InitialRunningTurn,
}

impl InitialFamilyRunningRead {
    pub(crate) fn group(&self) -> u64 { self.group }

    pub(crate) fn after_event(state: &mut State, event: &crate::Event) -> Option<Self> {
        use crate::Event;
        // In either order, the State has already admitted or rejected the
        // event. A foreign or stale callback is never a reason to enqueue.
        match event {
            Event::Family { steam_id, .. } if *steam_id == state.steam_id => {}
            Event::InventoryAccess { owner, key } if *owner == state.steam_id
                && state.inventory_access.as_ref().is_some_and(|k| std::sync::Arc::ptr_eq(k, key)) => {}
            Event::LaunchEpoch { owner, epoch } if *owner == state.steam_id && *epoch == state.launch_epoch => {}
            _ => return None,
        }
        let (owner, epoch) = (viewer(state)?, state.launch_epoch);
        if epoch == 0 || !state.online() { return None; }
        let index = current_index(state).filter(|i| i.scope.has_connection_identity());
        // Revoke queued work even when an old UI snapshot still owns its
        // catalogue/key. Keep the per-group send budget across errors and ABA.
        for (&group, turn) in &state.family_initial_reads.groups {
            if !index.is_some_and(|i| i.scope.family_id == group
                && i.scope.generation.as_ref() == Some(&turn.connection)
                && turn.catalogue.0.ptr_eq(&std::sync::Arc::downgrade(&i.revision))) {
                turn.live.store(false, Ordering::Release);
            }
        }
        let index = index?;
        let group = index.scope.family_id;
        let connection = index.scope.generation.clone()?;
        let catalogue = Generation(std::sync::Arc::downgrade(&index.revision));
        let same_login = state.family_initial_reads.login == (owner, epoch);
        let previous = state.family_initial_reads.groups.get(&group).filter(|_| same_login);
        if previous.is_some_and(|turn| turn.issued.load(Ordering::Acquire)
            || (turn.live.load(Ordering::Acquire) && turn.catalogue == catalogue && turn.connection == connection)) {
            return None;
        }
        let now = RunningReportStamp::now();
        if !index.apps.iter().any(|(&app, row)| !row.excluded &&
            !app_running_report(state, index, app).is_some_and(|(_, witness)|
                witness.received.display_remaining(now).is_some())) {
            return None;
        }
        // A newer catalogue may replace a queued, now-invalid ticket, but
        // all replacements share one actual send budget for this login/group.
        let issued = previous.map(|turn| turn.issued.clone()).unwrap_or_default();
        let turn = InitialRunningTurn { catalogue, connection, issued, live: std::sync::Arc::new(true.into()) };
        let reads = &mut state.family_initial_reads;
        if !same_login {
            reads.groups.clear();
            reads.login = (owner, epoch);
        }
        reads.groups.insert(group, turn.clone());
        Some(Self { owner, epoch, group, turn })
    }

    fn try_issue(&self, state: &State) -> bool {
        if !FamilyLaunchSnapshot::matches_transport(state, self.owner, self.epoch)
            || !self.turn.live.load(Ordering::Acquire)
            || self.turn.catalogue.0.upgrade().is_none() || self.turn.connection.0.upgrade().is_none()
            || !current_index(state).is_some_and(|i| i.scope.family_id == self.group && i.scope.has_connection_identity()
                && i.apps.values().any(|row| !row.excluded)) {
            return false;
        }
        self.turn.issued.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

impl FamilyLaunchSnapshot {
    /// The actor independently verifies the actual catalogue and the retained
    /// connection after acquiring the family gate. Its launch permissions and
    /// evidence are not changed by an attempted, failed, or successful RPC.
    pub(crate) fn take_initial_running_read(&self, request: &InitialFamilyRunningRead) -> bool {
        self.0.lock().is_ok_and(|cache| request.try_issue(&cache.state))
    }
}

/// The request result only acknowledges the existing GetFamilyGroup call.
/// NotifyRunningApps is a separate unsolicited observation and has no RPC id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FamilyRecheckResult { Requested, Failed }

/// Dropping the originating popup/lease retires the request even if the RPC
/// was already in flight. No response mutates the family occupancy reducer.
pub struct FamilyRecheckLease {
    _alive: std::sync::Arc<()>,
}

#[derive(Clone)]
pub struct FamilyRecheckRequest {
    key: FamilyRecheckKey,
    alive: std::sync::Weak<()>,
    reply: std::sync::Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<FamilyRecheckResult>>>>,
}
impl std::fmt::Debug for FamilyRecheckRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FamilyRecheckRequest").finish_non_exhaustive()
    }
}
impl FamilyRecheckRequest {
    pub(crate) fn new(offer: FamilyRecheckOffer) -> (Self, FamilyRecheckLease,
        tokio::sync::oneshot::Receiver<FamilyRecheckResult>) {
        let alive = std::sync::Arc::new(());
        let (reply, received) = tokio::sync::oneshot::channel();
        (Self { key: offer.key, alive: std::sync::Arc::downgrade(&alive),
            reply: std::sync::Arc::new(std::sync::Mutex::new(Some(reply))) },
            FamilyRecheckLease { _alive: alive }, received)
    }
    pub(crate) fn live(&self) -> bool { self.alive.strong_count() != 0 }
    pub(crate) fn group(&self) -> u64 { self.key.group }
    pub(crate) fn belongs_to(&self, owner: SteamId, epoch: u64) -> bool {
        self.live() && owner != 0 && epoch != 0 && self.key.owner == owner && self.key.epoch == epoch
    }
    pub(crate) fn take_reply(&self) -> Option<tokio::sync::oneshot::Sender<FamilyRecheckResult>> {
        self.reply.lock().ok()?.take()
    }
    pub(crate) fn confirms_members(&self, members: &[SteamId]) -> bool {
        members.contains(&self.key.owner)
            && self.key.owners.iter().all(|owner| members.contains(owner))
            && self.key.holders.iter().flatten().all(|holder| members.contains(&holder.member))
    }
}

impl FamilyLaunchSnapshot {
    pub(crate) fn authorizes_recheck(&self, request: &FamilyRecheckRequest) -> bool {
        request.live() && self.0.lock().is_ok_and(|cache|
            FamilyRecheckKey::current(&cache.state, request.key.app, request.key.kind).as_ref() == Some(&request.key))
    }
}

/// Inspect borrowed-library ownership and live copy availability for `app_id`.
pub fn inspect(state: &State, app_id: AppId) -> AppFamilyStatus {
    let scope = AccountScope::current(state);
    let source = copy_source(state, app_id);
    match source {
        CopySource::Offline => {
            return AppFamilyStatus {
                scope,
                source,
                ownership: Ownership::Offline,
                availability: Availability::Offline,
            };
        }
        CopySource::NoFamily => {
            return AppFamilyStatus {
                scope,
                source,
                ownership: Ownership::NoFamily,
                availability: Availability::NoFamily,
            };
        }
        // Unknown may describe only the preference. Look up the independent
        // owner row before deciding whether ownership and occupancy are unknown.
        CopySource::Unknown | CopySource::Excluded | CopySource::Multiple
            | CopySource::Sole(_) | CopySource::Preferred(_) => {}
    }

    let Some(index) = current_index(state) else {
        return AppFamilyStatus { scope, source: CopySource::Unknown,
            ownership: Ownership::Unknown, availability: Availability::Unknown };
    };
    let Some(row) = index.apps.get(&app_id) else {
        return AppFamilyStatus { scope, source: CopySource::Unknown,
            ownership: Ownership::Unknown, availability: Availability::Unknown };
    };
    if row.excluded {
        return AppFamilyStatus { scope, source,
            ownership: Ownership::Excluded { owned_by_viewer: row.owned_by_viewer },
            availability: Availability::Excluded };
    }

    let total_copies = row.owners.len();
    let active_lender = match source {
        CopySource::Sole(id) | CopySource::Preferred(id) => Some(id),
        _ => None,
    };
    let ownership = if row.rejected_selection {
        // Existing action consumers require Owned/Borrowed. A contradictory
        // raw record must not turn an old refusal into a preference write.
        Ownership::Unknown
    } else if row.owned_by_viewer {
        Ownership::Owned {
            family_copies: total_copies,
            preferred_lender: match row.preferred {
                PreferredCopyState::Owner(id) => Some(id),
                _ => None,
            },
        }
    } else {
        Ownership::Borrowed {
            lender: active_lender,
            owners: row.owners.clone(),
            preferred_selected: matches!(source, CopySource::Preferred(_)),
        }
    };

    let Some((sessions, _)) = app_running_report(state, index, app_id)
    else { return AppFamilyStatus { scope, source, ownership, availability: Availability::Unknown }; };
    // A personal copy is its own required authority; a spare relative's copy
    // is not consent to replace it. Preserve the selected-source metadata above.
    let required_copy = if row.owned_by_viewer {
        Some(index.scope.steam_id)
    } else {
        active_lender
    };
    let in_use = sessions.len().min(total_copies);
    let free_copies = total_copies.saturating_sub(in_use);
    let active_players: Vec<SteamId> = sessions.iter().map(|s| s.member).collect();

    let availability = if free_copies == 0 {
        Availability::Conflict(LenderConflict::AllCopiesInUse {
            lender: required_copy,
            active_players,
            total_copies,
        })
    } else if let Some(lender) = required_copy
        && let Some(holder) = sessions.iter().find(|s| s.owner == lender)
    {
        Availability::Conflict(LenderConflict::PreferredLenderBusy {
            lender,
            active_player: holder.member,
            free_copies,
            total_copies,
        })
    } else if row.rejected_selection || (!row.owned_by_viewer && row.preferred == PreferredCopyState::Unverified) {
        // Known owners / spare copies do not verify which copy Steam may lend.
        Availability::Unknown
    } else if required_copy.is_some() && sessions.iter().any(|s| s.owner == 0) {
        // The pool has spare capacity but Steam did not identify which copy is occupied.
        Availability::Unknown
    } else {
        Availability::Available { free_copies, total_copies }
    };

    AppFamilyStatus { scope, source, ownership, availability }
}

/// In-process fingerprint of family ownership & live availability inputs so
/// UI caches (such as Big Picture's library grid) refresh cleanly on changes.
pub fn state_fingerprint(state: &State) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    viewer(state).hash(&mut h);
    state.online().hash(&mut h);
    state.launch_epoch.hash(&mut h);
    if let Some((_, group)) = verified_family(state)
        && let Some(index) = current_index(state)
    {
        // In-memory cache discriminator only: no credential or identity is
        // serialized. A reused card must not survive a same-account reconnect.
        index.scope.generation.as_ref().map(|generation| generation.0.as_ptr()).hash(&mut h);
        group.id.hash(&mut h);
        group.members.len().hash(&mut h);
        for member in &group.members {
            member.steam_id.hash(&mut h);
            std::mem::discriminant(&member.role).hash(&mut h);
            member.joined.hash(&mut h);
        }
        for app in &group.shared {
            app.app_id.hash(&mut h);
            app.excluded.hash(&mut h);
            app.owners.hash(&mut h);
        }
        group.preferred_status.hash(&mut h);
        for &(app_id, owner) in &group.preferred {
            app_id.hash(&mut h);
            owner.hash(&mut h);
        }
        index.missing_fenced.hash(&mut h);
        state.family_missing_row_fence.as_ref().is_some_and(|fence|
            fence.steam_id == index.scope.steam_id).hash(&mut h);
        if let Some(running) = current_running(state, index) {
            true.hash(&mut h);
            running.family_id.hash(&mut h);
            for (app_id, members) in &running.apps {
                app_id.hash(&mut h);
                members.hash(&mut h);
                running.witnesses.get(app_id).map(|witness| witness.revision).hash(&mut h);
            }
        } else {
            false.hash(&mut h);
        }
    } else {
        0u64.hash(&mut h);
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Event, Link};
    use model::{FamilyMember, Persona, PersonaState};

    fn make_family(id: u64, members: &[SteamId], shared: Vec<SharedApp>, preferred: Vec<(AppId, SteamId)>) -> FamilyStatus {
        FamilyStatus {
            role: FamilyRole::Adult,
            family: Some(Family {
                id,
                shared_available: true,
                members: members
                    .iter()
                    .map(|&steam_id| FamilyMember { steam_id, role: FamilyRole::Adult, ..Default::default() })
                    .collect(),
                shared,
                preferred,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn logged_in_state(me: SteamId, status: FamilyStatus) -> State {
        let mut s = State::default();
        s.apply(&Event::LoggedIn { steam_id: me, account: "alice".into() });
        connect(&mut s, me);
        s.apply(&Event::Family { steam_id: me, result: Ok(status) });
        s
    }

    fn connect(s: &mut State, owner: SteamId) {
        s.apply(&Event::InventoryAccess { owner, key: std::sync::Arc::new(()) });
    }


    fn initial_step(ui: &mut State, event: &Event) -> Option<InitialFamilyRunningRead> {
        ui.apply(event);
        InitialFamilyRunningRead::after_event(ui, event)
    }

    #[test]
    fn w52_initial_family_running_after_catalogue_and_credential_in_either_order() {
        let app = 42;
        for catalogue_first in [true, false] {
            let (owner, epoch, group) = (7, 11, 5);
            let catalogue = Event::Family { steam_id: owner, result: Ok(make_family(group, &[7,8],
                vec![SharedApp { app_id: app, owners: vec![8], ..Default::default() }], vec![])) };
            let access = Event::InventoryAccess { owner, key: std::sync::Arc::new(()) };
            let report = |me, id, rows| Event::FamilyRunningApps { steam_id: me, family_id: id, apps: rows };
            let idle_row = || FamilyRunningApp { app_id: app, playing_members: vec![] };
            let mut ui = State::default();
            initial_step(&mut ui, &Event::LoggedIn { steam_id: owner, account: "fixture".into() });
            initial_step(&mut ui, &Event::Link(Link::Online));
            initial_step(&mut ui, &Event::LaunchEpoch { owner, epoch });
            let actor = FamilyLaunchSnapshot::connected(owner, epoch);
            let (first, last) = if catalogue_first { (&catalogue, &access) } else { (&access, &catalogue) };
            if catalogue_first { actor.observe(&catalogue); }
            assert!(initial_step(&mut ui, first).is_none());
            let early = report(owner, group, vec![idle_row()]);
            actor.observe(&early);
            assert!(initial_step(&mut ui, &early).is_none());
            assert_eq!(inspect(&ui, app).availability, Availability::Unknown);
            if !catalogue_first { actor.observe(&catalogue); }
            let read = initial_step(&mut ui, last).expect("one read after both gates");
            assert_eq!(read.group(), group);
            assert!(initial_step(&mut ui, &catalogue).is_none());
            assert!(initial_step(&mut ui, &access).is_none());
            assert!(!FamilyLaunchSnapshot::connected(8, epoch).take_initial_running_read(&read));
            assert!(!FamilyLaunchSnapshot::connected(owner, epoch+1).take_initial_running_read(&read));
            assert!(actor.take_initial_running_read(&read));
            assert!(!actor.take_initial_running_read(&read.clone()), "actual send is single-use");
            // No RPC outcome enters this reducer: send, timeout or ACK leave it unknown.
            for not_proof in [report(8,group,vec![idle_row()]), report(owner,group+1,vec![idle_row()]),
                report(owner,group,vec![])] {
                assert!(initial_step(&mut ui, &not_proof).is_none());
                assert_eq!(inspect(&ui, app).availability, Availability::Unknown);
            }
            let busy = report(owner, group, vec![FamilyRunningApp { app_id: app,
                playing_members: vec![FamilyPlayingMember {member:8,owner:8}] }]);
            assert!(initial_step(&mut ui, &busy).is_none());
            assert!(inspect(&ui, app).is_busy());
            initial_step(&mut ui, &report(owner, group, vec![idle_row()]));
            assert_eq!(inspect(&ui, app).copy_counts(), Some((1,1)));
            assert!(initial_step(&mut ui, &catalogue).is_none());
        }
    }

    #[test]
    fn w52_initial_family_running_skips_complete_and_retires_stale_or_replaced_reads() {
        let (owner, epoch, group) = (7,11,5);
        let status = make_family(group, &[7,8], vec![
            SharedApp { app_id: 42, owners: vec![8], ..Default::default() },
            SharedApp { app_id: 43, owners: vec![7], excluded: true, ..Default::default() }], vec![]);
        let cat = Event::Family { steam_id: owner, result: Ok(status.clone()) };
        let mut ui = logged_in_state(owner, status.clone());
        ui.launch_epoch = epoch;
        let actor = FamilyLaunchSnapshot::connected(owner, epoch);
        actor.observe(&cat);
        let row = FamilyRunningApp { app_id: 42, playing_members: vec![FamilyPlayingMember {member:8,owner:8}] };
        ui.apply(&Event::FamilyRunningApps { steam_id: owner, family_id: group, apps: vec![row.clone()] });
        assert!(initial_step(&mut ui, &cat).is_none(), "fresh complete rows need no read; excluded does not count");
        let now = RunningReportStamp::now();
        apply_running_report_at(&mut ui, owner, group, &[row], RunningReportStamp {
            monotonic: now.monotonic-COPY_DISPLAY_AGE, wall: now.wall-COPY_DISPLAY_AGE });
        let stale_read = initial_step(&mut ui, &cat).expect("expired display evidence is not a fresh report");
        assert!(inspect(&ui,42).is_busy(), "expiry is not permission");
        let old_snapshot = ui.clone(); // even a retained page cannot keep its old ticket valid
        let err = Event::Family { steam_id: owner, result: Err("synthetic".into()) };
        actor.observe(&err);
        assert!(initial_step(&mut ui, &err).is_none());
        assert!(!actor.take_initial_running_read(&stale_read));
        actor.observe(&cat);
        let current = initial_step(&mut ui, &cat).unwrap();
        assert!(inspect(&old_snapshot, 42).is_busy());
        assert!(!actor.take_initial_running_read(&stale_read), "stale catalogue is not usable after ABA");
        assert!(actor.take_initial_running_read(&current));
        initial_step(&mut ui, &err);
        assert!(initial_step(&mut ui,&cat).is_none(), "reload and failure cannot trigger a retry loop");
        assert!(FamilyRecheckOffer::current_availability(&ui, 42).is_some(), "manual read still offered");
        actor.retire();
        assert!(!actor.take_initial_running_read(&current));
        let mut no_access = State::default();
        assert!(initial_step(&mut no_access, &cat).is_none());
        let no_group = Event::Family { steam_id: owner, result: Ok(Default::default()) };
        assert!(initial_step(&mut ui, &no_group).is_none());
        assert!(initial_step(&mut ui, &Event::Link(Link::Offline)).is_none());
        assert!(initial_step(&mut ui, &cat).is_none());
    }

    #[test]
    fn w52_family_availability_read_only_offer_requires_live_app_and_independent_report() {
        let status=make_family(5,&[7,8,9],vec![
            SharedApp{app_id:42,owners:vec![8],..Default::default()},
            SharedApp{app_id:43,owners:vec![7],..Default::default()},
            SharedApp{app_id:44,owners:vec![8],excluded:true,..Default::default()},
        ],vec![]);
        let mut ui=logged_in_state(7,status.clone());
        ui.launch_epoch=11;
        ui.link=crate::Link::Online;
        let actor=FamilyLaunchSnapshot::connected(7,11);
        actor.observe(&Event::Family{steam_id:7,result:Ok(status)});
        assert!(FamilyRecheckOffer::current(&ui,42).is_none(), "old borrowed-busy contract preserved");
        assert!(FamilyRecheckOffer::current_availability(&ui,43).is_some(), "owned catalogue may request a read");
        assert!(FamilyRecheckOffer::current_availability(&ui,44).is_none());
        assert!(FamilyRecheckOffer::current_availability(&ui,45).is_none());
        let unknown=FamilyRecheckOffer::current_availability(&ui,42).unwrap();
        let (request,lease,mut received)=FamilyRecheckRequest::new(unknown.clone());
        assert!(actor.authorizes_recheck(&request)&&request.belongs_to(7,11));
        assert!(request.confirms_members(&[7,8,9])&&!request.confirms_members(&[7,9]));
        assert!(request.take_reply().unwrap().send(FamilyRecheckResult::Requested).is_ok());
        assert!(request.clone().take_reply().is_none());
        assert_eq!(received.try_recv(),Ok(FamilyRecheckResult::Requested));
        assert_eq!(inspect(&ui,42).availability,Availability::Unknown);
        assert!(copy_occupancy(&ui,42).is_none(),"read acknowledgement isn't a copy observation");
        assert!(unknown.matches(&ui));
        let omitted=Event::FamilyRunningApps{steam_id:7,family_id:5,apps:vec![]};
        actor.observe(&omitted);ui.apply(&omitted);
        assert!(unknown.matches(&ui) && copy_occupancy(&ui,42).is_none());
        let row=|member|Event::FamilyRunningApps{steam_id:7,family_id:5,apps:vec![
            FamilyRunningApp{app_id:42,playing_members:vec![FamilyPlayingMember{member,owner:8}]}]};
        let real=row(8);
        actor.observe(&real);ui.apply(&real);
        assert!(inspect(&ui,42).is_busy());
        assert!(FamilyRecheckOffer::current_availability(&ui,42).is_none());
        assert!(FamilyRecheckOffer::current(&ui,42).is_some());
        assert!(!unknown.matches(&ui)&&!actor.authorizes_recheck(&request));
        let contradictory=row(0);
        actor.observe(&contradictory);ui.apply(&contradictory);
        assert!(copy_occupancy(&ui,42).is_none());
        let again=FamilyRecheckOffer::current_availability(&ui,42).unwrap();
        assert_ne!(again.running_revision,unknown.running_revision);
        assert!(!unknown.matches(&ui), "unknown ABA must retire old presentation");
        assert!(again.matches(&ui));
        drop(lease);
        assert!(!request.live());
        let (again_request,again_lease,_)=FamilyRecheckRequest::new(again);
        assert!(actor.authorizes_recheck(&again_request));
        actor.retire();
        assert!(!actor.authorizes_recheck(&again_request));
        drop(again_lease);
        ui.link=crate::Link::Offline;
        assert!(FamilyRecheckOffer::current_availability(&ui,42).is_none());
    }

    #[test]
    fn m26u_late_detail_retry_ack_and_failure_do_not_cross_personal_license_aba() {
        let (me, app) = (7, 42);
        let catalogue = make_family(5, &[me, 8], vec![
            SharedApp {app_id: app, owners: vec![me], ..Default::default()}], vec![]);
        let license = |turn, ids: Option<&[AppId]>| Event::CurrentCatalogLicense(crate::CurrentCatalogLicense {
            owner: me, epoch: 11, turn,
            apps: ids.map(|ids| std::sync::Arc::new(ids.iter().copied().collect())),
        });
        for answer in [FamilyRecheckResult::Requested, FamilyRecheckResult::Failed] {
            let mut s = State::default();
            s.apply(&Event::LoggedIn { steam_id: me, account: "synthetic".into() });
            s.apply(&Event::Link(Link::Online));
            s.apply(&Event::LaunchEpoch { owner: me, epoch: 11 });
            connect(&mut s, me);
            s.apply(&Event::Family { steam_id: me, result: Ok(catalogue.clone()) });
            s.apply(&Event::Apps(vec![model::OwnedApp { app_id: app, ..Default::default() }]));
            s.apply(&license(1, None));
            let old = FamilyRecheckOffer::current_availability(&s, app).unwrap();
            let (request, lease, mut receipt) = FamilyRecheckRequest::new(old.clone());
            let reply = request.take_reply().unwrap();
            // Same game, family and transport, but licence arrived and was
            // withdrawn by a newer turn before the next UI frame.
            s.apply(&license(1, Some(&[app])));
            assert!(s.has_current_catalog_license(app));
            s.apply(&license(2, None));
            assert!(!s.has_current_catalog_license(app));
            let new = FamilyRecheckOffer::current_availability(&s, app).unwrap();
            assert!(new.key == old.key, "the RPC contract did not change");
            assert!(!old.matches(&s) && new.matches(&s));
            assert!(new != old, "local pending receipt must be retired");
            assert!(reply.send(answer).is_ok());
            assert_eq!(receipt.try_recv(), Ok(answer));
            assert_eq!(inspect(&s, app).availability, Availability::Unknown);
            assert!(!s.has_current_catalog_license(app));
            drop(lease);
            assert!(!request.live());
            s.apply(&license(2, Some(&[app])));
            assert!(!new.matches(&s), "publication within the same turn retires the stale face");
            s.apply(&Event::FamilyRunningApps { steam_id: me, family_id: 5,
                apps: vec![FamilyRunningApp {app_id: app, playing_members: vec![]}] });
            assert_eq!(inspect(&s, app).copy_counts(), Some((1, 1)));
            assert!(FamilyRecheckOffer::current_availability(&s, app).is_none());
        }
    }

    #[test]
    fn w52_family_availability_stale_busy_report_does_not_clear_negative_gate() {
        let status=make_family(5,&[7,8],vec![
            SharedApp{app_id:42,owners:vec![8],..Default::default()}
        ],vec![]);
        let mut ui=logged_in_state(7,status);
        ui.launch_epoch=11;
        ui.link=crate::Link::Online;
        let now=RunningReportStamp::now();
        let stamp=RunningReportStamp{monotonic:now.monotonic-COPY_DISPLAY_AGE,
            wall:now.wall-COPY_DISPLAY_AGE};
        apply_running_report_at(&mut ui,7,5,&[FamilyRunningApp{app_id:42,
            playing_members:vec![FamilyPlayingMember{member:8,owner:8}]}],stamp);
        assert!(copy_occupancy(&ui,42).is_none());
        assert!(FamilyRecheckOffer::current_availability(&ui,42).is_some());
        assert!(inspect(&ui,42).is_busy());
        assert_eq!(known_family_play_block(&ui,42),Some("Game is unavailable"));
        let prior=FamilyRecheckOffer::current_availability(&ui,42).unwrap();
        connect(&mut ui,7);
        assert!(!prior.matches(&ui),"retired connection can never reuse the old offer");
        if let Some(replacement)=FamilyRecheckOffer::current_availability(&ui,42) {
            assert!(replacement!=prior,"a valid rebuilt catalogue gets only its new offer");
        }
    }

    #[test]
    fn w49_family_recheck_is_single_use_and_retires_on_copy_holder_or_connection_change() {
        let shared = SharedApp { app_id: 42, owners: vec![8], ..Default::default() };
        let status = make_family(5, &[7, 8, 9], vec![shared], vec![]);
        let mut ui = logged_in_state(7, status.clone());
        ui.launch_epoch = 11;
        ui.link = crate::Link::Online;
        let actor = FamilyLaunchSnapshot::connected(7, 11);
        actor.observe(&Event::Family { steam_id: 7, result: Ok(status) });
        let running = |holder| Event::FamilyRunningApps { steam_id: 7, family_id: 5,
            apps: vec![FamilyRunningApp { app_id: 42,
                playing_members: vec![FamilyPlayingMember { member: holder, owner: 8 }] }] };
        assert!(FamilyRecheckOffer::current(&ui, 42).is_none()); // no observation, no offer
        ui.apply(&running(8));
        actor.observe(&running(8));
        let offer = FamilyRecheckOffer::current(&ui, 42).expect("current verified borrowed conflict");
        let (request, lease, mut received) = FamilyRecheckRequest::new(offer.clone());
        assert!(request.belongs_to(7, 11) && actor.authorizes_recheck(&request));
        assert!(!request.belongs_to(7, 12) && !request.belongs_to(8, 11));
        assert!(request.confirms_members(&[7, 8, 9]));
        assert!(!request.confirms_members(&[7, 9]));
        let reply = request.take_reply().expect("first dispatch takes its receipt");
        assert!(request.clone().take_reply().is_none());
        assert!(reply.send(FamilyRecheckResult::Requested).is_ok());
        assert_eq!(received.try_recv(), Ok(FamilyRecheckResult::Requested));
        assert!(inspect(&ui, 42).is_busy(), "RPC acknowledgement cannot clear occupation");
        assert!(offer.matches(&ui));
        assert!(!offer.observed_again(&ui), "RPC acknowledgement is not a running-app notification");
        let later_stamp = RunningReportStamp {
            monotonic: offer.received.monotonic + Duration::from_secs(1),
            wall: offer.received.wall + Duration::from_secs(1),
        };
        apply_running_report_at(&mut ui, 7, 5, &[FamilyRunningApp { app_id: 42,
            playing_members: vec![FamilyPlayingMember { member: 8, owner: 8 }] }], later_stamp);
        assert!(offer.matches(&ui));
        assert!(offer.observed_again(&ui), "independent identical live row is a distinct observation");
        assert!(inspect(&ui, 42).is_busy());

        let (later, lease2, _) = FamilyRecheckRequest::new(offer.clone());
        ui.apply(&running(9));
        actor.observe(&running(9));
        assert!(!offer.matches(&ui));
        assert!(!actor.authorizes_recheck(&later));
        drop(lease2);
        assert!(!later.live());
        drop(lease);
        assert!(!request.live());
        let replacement = FamilyRecheckOffer::current(&ui, 42).unwrap();
        let (replacement_request, _replacement_lease, _) = FamilyRecheckRequest::new(replacement.clone());
        assert!(actor.authorizes_recheck(&replacement_request));
        actor.retire();
        assert!(!actor.authorizes_recheck(&replacement_request));
        ui.launch_epoch = 12;
        assert!(!replacement.matches(&ui));
    }

    #[test]
    fn w52_family_recheck_same_holder_rebuild_retires_old_local_offer() {
        let status = make_family(5, &[7, 8, 9], vec![
            SharedApp { app_id: 42, owners: vec![8], ..Default::default() },
            SharedApp { app_id: 43, owners: vec![8], ..Default::default() },
        ], vec![]);
        let mut ui = logged_in_state(7, status.clone());
        ui.launch_epoch = 11;
        ui.link = Link::Online;
        let start = RunningReportStamp::now();
        let stamp = |seconds: u64| RunningReportStamp {
            monotonic: start.monotonic + Duration::from_secs(seconds),
            wall: start.wall + Duration::from_secs(seconds),
        };
        let row = |app_id, member| FamilyRunningApp {
            app_id, playing_members: vec![FamilyPlayingMember { member, owner: 8 }],
        };
        let update = |ui: &mut State, app_id, member, seconds| {
            apply_running_report_at(ui, 7, 5, &[row(app_id, member)], stamp(seconds));
        };
        update(&mut ui, 42, 8, 0);
        let first = FamilyRecheckOffer::current(&ui, 42).expect("busy offer");

        update(&mut ui, 42, 8, 1);
        assert!(first.matches(&ui) && first.observed_again(&ui), "continuous renewal preserves offer");
        let renewed = FamilyRecheckOffer::current(&ui, 42).unwrap();
        assert!(renewed == first);
        update(&mut ui, 43, 9, 2);
        assert!(renewed.matches(&ui) && !renewed.observed_again(&ui), "other app is not our report");

        // Neither intermediate state need have been painted by the popup.
        update(&mut ui, 42, 9, 3);
        assert!(!first.matches(&ui));
        update(&mut ui, 42, 8, 4);
        let rebuilt = FamilyRecheckOffer::current(&ui, 42).expect("same visible conflict returns");
        assert!(rebuilt.key == first.key && rebuilt.scope == first.scope
            && rebuilt.revision == first.revision);
        assert_ne!(rebuilt.running_revision, first.running_revision);
        assert!(!first.matches(&ui) && !first.observed_again(&ui));
        assert!(!renewed.matches(&ui) && !renewed.observed_again(&ui));

        update(&mut ui, 42, 0, 5); // contradictory member retires this app's witness
        assert!(FamilyRecheckOffer::current(&ui, 42).is_none());
        update(&mut ui, 42, 8, 6);
        let after_invalid = FamilyRecheckOffer::current(&ui, 42).unwrap();
        assert!(after_invalid.key == rebuilt.key && after_invalid.revision == rebuilt.revision);
        assert_ne!(after_invalid.running_revision, rebuilt.running_revision);
        assert!(!rebuilt.matches(&ui) && !rebuilt.observed_again(&ui));

        let after_gap = 6 + COPY_DISPLAY_AGE.as_secs();
        update(&mut ui, 42, 8, after_gap); // equal row arriving after the existing lease expired
        let fresh = FamilyRecheckOffer::current(&ui, 42).unwrap();
        assert!(fresh.key == after_invalid.key && fresh.revision == after_invalid.revision);
        assert_ne!(fresh.running_revision, after_invalid.running_revision);
        assert!(!after_invalid.matches(&ui) && !after_invalid.observed_again(&ui));
        update(&mut ui, 42, 8, after_gap + 1);
        assert!(fresh.matches(&ui) && fresh.observed_again(&ui));
        assert!(inspect(&ui, 42).is_busy());

        // The actor first observes its own matching conflict. Its independently
        // allocated revision is necessarily different, even for identical facts.
        let actor = FamilyLaunchSnapshot::connected(7, 11);
        actor.observe(&Event::Family { steam_id: 7, result: Ok(status) });
        actor.observe(&Event::FamilyRunningApps { steam_id: 7, family_id: 5, apps: vec![row(42, 8)] });
        {
            let cache = actor.0.lock().unwrap();
            let index = current_index(&cache.state).unwrap();
            let (_, actor_witness) = app_running_report(&cache.state, index, 42).unwrap();
            assert_ne!(actor_witness.revision, fresh.running_revision);
        }
        let (request, lease, _) = FamilyRecheckRequest::new(fresh);
        assert!(request.belongs_to(7, 11) && actor.authorizes_recheck(&request));
        drop(lease);
        assert!(!actor.authorizes_recheck(&request));
    }

    #[test]
    fn w33_actor_family_late_busy_rechecks_and_old_transport_cannot_authorize_worker() {
        let shared = SharedApp { app_id: 42, owners: vec![8, 9], ..Default::default() };
        let family = make_family(5, &[7, 8, 9], vec![shared], vec![(42, 8)]);
        let current = FamilyLaunchSnapshot::connected(7, 11);
        let old_clone = current.clone();
        let report = |owner, group, playing_members| Event::FamilyRunningApps { steam_id: owner, family_id: group,
            apps: vec![FamilyRunningApp { app_id: 42, playing_members }] };
        current.observe(&Event::Family { steam_id: 7, result: Ok(family.clone()) });
        current.observe(&report(7, 5, vec![]));
        assert_eq!(current.block_reason(7, 11, 42), None); // initial Play
        let busy = vec![FamilyPlayingMember { member: 8, owner: 8 }];
        current.observe(&report(8, 5, busy.clone())); // wrong viewer
        current.observe(&report(7, 99, busy.clone())); // wrong family
        assert_eq!(current.block_reason(7, 11, 42), None);
        current.observe(&report(7, 5, busy.clone())); // while cloud held
        assert_eq!(current.block_reason(7, 11, 42), Some("Preferred copy in use"));
        assert_eq!(current.worker_block_reason(7, 11, 42), Some("Preferred copy in use"));
        assert_eq!(current.block_reason(7, 11, 100), None);
        // No implicit borrowing another free copy. A genuine new clear row
        // removes the negative; a further occupied row vetoes at final spawn.
        current.observe(&report(7, 5, vec![]));
        assert_eq!(current.block_reason(7, 11, 42), None);
        current.observe(&report(7, 5, vec![
            FamilyPlayingMember { member: 8, owner: 8 }, FamilyPlayingMember { member: 9, owner: 9 }
        ]));
        assert_eq!(current.block_reason(7, 11, 42), Some("All family copies in use"));
        current.retire();
        let replacement = FamilyLaunchSnapshot::connected(7, 12);
        old_clone.observe(&Event::Family { steam_id: 7, result: Ok(family) });
        old_clone.observe(&report(7, 5, busy)); // late worker
        assert_eq!(replacement.block_reason(7, 12, 42), None);
        assert_eq!(old_clone.block_reason(7, 11, 42), None);
        assert!(old_clone.worker_block_reason(7, 11, 42).is_some());
        assert_eq!(replacement.worker_block_reason(7, 12, 42), None);
    }

    #[test]
    fn w53_m30zi_failed_preference_is_not_absent_or_authority_to_borrow() {
        let app = 610;
        let status = make_family(42, &[7, 8, 9], vec![
            SharedApp { app_id: app, owners: vec![9, 8], ..Default::default() },
        ], vec![(app, 8)]);
        let catalogue = |value| Event::Family { steam_id: 7, result: Ok(value) };
        let report = |playing_members| Event::FamilyRunningApps { steam_id: 7, family_id: 42,
            apps: vec![FamilyRunningApp { app_id: app, playing_members }] };
        let mut ui = logged_in_state(7, status.clone());
        let actor = FamilyLaunchSnapshot::connected(7, 11);
        actor.observe(&catalogue(status.clone()));
        let partial = report(vec![FamilyPlayingMember { member: 9, owner: 8 }]);
        ui.apply(&partial);
        actor.observe(&partial);
        assert_eq!(copy_source(&ui, app), CopySource::Preferred(8));
        assert_eq!(actor.worker_block_reason(7, 11, app), Some("Preferred copy in use"));
        let evidence = copy_occupancy(&ui, app).unwrap();
        let before = ScopedValue::new(&ui, ()).unwrap();
        let verified_fingerprint = state_fingerprint(&ui);

        let mut failed = status.clone();
        failed.family.as_mut().unwrap().preferred_status = model::PreferredLendersStatus::Unverified;
        // An identical stale vector and a genuinely empty failed reply are equally untrusted.
        let event = catalogue(failed.clone());
        ui.apply(&event);
        actor.observe(&event);
        assert_ne!(verified_fingerprint, state_fingerprint(&ui));
        assert!(before.get(&ui).is_none());
        assert_eq!(copy_occupancy(&ui, app).as_ref(), Some(&evidence));
        for raw in [vec![(app, 8)], vec![]] {
            failed.family.as_mut().unwrap().preferred = raw;
            let event = catalogue(failed.clone());
            ui.apply(&event);
            actor.observe(&event);
            let view = inspect(&ui, app);
            assert_eq!(view.source, CopySource::Unknown);
            assert_eq!(view.active_lender(), None);
            assert_eq!(view.ownership, Ownership::Borrowed {
                lender: None, owners: vec![8, 9], preferred_selected: false,
            });
            assert_eq!(view.availability, Availability::Unknown);
            assert_eq!(copy_occupancy(&ui, app).unwrap().reported_holder(8), Some(9));
            assert_eq!(actor.worker_block_reason(7, 11, app), Some("Game is unavailable"));
        }
        let idle = report(vec![]);
        ui.apply(&idle);
        actor.observe(&idle);
        assert_eq!(copy_occupancy(&ui, app).unwrap().in_use_by_others(), 0);
        assert_eq!(inspect(&ui, app).availability, Availability::Unknown);
        assert_eq!(actor.worker_block_reason(7, 11, app), Some("Game is unavailable"));

        // Only a verified empty preference permits normal pool selection, and a
        // new selection cannot reuse an idle borrowed report from the failed read.
        failed.family.as_mut().unwrap().preferred_status = model::PreferredLendersStatus::Verified;
        let recovered = catalogue(failed);
        ui.apply(&recovered);
        actor.observe(&recovered);
        assert_eq!(copy_source(&ui, app), CopySource::Multiple);
        assert_eq!(actor.worker_block_reason(7, 11, app), Some("Game is unavailable"));
        ui.apply(&idle);
        actor.observe(&idle);
        assert_eq!(inspect(&ui, app).copy_counts(), Some((2, 2)));
        assert_eq!(actor.worker_block_reason(7, 11, app), None);
    }

    #[test]
    fn w53_m30zi_failed_preference_preserves_full_pool_and_required_personal_blocks() {
        let mut status = make_family(42, &[7, 8, 9], vec![
            SharedApp { app_id: 611, owners: vec![8, 9], ..Default::default() },
            SharedApp { app_id: 612, owners: vec![7, 8], ..Default::default() },
            SharedApp { app_id: 613, owners: vec![8], ..Default::default() },
        ], vec![(611, 8), (612, 8), (613, 8)]);
        let mut ui = logged_in_state(7, status.clone());
        let actor = FamilyLaunchSnapshot::connected(7, 11);
        actor.observe(&Event::Family { steam_id: 7, result: Ok(status.clone()) });
        let occupied = Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![
            FamilyRunningApp { app_id: 611, playing_members: vec![
                FamilyPlayingMember { member: 8, owner: 8 }, FamilyPlayingMember { member: 9, owner: 9 },
            ] },
            FamilyRunningApp { app_id: 612, playing_members: vec![FamilyPlayingMember { member: 8, owner: 7 }] },
            FamilyRunningApp { app_id: 613, playing_members: vec![] },
        ] };
        ui.apply(&occupied);
        actor.observe(&occupied);
        let before = copy_occupancy(&ui, 612).unwrap();
        status.family.as_mut().unwrap().preferred_status = model::PreferredLendersStatus::Unverified;
        let failed = Event::Family { steam_id: 7, result: Ok(status) };
        ui.apply(&failed);
        actor.observe(&failed);
        assert_eq!(inspect(&ui, 611).conflict(), Some(&LenderConflict::AllCopiesInUse {
            lender: None, active_players: vec![8, 9], total_copies: 2,
        }));
        assert_eq!(actor.worker_block_reason(7, 11, 611), Some("All family copies in use"));
        assert_eq!(inspect(&ui, 612).ownership, Ownership::Owned { family_copies: 2, preferred_lender: None });
        assert_eq!(copy_occupancy(&ui, 612).as_ref(), Some(&before));
        assert_eq!(before.reported_holder(7), Some(8));
        assert_eq!(inspect(&ui, 612).conflict(), Some(&LenderConflict::PreferredLenderBusy {
            lender: 7, active_player: 8, free_copies: 1, total_copies: 2,
        }));
        assert_eq!(actor.worker_block_reason(7, 11, 612), Some("Your copy is in use"));
        assert_eq!(inspect(&ui, 613).active_lender(), None);
        assert_eq!(actor.worker_block_reason(7, 11, 613), Some("Game is unavailable"));
        assert_eq!(actor.worker_block_reason(7, 11, 999), None);
    }

    #[test]
    fn w53_m30zi_malformed_preference_is_app_local_and_does_not_verify_bad_owners() {
        for bad in [vec![(614, 8), (614, 8)], vec![(614, 8), (614, 9)], vec![(614, 7)], vec![(614, 0)]] {
            let mut preferred = bad;
            preferred.push((615, 9));
            let mut ui = logged_in_state(7, make_family(42, &[7, 8, 9], vec![
                SharedApp { app_id: 614, owners: vec![8, 9], ..Default::default() },
                SharedApp { app_id: 615, owners: vec![8, 9], ..Default::default() },
                SharedApp { app_id: 616, owners: vec![8, 8], ..Default::default() },
            ], preferred));
            let app = |app_id| FamilyRunningApp { app_id, playing_members: vec![] };
            ui.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42,
                apps: vec![app(614), app(615), app(616)] });
            let rejected = inspect(&ui, 614);
            assert_eq!(rejected.source, CopySource::Unknown);
            assert_eq!(rejected.ownership, Ownership::Unknown, "do not open an actionable desktop copy row");
            assert_eq!(known_family_play_block(&ui, 614), Some("Game is unavailable"));
            assert!(copy_occupancy(&ui, 614).unwrap().matches_owners(&[8, 9]));
            assert_eq!(copy_source(&ui, 615), CopySource::Preferred(9));
            assert_eq!(known_family_play_block(&ui, 615), None);
            assert_eq!(inspect(&ui, 616).ownership, Ownership::Unknown);
            assert!(copy_occupancy(&ui, 616).is_none());
            assert_eq!(known_family_play_block(&ui, 616), Some("Game is unavailable"));
        }
    }

    #[test]
    fn w39_personal_preference_does_not_discard_exact_copy_report_or_authorize_borrowing() {
        let own = 202;
        let borrowed = 203;
        let status = make_family(42, &[7, 8, 9], vec![
            SharedApp { app_id: own, owners: vec![7, 8], ..Default::default() },
            SharedApp { app_id: borrowed, owners: vec![8, 9], ..Default::default() },
        ], vec![(own, 7), (borrowed, 8)]);
        let mut state = logged_in_state(7, status.clone());
        let report = |app_id, owner| Event::FamilyRunningApps { steam_id: 7, family_id: 42,
            apps: vec![FamilyRunningApp { app_id, playing_members: vec![FamilyPlayingMember { member: 9, owner }] }] };
        state.apply(&report(own, 8));
        state.apply(&report(borrowed, 8));
        let before = copy_occupancy(&state, own).unwrap();
        assert_eq!(before.copy_use(7), CopyUse::NotInUseByOther);
        let preference = |app_id, lender| Event::PreferredCopyChanged {
            request_id: 1, steam_id: 7, family_id: 42, app_id, lender, result: Ok(()),
        };
        state.apply(&preference(own, 8));
        assert_eq!(inspect(&state, own).availability, Availability::Available { free_copies: 1, total_copies: 2 });
        assert_eq!(copy_occupancy(&state, own).as_ref(), Some(&before));
        assert_eq!(known_family_play_block(&state, own), None);
        // A real later personal occupancy remains a block, even if the
        // old preference returns. Metadata does not waive the actual copy.
        state.apply(&report(own, 7));
        state.apply(&preference(own, 7));
        assert_eq!(known_family_play_block(&state, own), Some("Your copy is in use"));

        assert_eq!(known_family_play_block(&state, borrowed), Some("Preferred copy in use"));
        state.apply(&preference(borrowed, 9));
        assert_eq!(inspect(&state, borrowed).availability, Availability::Unknown);
        assert_eq!(known_family_play_block(&state, borrowed), Some("Game is unavailable"));
        state.apply(&report(borrowed, 8));
        assert_eq!(known_family_play_block(&state, borrowed), None);
        // A malformed later row cannot establish free personal/borrowed copy.
        state.apply(&report(own, 999));
        assert_eq!(known_family_play_block(&state, own), Some("Game is unavailable"));
        state.apply(&report(own, 8));
        assert_eq!(known_family_play_block(&state, own), None);
        assert_eq!(known_family_play_block(&state, 9999), None);
        // Exact owner pool change truly retires the report and permission.
        let mut changed = status;
        changed.family.as_mut().unwrap().shared[0].owners = vec![7];
        state.apply(&Event::Family { steam_id: 7, result: Ok(changed) });
        assert_eq!(copy_occupancy(&state, own), None);
        assert_eq!(known_family_play_block(&state, own), Some("Game is unavailable"));
    }

    #[test]
    fn w39_queued_actor_rejects_known_unresolved_borrowed_but_not_unrelated_or_initial_personal() {
        let status = make_family(42, &[7, 8, 9], vec![
            SharedApp { app_id: 202, owners: vec![7, 8], ..Default::default() },
            SharedApp { app_id: 203, owners: vec![8, 9], ..Default::default() },
        ], vec![(203, 8)]);
        let actor = FamilyLaunchSnapshot::connected(7, 11);
        actor.observe(&Event::Family { steam_id: 7, result: Ok(status.clone()) });
        assert_eq!(actor.worker_block_reason(7, 11, 202), None);
        assert_eq!(actor.worker_block_reason(7, 11, 999), None);
        assert_eq!(actor.worker_block_reason(7, 11, 203), Some("Game is unavailable"));
        let report = |members| Event::FamilyRunningApps { steam_id: 7, family_id: 42,
            apps: vec![FamilyRunningApp { app_id: 203, playing_members: members }] };
        actor.observe(&report(vec![]));
        assert_eq!(actor.worker_block_reason(7, 11, 203), None);
        actor.observe(&report(vec![FamilyPlayingMember { member: 9, owner: 8 }]));
        assert_eq!(actor.block_reason(7, 11, 203), Some("Preferred copy in use"));
        actor.observe(&Event::Family { steam_id: 7, result: Err("synthetic refresh failure".into()) });
        assert_eq!(actor.worker_block_reason(7, 11, 203), Some("Game is unavailable"));
        assert_eq!(actor.worker_block_reason(7, 11, 999), None);
        actor.observe(&Event::Family { steam_id: 7, result: Ok(status) });
        assert_eq!(actor.worker_block_reason(7, 11, 203), Some("Game is unavailable"));
        actor.observe(&report(vec![FamilyPlayingMember { member: 9, owner: 999 }]));
        assert_eq!(actor.worker_block_reason(7, 11, 203), Some("Game is unavailable"));
        actor.observe(&report(vec![]));
        assert_eq!(actor.worker_block_reason(7, 11, 203), None);
        actor.retire();
        assert_eq!(actor.worker_block_reason(7, 11, 203), Some("Game is unavailable"));
    }

    #[test]
    fn n08_05_family_restrictions_clear_across_logout_and_account_switch() {
        let family = make_family(10, &[7, 8],
            vec![SharedApp { app_id: 400, owners: vec![8], ..Default::default() }], vec![]);
        let mut s = logged_in_state(7, family.clone());
        s.inventory_access = Some(std::sync::Arc::new(()));
        let mut cached = ScopedValue::new(&s, FamilyRole::Adult);
        s.inventory_access = Some(std::sync::Arc::new(()));
        assert!(ScopedValue::retain_current(&mut cached, &s).is_none() && cached.is_none());
        let mut cached = ScopedValue::new(&s, FamilyRole::Adult);
        let mut child = family.clone();
        child.role = FamilyRole::Child;
        child.family.as_mut().unwrap().members[0].role = FamilyRole::Child;
        apply_scoped_event(&mut s, &Event::Family { steam_id: 7, result: Ok(child) });
        assert!(ScopedValue::retain_current(&mut cached, &s).is_none() && cached.is_none());
        for boundary in [Event::Link(Link::Offline), Event::LoggedOut { reason: String::new() },
            Event::LoggedIn { steam_id: 8, account: "child".into() },
            Event::LoggedIn { steam_id: 7, account: "alice".into() }] {
            let mut s = logged_in_state(7, family.clone());
            assert!(verified_family(&s).is_some());
            apply_scoped_event(&mut s, &boundary);
            assert!(s.family.is_none() && s.family_running.is_none() && s.family_action.is_none());
            assert!(verified_family(&s).is_none());
            assert!(!inspect(&s, 400).is_borrowed());
            if !s.online() {
                apply_scoped_event(&mut s, &Event::Family { steam_id: 7, result: Ok(family.clone()) });
                apply_scoped_event(&mut s, &Event::Link(Link::Online));
                assert!(s.family.is_none());
            }
        }
    }

    #[test]
    fn classifies_borrowed_owned_multi_copy_and_excluded_apps() {
        let status = make_family(
            42,
            &[7, 8, 9],
            vec![
                SharedApp { app_id: 100, owners: vec![8], ..Default::default() },
                SharedApp { app_id: 101, owners: vec![7], ..Default::default() },
                SharedApp { app_id: 102, owners: vec![8, 9], ..Default::default() },
                SharedApp { app_id: 103, owners: vec![8, 9], ..Default::default() },
                SharedApp { app_id: 104, owners: vec![7, 8], ..Default::default() },
                SharedApp { app_id: 105, owners: vec![8], excluded: true, ..Default::default() },
                SharedApp { app_id: 106, owners: vec![7], excluded: true, ..Default::default() },
            ],
            vec![(103, 9), (104, 8)],
        );
        let mut s = logged_in_state(7, status);
        assert_eq!(inspect(&s, 100).availability, Availability::Unknown);
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![] });
        for app_id in 100..=104 {
            assert_eq!(inspect(&s, app_id).copy_counts(), None);
        }
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42,
            apps: (100..=104).map(|app_id| FamilyRunningApp { app_id, playing_members: vec![] }).collect(),
        });

        let borrowed_sole = inspect(&s, 100);
        assert!(borrowed_sole.is_borrowed());
        assert!(!borrowed_sole.is_owned_by_viewer());
        assert_eq!(borrowed_sole.active_lender(), Some(8));
        assert_eq!(borrowed_sole.copy_counts(), Some((1, 1)));
        assert_eq!(borrowed_sole.conflict(), None);

        let owned_sole = inspect(&s, 101);
        assert!(!owned_sole.is_borrowed());
        assert!(owned_sole.is_owned_by_viewer());
        assert_eq!(owned_sole.copy_counts(), Some((1, 1)));

        let borrowed_multi = inspect(&s, 102);
        assert!(borrowed_multi.is_borrowed());
        assert_eq!(borrowed_multi.active_lender(), None);
        assert_eq!(
            borrowed_multi.ownership,
            Ownership::Borrowed { lender: None, owners: vec![8, 9], preferred_selected: false }
        );
        assert_eq!(borrowed_multi.copy_counts(), Some((2, 2)));

        let borrowed_pref = inspect(&s, 103);
        assert!(borrowed_pref.is_borrowed());
        assert_eq!(borrowed_pref.active_lender(), Some(9));
        assert_eq!(
            borrowed_pref.ownership,
            Ownership::Borrowed { lender: Some(9), owners: vec![8, 9], preferred_selected: true }
        );

        let owned_with_pref = inspect(&s, 104);
        assert!(!owned_with_pref.is_borrowed());
        assert!(owned_with_pref.is_owned_by_viewer());
        assert_eq!(owned_with_pref.active_lender(), Some(8));

        let excluded_other = inspect(&s, 105);
        assert!(!excluded_other.is_borrowed());
        assert!(!excluded_other.is_owned_by_viewer());
        assert_eq!(excluded_other.availability, Availability::Excluded);

        let excluded_mine = inspect(&s, 106);
        assert!(!excluded_mine.is_borrowed());
        assert!(excluded_mine.is_owned_by_viewer());
        assert_eq!(excluded_mine.availability, Availability::Excluded);
    }

    #[test]
    fn w15b_owned_missing_row_is_not_malformed_ambiguous_or_retired() {
        let make = |owners| make_family(42, &[7, 8, 9], vec![
            SharedApp { app_id: 202, owners, ..Default::default() },
            SharedApp { app_id: 203, owners: vec![8], ..Default::default() },
        ], vec![]);
        let mut s = logged_in_state(7, make(vec![7, 8]));
        let report = |who, apps| Event::FamilyRunningApps { steam_id: who, family_id: 42, apps };
        let row = |app_id, playing_members| FamilyRunningApp { app_id, playing_members };
        assert_eq!(inspect(&s, 202).availability, Availability::Unknown);
        assert!(owned_app_missing_running_row(&s, 202));
        assert!(!owned_app_missing_running_row(&s, 203));
        assert!(!owned_app_missing_running_row(&s, 0));
        s.apply(&report(9, vec![row(202, vec![])]));
        s.apply(&report(7, vec![row(203, vec![])]));
        assert!(owned_app_missing_running_row(&s, 202));
        assert_eq!(inspect(&s, 202).copy_counts(), None);

        s.apply(&report(7, vec![row(202, vec![FamilyPlayingMember { member: 9, owner: 0 }])]));
        assert_eq!(inspect(&s, 202).availability, Availability::Unknown);
        assert!(!owned_app_missing_running_row(&s, 202));
        s.apply(&report(7, vec![row(202, vec![FamilyPlayingMember { member: 9, owner: 7 }])]));
        assert!(inspect(&s, 202).is_busy());
        s.apply(&report(7, vec![row(202, vec![]), row(202, vec![])]));
        assert_eq!(inspect(&s, 202).availability, Availability::Unknown);
        assert!(!owned_app_missing_running_row(&s, 202));
        s.apply(&report(7, vec![row(203, vec![])]));
        assert!(!owned_app_missing_running_row(&s, 202));
        assert_eq!(inspect(&s, 203).copy_counts(), Some((1, 1)));

        s.apply(&report(7, vec![row(202, vec![])]));
        assert_eq!(inspect(&s, 202).copy_counts(), Some((2, 2)));
        s.apply(&Event::Family { steam_id: 7, result: Ok(make(vec![7])) });
        assert_eq!(inspect(&s, 202).availability, Availability::Unknown);
        assert!(!owned_app_missing_running_row(&s, 202));
        assert_eq!(inspect(&s, 203).copy_counts(), Some((1, 1)));
        s.apply(&Event::Link(Link::Offline));
        assert!(!owned_app_missing_running_row(&s, 202));
        s.apply(&Event::Link(Link::Online));
        assert!(!owned_app_missing_running_row(&s, 202));
    }

    #[test]
    fn w15b_first_malformed_row_stays_distinct_from_no_row() {
        let make = |owners| make_family(42, &[7, 8, 9], vec![
            SharedApp { app_id: 202, owners, ..Default::default() },
        ], vec![]);
        let mut s = logged_in_state(7, make(vec![7, 8]));
        assert!(owned_app_missing_running_row(&s, 202));
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![
            FamilyRunningApp { app_id: 202,
                playing_members: vec![FamilyPlayingMember { member: 99, owner: 7 }] },
        ] });
        assert_eq!(inspect(&s, 202).availability, Availability::Unknown);
        assert!(!owned_app_missing_running_row(&s, 202));

        let mut s = logged_in_state(7, make(vec![8]));
        assert!(!owned_app_missing_running_row(&s, 202));
        s.apply(&Event::Family { steam_id: 7, result: Ok(make(vec![7])) });
        assert!(matches!(inspect(&s, 202).ownership, Ownership::Owned { .. }));
        assert_eq!(inspect(&s, 202).availability, Availability::Unknown);
        assert!(!owned_app_missing_running_row(&s, 202));
        // A failed family refresh can remove both the index and running
        // report. It must not clear a same-connection negative fence.
        s.apply(&Event::Family { steam_id: 7, result: Err("synthetic".into()) });
        s.apply(&Event::Family { steam_id: 7, result: Ok(make(vec![7])) });
        assert!(!owned_app_missing_running_row(&s, 202));
        let mut s = logged_in_state(7, make(vec![7, 7]));
        s.apply(&Event::Family { steam_id: 7, result: Ok(make(vec![7])) });
        assert!(!owned_app_missing_running_row(&s, 202));
    }

    #[test]
    fn owned_required_copy_cannot_be_substituted_by_a_spare_family_copy() {
        let status = make_family(42, &[7, 8, 9, 10], vec![
            SharedApp { app_id: 202, owners: vec![7, 8], ..Default::default() },
        ], vec![(202, 8)]);
        let mut s = logged_in_state(7, status);
        let report = |playing_members| Event::FamilyRunningApps { steam_id: 7, family_id: 42,
            apps: vec![FamilyRunningApp { app_id: 202, playing_members }] };
        assert!(inspect(&s, 202).is_owned_by_viewer());
        assert_eq!(inspect(&s, 202).availability, Availability::Unknown);
        s.apply(&report(vec![FamilyPlayingMember { member: 9, owner: 7 }]));
        let busy = inspect(&s, 202);
        assert!(busy.is_owned_by_viewer());
        assert_eq!(busy.active_lender(), Some(8)); // selection metadata, not authority to borrow
        assert_eq!(busy.conflict(), Some(&LenderConflict::PreferredLenderBusy {
            lender: 7, active_player: 9, free_copies: 1, total_copies: 2,
        }));
        s.apply(&report(vec![FamilyPlayingMember { member: 9, owner: 8 }]));
        assert_eq!(inspect(&s, 202).availability, Availability::Available { free_copies: 1, total_copies: 2 });
        s.apply(&report(vec![FamilyPlayingMember { member: 9, owner: 0 }]));
        assert_eq!(inspect(&s, 202).availability, Availability::Unknown);
        s.apply(&report(vec![FamilyPlayingMember { member: 9, owner: 7 },
            FamilyPlayingMember { member: 10, owner: 8 }]));
        assert_eq!(inspect(&s, 202).conflict(), Some(&LenderConflict::AllCopiesInUse {
            lender: Some(7), active_players: vec![9, 10], total_copies: 2,
        }));
        s.apply(&report(vec![]));
        assert_eq!(inspect(&s, 202).copy_counts(), Some((2, 2)));
    }

    #[test]
    fn detects_sole_lender_all_copies_and_preferred_lender_busy_conflicts() {
        let status = make_family(
            42,
            &[7, 8, 9, 10],
            vec![
                SharedApp { app_id: 200, owners: vec![8], ..Default::default() },
                SharedApp { app_id: 201, owners: vec![8, 9], ..Default::default() },
            ],
            vec![(201, 8)],
        );
        let mut s = logged_in_state(7, status);

        // Sole lender playing their own copy -> AllCopiesInUse.
        // Preferred lender's copy used by member 10 while copy 9 is free -> PreferredLenderBusy.
        s.apply(&Event::FamilyRunningApps {
            steam_id: 7,
            family_id: 42,
            apps: vec![
                FamilyRunningApp {
                    app_id: 200,
                    playing_members: vec![FamilyPlayingMember { member: 8, owner: 8 }],
                },
                FamilyRunningApp {
                    app_id: 201,
                    playing_members: vec![FamilyPlayingMember { member: 10, owner: 8 }],
                },
            ],
        });

        let sole_busy = inspect(&s, 200);
        assert!(sole_busy.is_borrowed());
        assert!(sole_busy.is_busy());
        assert_eq!(sole_busy.copy_counts(), Some((0, 1)));
        assert_eq!(
            sole_busy.conflict(),
            Some(&LenderConflict::AllCopiesInUse {
                lender: Some(8),
                active_players: vec![8],
                total_copies: 1,
            })
        );

        let pref_busy = inspect(&s, 201);
        assert!(pref_busy.is_borrowed());
        assert!(pref_busy.is_busy());
        assert_eq!(pref_busy.copy_counts(), Some((1, 2)));
        assert_eq!(
            pref_busy.conflict(),
            Some(&LenderConflict::PreferredLenderBusy {
                lender: 8,
                active_player: 10,
                free_copies: 1,
                total_copies: 2,
            })
        );

        // If only the non-preferred copy (9) is in use, preferred copy (8) stays available.
        s.apply(&Event::FamilyRunningApps {
            steam_id: 7,
            family_id: 42,
            apps: vec![FamilyRunningApp {
                app_id: 201,
                playing_members: vec![FamilyPlayingMember { member: 9, owner: 9 }],
            }],
        });
        let pref_free = inspect(&s, 201);
        assert!(!pref_free.is_busy());
        assert_eq!(pref_free.availability, Availability::Available { free_copies: 1, total_copies: 2 });

        // Both copies in use escalates to AllCopiesInUse.
        s.apply(&Event::FamilyRunningApps {
            steam_id: 7,
            family_id: 42,
            apps: vec![FamilyRunningApp {
                app_id: 201,
                playing_members: vec![
                    FamilyPlayingMember { member: 10, owner: 8 },
                    FamilyPlayingMember { member: 9, owner: 9 },
                ],
            }],
        });
        assert_eq!(
            inspect(&s, 201).conflict(),
            Some(&LenderConflict::AllCopiesInUse {
                lender: Some(8),
                active_players: vec![9, 10],
                total_copies: 2,
            })
        );

        // Viewer playing the borrowed game themselves never creates a self-conflict.
        s.apply(&Event::FamilyRunningApps {
            steam_id: 7,
            family_id: 42,
            apps: vec![FamilyRunningApp {
                app_id: 200,
                playing_members: vec![FamilyPlayingMember { member: 7, owner: 8 }],
            }],
        });
        assert!(!inspect(&s, 200).is_busy());
        assert_eq!(inspect(&s, 200).copy_counts(), Some((1, 1)));
    }

    #[test]
    fn w10_persona_is_not_a_running_snapshot() {
        let status = make_family(
            42,
            &[7, 8],
            vec![SharedApp { app_id: 300, owners: vec![8], ..Default::default() }],
            vec![],
        );
        let mut s = logged_in_state(7, status);
        s.apply(&Event::Personas(vec![Persona {
            steam_id: 8, state: PersonaState::Online, game_app_id: Some(300), ..Default::default()
        }]));
        let via_persona = inspect(&s, 300);
        assert_eq!(via_persona.availability, Availability::Unknown);
        assert_eq!(via_persona.copy_counts(), None);

        // An omitted AppID, including an empty report, is not proof of availability.
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![] });
        assert_eq!(inspect(&s, 300).availability, Availability::Unknown);
        assert_eq!(inspect(&s, 300).copy_counts(), None);
        // An explicit idle row for this AppID supersedes stale persona.
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![
            FamilyRunningApp { app_id: 300, playing_members: vec![] }
        ] });
        assert!(!inspect(&s, 300).is_busy());
        assert_eq!(inspect(&s, 300).copy_counts(), Some((1, 1)));
    }

    #[test]
    fn family_presence_and_an_unrelated_notice_do_not_prove_availability() {
        let status = make_family(42, &[7, 8], vec![
            SharedApp { app_id: 300, owners: vec![8], ..Default::default() },
            SharedApp { app_id: 301, owners: vec![8], ..Default::default() },
        ], vec![]);
        let mut s = logged_in_state(7, status);
        s.apply(&Event::Personas(vec![Persona {
            steam_id: 8, state: PersonaState::Online, game_app_id: Some(300), ..Default::default()
        }]));
        assert_eq!(inspect(&s, 300).availability, Availability::Unknown);
        let report = |rows| Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: rows };
        let free = |app_id| FamilyRunningApp { app_id, playing_members: vec![] };
        s.apply(&report(vec![free(301)]));
        assert_eq!(inspect(&s, 301).copy_counts(), Some((1, 1)));
        assert_eq!(inspect(&s, 300).availability, Availability::Unknown);
        s.apply(&report(vec![FamilyRunningApp { app_id: 300,
            playing_members: vec![FamilyPlayingMember { member: 8, owner: 8 }] }]));
        assert!(inspect(&s, 300).is_busy());
        s.apply(&report(vec![]));
        assert!(inspect(&s, 300).is_busy());
        assert_eq!(inspect(&s, 301).copy_counts(), Some((1, 1)));
        s.apply(&report(vec![free(300)]));
        assert_eq!(inspect(&s, 300).copy_counts(), Some((1, 1)));
        assert_eq!(inspect(&s, 301).copy_counts(), Some((1, 1)));
    }

    #[test]
    fn account_scoped_isolation_fails_closed_across_switch_offline_demo_and_mismatch() {
        let status = make_family(
            42,
            &[7, 8],
            vec![SharedApp { app_id: 400, owners: vec![8], ..Default::default() }],
            vec![],
        );
        let mut s = logged_in_state(7, status.clone());
        s.apply(&Event::FamilyRunningApps {
            steam_id: 7,
            family_id: 42,
            apps: vec![FamilyRunningApp {
                app_id: 400,
                playing_members: vec![FamilyPlayingMember { member: 8, owner: 8 }],
            }],
        });
        let fp_busy = state_fingerprint(&s);
        let mut cached = ScopedValue::new(&s, "notice-for-7");
        assert_eq!(cached.as_ref().map(ScopedValue::scope), Some(AccountScope { steam_id: 7, family_id: Some(42) }));
        assert!(cached.as_ref().unwrap().scope().matches_viewer(&s));
        assert_eq!(ScopedValue::retain_current(&mut cached, &s), Some(&"notice-for-7"));
        let owned_copy = ScopedValue::new(&s, 123u32).unwrap();
        assert_eq!(owned_copy.into_if_current(&s), Some(123));

        // Explicit apparent idle reports from the wrong viewer/family cannot clear occupancy.
        let wrong_idle = |steam_id, family_id| Event::FamilyRunningApps {
            steam_id, family_id, apps: vec![FamilyRunningApp { app_id: 400, playing_members: vec![] }],
        };
        s.apply(&wrong_idle(99, 42));
        s.apply(&wrong_idle(7, 999));
        assert!(inspect(&s, 400).is_busy());

        // Going offline clears live running snapshot and fails closed.
        s.apply(&Event::Link(Link::Offline));
        assert!(s.family_running.is_none());
        assert!(!inspect(&s, 400).is_borrowed());
        assert_eq!(inspect(&s, 400).availability, Availability::Offline);
        assert_ne!(state_fingerprint(&s), fp_busy);
        assert_eq!(ScopedValue::retain_current(&mut cached, &s), None);
        assert!(cached.is_none());

        // Re-binding and switching to another account clears previous family and invalidates scope.
        s.apply(&Event::Link(Link::Online));
        connect(&mut s, 7);
        let mut cached = ScopedValue::new(&s, "rebound");
        assert_eq!(cached.as_ref().and_then(|c| c.get(&s)), Some(&"rebound"));
        s.apply(&Event::LoggedIn { steam_id: 9, account: "carol".into() });
        assert!(s.family.is_none());
        assert!(s.family_running.is_none());
        assert_eq!(ScopedValue::retain_current(&mut cached, &s), None);
        // Late event for old account 7 is dropped.
        s.apply(&Event::Family { steam_id: 7, result: Ok(status.clone()) });
        s.apply(&Event::FamilyRunningApps {
            steam_id: 7,
            family_id: 42,
            apps: vec![FamilyRunningApp {
                app_id: 400,
                playing_members: vec![FamilyPlayingMember { member: 8, owner: 8 }],
            }],
        });
        assert_eq!(inspect(&s, 400).ownership, Ownership::Unknown);
        assert!(!inspect(&s, 400).is_busy());

        // Demo account never exposes family data or scope.
        s.apply(&Event::LoggedIn { steam_id: 7, account: "demo".into() });
        assert!(AccountScope::current(&s).is_none());
        assert!(ScopedValue::new(&s, 1u8).is_none());
        assert_eq!(inspect(&s, 400).ownership, Ownership::Unknown);
    }

    #[test]
    fn running_report_without_verified_family_never_seeds_the_next_revision() {
        let mut s = State::default();
        s.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        connect(&mut s, 7);
        let running = |family_id| Event::FamilyRunningApps {
            steam_id: 7, family_id, apps: vec![FamilyRunningApp { app_id: 500,
                playing_members: vec![FamilyPlayingMember { member: 8, owner: 8 }] }],
        };
        s.apply(&running(55));
        assert!(s.family_running.is_none());
        let status = make_family(55, &[7, 8],
            vec![SharedApp { app_id: 500, owners: vec![8], ..Default::default() }], vec![]);
        s.apply(&Event::Family { steam_id: 7, result: Ok(status) });
        assert_eq!(inspect(&s, 500).availability, Availability::Unknown);
        s.apply(&running(54));
        assert_eq!(inspect(&s, 500).availability, Availability::Unknown);
        s.apply(&running(55));
        assert!(inspect(&s, 500).is_busy());
    }

    #[test]
    fn w16_catalogue_before_credential_never_authorizes_occupancy() {
        let group = make_family(42, &[7, 8],
            vec![SharedApp { app_id: 77, owners: vec![8], ..Default::default() }], vec![]);
        let login = Event::LoggedIn { steam_id: 7, account: "fixture".into() };
        let catalogue = Event::Family { steam_id: 7, result: Ok(group) };
        let report = |apps| Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps };
        let idle = report(vec![FamilyRunningApp { app_id: 77, playing_members: vec![] }]);
        let occupied = report(vec![FamilyRunningApp { app_id: 77,
            playing_members: vec![FamilyPlayingMember { member: 8, owner: 8 }] }]);
        let mut s = State::default();
        s.apply(&login);
        s.apply(&catalogue);
        let before = state_fingerprint(&s);
        assert_eq!(inspect(&s, 77).source, CopySource::Sole(8));
        assert!(ScopedValue::new(&s, "no connection").is_none());
        s.apply(&occupied);
        s.apply(&idle);
        assert!(s.family_running.is_none());
        assert_eq!(inspect(&s, 77).availability, Availability::Unknown);
        assert_eq!(before, state_fingerprint(&s));

        connect(&mut s, 7);
        assert_ne!(before, state_fingerprint(&s));
        s.apply(&report(vec![]));
        assert_eq!(inspect(&s, 77).availability, Availability::Unknown);
        s.apply(&idle);
        assert_eq!(inspect(&s, 77).copy_counts(), Some((1, 1)));
        s.apply(&occupied);
        let old_report = s.family_running.clone();
        let busy_fingerprint = state_fingerprint(&s);
        assert!(inspect(&s, 77).is_busy());

        // Same-account relogin and reconnect can retain the exact same IDs,
        // but neither a replayed snapshot nor an empty batch proves occupancy.
        s.apply(&login);
        s.apply(&catalogue);
        connect(&mut s, 7);
        s.family_running = old_report.clone();
        assert_eq!(inspect(&s, 77).source, CopySource::Sole(8));
        assert_eq!(inspect(&s, 77).availability, Availability::Unknown);
        assert_ne!(busy_fingerprint, state_fingerprint(&s));
        s.apply(&idle);
        assert_eq!(inspect(&s, 77).copy_counts(), Some((1, 1)));
        s.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 1 }));
        assert_eq!(inspect(&s, 77).availability, Availability::Offline);
        s.apply(&Event::Link(Link::Online));
        s.apply(&catalogue);
        connect(&mut s, 7);
        s.family_running = old_report;
        s.apply(&report(vec![]));
        assert_eq!(inspect(&s, 77).availability, Availability::Unknown);
        s.apply(&occupied);
        assert!(inspect(&s, 77).is_busy());
    }

    #[test]
    fn rejects_malformed_running_rows_without_erasing_another_apps_report() {
        let status = make_family(42, &[7, 8, 9], vec![
            SharedApp { app_id: 600, owners: vec![8], ..Default::default() },
            SharedApp { app_id: 601, owners: vec![9], ..Default::default() },
        ], vec![]);
        let mut s = logged_in_state(7, status);
        let report = |rows| Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: rows };
        let idle = |app_id| FamilyRunningApp { app_id, playing_members: vec![] };
        s.apply(&report(vec![idle(600), idle(601)]));
        s.apply(&report(vec![FamilyRunningApp { app_id: 600, playing_members: vec![
            FamilyPlayingMember { member: 999, owner: 8 },
        ] }]));
        assert_eq!(inspect(&s, 600).availability, Availability::Unknown);
        assert_eq!(inspect(&s, 601).copy_counts(), Some((1, 1)));
        s.apply(&report(vec![idle(600)]));
        assert_eq!(inspect(&s, 600).copy_counts(), Some((1, 1)));
        s.apply(&report(vec![FamilyRunningApp { app_id:600, playing_members: vec![
            FamilyPlayingMember { member:0, owner:8 }] }]));
        assert_eq!(inspect(&s, 600).availability, Availability::Unknown);
        assert_eq!(inspect(&s, 601).copy_counts(), Some((1, 1)));
        s.apply(&report(vec![idle(600), idle(600)]));
        assert_eq!(inspect(&s, 600).availability, Availability::Unknown);

        // Retain the W10 malformed-member, owner and conflicting duplicate
        // cases; none can manufacture a free or a busy receipt for app 600.
        for malformed in [
            vec![FamilyPlayingMember { member: 9, owner: 999 }],
            vec![FamilyPlayingMember { member: 9, owner: 0 },
                FamilyPlayingMember { member: 9, owner: 9 }],
            vec![FamilyPlayingMember { member: 999, owner: 8 },
                FamilyPlayingMember { member: 9, owner: 999 },
                FamilyPlayingMember { member: 9, owner: 0 },
                FamilyPlayingMember { member: 9, owner: 9 }],
        ] {
            s.apply(&report(vec![idle(600)]));
            assert_eq!(inspect(&s, 600).copy_counts(), Some((1, 1)));
            s.apply(&report(vec![FamilyRunningApp { app_id: 600, playing_members: malformed }]));
            let st = inspect(&s, 600);
            assert!(!st.is_busy());
            assert_eq!(st.availability, Availability::Unknown);
            assert_eq!(st.copy_counts(), None);
            assert_eq!(inspect(&s, 601).copy_counts(), Some((1, 1)));
        }
        // A duplicate member row, even with an identical owner, must not
        // manufacture free or occupied-copy evidence. A fresh exact report
        // containing one member restores the genuine occupied copy only.
        s.apply(&report(vec![FamilyRunningApp { app_id: 600, playing_members: vec![
            FamilyPlayingMember { member: 9, owner: 8 },
            FamilyPlayingMember { member: 9, owner: 8 },
        ] }]));
        assert_eq!(inspect(&s, 600).availability, Availability::Unknown);
        assert_eq!(inspect(&s, 600).copy_counts(), None);
        assert_eq!(inspect(&s, 601).copy_counts(), Some((1, 1)));
        s.apply(&report(vec![FamilyRunningApp { app_id: 600, playing_members: vec![
            FamilyPlayingMember { member: 9, owner: 8 },
        ] }]));
        assert_eq!(inspect(&s, 600).copy_counts(), Some((0, 1)));
        assert_eq!(inspect(&s, 601).copy_counts(), Some((1, 1)));
    }

    #[test]
    fn multi_copy_group_with_two_of_three_busy_keeps_one_copy_free() {
        let status = make_family(
            42,
            &[7, 8, 9, 10],
            vec![SharedApp { app_id: 700, owners: vec![8, 9, 10], ..Default::default() }],
            vec![],
        );
        let mut s = logged_in_state(7, status);

        // The catalogue proves there are copies, not that they are free.
        assert_eq!(inspect(&s, 700).copy_counts(), None);
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![] });
        assert_eq!(inspect(&s, 700).copy_counts(), None);
        // Only the explicit AppID-specific idle row establishes all three free.
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![
            FamilyRunningApp { app_id: 700, playing_members: vec![] }
        ] });
        assert_eq!(inspect(&s, 700).copy_counts(), Some((3, 3)));

        // Two of the three copies are occupied by other family members.
        s.apply(&Event::FamilyRunningApps {
            steam_id: 7,
            family_id: 42,
            apps: vec![FamilyRunningApp {
                app_id: 700,
                playing_members: vec![
                    FamilyPlayingMember { member: 8, owner: 8 },
                    FamilyPlayingMember { member: 9, owner: 9 },
                ],
            }],
        });

        let st = inspect(&s, 700);
        assert!(st.is_borrowed());
        assert!(!st.is_busy());
        assert_eq!(st.conflict(), None);
        assert_eq!(st.copy_counts(), Some((1, 3)));
        assert_eq!(st.availability, Availability::Available { free_copies: 1, total_copies: 3 });
        assert_eq!(
            st.ownership,
            Ownership::Borrowed { lender: None, owners: vec![8, 9, 10], preferred_selected: false }
        );
    }

    #[test]
    fn w37_exact_copy_occupancy_revokes_before_a_matching_row_can_return() {
        let app = 700;
        let shared = SharedApp { app_id: app, owners: vec![10, 8, 9], ..Default::default() };
        let family = |id| make_family(id, &[7, 8, 9, 10], vec![shared.clone()], vec![]);
        let mut state = logged_in_state(7, family(42));
        let report = |steam_id, family_id, playing_members| Event::FamilyRunningApps {
            steam_id, family_id, apps: vec![FamilyRunningApp { app_id: app, playing_members }],
        };
        let one_free = vec![
            FamilyPlayingMember { member: 8, owner: 8 },
            FamilyPlayingMember { member: 9, owner: 9 },
        ];
        state.apply(&report(7, 99, one_free.clone()));
        state.apply(&report(8, 42, one_free.clone()));
        assert!(copy_occupancy(&state, app).is_none());
        state.apply(&report(7, 42, one_free.clone()));
        let first = copy_occupancy(&state, app).unwrap();
        assert!(first.matches_owners(&[8, 9, 10]));
        assert_eq!(first.in_use_by_others(), 2);
        assert_eq!(first.copy_use(8), CopyUse::InUse);
        assert_eq!(first.copy_use(10), CopyUse::NotInUseByOther);
        assert_eq!(first.copy_use(11), CopyUse::Unknown);
        assert!(inspect(&state, app).conflict().is_none());
        let first_fingerprint = state_fingerprint(&state);
        state.apply(&report(7, 42, one_free.clone()));
        assert_eq!(copy_occupancy(&state, app).as_ref(), Some(&first));
        assert_eq!(state_fingerprint(&state), first_fingerprint);

        let mut all_busy = one_free.clone();
        all_busy.push(FamilyPlayingMember { member: 10, owner: 0 });
        state.apply(&report(7, 42, all_busy));
        assert_eq!(copy_occupancy(&state, app).unwrap().copy_use(10), CopyUse::InUse);
        assert!(matches!(inspect(&state, app).conflict(),
            Some(LenderConflict::AllCopiesInUse { total_copies: 3, .. })));

        state.apply(&report(7, 42, vec![
            FamilyPlayingMember { member: 8, owner: 8 },
            FamilyPlayingMember { member: 9, owner: 0 },
        ]));
        let ambiguous = copy_occupancy(&state, app).unwrap();
        assert_eq!(ambiguous.copy_use(8), CopyUse::InUse);
        assert_eq!(ambiguous.copy_use(10), CopyUse::Unknown);
        state.apply(&report(7, 42, vec![
            FamilyPlayingMember { member: 8, owner: 8 },
            FamilyPlayingMember { member: 9, owner: 8 },
        ]));
        assert!(copy_occupancy(&state, app).is_none());
        assert!(inspect(&state, app).conflict().is_none());
        state.apply(&report(7, 42, one_free.clone()));
        assert_ne!(copy_occupancy(&state, app).as_ref(), Some(&first));
        assert_ne!(state_fingerprint(&state), first_fingerprint);

        state.apply(&Event::Family { steam_id: 7, result: Ok(family(43)) });
        state.apply(&report(7, 42, one_free.clone()));
        assert!(copy_occupancy(&state, app).is_none());
        state.apply(&report(7, 43, one_free));
        assert!(copy_occupancy(&state, app).is_some());
        apply_scoped_event(&mut state, &Event::Link(Link::Offline));
        assert!(copy_occupancy(&state, app).is_none());
        apply_scoped_event(&mut state, &Event::LoggedOut { reason: String::new() });
        assert!(copy_occupancy(&state, app).is_none());
    }

    #[test]
    fn lender_persona_transitions_offline_online_playing_stopped_without_stale_conflict() {
        let status = make_family(
            42,
            &[7, 8],
            vec![SharedApp { app_id: 800, owners: vec![8], ..Default::default() }],
            vec![],
        );
        let mut s = logged_in_state(7, status);
        let persona = |state: PersonaState, game_app_id: Option<AppId>| {
            Event::Personas(vec![Persona {
                steam_id: 8,
                name: "Bob".into(),
                state,
                game_app_id,
                ..Default::default()
            }])
        };

        for (presence, app) in [(PersonaState::Offline, None), (PersonaState::Online, None),
             (PersonaState::Online, Some(800)), (PersonaState::Online, None)] {
            s.apply(&persona(presence, app));
            assert_eq!(inspect(&s, 800).availability, Availability::Unknown);
        }
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![] });
        assert_eq!(inspect(&s, 800).availability, Availability::Unknown);
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![
            FamilyRunningApp { app_id: 800, playing_members: vec![] }
        ] });
        assert_eq!(inspect(&s, 800).copy_counts(), Some((1, 1)));
        s.apply(&Event::Link(Link::Offline));
        assert_eq!(inspect(&s, 800).copy_counts(), None);
    }

    #[test]
    fn w10_family_revision_revokes_snapshot_and_cannot_resurrect_loan() {
        let f = make_family(42, &[7, 8], vec![SharedApp { app_id: 900, owners: vec![8], ..Default::default() }], vec![]);
        let mut s = logged_in_state(7, f.clone());
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![] });
        assert_eq!(inspect(&s, 900).availability, Availability::Unknown);
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![
            FamilyRunningApp { app_id: 900, playing_members: vec![] }
        ] });
        let receipt = ScopedValue::new(&s, "available-for-7").unwrap();
        assert_eq!(inspect(&s, 900).copy_counts(), Some((1, 1)));
        s.apply(&Event::FamilyAction(Ok(model::FamilyActionDone::Left)));
        assert_eq!(receipt.get(&s), None);
        assert_eq!(inspect(&s, 900).availability, Availability::NoFamily);
        s.apply(&Event::Family { steam_id: 7, result: Ok(f.clone()) }); // stale positive reply
        assert!(verified_family(&s).is_none());
        assert!(!inspect(&s, 900).is_borrowed());
        // A new connection plus fresh family/running reports can restore access.
        s.apply(&Event::Link(Link::Offline));
        s.apply(&Event::Link(Link::Online));
        connect(&mut s, 7);
        s.apply(&Event::Family { steam_id: 7, result: Ok(f) });
        assert_eq!(inspect(&s, 900).availability, Availability::Unknown);
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![] });
        assert_eq!(inspect(&s, 900).availability, Availability::Unknown);
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![
            FamilyRunningApp { app_id: 900, playing_members: vec![] }
        ] });
        assert_eq!(inspect(&s, 900).copy_counts(), Some((1, 1)));
    }

    #[test]
    fn revoke_owner_or_session_revision_drops_copy_evidence_before_next_view() {
        let make = |owner| make_family(42, &[7, 8, 9], vec![
            SharedApp { app_id: 800, owners: vec![owner], ..Default::default() },
            SharedApp { app_id: 802, owners: vec![8], ..Default::default() },
        ], vec![]);
        let mut s = logged_in_state(7, make(8));
        let idle = Event::FamilyRunningApps { steam_id: 7, family_id: 42,
            apps: vec![
                FamilyRunningApp { app_id: 800, playing_members: vec![] },
                FamilyRunningApp { app_id: 802, playing_members: vec![] },
            ] };
        s.apply(&idle);
        assert_eq!(inspect(&s, 800).copy_counts(), Some((1, 1)));
        let prior = ScopedValue::new(&s, "prior").unwrap();
        s.apply(&Event::Family { steam_id: 7, result: Ok(make(9)) });
        assert_eq!(copy_source(&s, 800), CopySource::Sole(9));
        assert_eq!(inspect(&s, 800).availability, Availability::Unknown);
        assert_eq!(inspect(&s, 802).copy_counts(), Some((1, 1)));
        assert_eq!(prior.get(&s), None);
        s.apply(&idle);
        assert_eq!(inspect(&s, 800).copy_counts(), Some((1, 1)));
        s.apply(&Event::LoggedIn { steam_id: 7, account: "same-owner, new session".into() });
        s.apply(&Event::Family { steam_id: 7, result: Ok(make(9)) });
        assert_eq!(inspect(&s, 800).availability, Availability::Unknown);
    }

    #[test]
    fn w45_copy_display_expires_by_either_clock_without_releasing_launch_evidence() {
        let app = 810;
        let mut state = logged_in_state(7, make_family(42, &[7, 8, 9, 10, 11],
            vec![SharedApp { app_id: app, owners: vec![8, 9, 10], ..Default::default() }],
            vec![(app, 8)]));
        let report = FamilyRunningApp { app_id: app, playing_members: vec![
            FamilyPlayingMember { member: 11, owner: 8 },
        ] };
        let start = RunningReportStamp::now();
        let advance = |at: RunningReportStamp, d: Duration| RunningReportStamp {
            monotonic: at.monotonic + d, wall: at.wall + d,
        };
        apply_running_report_at(&mut state, 7, 42, std::slice::from_ref(&report), start);
        let (first, left) = copy_occupancy_at(&state, app, start).unwrap();
        assert_eq!(left, COPY_DISPLAY_AGE);
        assert_eq!(first.reported_holder(8), Some(11));
        assert_eq!(first.reported_holder(9), None);
        assert_eq!(first.copy_use(9), CopyUse::NotInUseByOther);

        let midway = advance(start, Duration::from_secs(60));
        apply_running_report_at(&mut state, 7, 42, std::slice::from_ref(&report), midway);
        assert_eq!(copy_occupancy_at(&state, app, midway), Some((first.clone(), COPY_DISPLAY_AGE)));
        let expired = advance(midway, COPY_DISPLAY_AGE);
        assert!(copy_occupancy_at(&state, app, expired).is_none());
        assert!(copy_occupancy_at(&state, app, RunningReportStamp { monotonic: midway.monotonic, ..expired }).is_none());
        assert!(copy_occupancy_at(&state, app, RunningReportStamp { wall: midway.wall, ..expired }).is_none());
        assert!(copy_occupancy_at(&state, app, start).is_none(), "clock rewind is not fresh evidence");
        // The negative gate remains, but the expired report cannot name a current holder.
        assert_eq!(known_family_play_block_at(&state, app, expired), Some("Game is unavailable"));

        // An omitted or cross-viewer reply cannot refresh this exact app.
        apply_running_report_at(&mut state, 7, 42, &[], expired);
        apply_running_report_at(&mut state, 8, 42, std::slice::from_ref(&report), expired);
        assert!(copy_occupancy_at(&state, app, expired).is_none());

        // Same values after an expiry start a different display witness, so a
        // hidden review cannot become current without painting the new report.
        apply_running_report_at(&mut state, 7, 42, &[report], expired);
        assert_ne!(copy_occupancy_at(&state, app, expired).unwrap().0, first);
    }

    #[test]
    fn w45_same_member_rejoin_retires_the_old_report_even_with_identical_owners() {
        let app = 811;
        let mut status = make_family(42, &[7, 8, 9], vec![
            SharedApp { app_id: app, owners: vec![8, 9], ..Default::default() },
        ], vec![(app, 8)]);
        let mut state = logged_in_state(7, status.clone());
        let report = FamilyRunningApp { app_id: app, playing_members: vec![
            FamilyPlayingMember { member: 9, owner: 8 },
        ] };
        let now = RunningReportStamp::now();
        apply_running_report_at(&mut state, 7, 42, std::slice::from_ref(&report), now);
        assert_eq!(known_family_play_block(&state, app), Some("Preferred copy in use"));
        let old = copy_occupancy_at(&state, app, now).unwrap().0;
        let prior = ScopedValue::new(&state, "prior").unwrap();

        // Same family, member IDs, roles, and copy owners. A changed join date
        // still retires the old occupancy and the corresponding scope witness.
        status.family.as_mut().unwrap().members[2].joined = 10;
        state.apply(&Event::Family { steam_id: 7, result: Ok(status) });
        assert!(prior.get(&state).is_none());
        assert!(copy_occupancy_at(&state, app, now).is_none());
        assert_eq!(inspect(&state, app).availability, Availability::Unknown);
        assert_eq!(known_family_play_block(&state, app), Some("Game is unavailable"));
        apply_running_report_at(&mut state, 7, 42, &[report], now);
        assert_ne!(copy_occupancy_at(&state, app, now).unwrap().0, old);
    }

    #[test]
    fn explicit_membership_end_hides_index_immediately() {
        let mut s = logged_in_state(7, make_family(42, &[7, 8], vec![
            SharedApp { app_id: 801, owners: vec![8], ..Default::default() },
        ], vec![]));
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![
            FamilyRunningApp { app_id: 801, playing_members: vec![] }
        ] });
        let prior = ScopedValue::new(&s, "prior").unwrap();
        s.apply(&Event::FamilyAction(Ok(model::FamilyActionDone::Left)));
        assert_eq!(copy_source(&s, 801), CopySource::NoFamily);
        assert!(prior.get(&s).is_none());
    }

    #[test]
    fn account_switch_between_family_members_invalidates_scoped_value_and_running_snapshot() {
        let status = make_family(
            42,
            &[7, 8, 9],
            vec![SharedApp { app_id: 900, owners: vec![9], ..Default::default() }],
            vec![],
        );
        let mut s = logged_in_state(7, status.clone());
        let running = FamilyRunningApp {
            app_id: 900,
            playing_members: vec![FamilyPlayingMember { member: 9, owner: 9 }],
        };
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![running.clone()] });
        assert!(inspect(&s, 900).is_busy());
        assert!(s.family_running.is_some());

        // Cache a notice and a running snapshot bound to account 7 / family 42.
        let mut notice_slot = Some(ScopedValue::new(&s, "notice-for-7").unwrap());
        let cached_running = ScopedValue::new(&s, s.family_running.clone().unwrap()).unwrap();
        assert_eq!(notice_slot.as_ref().unwrap().scope(), AccountScope { steam_id: 7, family_id: Some(42) });

        // Switch to family member 8: cached scope and running snapshot invalidate immediately.
        s.apply(&Event::LoggedIn { steam_id: 8, account: "bob".into() });
        assert!(s.family.is_none());
        assert!(s.family_running.is_none());
        assert!(ScopedValue::retain_current(&mut notice_slot, &s).is_none());
        assert!(notice_slot.is_none());
        assert!(cached_running.get(&s).is_none());
        assert!(cached_running.into_if_current(&s).is_none());

        // Late family/running events for the old account are dropped.
        s.apply(&Event::Family { steam_id: 7, result: Ok(status.clone()) });
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![running.clone()] });
        assert!(s.family.is_none());
        assert!(s.family_running.is_none());
        assert_eq!(inspect(&s, 900).ownership, Ownership::Unknown);

        // Member 8 loads the shared family and receives its own running snapshot.
        connect(&mut s, 8);
        s.apply(&Event::Family { steam_id: 8, result: Ok(status) });
        s.apply(&Event::FamilyRunningApps { steam_id: 8, family_id: 42, apps: vec![running] });
        assert!(s.family_running.is_some());
        assert_eq!(
            inspect(&s, 900).conflict(),
            Some(&LenderConflict::AllCopiesInUse {
                lender: Some(9),
                active_players: vec![9],
                total_copies: 1,
            })
        );
    }

    #[test]
    fn w52_m27v_multicopy_borrow_release_own_copy_and_temp_invisible_boundaries() {
        let borrowed_app = 910;
        let owned_app = 911;
        let status = make_family(
            42,
            &[7, 8, 9, 10, 11],
            vec![
                SharedApp { app_id: borrowed_app, owners: vec![8, 9, 10], ..Default::default() },
                SharedApp { app_id: owned_app, owners: vec![7, 8, 9], ..Default::default() },
            ],
            vec![(borrowed_app, 8)],
        );
        let mut s = logged_in_state(7, status);
        let report = |family_id, app_id, playing_members| Event::FamilyRunningApps {
            steam_id: 7, family_id, apps: vec![FamilyRunningApp { app_id, playing_members }],
        };

        // Borrowed 3-copy pool: preferred 8 busy -> all 3 busy -> persona offline/other family ignored -> 9 released -> all released.
        let b8 = FamilyPlayingMember { member: 11, owner: 8 };
        let b9 = FamilyPlayingMember { member: 9, owner: 9 };
        let b10 = FamilyPlayingMember { member: 10, owner: 10 };
        s.apply(&report(42, borrowed_app, vec![b8]));
        assert!(matches!(inspect(&s, borrowed_app).conflict(),
            Some(LenderConflict::PreferredLenderBusy { lender: 8, free_copies: 2, total_copies: 3, .. })));
        assert_eq!(copy_occupancy(&s, borrowed_app).unwrap().copy_use(9), CopyUse::NotInUseByOther);

        s.apply(&report(42, borrowed_app, vec![b8, b9, b10]));
        assert!(matches!(inspect(&s, borrowed_app).conflict(),
            Some(LenderConflict::AllCopiesInUse { total_copies: 3, .. })));
        assert_eq!(known_family_play_block(&s, borrowed_app), Some("All family copies in use"));

        s.apply(&Event::Personas(vec![Persona {
            steam_id: 9, state: PersonaState::Invisible, ..Default::default()
        }]));
        s.apply(&report(99, borrowed_app, vec![]));
        assert_eq!(known_family_play_block(&s, borrowed_app), Some("All family copies in use"));

        s.apply(&report(42, borrowed_app, vec![b8, b10]));
        assert!(matches!(inspect(&s, borrowed_app).conflict(),
            Some(LenderConflict::PreferredLenderBusy { lender: 8, free_copies: 1, total_copies: 3, .. })));
        assert_eq!(copy_occupancy(&s, borrowed_app).unwrap().copy_use(9), CopyUse::NotInUseByOther);

        s.apply(&report(42, borrowed_app, vec![]));
        assert_eq!(inspect(&s, borrowed_app).availability, Availability::Available { free_copies: 3, total_copies: 3 });
        assert_eq!(known_family_play_block(&s, borrowed_app), None);

        // Contradictory/temp-invisible report retires occupancy to Unknown (never idle).
        s.apply(&report(42, borrowed_app, vec![b8, b8]));
        assert_eq!(inspect(&s, borrowed_app).availability, Availability::Unknown);
        assert!(copy_occupancy(&s, borrowed_app).is_none());
        assert_eq!(known_family_play_block(&s, borrowed_app), Some("Game is unavailable"));

        // Owned multi-copy pool: own copy 7 free while 8 & 9 busy -> available; own copy 7 busy -> conflict;
        // ambiguous owner=0 -> Unknown (never idle); released -> available.
        s.apply(&report(42, owned_app, vec![b8, b9]));
        assert_eq!(inspect(&s, owned_app).availability, Availability::Available { free_copies: 1, total_copies: 3 });
        assert_eq!(known_family_play_block(&s, owned_app), None);

        s.apply(&report(42, owned_app, vec![FamilyPlayingMember { member: 11, owner: 7 }]));
        assert!(matches!(inspect(&s, owned_app).conflict(),
            Some(LenderConflict::PreferredLenderBusy { lender: 7, active_player: 11, free_copies: 2, total_copies: 3 })));
        assert_eq!(known_family_play_block(&s, owned_app), Some("Your copy is in use"));

        s.apply(&report(42, owned_app, vec![FamilyPlayingMember { member: 11, owner: 0 }]));
        assert_eq!(inspect(&s, owned_app).availability, Availability::Unknown);
        assert_eq!(known_family_play_block(&s, owned_app), Some("Game is unavailable"));

        s.apply(&report(42, owned_app, vec![b8]));
        assert_eq!(inspect(&s, owned_app).availability, Availability::Available { free_copies: 2, total_copies: 3 });
        assert_eq!(known_family_play_block(&s, owned_app), None);
    }

    #[test]
    fn w53_m28y_occupied_holder_multicopy_counts_app_switch_and_offline_boundaries() {
        let app_a = 920;
        let app_b = 921;
        let status = make_family(
            43,
            &[7, 8, 9, 10, 11],
            vec![
                SharedApp { app_id: app_a, owners: vec![8, 9, 10], ..Default::default() },
                SharedApp { app_id: app_b, owners: vec![8, 9], ..Default::default() },
            ],
            vec![(app_a, 8)],
        );
        let mut s = logged_in_state(7, status);
        s.launch_epoch = 17;
        s.link = Link::Online;
        let report = |app_id, playing_members| Event::FamilyRunningApps {
            steam_id: 7, family_id: 43, apps: vec![FamilyRunningApp { app_id, playing_members }],
        };

        // App A has 3 copies, preferred 8 occupied by member 11, copy 9 occupied by member 10 -> 1 of 3 free.
        s.apply(&report(app_a, vec![
            FamilyPlayingMember { member: 11, owner: 8 },
            FamilyPlayingMember { member: 10, owner: 9 },
        ]));
        let st_a = inspect(&s, app_a);
        assert_eq!(st_a.copy_counts(), Some((1, 3)));
        assert!(matches!(st_a.conflict(), Some(LenderConflict::PreferredLenderBusy {
            lender: 8, active_player: 11, free_copies: 1, total_copies: 3
        })));
        let occ_a = copy_occupancy(&s, app_a).unwrap();
        assert_eq!(occ_a.reported_holder(8), Some(11));
        assert_eq!(occ_a.reported_holder(9), Some(10));
        assert_eq!(occ_a.reported_holder(10), None);
        assert_eq!(occ_a.copy_use(10), CopyUse::NotInUseByOther);

        // Switching to App B never inherits App A's occupied state or recheck offer.
        assert_eq!(inspect(&s, app_b).availability, Availability::Unknown);
        assert!(copy_occupancy(&s, app_b).is_none());
        let offer_a = FamilyRecheckOffer::current(&s, app_a).expect("borrowed busy offer for app A");
        assert!(FamilyRecheckOffer::current(&s, app_b).is_none());
        s.apply(&report(app_b, vec![]));
        assert_eq!(inspect(&s, app_b).copy_counts(), Some((2, 2)));
        assert_eq!(inspect(&s, app_a).copy_counts(), Some((1, 3)));
        assert!(offer_a.matches(&s));

        // Offline transition redacts live occupancy and counts while keeping licensing strict.
        s.apply(&Event::Link(Link::Offline));
        assert_eq!(inspect(&s, app_a).availability, Availability::Offline);
        assert_eq!(inspect(&s, app_a).copy_counts(), None);
        assert!(copy_occupancy(&s, app_a).is_none());
        assert!(!offer_a.matches(&s));
    }


    #[test]
    fn w53_m43h_busy_recheck_cannot_cross_a_holder_rejoin() {
        let (me, group, app) = (7, 42, 947);
        let mut catalogue = make_family(group, &[me, 8, 9, 10], vec![
            SharedApp { app_id: app, owners: vec![8, 9], ..Default::default() },
        ], vec![(app, 8)]);
        let mut ui = logged_in_state(me, catalogue.clone());
        ui.launch_epoch = 31;
        let actor = FamilyLaunchSnapshot::connected(me, 31);
        let publish = |ui: &mut State, event: Event| {
            ui.apply(&event);
            actor.observe(&event);
        };
        let library = |status| Event::Family { steam_id: me, result: Ok(status) };
        let running = |players| Event::FamilyRunningApps { steam_id: me, family_id: group,
            apps: vec![FamilyRunningApp { app_id: app, playing_members: players }] };
        let busy = || running(vec![FamilyPlayingMember { member: 10, owner: 8 }]);
        publish(&mut ui, library(catalogue.clone()));
        publish(&mut ui, busy());
        let old = FamilyRecheckOffer::current(&ui, app).unwrap();
        let (pending, _keep_popup_alive, _) = FamilyRecheckRequest::new(old.clone());
        assert!(actor.authorizes_recheck(&pending));

        // Reordering an equivalent catalogue or the old holder going offline
        // does not release copy 8. Copy 9 is free, not a substitute.
        catalogue.family.as_mut().unwrap().members.reverse();
        publish(&mut ui, library(catalogue.clone()));
        publish(&mut ui, Event::Personas(vec![Persona { steam_id: 10,
            state: PersonaState::Offline, ..Default::default() }]));
        assert!(old.matches(&ui) && actor.authorizes_recheck(&pending));
        assert_eq!(copy_occupancy(&ui, app).unwrap().reported_holder(8), Some(10));
        assert_eq!(inspect(&ui, app).copy_counts(), Some((1, 2)));
        assert_eq!(actor.worker_block_reason(me, 31, app), Some("Preferred copy in use"));

        // The hidden popup still owns its lease. The same player ID re-joins,
        // then an identical report arrives before the popup paints again.
        let holder = catalogue.family.as_mut().unwrap().members.iter_mut()
            .find(|member| member.steam_id == 10).unwrap();
        holder.joined += 1;
        publish(&mut ui, library(catalogue));
        assert!(copy_occupancy(&ui, app).is_none());
        assert_eq!(inspect(&ui, app).availability, Availability::Unknown);
        publish(&mut ui, busy());
        assert!(!old.matches(&ui));
        assert!(!actor.authorizes_recheck(&pending), "old holder incarnation must not own the new read");
        let fresh = FamilyRecheckOffer::current(&ui, app).unwrap();
        let (new_read, lease, _) = FamilyRecheckRequest::new(fresh);
        assert!(actor.authorizes_recheck(&new_read));
        assert_eq!(actor.worker_block_reason(me, 31, app), Some("Preferred copy in use"));
        drop(lease);
        assert!(!actor.authorizes_recheck(&new_read));

        publish(&mut ui, running(vec![]));
        assert_eq!(copy_occupancy(&ui, app).unwrap().reported_holder(8), None);
        assert_eq!(inspect(&ui, app).copy_counts(), Some((2, 2)));
        assert_eq!(actor.worker_block_reason(me, 31, app), None);
    }

    #[test]
    fn w53_m43h_missing_copy_recheck_cannot_cross_a_viewer_role_change() {
        let (me, app) = (7, 948);
        let mut catalogue = make_family(42, &[me, 8], vec![
            SharedApp { app_id: app, owners: vec![8], ..Default::default() },
        ], vec![]);
        let mut ui = logged_in_state(me, catalogue.clone());
        ui.launch_epoch = 32;
        let actor = FamilyLaunchSnapshot::connected(me, 32);
        let library = |status| Event::Family { steam_id: me, result: Ok(status) };
        actor.observe(&library(catalogue.clone()));
        let old = FamilyRecheckOffer::current_availability(&ui, app).unwrap();
        let (pending, _keep_popup_alive, _) = FamilyRecheckRequest::new(old.clone());
        assert!(actor.authorizes_recheck(&pending));
        catalogue.role = FamilyRole::Child;
        catalogue.family.as_mut().unwrap().members[0].role = FamilyRole::Child;
        let updated = library(catalogue);
        ui.apply(&updated);
        actor.observe(&updated);
        assert!(!old.matches(&ui));
        assert!(!actor.authorizes_recheck(&pending), "missing row is not the old viewer's read");
        let new = FamilyRecheckOffer::current_availability(&ui, app).unwrap();
        let (current, _lease, _) = FamilyRecheckRequest::new(new);
        assert!(actor.authorizes_recheck(&current));
        assert_eq!(inspect(&ui, app).availability, Availability::Unknown);
        assert_eq!(actor.worker_block_reason(me, 32, app), Some("Game is unavailable"));
    }

    #[test]
    fn w53_m29p_availability_observed_again_anonymous_multicopy_and_preferred_fence() {
        let multi_borrowed = 930;
        let own_fenced = 931;
        let sole_borrowed = 932;
        let own_unfenced = 933;
        let status = make_family(
            44,
            &[7, 8, 9],
            vec![
                SharedApp { app_id: multi_borrowed, owners: vec![8, 9], ..Default::default() },
                SharedApp { app_id: own_fenced, owners: vec![7, 8], ..Default::default() },
                SharedApp { app_id: sole_borrowed, owners: vec![8], ..Default::default() },
                SharedApp { app_id: own_unfenced, owners: vec![7, 8], ..Default::default() },
            ],
            vec![],
        );
        let mut ui = logged_in_state(7, status.clone());
        ui.launch_epoch = 19;
        ui.link = Link::Online;
        let actor = FamilyLaunchSnapshot::connected(7, 19);
        actor.observe(&Event::Family { steam_id: 7, result: Ok(status.clone()) });

        // Unreported Availability offer (holders == None) must never falsely report observed_again.
        let missing_offer = FamilyRecheckOffer::current_availability(&ui, multi_borrowed)
            .expect("missing occupancy admits Availability offer");
        assert!(missing_offer.key.holders.is_none());
        assert!(!missing_offer.observed_again(&ui));
        ui.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 44, apps: vec![] });
        assert!(!missing_offer.observed_again(&ui));

        // Fresh anonymous owner==0 session in a CopySource::Multiple pool yields Available{1,2}
        // while every owner has CopyUse::Unknown; Availability admits it and observed_again tracks repeats.
        let start = RunningReportStamp::now();
        let at = |secs: u64| RunningReportStamp {
            monotonic: start.monotonic - Duration::from_secs(10 - secs),
            wall: start.wall - Duration::from_secs(10 - secs),
        };
        let anon_row = FamilyRunningApp {
            app_id: multi_borrowed,
            playing_members: vec![FamilyPlayingMember { member: 8, owner: 0 }],
        };
        apply_running_report_at(&mut ui, 7, 44, std::slice::from_ref(&anon_row), at(0));
        actor.observe(&Event::FamilyRunningApps {
            steam_id: 7, family_id: 44, apps: vec![anon_row.clone()],
        });
        assert_eq!(inspect(&ui, multi_borrowed).source, CopySource::Multiple);
        assert_eq!(inspect(&ui, multi_borrowed).availability, Availability::Available { free_copies: 1, total_copies: 2 });
        let anon_occ = copy_occupancy(&ui, multi_borrowed).unwrap();
        assert_eq!(anon_occ.copy_use(8), CopyUse::Unknown);
        assert_eq!(anon_occ.copy_use(9), CopyUse::Unknown);
        assert!(FamilyRecheckOffer::current(&ui, multi_borrowed).is_none());
        let anon_offer = FamilyRecheckOffer::current_availability(&ui, multi_borrowed)
            .expect("fresh anonymous multi-copy session admits Availability recheck");
        assert!(!anon_offer.observed_again(&ui));
        assert!(!missing_offer.matches(&ui));

        let (req, lease, mut rx) = FamilyRecheckRequest::new(anon_offer.clone());
        assert!(req.belongs_to(7, 19) && actor.authorizes_recheck(&req));
        assert!(req.confirms_members(&[7, 8, 9]) && !req.confirms_members(&[7, 9]));
        assert!(req.take_reply().unwrap().send(FamilyRecheckResult::Requested).is_ok());
        assert_eq!(rx.try_recv(), Ok(FamilyRecheckResult::Requested));
        assert!(!anon_offer.observed_again(&ui), "RPC ACK is not a live running-app report");

        apply_running_report_at(&mut ui, 7, 44, std::slice::from_ref(&anon_row), at(1));
        assert!(anon_offer.matches(&ui));
        assert!(anon_offer.observed_again(&ui), "identical fresh Availability row must satisfy observed_again");

        // Resolving the anonymous session to an explicit owner retires Availability recheck.
        let explicit_partial = FamilyRunningApp {
            app_id: multi_borrowed,
            playing_members: vec![FamilyPlayingMember { member: 8, owner: 8 }],
        };
        apply_running_report_at(&mut ui, 7, 44, std::slice::from_ref(&explicit_partial), at(2));
        assert!(!anon_offer.matches(&ui) && !anon_offer.observed_again(&ui));
        assert!(FamilyRecheckOffer::current_availability(&ui, multi_borrowed).is_none());
        assert!(FamilyRecheckOffer::current(&ui, multi_borrowed).is_none());
        drop(lease);
        assert!(!req.live());

        // Explicit owner busy stays BorrowedBusy only (preserving w52_family_availability contract).
        let explicit_busy = FamilyRunningApp {
            app_id: sole_borrowed,
            playing_members: vec![FamilyPlayingMember { member: 8, owner: 8 }],
        };
        apply_running_report_at(&mut ui, 7, 44, std::slice::from_ref(&explicit_busy), at(3));
        assert!(FamilyRecheckOffer::current_availability(&ui, sole_borrowed).is_none());
        let busy_offer = FamilyRecheckOffer::current(&ui, sole_borrowed)
            .expect("explicit borrowed busy remains BorrowedBusy");
        assert!(!busy_offer.observed_again(&ui));
        apply_running_report_at(&mut ui, 7, 44, std::slice::from_ref(&explicit_busy), at(4));
        assert!(busy_offer.observed_again(&ui));

        // Offline transition preserves Offline vs Unknown distinction and withdraws offers.
        let mut offline_ui = ui.clone();
        offline_ui.apply(&Event::Link(Link::Offline));
        assert_eq!(inspect(&offline_ui, multi_borrowed).availability, Availability::Offline);
        assert!(FamilyRecheckOffer::current_availability(&offline_ui, multi_borrowed).is_none());
        assert!(FamilyRecheckOffer::current(&offline_ui, sole_borrowed).is_none());

        // LaunchFamilyEvidence::remember records PreferredCopyChanged missing_fenced owned apps across Family Err.
        assert_eq!(actor.worker_block_reason(7, 19, own_fenced), None);
        assert_eq!(actor.worker_block_reason(7, 19, own_unfenced), None);
        assert_eq!(actor.worker_block_reason(7, 19, 999), None);
        // Foreign viewer/family failures and successful personal metadata switch do not fence unfenced owned apps.
        actor.observe(&Event::PreferredCopyChanged {
            request_id: 1, steam_id: 8, family_id: 44, app_id: own_unfenced, lender: 8, result: Err("foreign".into()),
        });
        actor.observe(&Event::PreferredCopyChanged {
            request_id: 2, steam_id: 7, family_id: 99, app_id: own_unfenced, lender: 8, result: Err("other group".into()),
        });
        actor.observe(&Event::PreferredCopyChanged {
            request_id: 3, steam_id: 7, family_id: 44, app_id: own_unfenced, lender: 8, result: Ok(()),
        });
        assert_eq!(actor.worker_block_reason(7, 19, own_unfenced), None);

        actor.observe(&Event::PreferredCopyChanged {
            request_id: 4, steam_id: 7, family_id: 44, app_id: own_fenced, lender: 8, result: Err("synthetic refusal".into()),
        });
        assert_eq!(actor.worker_block_reason(7, 19, own_fenced), Some("Game is unavailable"));
        assert_eq!(actor.block_reason(7, 19, own_fenced), Some("Game is unavailable"));

        // A subsequent Family Err retires current_index; own_fenced must stay fenced via affected.
        actor.observe(&Event::Family { steam_id: 7, result: Err("synthetic refresh error".into()) });
        assert_eq!(actor.worker_block_reason(7, 19, own_fenced), Some("Game is unavailable"));
        assert_eq!(actor.block_reason(7, 19, own_fenced), Some("Game is unavailable"));
        assert_eq!(actor.worker_block_reason(7, 19, own_unfenced), None);
        assert_eq!(actor.worker_block_reason(7, 19, 999), None);

        // Reloading the family keeps the fence until an explicit running row proves personal copy 7 is free.
        actor.observe(&Event::Family { steam_id: 7, result: Ok(status) });
        assert_eq!(actor.worker_block_reason(7, 19, own_fenced), Some("Game is unavailable"));
        actor.observe(&Event::FamilyRunningApps {
            steam_id: 7, family_id: 44, apps: vec![FamilyRunningApp { app_id: own_fenced, playing_members: vec![] }],
        });
        assert_eq!(actor.worker_block_reason(7, 19, own_fenced), None);
    }
    #[test]
    fn w53_m46v_queued_owner_reason_tracks_the_required_copy_not_the_spare() {
        let (me, group, epoch, app) = (7, 42, 33, 950);
        let family = make_family(group, &[me, 8, 9, 10], vec![
            SharedApp { app_id: app, owners: vec![me, 8], ..Default::default() },
        ], vec![(app, 8)]);
        let actor = FamilyLaunchSnapshot::connected(me, epoch);
        actor.observe(&Event::Family { steam_id: me, result: Ok(family) });
        let update = |members| Event::FamilyRunningApps { steam_id: me, family_id: group,
            apps: vec![FamilyRunningApp { app_id: app, playing_members: members }] };
        let own = FamilyPlayingMember { member: 9, owner: me };
        let other = FamilyPlayingMember { member: 10, owner: 8 };
        let assert_reason = |reason| {
            assert_eq!(actor.block_reason(me, epoch, app), reason);
            assert_eq!(actor.worker_block_reason(me, epoch, app), reason);
        };
        actor.observe(&update(vec![own, other]));
        assert_reason(Some("All family copies in use"));
        // The selected relative's copy is now spare; the personal copy is still required.
        actor.observe(&update(vec![own]));
        assert_reason(Some("Your copy is in use"));
        actor.observe(&Event::FamilyRunningApps { steam_id: me, family_id: group, apps: vec![] });
        assert_reason(Some("Your copy is in use")); // omission is not a release
        actor.observe(&update(vec![other]));
        assert_reason(None); // actual personal holder released; preference did not change
        actor.observe(&update(vec![FamilyPlayingMember { member: 9, owner: 0 }]));
        assert_reason(Some("Game is unavailable")); // anonymous holder cannot be assigned
        actor.retire();
        assert_eq!(actor.worker_block_reason(me, epoch, app), Some("Game is unavailable"));
    }

    #[test]
    fn w53_m46v_stale_actor_copy_note_does_not_name_current_occupancy() {
        let (me, group, epoch, app) = (7, 42, 33, 951);
        let family = make_family(group, &[me, 8, 9, 10, 11], vec![
            SharedApp { app_id: app, owners: vec![8, 9], ..Default::default() },
        ], vec![(app, 8)]);
        let actor = FamilyLaunchSnapshot::connected(me, epoch);
        actor.observe(&Event::Family { steam_id: me, result: Ok(family) });
        let first = FamilyPlayingMember { member: 10, owner: 8 };
        let second = FamilyPlayingMember { member: 11, owner: 9 };
        let now = RunningReportStamp::now();
        let age = COPY_DISPLAY_AGE + Duration::from_secs(1);
        let old = RunningReportStamp { monotonic: now.monotonic - age, wall: now.wall - age };
        for (players, precise) in [(vec![first], "Preferred copy in use"),
            (vec![first, second], "All family copies in use")] {
            let row = FamilyRunningApp { app_id: app, playing_members: players };
            apply_running_report_at(&mut actor.0.lock().unwrap().state, me, group,
                std::slice::from_ref(&row), old);
            assert_eq!(actor.block_reason(me, epoch, app), Some("Game is unavailable"));
            assert_eq!(actor.worker_block_reason(me, epoch, app), Some("Game is unavailable"));
            actor.observe(&Event::FamilyRunningApps { steam_id: me, family_id: group, apps: vec![row] });
            assert_eq!(actor.worker_block_reason(me, epoch, app), Some(precise));
        }
    }
    #[test]
    fn m53a_owned_two_copy_release_retires_old_check_receipt_after_member_update() {
        let (me, group, epoch, app) = (7, 42, 53, 960);
        let family = make_family(group, &[me, 8, 9, 10], vec![
            SharedApp { app_id: app, owners: vec![me, 8], ..Default::default() },
        ], vec![(app, 8)]);
        let mut ui = logged_in_state(me, family.clone());
        ui.launch_epoch = epoch;
        let actor = FamilyLaunchSnapshot::connected(me, epoch);
        actor.observe(&Event::Family { steam_id: me, result: Ok(family.clone()) });
        let row = |playing_members| Event::FamilyRunningApps {
            steam_id: me, family_id: group,
            apps: vec![FamilyRunningApp { app_id: app, playing_members }],
        };
        let mut publish = |event: &Event| { ui.apply(event); actor.observe(event); };
        publish(&row(vec![FamilyPlayingMember { member: 9, owner: 0 }]));
        let old = FamilyRecheckOffer::current_availability(&ui, app).unwrap();
        let (request, lease, mut receipt) = FamilyRecheckRequest::new(old.clone());
        let reply = request.take_reply().unwrap();
        assert!(actor.authorizes_recheck(&request));
        assert_eq!(inspect(&ui, app).availability, Availability::Unknown);
        assert_eq!(actor.block_reason(me, epoch, app), Some("Game is unavailable"));
        let personal = FamilyPlayingMember { member: 9, owner: me };
        let spare = FamilyPlayingMember { member: 10, owner: 8 };
        for event in [row(vec![personal, spare]), row(vec![spare])] {
            ui.apply(&event);
            actor.observe(&event);
        }
        let freed = copy_occupancy(&ui, app).unwrap();
        assert_eq!(freed.copy_use(me), CopyUse::NotInUseByOther);
        assert_eq!(freed.reported_holder(8), Some(10));
        assert_eq!(inspect(&ui, app).availability,
            Availability::Available { free_copies: 1, total_copies: 2 });
        assert_eq!(actor.block_reason(me, epoch, app), None);
        assert!(!old.matches(&ui));
        assert!(!actor.authorizes_recheck(&request));
        // A later membership-request receipt is independent of copy
        // occupancy; it must not reactivate the superseded status prompt.
        let update = Event::FamilyAction(Ok(model::FamilyActionDone::Invited { needs_2fa: true }));
        ui.apply(&update);
        actor.observe(&update);
        assert_eq!(copy_occupancy(&ui, app), Some(freed));
        assert!(FamilyRecheckOffer::current_availability(&ui, app).is_none());
        assert!(reply.send(FamilyRecheckResult::Failed).is_ok());
        assert_eq!(receipt.try_recv(), Ok(FamilyRecheckResult::Failed));
        assert!(!old.matches(&ui));
        assert_eq!(actor.block_reason(me, epoch, app), None);
        drop(lease);
        assert!(!request.live());
        // The spare copy being busy cannot replace the required personal
        // copy; a genuinely new reported personal holder still blocks.
        let now_busy = row(vec![personal]);
        ui.apply(&now_busy);
        actor.observe(&now_busy);
        assert_eq!(actor.block_reason(me, epoch, app), Some("Your copy is in use"));
        assert!(matches!(inspect(&ui, app).conflict(),
            Some(LenderConflict::PreferredLenderBusy { lender: 7, active_player: 9, .. })));
    }
    #[test]
    fn m57c_borrowed_preferred_copy_reconnect_retires_old_prompt_and_requires_current_release() {
        let (me, group, old_epoch, new_epoch, app) = (7, 42, 71, 72, 970);
        let family = make_family(group, &[me, 8, 9, 10, 11], vec![
            SharedApp { app_id: app, owners: vec![8, 9], ..Default::default() },
        ], vec![(app, 8)]);
        let catalogue = Event::Family { steam_id: me, result: Ok(family.clone()) };
        let row = |playing_members| Event::FamilyRunningApps {
            steam_id: me, family_id: group,
            apps: vec![FamilyRunningApp { app_id: app, playing_members }],
        };
        let required = FamilyPlayingMember { member: 10, owner: 8 };
        let spare = FamilyPlayingMember { member: 11, owner: 9 };
        let mut previous = logged_in_state(me, family.clone());
        previous.launch_epoch = old_epoch;
        let old_actor = FamilyLaunchSnapshot::connected(me, old_epoch);
        old_actor.observe(&catalogue);
        previous.apply(&row(vec![required]));
        old_actor.observe(&row(vec![required]));
        let old_offer = FamilyRecheckOffer::current(&previous, app).expect("the preferred copy is occupied");
        let (old_request, old_lease, mut old_receipt) = FamilyRecheckRequest::new(old_offer.clone());
        let old_reply = old_request.take_reply().unwrap();
        assert!(old_actor.authorizes_recheck(&old_request));
        assert_eq!(old_actor.worker_block_reason(me, old_epoch, app), Some("Preferred copy in use"));

        // The actual session creates a fresh snapshot for a new transport.
        // Keep a retired clone to emulate an outstanding old worker/receipt.
        let retired = old_actor.clone();
        old_actor.retire();
        let mut current = logged_in_state(me, family);
        current.launch_epoch = new_epoch;
        let actor = FamilyLaunchSnapshot::connected(me, new_epoch);
        actor.observe(&catalogue);
        assert_eq!(inspect(&current, app).availability, Availability::Unknown);
        assert_eq!(actor.worker_block_reason(me, new_epoch, app), Some("Game is unavailable"));
        assert!(!old_offer.matches(&current));
        assert!(!actor.authorizes_recheck(&old_request));
        assert_eq!(retired.worker_block_reason(me, old_epoch, app), Some("Game is unavailable"));

        // The same busy copy is now independently witnessed by this epoch.
        // A reconnect is not itself a release; another freed copy isn't it either.
        for holders in [vec![required, spare], vec![required]] {
            let event = row(holders);
            current.apply(&event);
            actor.observe(&event);
        }
        assert_eq!(actor.worker_block_reason(me, new_epoch, app), Some("Preferred copy in use"));
        assert_eq!(copy_occupancy(&current, app).unwrap().copy_use(9), CopyUse::NotInUseByOther);
        let new_offer = FamilyRecheckOffer::current(&current, app).unwrap();
        assert!(!old_offer.matches(&current));
        assert!(!old_request.belongs_to(me, new_epoch));
        assert!(new_offer != old_offer);
        let (new_request, _new_lease, mut new_receipt) = FamilyRecheckRequest::new(new_offer.clone());
        assert!(actor.authorizes_recheck(&new_request));
        assert!(!actor.authorizes_recheck(&old_request));
        let new_reply = new_request.take_reply().unwrap();

        // Omission or a request acknowledgement is not a replacement report.
        let omitted = Event::FamilyRunningApps { steam_id: me, family_id: group, apps: vec![] };
        current.apply(&omitted); actor.observe(&omitted);
        assert!(new_reply.send(FamilyRecheckResult::Requested).is_ok());
        assert_eq!(new_receipt.try_recv(), Ok(FamilyRecheckResult::Requested));
        assert_eq!(actor.worker_block_reason(me, new_epoch, app), Some("Preferred copy in use"));
        assert!(new_offer.matches(&current));

        // Release exactly 8 while 9 is occupied: borrowing still requires 8,
        // and current exact occupancy is free, not the retired prompt.
        let released = row(vec![spare]);
        current.apply(&released); actor.observe(&released);
        assert_eq!(inspect(&current, app).availability, Availability::Available { free_copies: 1, total_copies: 2 });
        let occupancy = copy_occupancy(&current, app).unwrap();
        assert_eq!(occupancy.copy_use(8), CopyUse::NotInUseByOther);
        assert_eq!(occupancy.reported_holder(9), Some(11));
        assert_eq!(actor.worker_block_reason(me, new_epoch, app), None);
        assert!(!new_offer.matches(&current) && !old_offer.matches(&current));
        assert!(!actor.authorizes_recheck(&new_request) && !actor.authorizes_recheck(&old_request));
        assert!(FamilyRecheckOffer::current(&current, app).is_none());

        // A delayed result and a retired worker's busy notification cannot
        // acquire the replacement transport's authority.
        retired.observe(&catalogue);
        retired.observe(&row(vec![required]));
        assert!(old_reply.send(FamilyRecheckResult::Failed).is_ok());
        assert_eq!(old_receipt.try_recv(), Ok(FamilyRecheckResult::Failed));
        assert_eq!(retired.worker_block_reason(me, old_epoch, app), Some("Game is unavailable"));
        assert_eq!(actor.worker_block_reason(me, new_epoch, app), None);
        assert_eq!(copy_occupancy(&current, app), Some(occupancy));
        assert!(!old_offer.matches(&current));
        drop(old_lease);
        assert!(!old_request.live());

        // Genuine current unknown and preferred-copy occupation still fail closed.
        for (holders, reason) in [
            (vec![FamilyPlayingMember { member: 10, owner: 0 }], "Game is unavailable"),
            (vec![required], "Preferred copy in use"),
        ] {
            let event = row(holders);
            current.apply(&event); actor.observe(&event);
            assert_eq!(actor.worker_block_reason(me, new_epoch, app), Some(reason));
            assert!(!old_offer.matches(&current));
        }
        assert_eq!(actor.worker_block_reason(me, old_epoch, app), Some("Game is unavailable"));
    }

}
