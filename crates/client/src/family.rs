//! Steam Family borrowed-library ownership, copy availability, lender active/busy
//! conflict detection, and account-scoped isolation helpers.
//!
//! Every projection fails closed: an offline or reconnecting link, demo account,
//! logged-out state, cross-account/cross-family snapshot, or ambiguous Steam
//! report never produces a borrowed badge or conflict claim.

use crate::state::{Phase, State};
use model::{AppId, Family, FamilyPlayingMember, FamilyRole, FamilyStatus, PersonaState, SharedApp, SteamId};
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};

/// Connection-scoped snapshot of currently running apps inside one Steam Family.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunningSnapshot {
    pub family_id: u64,
    pub apps: BTreeMap<AppId, Vec<FamilyPlayingMember>>,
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
    generation: Option<Generation>,
    role: Option<FamilyRole>,
    value: T,
}

impl<T> ScopedValue<T> {
    pub fn new(state: &State, value: T) -> Option<Self> {
        state.online().then_some(())?;
        Some(Self {
            scope: AccountScope::current(state)?,
            generation: state.inventory_access.as_ref().map(|key| Generation(std::sync::Arc::downgrade(key))),
            role: verified_family(state).and_then(|(me, group)| group.members.iter().find(|m| m.steam_id == me).map(|m| m.role)),
            value,
        })
    }

    fn matches(&self, state: &State) -> bool {
        self.scope.matches_live(state)
            && self.role == verified_family(state).and_then(|(me, group)| group.members.iter().find(|m| m.steam_id == me).map(|m| m.role))
            && match (&self.generation, &state.inventory_access) {
                (Some(old), Some(now)) => old.0.ptr_eq(&std::sync::Arc::downgrade(now)),
                (None, None) => true,
                _ => false,
            }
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
        /// Active lender (`Sole` or `Preferred`), or `None` when multiple copies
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
    /// The preferred lender's copy is currently in use, while another copy is free.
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

    /// The sole or preferred lender when uniquely known.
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

/// Returns `(viewer_id, group)` only when `state` is online, non-demo, and holds
/// a self-consistent Steam Family snapshot with `shared_available == true`.
pub fn verified_family(state: &State) -> Option<(SteamId, &Family)> {
    let me = viewer(state)?;
    if !state.online() {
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

fn verified_shared_app<'a>(
    group: &'a Family,
    status: &FamilyStatus,
    me: SteamId,
    app_id: AppId,
) -> Option<&'a SharedApp> {
    if app_id == 0 {
        return None;
    }
    let mut rows = group.shared.iter().filter(|a| a.app_id == app_id);
    let row = rows.next()?;
    if rows.next().is_some() {
        return None;
    }
    if row.excluded {
        return Some(row);
    }
    if row.owners.is_empty()
        || row.owners.len() > group.members.len()
        || row
            .owners
            .iter()
            .enumerate()
            .any(|(i, id)| !is_verified_member(group, status.role, me, *id) || row.owners[..i].contains(id))
    {
        return None;
    }
    let mut choices = group.preferred.iter().filter(|(a, _)| *a == app_id);
    if let Some((_, id)) = choices.next()
        && (choices.next().is_some() || !row.owners.contains(id))
    {
        return None;
    }
    Some(row)
}

/// Verified copy source for `app_id`, matching Big Picture's strict read-only semantics.
pub fn copy_source(state: &State, app_id: AppId) -> CopySource {
    let Some(me) = viewer(state) else {
        return CopySource::Unknown;
    };
    if !state.online() {
        return CopySource::Offline;
    }
    let Some(Ok(status)) = &state.family else {
        return CopySource::Unknown;
    };
    if !status_matches_viewer(me, status) {
        return CopySource::Unknown;
    }
    let Some(group) = &status.family else {
        return if status.role == FamilyRole::Unknown {
            CopySource::NoFamily
        } else {
            CopySource::Unknown
        };
    };
    if app_id == 0 || group.id == 0 || !group.shared_available || !is_verified_member(group, status.role, me, me) {
        return CopySource::Unknown;
    }
    let Some(row) = verified_shared_app(group, status, me, app_id) else {
        return CopySource::Unknown;
    };
    if row.excluded {
        return CopySource::Excluded;
    }
    match row.owners.as_slice() {
        [id] => CopySource::Sole(*id),
        _ => group.preferred_copy(app_id).map_or(CopySource::Multiple, CopySource::Preferred),
    }
}

/// Collect other verified family members currently playing `app_id`.
///
/// Prefers Steam's authoritative `FamilyGroupsClient.NotifyRunningApps` snapshot
/// (when bound to the same `group.id`), falling back to live online member
/// personas when no running-apps snapshot has arrived on this connection yet.
fn active_other_sessions(
    state: &State,
    group: &Family,
    status: &FamilyStatus,
    me: SteamId,
    row: &SharedApp,
) -> Vec<FamilyPlayingMember> {
    let mut by_member: BTreeMap<SteamId, SteamId> = BTreeMap::new();
    let sole_owner = match row.owners.as_slice() {
        [id] => Some(*id),
        _ => None,
    };

    if let Some(running) = state.family_running.as_ref().filter(|r| r.family_id == group.id) {
        if let Some(entries) = running.apps.get(&row.app_id) {
            for entry in entries {
                if entry.member == me || !is_verified_member(group, status.role, me, entry.member) {
                    continue;
                }
                if entry.owner != 0 && !row.owners.contains(&entry.owner) {
                    continue;
                }
                let owner = if entry.owner != 0 {
                    entry.owner
                } else {
                    sole_owner.unwrap_or(0)
                };
                by_member
                    .entry(entry.member)
                    .and_modify(|existing| {
                        if *existing == 0 && owner != 0 {
                            *existing = owner;
                        }
                    })
                    .or_insert(owner);
            }
        }
    } else {
        for member in &group.members {
            let id = member.steam_id;
            if id == me || !is_verified_member(group, status.role, me, id) {
                continue;
            }
            let Some(persona) = state.personas.get(&id).filter(|p| p.steam_id == id) else {
                continue;
            };
            if persona.state == PersonaState::Offline || persona.game_app_id != Some(row.app_id) {
                continue;
            }
            let owner = if row.owners.contains(&id) {
                id
            } else {
                sole_owner.unwrap_or(0)
            };
            by_member.entry(id).or_insert(owner);
        }
    }

    by_member
        .into_iter()
        .map(|(member, owner)| FamilyPlayingMember { member, owner })
        .collect()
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
        CopySource::Unknown => {
            return AppFamilyStatus {
                scope,
                source,
                ownership: Ownership::Unknown,
                availability: Availability::Unknown,
            };
        }
        CopySource::Excluded | CopySource::Multiple | CopySource::Sole(_) | CopySource::Preferred(_) => {}
    }

    let Some(me) = viewer(state) else {
        return AppFamilyStatus {
            scope: None,
            source: CopySource::Unknown,
            ownership: Ownership::Unknown,
            availability: Availability::Unknown,
        };
    };
    let Some(Ok(status)) = &state.family else {
        return AppFamilyStatus {
            scope,
            source: CopySource::Unknown,
            ownership: Ownership::Unknown,
            availability: Availability::Unknown,
        };
    };
    let Some(group) = &status.family else {
        return AppFamilyStatus {
            scope,
            source: CopySource::Unknown,
            ownership: Ownership::Unknown,
            availability: Availability::Unknown,
        };
    };
    let Some(row) = verified_shared_app(group, status, me, app_id) else {
        return AppFamilyStatus {
            scope,
            source: CopySource::Unknown,
            ownership: Ownership::Unknown,
            availability: Availability::Unknown,
        };
    };

    if row.excluded {
        let owned_by_viewer = row.owners.contains(&me);
        return AppFamilyStatus {
            scope,
            source,
            ownership: Ownership::Excluded { owned_by_viewer },
            availability: Availability::Excluded,
        };
    }

    let total_copies = row.owners.len();
    let active_lender = match source {
        CopySource::Sole(id) | CopySource::Preferred(id) => Some(id),
        _ => None,
    };
    let ownership = if row.owners.contains(&me) {
        Ownership::Owned {
            family_copies: total_copies,
            preferred_lender: group.preferred_copy(app_id),
        }
    } else {
        Ownership::Borrowed {
            lender: active_lender,
            owners: row.owners.clone(),
            preferred_selected: matches!(source, CopySource::Preferred(_)),
        }
    };

    let sessions = active_other_sessions(state, group, status, me, row);
    let in_use = sessions.len().min(total_copies);
    let free_copies = total_copies.saturating_sub(in_use);
    let active_players: Vec<SteamId> = sessions.iter().map(|s| s.member).collect();

    let availability = if free_copies == 0 {
        Availability::Conflict(LenderConflict::AllCopiesInUse {
            lender: active_lender,
            active_players,
            total_copies,
        })
    } else if let Some(lender) = active_lender
        && let Some(holder) = sessions.iter().find(|s| s.owner == lender)
    {
        Availability::Conflict(LenderConflict::PreferredLenderBusy {
            lender,
            active_player: holder.member,
            free_copies,
            total_copies,
        })
    } else {
        Availability::Available { free_copies, total_copies }
    };

    AppFamilyStatus { scope, source, ownership, availability }
}

/// Deterministic fingerprint of family ownership & live availability inputs so
/// UI caches (such as Big Picture's library grid) refresh cleanly on changes.
pub fn state_fingerprint(state: &State) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    viewer(state).hash(&mut h);
    state.online().hash(&mut h);
    if let Some((me, group)) = verified_family(state) {
        group.id.hash(&mut h);
        group.members.len().hash(&mut h);
        for member in &group.members {
            member.steam_id.hash(&mut h);
            std::mem::discriminant(&member.role).hash(&mut h);
        }
        for app in &group.shared {
            app.app_id.hash(&mut h);
            app.excluded.hash(&mut h);
            app.owners.hash(&mut h);
        }
        for &(app_id, owner) in &group.preferred {
            app_id.hash(&mut h);
            owner.hash(&mut h);
        }
        if let Some(running) = state.family_running.as_ref().filter(|r| r.family_id == group.id) {
            true.hash(&mut h);
            running.family_id.hash(&mut h);
            for (app_id, members) in &running.apps {
                app_id.hash(&mut h);
                members.hash(&mut h);
            }
        } else {
            false.hash(&mut h);
            for m in &group.members {
                if m.steam_id == me {
                    continue;
                }
                m.steam_id.hash(&mut h);
                if let Some(p) = state.personas.get(&m.steam_id).filter(|p| p.steam_id == m.steam_id) {
                    (p.state != PersonaState::Offline).hash(&mut h);
                    p.game_app_id.hash(&mut h);
                }
            }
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
    use model::{FamilyMember, FamilyRunningApp, Persona};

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
        s.apply(&Event::Family { steam_id: me, result: Ok(status) });
        s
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
        let s = logged_in_state(7, status);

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
    fn persona_fallback_detects_busy_lender_until_running_apps_snapshot_arrives() {
        let status = make_family(
            42,
            &[7, 8],
            vec![SharedApp { app_id: 300, owners: vec![8], ..Default::default() }],
            vec![],
        );
        let mut s = logged_in_state(7, status);
        s.apply(&Event::Personas(vec![Persona {
            steam_id: 8,
            name: "Bob".into(),
            state: PersonaState::Online,
            game_app_id: Some(300),
            ..Default::default()
        }]));
        let via_persona = inspect(&s, 300);
        assert!(via_persona.is_busy());
        assert_eq!(
            via_persona.conflict(),
            Some(&LenderConflict::AllCopiesInUse {
                lender: Some(8),
                active_players: vec![8],
                total_copies: 1,
            })
        );

        // Once authoritative NotifyRunningApps arrives with no active players, it overrides stale persona.
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 42, apps: vec![] });
        assert!(!inspect(&s, 300).is_busy());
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

        // Mismatched steam_id or family_id running-apps notifications are ignored.
        s.apply(&Event::FamilyRunningApps { steam_id: 99, family_id: 42, apps: vec![] });
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 999, apps: vec![] });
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
    fn running_apps_before_family_load_is_dropped_if_family_id_differs() {
        let mut s = State::default();
        s.apply(&Event::LoggedIn { steam_id: 7, account: "alice".into() });
        s.apply(&Event::FamilyRunningApps {
            steam_id: 7,
            family_id: 55,
            apps: vec![FamilyRunningApp {
                app_id: 500,
                playing_members: vec![FamilyPlayingMember { member: 8, owner: 8 }],
            }],
        });
        assert!(s.family_running.is_some());

        // Loading a different family retires the mismatched running snapshot.
        let other = make_family(
            77,
            &[7, 8],
            vec![SharedApp { app_id: 500, owners: vec![8], ..Default::default() }],
            vec![],
        );
        s.apply(&Event::Family { steam_id: 7, result: Ok(other) });
        assert!(s.family_running.is_none());
        assert!(!inspect(&s, 500).is_busy());
    }

    #[test]
    fn rejects_invalid_and_duplicate_running_member_entries() {
        let status = make_family(
            42,
            &[7, 8, 9],
            vec![SharedApp { app_id: 600, owners: vec![8, 9], ..Default::default() }],
            vec![(600, 8)],
        );
        let mut s = logged_in_state(7, status);
        s.apply(&Event::FamilyRunningApps {
            steam_id: 7,
            family_id: 42,
            apps: vec![FamilyRunningApp {
                app_id: 600,
                playing_members: vec![
                    // Non-member should be ignored.
                    FamilyPlayingMember { member: 999, owner: 8 },
                    // Invalid owner should be ignored.
                    FamilyPlayingMember { member: 9, owner: 999 },
                    // Duplicate member 9 (once with 0, once with 9) counts once.
                    FamilyPlayingMember { member: 9, owner: 0 },
                    FamilyPlayingMember { member: 9, owner: 9 },
                ],
            }],
        });
        let st = inspect(&s, 600);
        assert!(!st.is_busy());
        assert_eq!(st.copy_counts(), Some((1, 2)));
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

        // Initially all three family copies are free.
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

        // Lender starts offline -> available, no conflict.
        s.apply(&persona(PersonaState::Offline, None));
        assert!(!inspect(&s, 800).is_busy());
        assert_eq!(inspect(&s, 800).conflict(), None);
        assert_eq!(inspect(&s, 800).availability, Availability::Available { free_copies: 1, total_copies: 1 });

        // Lender comes online without launching the shared game -> still available.
        s.apply(&persona(PersonaState::Online, None));
        assert!(!inspect(&s, 800).is_busy());
        assert_eq!(inspect(&s, 800).conflict(), None);
        assert_eq!(inspect(&s, 800).copy_counts(), Some((1, 1)));

        // Lender starts playing the shared game -> sole copy conflict.
        s.apply(&persona(PersonaState::Online, Some(800)));
        let busy = inspect(&s, 800);
        assert!(busy.is_busy());
        assert_eq!(busy.copy_counts(), Some((0, 1)));
        assert_eq!(
            busy.conflict(),
            Some(&LenderConflict::AllCopiesInUse {
                lender: Some(8),
                active_players: vec![8],
                total_copies: 1,
            })
        );

        // Lender stops playing -> stale conflict clears immediately.
        s.apply(&persona(PersonaState::Online, None));
        let stopped = inspect(&s, 800);
        assert!(!stopped.is_busy());
        assert_eq!(stopped.conflict(), None);
        assert_eq!(stopped.copy_counts(), Some((1, 1)));
        assert_eq!(stopped.availability, Availability::Available { free_copies: 1, total_copies: 1 });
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
}
