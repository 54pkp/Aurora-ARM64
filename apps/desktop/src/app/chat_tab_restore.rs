/*! Explicit local, inactive chat bookmarks. No bootstrap origin is trusted;
    neither this preference nor a roster reply can open/read a conversation. */
use super::{VisibleChatScope, VisibleChatTarget};
use crate::bigpicture::ChatTarget;
use client::{Event, State};
use model::SteamId;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const MAX_OWNERS: usize = 32;
const MAX_TABS: usize = 16;
const MAX_GROUP_EVIDENCE: usize = 512;

/// Serialized content is only typed stable target IDs, never a draft, name,
/// message, token, profile, media reference, or current navigation state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(crate) enum Target {
    Friend(SteamId),
    Group(model::GroupChatId, model::ChatRoomId),
}

impl From<ChatTarget> for Target {
    fn from(value: ChatTarget) -> Self {
        match value {
            ChatTarget::Friend(id) => Self::Friend(id),
            ChatTarget::Group(group, room) => Self::Group(group, room),
        }
    }
}

impl From<Target> for ChatTarget {
    fn from(value: Target) -> Self {
        match value {
            Target::Friend(id) => Self::Friend(id),
            Target::Group(group, room) => Self::Group(group, room),
        }
    }
}

impl Target {
    fn valid(self, owner: SteamId) -> bool {
        owner != 0 && match self {
            Self::Friend(id) => id != 0 && id != owner,
            Self::Group(group, room) => group != 0 && room != 0,
        }
    }
    fn visible(self) -> VisibleChatTarget {
        match self {
            Self::Friend(id) => VisibleChatTarget::Friend(id),
            Self::Group(group, room) => VisibleChatTarget::Group(group, room),
        }
    }
}

fn read_accounts<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<SteamId, Vec<Target>>, D::Error> {
    let mut accounts = BTreeMap::<SteamId, Vec<Target>>::deserialize(d)?;
    // An absent owner is OFF; a present empty list is explicit ON. Do not
    // guess or truncate an over-limit stored owner's selection.
    if accounts.len() > MAX_OWNERS { return Ok(BTreeMap::new()); }
    accounts.retain(|owner, targets| {
        if *owner == 0 || targets.len() > MAX_TABS { return false; }
        let mut seen = BTreeSet::new();
        targets.retain(|target| target.valid(*owner) && seen.insert(*target));
        true
    });
    Ok(accounts)
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Saved {
    #[serde(deserialize_with = "read_accounts")]
    accounts: BTreeMap<SteamId, Vec<Target>>,
    #[serde(skip)]
    revision: u64,
    // A new explicit enable cannot recover an earlier in-memory reader.
    #[serde(skip)]
    enabled_generation: BTreeMap<SteamId, u64>,
}

impl Saved {
    pub(crate) fn enabled(&self, owner: SteamId) -> bool {
        owner != 0 && self.accounts.contains_key(&owner)
    }
    pub(crate) fn revision(&self) -> u64 { self.revision }
    pub(crate) fn can_toggle(&self, owner: SteamId) -> bool {
        owner != 0 && self.revision != u64::MAX
            && (self.enabled(owner) || self.accounts.len() < MAX_OWNERS)
    }
    fn advance(&mut self) -> bool {
        let Some(next) = self.revision.checked_add(1) else { return false; };
        self.revision = next;
        true
    }
    pub(crate) fn set_enabled(&mut self, owner: SteamId, before: u64, on: bool) -> bool {
        if owner == 0 || before != self.revision || self.enabled(owner) == on
            || on && self.accounts.len() >= MAX_OWNERS || !self.advance() {
            return false;
        }
        if on {
            self.accounts.insert(owner, Vec::new());
            self.enabled_generation.insert(owner, self.revision);
        } else {
            self.accounts.remove(&owner);
            self.enabled_generation.remove(&owner);
        }
        true
    }
    fn generation(&self, owner: SteamId) -> Option<u64> {
        self.enabled(owner).then(|| self.enabled_generation.get(&owner).copied().unwrap_or(0))
    }
    fn entries(&self, owner: SteamId) -> &[Target] {
        self.accounts.get(&owner).map_or(&[], Vec::as_slice)
    }
    fn record(&mut self, owner: SteamId, before: u64, target: Target) -> bool {
        if before != self.revision || !self.enabled(owner) || !target.valid(owner)
            || self.entries(owner).first() == Some(&target) || !self.advance() {
            return false;
        }
        let tabs = self.accounts.get_mut(&owner).expect("enabled owner");
        tabs.retain(|old| *old != target);
        tabs.insert(0, target);
        tabs.truncate(MAX_TABS);
        true
    }
    fn close(&mut self, owner: SteamId, before: u64, target: Target) -> bool {
        if before != self.revision || !self.entries(owner).contains(&target) || !self.advance() {
            return false;
        }
        self.accounts.get_mut(&owner).expect("remembered owner").retain(|old| *old != target);
        true
    }
    fn prune(&mut self, owner: SteamId, keep: impl Fn(Target) -> bool) {
        if self.entries(owner).iter().copied().all(&keep) || !self.advance() { return; }
        if let Some(tabs) = self.accounts.get_mut(&owner) { tabs.retain(|target| keep(*target)); }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Scope {
    pub(crate) owner: SteamId,
    epoch: u64,
    connection_floor: u64,
    connection: Option<u64>,
}

impl Scope {
    fn authenticated(state: &State) -> Option<Self> {
        (state.phase == client::state::Phase::LoggedIn && state.account != "demo"
            && state.steam_id != 0 && state.launch_epoch != 0 && state.connection_attempt != Some(0))
            .then_some(Self { owner: state.steam_id, epoch: state.launch_epoch,
                connection_floor: state.connection_attempt_floor, connection: state.connection_attempt })
    }
}

// The existing state's group_text_roster proves raw unique text-room IDs;
// its merged cosmetic group model can retain old membership/role fields.
// Require strictly positive raw membership and read grant as an additional
// *denial-only* condition (client/chat_groups.rs HistoryIdentity contract).
fn definite_text_grant(g: &model::ChatGroup) -> Option<bool> {
    if g.time_joined == 0 || g.my_rank == 0 { return None; }
    if !matches!(g.my_rank, 20 | 30 | 40 | 50) { return Some(false); }
    if g.my_rank == 50 { return Some(true); }
    if g.role_actions.is_empty() { return None; }
    let mut seen = BTreeSet::new();
    if g.role_actions.iter().any(|role| !seen.insert(role.role_id)) { return Some(false); }
    Some(g.role_actions.iter().any(|role| role.role_id != 0 && role.can_view_history
        && (g.my_role_ids.contains(&role.role_id) ||
            g.my_role_ids.is_empty() && g.default_role_id == role.role_id)))
}

#[derive(Clone, Copy)]
struct GroupEvidence {
    joined: u32,
    grant: Option<bool>,
    // Comparison only: an ambiguous full list cannot grant or revoke a tab,
    // but the next unique list still has to match the last known membership.
    last_joined: u32,
}
impl GroupEvidence {
    fn raw(g: &model::ChatGroup) -> Self {
        Self { joined: g.time_joined, grant: definite_text_grant(g), last_joined: g.time_joined }
    }
    fn unknown(last_joined: u32) -> Self {
        Self { joined: 0, grant: None, last_joined }
    }
}

// Only in memory: positions carry typed row identities and measured offsets,
// not text, unread receipts, or permission to fetch/display a transcript.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ReaderAnchor {
    pub(crate) row: ((u32, u32), SteamId),
    pub(crate) inset: f32,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ReaderPosition {
    pub(crate) pos: f32,
    pub(crate) anchors: [Option<ReaderAnchor>; 4],
}
#[derive(Clone, Copy)]
struct RememberedReader {
    owner: SteamId,
    target: Target,
    generation: u64,
    joined: Option<u32>,
    position: Option<ReaderPosition>,
}

/// The reducer can retain group presentation across a same-account reconnect.
/// A fresh full group list for this observed login is required independently.
#[derive(Default)]
pub(crate) struct Session {
    scope: Option<Scope>,
    epoch_floor: u64,
    groups: Option<Scope>,
    members: BTreeMap<model::GroupChatId, GroupEvidence>,
    friend_ready_seen: bool,
    roster_revision: u64,
    // Paint can read/write its small in-memory projection via shared Frame.
    // Actor roster events remain the sole authority and retire entries before
    // a later paint can consume them.
    readers: std::cell::RefCell<Vec<RememberedReader>>,
}

impl Session {
    pub(crate) fn current(&self, state: &State) -> Option<Scope> {
        let scope = Scope::authenticated(state)?;
        (state.online() && self.scope == Some(scope)).then_some(scope)
    }
    pub(crate) fn observe(&mut self, state: &State, event: &Event, saved: &mut Saved) -> Vec<Target> {
        // Preserve dormant same-owner positions across transport interruption,
        // never across an explicit sign-out or a different account.
        if matches!(event, Event::LoggedOut { .. } | Event::LoginCancelled | Event::LoginFailed(_)) {
            self.readers.get_mut().clear();
        } else if let Event::LoggedIn { steam_id, .. } = event {
            self.readers.get_mut().retain(|entry| entry.owner == *steam_id);
        }
        if matches!(event, Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::Connecting | Event::ConnectingScoped { .. } | Event::LoginCancelled
            | Event::LoginFailed(_) | Event::ConnectionError { .. } | Event::ConnectionErrorScoped { .. })
            || matches!(event, Event::Link(link) if *link != client::Link::Online) {
            self.scope = None;
            self.groups = None;
            self.members.clear();
            self.friend_ready_seen = false;
            self.epoch_floor = self.epoch_floor.max(state.launch_epoch);
        }
        if let Event::LaunchEpoch { owner, epoch } = event {
            // Initial online login emits its epoch before Link::Online.
            // A retired epoch or an unrelated owner can never rearm this session.
            if *epoch > self.epoch_floor && Scope::authenticated(state)
                .is_some_and(|s| s.owner == *owner && s.epoch == *epoch) {
                self.epoch_floor = *epoch;
                self.scope = Scope::authenticated(state);
                self.groups = None;
                self.members.clear();
                self.friend_ready_seen = false;
            }
        }
        let Some(scope) = self.current(state) else { return Vec::new(); };
        let remembered_before = saved.entries(scope.owner).to_vec();
        let roster_boundary = matches!(event, Event::Friends(_) | Event::FriendRequestRoster(_)
            | Event::ChatGroups(_) | Event::ChatGroupUpdated(_) | Event::ChatGroupRemoved(_)
            | Event::GroupHeaderUpdated(_) | Event::GroupRoomsChanged { .. })
            || matches!(event, Event::GroupMemberChanged { member, .. } if member.steam_id == scope.owner);
        if roster_boundary {
            // A previously shown list cannot be rearmed by a lost-then-new
            // roster even if several events are drained before the next UI pass.
            self.roster_revision = self.roster_revision.saturating_add(1);
        }
        if self.friend_ready_seen && matches!(event, Event::Friends(_)) {
            // The current actor publishes its complete updated map before
            // the new typed roster receipt. A known live friend removed
            // in that interval must not be revived by an immediate re-add.
            saved.prune(scope.owner, |target| !matches!(target, Target::Friend(peer)
                if state.friends.get(&peer) != Some(&model::Relationship::Friend)));
        }
        self.friend_ready_seen |= state.friend_request_roster_ready();
        match event {
            Event::ChatGroups(list) if list.len() > MAX_GROUP_EVIDENCE => {
                // Do not retain an unbounded copy of the actor's roster.
                // Unknown/oversize evidence grants no view and prunes nothing.
                self.groups = None;
                self.members.clear();
            }
            Event::ChatGroups(list) => {
                let previous = std::mem::take(&mut self.members);
                let mut seen = BTreeSet::new();
                let duplicates: BTreeSet<_> = list.iter().map(|raw| raw.id)
                    .filter(|id| !seen.insert(*id)).collect();
                for raw in list.iter().filter(|g| g.id != 0) {
                    let last_joined = previous.get(&raw.id).map_or(0, |old| old.last_joined);
                    if duplicates.contains(&raw.id) {
                        self.members.insert(raw.id, GroupEvidence::unknown(last_joined));
                        continue;
                    }
                    if raw.time_joined != 0 && last_joined != 0 && last_joined != raw.time_joined {
                        saved.prune(scope.owner, |target| !matches!(target, Target::Group(g, _) if g == raw.id));
                    }
                    self.members.insert(raw.id, GroupEvidence::raw(raw));
                }
                self.groups = Some(scope);
            }
            Event::ChatGroupRemoved(group) => {
                self.members.remove(group);
                saved.prune(scope.owner, |target| !matches!(target, Target::Group(g, _) if g == *group));
            }
            Event::ChatGroupUpdated(raw) if self.groups == Some(scope) => {
                if let Some(old) = self.members.get_mut(&raw.id) {
                    if raw.time_joined != 0 && old.joined != 0 && raw.time_joined != old.joined {
                        // State also retires its room roster on this change;
                        // wait for a new authenticated complete list.
                        *old = GroupEvidence::unknown(0);
                        saved.prune(scope.owner, |target| !matches!(target, Target::Group(g, _) if g == raw.id));
                    } else if raw.full_loaded && raw.time_joined != 0 && old.joined == raw.time_joined {
                        *old = GroupEvidence::raw(raw);
                    } else if raw.my_rank != 0 && !matches!(raw.my_rank, 20 | 30 | 40 | 50) {
                        old.grant = Some(false);
                    } else if !raw.role_actions.is_empty() {
                        // A partial assignment can retire a prior grant,
                        // never fill in missing member identity from cache.
                        if let Some(current) = state.chat_groups.get(&raw.id)
                            && old.joined != 0 && current.time_joined == old.joined
                        {
                            if definite_text_grant(current) != Some(true) {
                                old.grant = definite_text_grant(current);
                            }
                        } else { old.grant = None; }
                    }
                }
            }
            Event::GroupHeaderUpdated(raw) if self.groups == Some(scope) => {
                if !raw.role_actions.is_empty() {
                    if let Some(old) = self.members.get_mut(&raw.id) {
                        // The existing State owns the header merge. Only deny
                        // or preserve our earlier raw grant; never rearm one
                        // from the cosmetic merged model.
                        if let Some(current) = state.chat_groups.get(&raw.id) {
                            if definite_text_grant(current) != Some(true) {
                                old.grant = definite_text_grant(current);
                            }
                        } else { old.grant = None; }
                    }
                }
            }
            _ => {}
        }
        // Unknown roster is not a denial or permission: keep stored IDs
        // dormant until an authoritative current roster arrives.
        let saved_generation_for_readers = saved.generation(scope.owner);
        if saved.enabled(scope.owner) {
            saved.prune(scope.owner, |target| {
                if !self.known(state, scope, target) { return true; }
                let Some(witness) = self.witness(state, scope, target) else { return false; };
                // A reconnect clears the raw roster, not our last known
                // membership. A full new roster with a different join
                // identity is revocation, not a continuation of that tab.
                let generation = saved_generation_for_readers;
                !self.readers.borrow().iter().any(|entry| entry.owner == scope.owner
                    && entry.target == target && Some(entry.generation) == generation
                    && entry.joined != witness.proof.joined)
            });
        }
        self.reader_cleanup(saved, scope.owner);
        remembered_before.into_iter().filter(|target| !saved.entries(scope.owner).contains(target)).collect()
    }
    fn known(&self, state: &State, scope: Scope, target: Target) -> bool {
        if self.current(state) != Some(scope) { return false; }
        // Room absence from the current, typed roster is definitive even
        // while permission evidence for a present room is still incomplete.
        // Never consult an old cached room list or a different membership.
        if let Target::Group(group, room) = target
            && self.groups == Some(scope)
            && let Some(evidence) = self.members.get(&group)
            && evidence.joined != 0
            && state.chat_groups.get(&group).is_some_and(|g| g.time_joined == evidence.joined)
            && let Some(rooms) = state.group_text_roster.get(&group)
            && !rooms.contains(&room)
        {
            return true;
        }
        match target {
            Target::Friend(_) => state.friend_request_roster_ready(),
            Target::Group(group, _) => self.groups == Some(scope)
                && self.members.get(&group).is_none_or(|evidence| evidence.grant.is_some()),
        }
    }
    fn witness(&self, state: &State, scope: Scope, target: Target) -> Option<Witness> {
        if !target.valid(scope.owner) || !self.known(state, scope, target) { return None; }
        if let Target::Group(group, _) = target {
            let raw = self.members.get(&group)?;
            let current = state.chat_groups.get(&group)?;
            if raw.grant != Some(true) || raw.joined == 0 || raw.joined != current.time_joined
                || definite_text_grant(current) != Some(true) { return None; }
        }
        let proof = VisibleChatScope::current(state, target.visible())?;
        Some(Witness { target, proof })
    }
    /// Current proof for an explicitly revisited Friends-window room. This
    /// transient selection is not a saved tab and cannot grant transcript access.
    pub(crate) fn window_room_witness(&self, state: &State, group: model::GroupChatId,
        room: model::ChatRoomId) -> Option<Witness> {
        self.witness(state, self.current(state)?, Target::Group(group, room))
    }

    fn reader_cleanup(&self, saved: &Saved, owner: SteamId) {
        self.readers.borrow_mut().retain(|entry| entry.owner == owner
            && Some(entry.generation) == saved.generation(owner)
            && saved.entries(owner).contains(&entry.target));
    }

    // The existence bit authorizes neither a position nor transcript access.
    // It lets the same owner's reader stay dormant during fresh roster load.
    pub(crate) fn has_dormant_reader(&self, state: &State, saved: &Saved, target: Target) -> bool {
        let owner = state.steam_id;
        let Some(generation) = saved.generation(owner) else { return false; };
        saved.entries(owner).contains(&target) && self.readers.borrow().iter().any(|entry|
            entry.owner == owner && entry.target == target && entry.generation == generation
            && entry.position.is_some())
    }

    pub(crate) fn reader_position(&self, state: &State, saved: &Saved, target: Target) -> Option<ReaderPosition> {
        let scope = self.current(state)?;
        let generation = saved.generation(scope.owner)?;
        if !saved.entries(scope.owner).contains(&target) { return None; }
        let proof = self.witness(state, scope, target)?.proof;
        self.readers.borrow().iter().find(|entry| entry.owner == scope.owner
            && entry.target == target && entry.generation == generation && entry.joined == proof.joined)?.position
    }

    // A caller only supplies an actual painted, stable transcript position.
    // None is explicit tail following; it never fabricates a read receipt.
    pub(crate) fn remember_reader(&self, state: &State, saved: &Saved, target: Target,
        position: Option<ReaderPosition>) {
        let Some(scope) = self.current(state) else { return; };
        let Some(generation) = saved.generation(scope.owner) else { return; };
        if !saved.entries(scope.owner).contains(&target) { return; }
        let Some(proof) = self.witness(state, scope, target).map(|w| w.proof) else { return; };
        self.reader_cleanup(saved, scope.owner);
        let mut entries = self.readers.borrow_mut();
        if let Some(entry) = entries.iter_mut().find(|entry| entry.target == target) {
            if entry.joined == proof.joined { entry.position = position; }
            return;
        }
        if entries.len() < MAX_TABS {
            entries.push(RememberedReader { owner: scope.owner, target, generation, joined: proof.joined, position });
        }
    }

    pub(crate) fn record(&self, state: &State, saved: &mut Saved, scope: Scope,
        before: u64, target: Target) -> bool {
        let Some(proof) = self.witness(state, scope, target).map(|w| w.proof) else { return false; };
        if before != saved.revision() || !saved.enabled(scope.owner) { return false; }
        let changed = saved.record(scope.owner, before, target);
        self.reader_cleanup(saved, scope.owner);
        if let Some(generation) = saved.generation(scope.owner)
            && saved.entries(scope.owner).contains(&target) {
            let mut entries = self.readers.borrow_mut();
            if !entries.iter().any(|entry| entry.target == target) && entries.len() < MAX_TABS {
                entries.push(RememberedReader { owner: scope.owner, target, generation, joined: proof.joined, position: None });
            }
        }
        changed
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Witness {
    pub(crate) target: Target,
    proof: VisibleChatScope,
}

/// Ephemeral listing for one explicit Friends visit. It cannot be serialized,
/// carry new late entries, or execute a chat command itself.
pub(crate) struct View {
    scope: Scope,
    visit: u64,
    request: u64,
    revision: u64,
    roster_revision: u64,
    items: Vec<Witness>,
}

impl View {
    pub(crate) fn request(session: &Session, state: &State, saved: &Saved, scope: Scope, visit: u64,
        request: u64) -> Option<Self> {
        if visit == 0 || request == 0 || session.current(state) != Some(scope) || !saved.enabled(scope.owner)
            || session.roster_revision == u64::MAX {
            return None;
        }
        let items = saved.entries(scope.owner).iter().filter_map(|&target|
            session.witness(state, scope, target)).collect();
        Some(Self { scope, visit, request, revision: saved.revision(),
            roster_revision: session.roster_revision, items })
    }
    pub(crate) fn request_id(&self) -> u64 { self.request }
    pub(crate) fn current(&self, session: &Session, state: &State, saved: &Saved, scope: Scope, visit: u64) -> bool {
        self.scope == scope && self.visit == visit && session.current(state) == Some(scope)
            && saved.enabled(scope.owner) && saved.revision() == self.revision
            && session.roster_revision == self.roster_revision && self.roster_revision != u64::MAX
    }
    pub(crate) fn items(&self, session: &Session, state: &State, saved: &Saved, scope: Scope, visit: u64) -> Vec<Witness> {
        if !self.current(session, state, saved, scope, visit) { return Vec::new(); }
        self.items.iter().copied().filter(|item| saved.entries(scope.owner).contains(&item.target)
            && session.witness(state, scope, item.target) == Some(*item)).collect()
    }
    pub(crate) fn permits(&self, session: &Session, state: &State, saved: &Saved, scope: Scope,
        visit: u64, item: Witness) -> bool {
        self.current(session, state, saved, scope, visit) && self.items.contains(&item)
            && saved.entries(scope.owner).contains(&item.target)
            && session.witness(state, scope, item.target) == Some(item)
    }
    pub(crate) fn close(&mut self, session: &Session, state: &State, saved: &mut Saved, scope: Scope,
        visit: u64, item: Witness) -> bool {
        if !self.permits(session, state, saved, scope, visit, item)
            || !saved.close(scope.owner, self.revision, item.target) { return false; }
        session.reader_cleanup(saved, scope.owner);
        self.items.retain(|old| *old != item);
        self.revision = saved.revision();
        true
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use client::Link;

    fn step(session: &mut Session, state: &mut State, saved: &mut Saved, event: Event) {
        state.apply(&event);
        let _ = session.observe(state, &event, saved);
    }

    fn login(session: &mut Session, state: &mut State, saved: &mut Saved, owner: u64, epoch: u64) -> Scope {
        step(session,state,saved,Event::LoggedIn { steam_id:owner, account:"synthetic".into() });
        step(session,state,saved,Event::LaunchEpoch { owner, epoch });
        step(session,state,saved,Event::Link(Link::Online));
        session.current(state).unwrap()
    }

    fn enable(saved: &mut Saved, owner: u64) {
        let rev=saved.revision();
        assert!(saved.set_enabled(owner,rev,true));
    }

    fn group(joined: u32, rooms: &[u64]) -> model::ChatGroup {
        model::ChatGroup {
            id: 50, name: "fixture".into(), time_joined: joined, my_rank: 20,
            my_role_ids: vec![1],
            role_actions: vec![model::ChatRoleActions { role_id: 1, can_view_history: true, ..Default::default() }],
            rooms: rooms.iter().map(|&id| model::ChatRoomChannel { id, name: "fixture".into(), ..Default::default() }).collect(),
            ..Default::default()
        }
    }

    #[derive(Default)]
    struct Memory(BTreeMap<String,String>);
    impl eframe::Storage for Memory {
        fn get_string(&self,key:&str)->Option<String>{self.0.get(key).cloned()}
        fn set_string(&mut self,key:&str,value:String){self.0.insert(key.into(),value);}
        fn remove_string(&mut self,key:&str){self.0.remove(key);}
        fn flush(&mut self){}
    }

    #[test]
    fn w52_restore_readers_are_dormant_across_reconnect_and_retire_exact_membership() {
        let (mut state,mut session,mut saved)=(State::default(),Session::default(),Saved::default());
        enable(&mut saved,11);
        let scope=login(&mut session,&mut state,&mut saved,11,7);
        let (a,b,dm)=(Target::Group(50,51),Target::Group(50,52),Target::Friend(51));
        step(&mut session,&mut state,&mut saved,Event::ChatGroups(vec![group(9,&[51,52])]));
        for target in [a,b] {
            let rev=saved.revision();
            assert!(session.record(&state,&mut saved,scope,rev,target));
        }
        let pos=|dy| ReaderPosition {pos:dy,anchors:[Some(ReaderAnchor {
            row:((30,1),7),inset:dy/10.0
        }),None,None,None]};
        session.remember_reader(&state,&saved,a,Some(pos(45.0)));
        session.remember_reader(&state,&saved,b,Some(pos(80.0)));
        assert_eq!(session.reader_position(&state,&saved,a),Some(pos(45.0)));
        assert_eq!(session.reader_position(&state,&saved,b),Some(pos(80.0)));
        // A numeric room ID is not a DM identity. Even a stored ID and
        // cached friend map cannot forge the unproduced typed roster proof.
        assert!(saved.record(11,saved.revision(),dm));
        step(&mut session,&mut state,&mut saved,Event::Friends(vec![(51,model::Relationship::Friend)]));
        session.remember_reader(&state,&saved,dm,Some(pos(99.0)));
        assert_eq!(session.reader_position(&state,&saved,dm),None);
        assert_eq!(session.reader_position(&state,&saved,a),Some(pos(45.0)));
        step(&mut session,&mut state,&mut saved,Event::Link(Link::Offline));
        assert_eq!(session.reader_position(&state,&saved,a),None);
        let fresh=login(&mut session,&mut state,&mut saved,11,8);
        assert!(session.has_dormant_reader(&state,&saved,a));
        assert_eq!(session.reader_position(&state,&saved,a),None);
        step(&mut session,&mut state,&mut saved,Event::ChatGroups(vec![group(9,&[51,52])]));
        assert_eq!(session.reader_position(&state,&saved,a),Some(pos(45.0)));
        assert_eq!(session.reader_position(&state,&saved,b),Some(pos(80.0)));
        // Exact room loss in a fresh full roster retires only that room.
        let removed=Event::ChatGroups(vec![group(9,&[52])]);
        state.apply(&removed);
        assert_eq!(session.observe(&state,&removed,&mut saved),vec![a]);
        assert!(!session.has_dormant_reader(&state,&saved,a));
        assert_eq!(session.reader_position(&state,&saved,b),Some(pos(80.0)));
        step(&mut session,&mut state,&mut saved,Event::ChatGroups(vec![group(9,&[51,52])]));
        assert!(!saved.entries(11).contains(&a));
        let rev=saved.revision();
        assert!(session.record(&state,&mut saved,fresh,rev,a));
        assert_eq!(session.reader_position(&state,&saved,a),None);
        // A new membership across another reconnect must not inherit the
        // surviving other room's reader, even if the raw room IDs match.
        step(&mut session,&mut state,&mut saved,Event::Link(Link::Offline));
        login(&mut session,&mut state,&mut saved,11,9);
        let rejoined=Event::ChatGroups(vec![group(10,&[51,52])]);
        state.apply(&rejoined);
        let revoked=session.observe(&state,&rejoined,&mut saved);
        assert!(revoked.contains(&a) && revoked.contains(&b));
        assert!(!session.has_dormant_reader(&state,&saved,b));
        assert!(saved.entries(11).contains(&dm));
    }

    #[test]
    fn w52_window_room_witness_tracks_typed_room_and_live_membership_without_saving_a_tab() {
        let (mut state, mut session, mut saved) = (State::default(), Session::default(), Saved::default());
        login(&mut session, &mut state, &mut saved, 11, 7);
        assert!(session.window_room_witness(&state, 50, 52).is_none());
        step(&mut session, &mut state, &mut saved, Event::ChatGroups(vec![group(9, &[51, 52])]));
        let original = session.window_room_witness(&state, 50, 52).unwrap();
        assert_eq!(original.target, Target::Group(50, 52));
        assert!(session.window_room_witness(&state, 50, 51) != Some(original));
        assert!(session.window_room_witness(&state, 51, 52).is_none());
        assert!(!saved.enabled(11));

        let mut renamed = group(9, &[52, 51]);
        renamed.name = "Renamed synthetic group".into();
        step(&mut session, &mut state, &mut saved, Event::ChatGroups(vec![renamed]));
        assert!(session.window_room_witness(&state, 50, 52) == Some(original));
        step(&mut session, &mut state, &mut saved, Event::ChatGroups(vec![group(9, &[51])]));
        assert!(session.window_room_witness(&state, 50, 52).is_none());
        step(&mut session, &mut state, &mut saved, Event::Link(Link::Offline));
        login(&mut session, &mut state, &mut saved, 11, 8);
        step(&mut session, &mut state, &mut saved, Event::ChatGroups(vec![group(9, &[51, 52])]));
        assert!(session.window_room_witness(&state, 50, 52).is_some());
        assert!(session.window_room_witness(&state, 50, 52) != Some(original));
    }

    #[test]
    fn w52_restore_reader_opt_in_generation_never_revives_or_serializes_position() {
        let (mut state,mut session,mut saved)=(State::default(),Session::default(),Saved::default());
        enable(&mut saved,11);
        let scope=login(&mut session,&mut state,&mut saved,11,7);
        let target=Target::Group(50,51);
        step(&mut session,&mut state,&mut saved,Event::ChatGroups(vec![group(9,&[51])]));
        let rev=saved.revision(); assert!(session.record(&state,&mut saved,scope,rev,target));
        let pos=ReaderPosition {pos:33.0,anchors:[Some(ReaderAnchor {row:((30,1),7),inset:2.0}),None,None,None]};
        session.remember_reader(&state,&saved,target,Some(pos));
        let value=serde_json::to_value(&saved).unwrap();
        assert_eq!(value.as_object().unwrap().len(),1);
        assert!(value.get("accounts").is_some()); // only existing typed IDs
        assert_eq!(session.reader_position(&state,&saved,target),Some(pos));
        let rev=saved.revision(); assert!(saved.set_enabled(11,rev,false));
        assert!(!session.has_dormant_reader(&state,&saved,target));
        enable(&mut saved,11);
        let rev=saved.revision(); assert!(session.record(&state,&mut saved,scope,rev,target));
        assert_eq!(session.reader_position(&state,&saved,target),None);
        session.remember_reader(&state,&saved,target,Some(pos));
        session.remember_reader(&state,&saved,target,None); // user followed tail
        assert_eq!(session.reader_position(&state,&saved,target),None);
    }

    #[test]
    fn w52_chat_restore_pref_is_opt_in_typed_bounded_and_only_clears_owner() {
        let mut prefs = super::super::Prefs::default();
        let saved = &mut prefs.chat_tab_restore;
        assert!(!saved.enabled(11) && !saved.enabled(0));
        assert!(!saved.set_enabled(0,0,true));
        enable(saved,11); enable(saved,12);
        for id in 100..140 {
            assert!(saved.record(11,saved.revision(),Target::Friend(id)));
        }
        assert_eq!(saved.entries(11).len(),MAX_TABS);
        assert_eq!(saved.entries(11).first(),Some(&Target::Friend(139)));
        assert!(!saved.record(11,saved.revision(),Target::Friend(11)));
        assert!(!saved.record(11,saved.revision(),Target::Group(50,0)));
        assert!(saved.record(12,saved.revision(),Target::Group(60,70)));
        let old=saved.revision();
        assert!(saved.set_enabled(11,old,false));
        assert!(!saved.set_enabled(11,old,true)); // stale settings gesture
        assert!(!saved.enabled(11) && saved.entries(11).is_empty());
        assert_eq!(saved.entries(12), &[Target::Group(60,70)]);
        let mut memory=Memory::default();
        eframe::set_value(&mut memory,"prefs",&prefs);
        let roundtrip:super::super::Prefs=eframe::get_value(&memory,"prefs").unwrap();
        assert!(!roundtrip.chat_tab_restore.enabled(11));
        assert_eq!(roundtrip.chat_tab_restore.entries(12), &[Target::Group(60,70)]);
        assert_eq!(roundtrip.chat_tab_restore.revision(),0); // no runtime authority serialized
        assert!(!serde_json::from_value::<super::super::Prefs>(serde_json::json!({}))
            .unwrap().chat_tab_restore.enabled(11)); // absent old field is OFF
    }

    #[test]
    fn w52_chat_restore_request_is_inert_until_fresh_roster_and_explicit_close() {
        let (mut state,mut session,mut saved)=(State::default(),Session::default(),Saved::default());
        enable(&mut saved,11);
        let target=Target::Group(50,51);
        assert!(saved.record(11,saved.revision(),target)); // persisted prior explicit bookmark only
        assert!(session.current(&state).is_none()); // boot/unknown cannot restore
        let scope=login(&mut session,&mut state,&mut saved,11,7);
        let before=View::request(&session,&state,&saved,scope,1,1).unwrap();
        assert!(before.items(&session,&state,&saved,scope,1).is_empty());
        // Neither raw friend data nor a remembered numeric target attests a fresh friend roster.
        step(&mut session,&mut state,&mut saved,Event::Friends(vec![(99,model::Relationship::Friend)]));
        let revision=saved.revision();
        assert!(!session.record(&state,&mut saved,scope,revision,Target::Friend(99)));
        step(&mut session,&mut state,&mut saved,Event::ChatGroups(vec![group(9,&[51,52])]));
        assert!(before.items(&session,&state,&saved,scope,1).is_empty()); // no late auto-reveal
        let mut view=View::request(&session,&state,&saved,scope,1,2).unwrap();
        let items=view.items(&session,&state,&saved,scope,1);
        assert_eq!(items.len(),1);
        assert_eq!(items[0].target,target);
        assert!(view.items(&session,&state,&saved,scope,2).is_empty()); // Back/new visit
        assert_eq!(saved.entries(11), &[target]); // ordinary Back never deletes
        assert!(state.group_messages.is_empty()); // listing never fetches or reads
        assert!(view.close(&session,&state,&mut saved,scope,1,items[0]));
        assert!(!view.close(&session,&state,&mut saved,scope,1,items[0]));
        assert!(saved.entries(11).is_empty());
        assert!(View::request(&session,&state,&saved,scope,1,3).unwrap().items(
            &session,&state,&saved,scope,1).is_empty());
    }

    #[test]
    fn w52_chat_restore_friend_removal_between_roster_receipts_retires_local_bookmark() {
        let (mut state,mut session,mut saved)=(State::default(),Session::default(),Saved::default());
        enable(&mut saved,11);
        let scope=login(&mut session,&mut state,&mut saved,11,7);
        let target=Target::Friend(99);
        assert!(saved.record(11,saved.revision(),target));
        step(&mut session,&mut state,&mut saved,Event::Friends(vec![(99,model::Relationship::Friend)]));
        // The real actor-only typed roster producer is crate-private. Seed
        // only the earlier-observation marker for this local removal branch,
        // never a fake state permission: even now no item can be offered.
        session.friend_ready_seen=true;
        assert!(session.witness(&state,scope,target).is_none());
        step(&mut session,&mut state,&mut saved,Event::Friends(Vec::new()));
        assert!(saved.entries(11).is_empty());
        step(&mut session,&mut state,&mut saved,Event::Friends(vec![(99,model::Relationship::Friend)]));
        assert!(saved.entries(11).is_empty());
        assert!(session.witness(&state,scope,target).is_none());
    }

    #[test]
    fn w52_chat_restore_relogin_raw_group_merge_and_permission_loss_do_not_revive() {
        let (mut state,mut session,mut saved)=(State::default(),Session::default(),Saved::default());
        enable(&mut saved,11);enable(&mut saved,12);
        let scope=login(&mut session,&mut state,&mut saved,11,7);
        let target=Target::Group(50,51);
        step(&mut session,&mut state,&mut saved,Event::ChatGroups(vec![group(9,&[51])]));
        let rev=saved.revision();
        assert!(session.record(&state,&mut saved,scope,rev,target)); // actual exact positive
        let view=View::request(&session,&state,&saved,scope,1,1).unwrap();
        let item=view.items(&session,&state,&saved,scope,1)[0];
        step(&mut session,&mut state,&mut saved,Event::LoggedIn {steam_id:11,account:"synthetic".into()});
        step(&mut session,&mut state,&mut saved,Event::LaunchEpoch {owner:11,epoch:7});
        assert!(session.current(&state).is_none());
        step(&mut session,&mut state,&mut saved,Event::ChatGroups(vec![group(9,&[51])]));
        assert!(session.current(&state).is_none()); // delayed raw roster before new authority
        let fresh=login(&mut session,&mut state,&mut saved,11,8);
        assert!(!view.permits(&session,&state,&saved,fresh,1,item));
        assert!(View::request(&session,&state,&saved,fresh,2,2).unwrap().items(
            &session,&state,&saved,fresh,2).is_empty()); // stale merged old group is not a roster
        let mut incomplete=group(9,&[51]);
        incomplete.role_actions.clear(); // model merge fills from old, raw does not
        step(&mut session,&mut state,&mut saved,Event::ChatGroups(vec![incomplete]));
        assert!(!state.chat_groups[&50].role_actions.is_empty());
        assert!(session.witness(&state,fresh,target).is_none());
        assert_eq!(saved.entries(11), &[target]); // unknown is dormant, not a fabricated denial
        step(&mut session,&mut state,&mut saved,Event::ChatGroups(vec![group(9,&[51])]));
        assert!(session.witness(&state,fresh,target).is_some());
        let mut denied=group(9,&[51]);
        denied.role_actions[0].can_view_history=false;
        step(&mut session,&mut state,&mut saved,Event::GroupHeaderUpdated(denied));
        assert!(session.witness(&state,fresh,target).is_none());
        assert!(saved.entries(11).is_empty());
        step(&mut session,&mut state,&mut saved,Event::ChatGroups(vec![group(9,&[51])]));
        assert!(saved.entries(11).is_empty()); // permission return doesn't restore removed item
        let rev=saved.revision();
        assert!(session.record(&state,&mut saved,fresh,rev,target));
        step(&mut session,&mut state,&mut saved,Event::ChatGroupRemoved(50));
        assert!(saved.entries(11).is_empty());
        let other=login(&mut session,&mut state,&mut saved,12,9);
        assert_ne!(other.owner,fresh.owner);
        assert!(View::request(&session,&state,&saved,fresh,3,3).is_none());
        assert!(saved.entries(12).is_empty());
        step(&mut session,&mut state,&mut saved,Event::Link(Link::Offline));
        step(&mut session,&mut state,&mut saved,Event::Link(Link::Online));
        assert!(session.current(&state).is_none());
    }

    #[test]
    fn m45g_removed_room_cannot_reappear_when_pending_permission_resolves() {
        let (mut state, mut session, mut saved) = (State::default(), Session::default(), Saved::default());
        enable(&mut saved, 11);
        let scope = login(&mut session, &mut state, &mut saved, 11, 7);
        let removed = Target::Group(50, 51);
        let closed = Target::Group(50, 52);
        let other = Target::Group(60, 51);
        let mut same_name = group(12, &[51]);
        same_name.id = 60;
        step(&mut session, &mut state, &mut saved, Event::ChatGroups(vec![
            group(9, &[51, 52]), same_name.clone(),
        ]));
        for target in [removed, closed, other] {
            let revision = saved.revision();
            assert!(session.record(&state, &mut saved, scope, revision, target));
        }
        session.remember_reader(&state, &saved, removed, Some(ReaderPosition {
            pos: 20.0, anchors: [None; 4],
        }));
        let mut prior = View::request(&session, &state, &saved, scope, 1, 1).unwrap();
        let items = prior.items(&session, &state, &saved, scope, 1);
        let closed_item = *items.iter().find(|item| item.target == closed).unwrap();
        let removed_item = *items.iter().find(|item| item.target == removed).unwrap();
        let other_item = *items.iter().find(|item| item.target == other).unwrap();
        assert!(prior.close(&session, &state, &mut saved, scope, 1, closed_item));
        assert!(!prior.permits(&session, &state, &saved, scope, 2, other_item));
        let mut waiting = group(9, &[52, 51]);
        waiting.role_actions.clear();
        step(&mut session, &mut state, &mut saved, Event::ChatGroups(vec![
            same_name.clone(), waiting,
        ]));
        assert!(saved.entries(11).contains(&removed)); // unknown permission is not a denial
        assert!(!prior.permits(&session, &state, &saved, scope, 1, removed_item));
        assert!(session.has_dormant_reader(&state, &saved, removed));
        assert!(session.reader_position(&state, &saved, removed).is_none());
        let fresh_waiting = View::request(&session, &state, &saved, scope, 2, 2).unwrap();
        assert_eq!(fresh_waiting.items(&session, &state, &saved, scope, 2).iter()
            .map(|item| item.target).collect::<Vec<_>>(), vec![other]);

        let change = Event::GroupRoomsChanged {
            group_id: 50,
            default_chat_id: 52,
            rooms: group(9, &[52]).rooms,
        };
        state.apply(&change);
        assert_eq!(session.observe(&state, &change, &mut saved), vec![removed]);
        assert!(!session.has_dormant_reader(&state, &saved, removed));
        step(&mut session, &mut state, &mut saved, Event::ChatGroups(vec![
            group(9, &[52, 51]), same_name,
        ]));
        assert_eq!(saved.entries(11), &[other]); // neither removed nor closed comes back
        assert!(!fresh_waiting.permits(&session, &state, &saved, scope, 2, other_item));
        let fresh = View::request(&session, &state, &saved, scope, 2, 3).unwrap();
        assert_eq!(fresh.items(&session, &state, &saved, scope, 2).iter()
            .map(|item| item.target).collect::<Vec<_>>(), vec![other]);
        assert!(state.group_messages.is_empty()); // snapshot never opened or loaded any chat
    }

    #[test]
    fn m46q_duplicate_group_snapshot_does_not_retire_current_reader_by_row_order() {
        let current = Target::Group(50, 51);
        let sibling = Target::Group(60, 51);
        for reversed in [false, true] {
            let (mut state, mut session, mut saved) =
                (State::default(), Session::default(), Saved::default());
            enable(&mut saved, 11);
            let scope = login(&mut session, &mut state, &mut saved, 11, 7);
            let original = group(9, &[51, 52]);
            let mut other = group(12, &[51]);
            other.id = 60;
            step(&mut session, &mut state, &mut saved,
                Event::ChatGroups(vec![original.clone(), other.clone()]));
            for target in [sibling, current] {
                let rev = saved.revision();
                assert!(session.record(&state, &mut saved, scope, rev, target));
            }
            let pos = ReaderPosition { pos: 42.0, anchors: [None; 4] };
            session.remember_reader(&state, &saved, current, Some(pos));
            let old_view = View::request(&session, &state, &saved, scope, 1, 1).unwrap();
            let old_item = old_view.items(&session, &state, &saved, scope, 1)[0];
            assert_eq!(old_item.target, current);
            assert_eq!(session.reader_position(&state, &saved, current), Some(pos));

            let misleading = group(10, &[52]);
            let mut rows = vec![misleading, original.clone()];
            if reversed { rows.reverse(); }
            rows.insert(1, other.clone());
            let duplicated = Event::ChatGroups(rows);
            state.apply(&duplicated);
            assert!(!state.group_text_roster.contains_key(&50));
            assert!(session.observe(&state, &duplicated, &mut saved).is_empty(),
                "ambiguous roster must not permanently remove the active local bookmark");
            assert_eq!(saved.entries(11), &[current, sibling]);
            assert!(session.has_dormant_reader(&state, &saved, current));
            assert_eq!(session.reader_position(&state, &saved, current), None);
            assert!(!old_view.permits(&session, &state, &saved, scope, 1, old_item));
            let unknown = View::request(&session, &state, &saved, scope, 1, 2).unwrap();
            assert_eq!(unknown.items(&session, &state, &saved, scope, 1).iter()
                .map(|item| item.target).collect::<Vec<_>>(), vec![sibling]);

            let mut reordered = original;
            reordered.rooms.reverse();
            step(&mut session, &mut state, &mut saved,
                Event::ChatGroups(vec![other, reordered]));
            assert_eq!(session.reader_position(&state, &saved, current), Some(pos));
            assert!(!unknown.permits(&session, &state, &saved, scope, 1, old_item));
            let fresh = View::request(&session, &state, &saved, scope, 1, 3).unwrap();
            assert_eq!(fresh.items(&session, &state, &saved, scope, 1).iter()
                .map(|item| item.target).collect::<Vec<_>>(), vec![current, sibling]);
            assert!(state.group_messages.is_empty());
        }
    }

    #[test]
    fn m46q_unique_join_change_after_duplicate_retires_cold_bookmark() {
        let (mut state, mut session, mut saved) =
            (State::default(), Session::default(), Saved::default());
        enable(&mut saved, 11);
        let scope = login(&mut session, &mut state, &mut saved, 11, 7);
        let prior = Target::Group(50, 51);
        let rev = saved.revision();
        assert!(saved.record(11, rev, prior)); // persisted local ID; no reader this launch
        let original = group(9, &[51]);
        let changed = group(10, &[51]);
        step(&mut session, &mut state, &mut saved, Event::ChatGroups(vec![original.clone()]));
        let first = View::request(&session, &state, &saved, scope, 1, 1).unwrap();
        assert_eq!(first.items(&session, &state, &saved, scope, 1).len(), 1);
        step(&mut session, &mut state, &mut saved,
            Event::ChatGroups(vec![original, changed.clone()]));
        assert_eq!(saved.entries(11), &[prior]);
        let uncertain = View::request(&session, &state, &saved, scope, 1, 2).unwrap();
        assert!(uncertain.items(&session, &state, &saved, scope, 1).is_empty());

        let rejoined = Event::ChatGroups(vec![changed]);
        state.apply(&rejoined);
        assert_eq!(session.observe(&state, &rejoined, &mut saved), vec![prior]);
        assert!(saved.entries(11).is_empty());
        let next = View::request(&session, &state, &saved, scope, 1, 3).unwrap();
        assert!(next.items(&session, &state, &saved, scope, 1).is_empty());
        assert!(state.group_messages.is_empty());
    }

    #[test]
    fn m48y_restore_dedupes_same_ids_and_never_transfers_selection_between_owners() {
        let room = Target::Group(50, 51);
        let other_room = Target::Group(50, 52);
        let dm = Target::Friend(51);
        let mut saved: Saved = serde_json::from_value(serde_json::json!({
            "accounts": {
                "11": [
                    {"Group":[50,51]}, {"Friend":51}, {"Group":[50,51]},
                    {"Group":[50,52]}, {"Friend":11}, {"Friend":51}
                ],
                "12": [{"Group":[50,51]}, {"Group":[50,51]}]
            }
        })).unwrap();
        assert_eq!(saved.entries(11), &[room, dm, other_room]);
        assert_eq!(saved.entries(12), &[room]);

        let (mut state, mut session) = (State::default(), Session::default());
        let a = login(&mut session, &mut state, &mut saved, 11, 7);
        let roster = || Event::ChatGroups(vec![group(9, &[51, 52])]);
        step(&mut session, &mut state, &mut saved, roster());
        let mut old = View::request(&session, &state, &saved, a, 1, 1).unwrap();
        let rows = old.items(&session, &state, &saved, a, 1);
        // The numeric ID shared with the room does not confer DM authority.
        assert_eq!(rows.iter().map(|row| row.target).collect::<Vec<_>>(), vec![room, other_room]);
        let stale = rows[0];
        assert!(old.permits(&session, &state, &saved, a, 1, stale));

        let b = login(&mut session, &mut state, &mut saved, 12, 8);
        step(&mut session, &mut state, &mut saved, roster());
        let fresh_b = View::request(&session, &state, &saved, b, 1, 1).unwrap();
        let own = fresh_b.items(&session, &state, &saved, b, 1);
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].target, room);
        assert!(fresh_b.permits(&session, &state, &saved, b, 1, own[0]));
        assert!(!fresh_b.permits(&session, &state, &saved, b, 1, stale));
        assert!(!old.close(&session, &state, &mut saved, b, 1, stale));

        let leave = Event::ChatGroupRemoved(50);
        state.apply(&leave);
        assert_eq!(session.observe(&state, &leave, &mut saved), vec![room]);
        step(&mut session, &mut state, &mut saved, roster());
        assert!(saved.entries(12).is_empty());
        assert!(!fresh_b.permits(&session, &state, &saved, b, 1, own[0]));
        assert_eq!(saved.entries(11), &[room, dm, other_room]);

        let a_again = login(&mut session, &mut state, &mut saved, 11, 9);
        step(&mut session, &mut state, &mut saved, roster());
        let restored = View::request(&session, &state, &saved, a_again, 1, 1).unwrap();
        let new_item = restored.items(&session, &state, &saved, a_again, 1)[0];
        assert_eq!(new_item.target, room);
        assert!(restored.permits(&session, &state, &saved, a_again, 1, new_item));
        assert!(!restored.permits(&session, &state, &saved, a_again, 1, stale));
        assert!(state.chats.is_empty() && state.group_messages.is_empty());
    }

    #[test]
    fn m48y_restore_continuous_visit_cannot_rearm_a_withdrawn_selection() {
        let (mut state, mut session, mut saved) =
            (State::default(), Session::default(), Saved::default());
        enable(&mut saved, 11);
        let scope = login(&mut session, &mut state, &mut saved, 11, 7);
        let roster = group(9, &[51]);
        let room = Target::Group(50, 51);
        step(&mut session, &mut state, &mut saved, Event::ChatGroups(vec![roster.clone()]));
        let revision = saved.revision();
        assert!(session.record(&state, &mut saved, scope, revision, room));
        let revision = saved.revision();
        let mut old = View::request(&session, &state, &saved, scope, 1, 1).unwrap();
        let stale = old.items(&session, &state, &saved, scope, 1)[0];
        assert!(old.permits(&session, &state, &saved, scope, 1, stale));

        // The actor can drain both updates before the next paint. Temporary
        // ambiguity withdraws authority but must not delete a dormant tab.
        step(&mut session, &mut state, &mut saved,
            Event::ChatGroups(vec![roster.clone(), group(9, &[52])]));
        assert_eq!(saved.entries(11), &[room]);
        assert!(!old.permits(&session, &state, &saved, scope, 1, stale));
        step(&mut session, &mut state, &mut saved, Event::ChatGroups(vec![roster]));
        assert_eq!(saved.revision(), revision);
        assert!(old.items(&session, &state, &saved, scope, 1).is_empty());
        assert!(!old.permits(&session, &state, &saved, scope, 1, stale));
        assert!(!old.close(&session, &state, &mut saved, scope, 1, stale));

        let fresh = View::request(&session, &state, &saved, scope, 1, 2).unwrap();
        let items = fresh.items(&session, &state, &saved, scope, 1);
        assert_eq!(items.len(), 1);
        assert!(items[0] == stale); // same witness, new explicit view
        assert!(fresh.permits(&session, &state, &saved, scope, 1, items[0]));
        assert!(state.chats.is_empty() && state.group_messages.is_empty());
    }
}
