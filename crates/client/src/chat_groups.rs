//! Steam group chats (`ChatRoom` unified service): loading groups, channels,
//! members, history, invites, reactions, and moderation.

use crate::{Event, Sink};
use model::{
    AppId, ChatGroup, ChatGroupMember, ChatRole, ChatRoleActions, ChatRoomChannel, ChatRoomId, GroupBanInfo, GroupChatId, GroupInviteInfo,
    GroupInviteLink, GroupInviteRef, GroupMessage, GroupServerMessage, MessageReaction, Persona, PersonaState, SteamId, account_to_steam_id,
    steam_id_to_account,
};
use net::{Connection, emsg};
use proto::*;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Arc, Mutex};

/// One authenticated session's ChatRoom subscription and voice membership.
#[derive(Clone)]
pub struct ActiveGroups {
    state: Arc<Mutex<GroupSubscriptions>>,
    changed: tokio::sync::watch::Sender<()>,
}

#[derive(Default)]
struct GroupSubscriptions {
    interested: BTreeSet<GroupChatId>,
    voice_rooms: BTreeMap<GroupChatId, BTreeMap<ChatRoomId, VoiceRoomRoster>>,
    history: BTreeMap<GroupChatId, TextHistoryRooms>,
    history_barrier: BTreeMap<GroupChatId, u64>,
    history_view: Option<(GroupChatId, ChatRoomId, u64)>,
    history_view_order: u64,
    // Authenticated membership identity is distinct from a reused room ID.
    members: BTreeMap<GroupChatId, MemberEpoch>,
    member_views: BTreeMap<GroupChatId, MemberListView>,
    revision: u64,
    // Supersede invitation reads only for the affected group or a disconnect.
    invite_generation: u64,
    invite_barriers: BTreeMap<GroupChatId, u64>,
    invite_disconnect: u64,
    retired: bool,
    group_friends: Option<BTreeSet<SteamId>>,
    // One active group call per authenticated actor. The callback may only
    // revoke its own capture/egress; it never takes the registry lock.
    live_capture: Option<(GroupChatId, ChatRoomId, u64, Box<dyn Fn() + Send + Sync>)>,
}

// Separate display-readback version from the existing Join/Leave lease.
// A fresh publication gets a fresh process-local token even if membership
// is identical; neither serialization, media packets nor a reused room ID
// can recreate the original read witness.
struct VoiceRoomRoster {
    lease: u64,
    version: u64,
    members: Vec<u32>,
}

// The wire view_id stays stable per group, so a refresh replaces the server's
// view instead of growing subscriptions. Its echoed client change identifies
// the particular request, even after reopening the same group or connection.
struct MemberListView {
    order: u64,
    client_change: Option<i32>,
    server_change: Option<i32>,
}

fn next_member_view_change() -> Option<i32> {
    use std::sync::atomic::{AtomicI32, Ordering};
    static NEXT: AtomicI32 = AtomicI32::new(1);
    NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next| next.checked_add(1)).ok()
}

fn next_voice_roster_version() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1)).unwrap_or(0)
}

fn voice_roster_members(ids: &[u32]) -> Vec<u32> {
    let mut members: Vec<_> = ids.iter().copied().filter(|id| *id != 0).collect();
    members.sort_unstable();
    members.dedup();
    members
}

impl VoiceRoomRoster {
    fn corroborates(&self, room: &ChatRoomChannel) -> bool {
        room.voice_allowed && self.lease != 0 && self.version != 0 && room.voice_roster_version == self.version
            && voice_roster_members(&room.members_in_voice) == self.members
    }
}

fn stamp_voice_roster(rooms: &mut [ChatRoomChannel], live: Option<&BTreeMap<ChatRoomId, VoiceRoomRoster>>) {
    let mut seen = BTreeSet::new();
    let duplicates: BTreeSet<_> = rooms.iter().filter_map(|room| (!seen.insert(room.id)).then_some(room.id)).collect();
    for room in rooms {
        room.voice_roster_version = 0;
        if room.id == 0 || !room.voice_allowed || duplicates.contains(&room.id) { continue; }
        if let Some(read) = live.and_then(|roster| roster.get(&room.id))
            && voice_roster_members(&room.members_in_voice) == read.members {
            room.voice_roster_version = read.version;
        }
    }
}

#[derive(PartialEq, Eq)]
struct MemberEpoch {
    joined: u32,
    rank: i32,
    default_role: u64,
    roles: BTreeSet<u64>,
    chat_policy: BTreeSet<(u64, bool)>,
}

impl From<&ChatGroup> for MemberEpoch {
    fn from(group: &ChatGroup) -> Self {
        Self { joined: group.time_joined, rank: group.my_rank, default_role: group.default_role_id,
            roles: group.my_role_ids.iter().copied().collect(),
            // Change detection only, never infer voice admission from text permission.
            chat_policy: group.role_actions.iter().map(|a| (a.role_id, a.can_chat)).collect() }
    }
}

// Never use a voice lease or an invitation/preview as text-history authority.
// The join and room floors share the original pre-enqueue community clock.
#[derive(Clone, PartialEq, Eq)]
struct TextRoleIdentity {
    joined: u32,
    rank: i32,
    roles: BTreeSet<u64>,
    default_role: u64,
    grants: Vec<(u64, bool)>,
}

impl TextRoleIdentity {
    fn new(g: &ChatGroup) -> Self {
        Self::for_grant(g, |a| a.can_view_history)
    }
    fn for_grant(g: &ChatGroup, grant: fn(&ChatRoleActions) -> bool) -> Self {
        let mut grants: Vec<_> = g.role_actions.iter().map(|a| (a.role_id, grant(a))).collect();
        grants.sort_unstable();
        Self { joined: g.time_joined, rank: g.my_rank, roles: g.my_role_ids.iter().copied().collect(),
            default_role: g.default_role_id, grants }
    }
    fn header(&mut self, update: &ChatGroup) {
        self.header_grant(update, |a| a.can_view_history);
    }
    fn header_grant(&mut self, update: &ChatGroup, grant: fn(&ChatRoleActions) -> bool) {
        // Header-only updates carry no authenticated role assignment. Preserve
        // the signed assignment, never substitute an invited/preview actor.
        if update.default_role_id != 0 { self.default_role = update.default_role_id; }
        if !update.role_actions.is_empty() {
            self.grants = update.role_actions.iter().map(|a| (a.role_id, grant(a))).collect();
            self.grants.sort_unstable();
        }
    }
    fn allows(&self) -> bool {
        if self.joined == 0 || !matches!(self.rank, 20 | 30 | 40 | 50) { return false; }
        if self.rank == 50 { return true; }
        !self.grants.windows(2).any(|w| w[0].0 == w[1].0) && self.grants.iter().any(|(role, can)|
            *role != 0 && *can && (self.roles.contains(role) || (self.roles.is_empty() && *role == self.default_role)))
    }
}

pub(crate) fn confirmed_room_history(group: &ChatGroup, room: ChatRoomId) -> bool {
    exact_room(group, room, false) && TextRoleIdentity::new(group).allows()
}

pub(crate) fn readable_text_rooms(group: &ChatGroup) -> BTreeSet<ChatRoomId> {
    if !TextRoleIdentity::new(group).allows() { return BTreeSet::new(); }
    unique_text_rooms(&group.rooms)
}

pub(crate) fn unique_text_rooms(rooms: &[ChatRoomChannel]) -> BTreeSet<ChatRoomId> {
    let mut seen = BTreeSet::new();
    let mut keep = BTreeSet::new();
    for r in rooms {
        if !seen.insert(r.id) { keep.remove(&r.id); }
        else if r.id != 0 && !r.voice_allowed { keep.insert(r.id); }
    }
    keep
}

#[derive(Clone)]
struct TextHistoryRooms {
    detail_order: u64,
    member: TextRoleIdentity,
    rooms: BTreeMap<ChatRoomId, u64>,
    // Only installed by the authenticated GetMy response with a matching joined user row.
    posting: Option<PostingRooms>,
    channel_admin: TextRoleIdentity,
    channel_admin_generation: u64,
    management: ManagementAuthority,
}

impl TextHistoryRooms {
    fn replace(&mut self, rooms: &[ChatRoomChannel]) {
        replace_room_floors(&mut self.rooms, rooms);
    }
    fn update_channel_admin(&mut self, policy: TextRoleIdentity) {
        if self.channel_admin != policy {
            self.channel_admin = policy;
            self.channel_admin_generation = crate::session::community_order();
        }
    }
    fn policy_changed(&mut self, member: TextRoleIdentity) {
        if member != self.member {
            self.member = member;
            let floor = crate::session::community_order();
            self.rooms.values_mut().for_each(|v| *v = floor);
        }
    }
}

fn replace_room_floors(floors: &mut BTreeMap<ChatRoomId, u64>, rooms: &[ChatRoomChannel]) {
    let old = std::mem::take(floors);
    let next = crate::session::community_order();
    *floors = unique_text_rooms(rooms).into_iter().map(|id| {
        (id, old.get(&id).copied().unwrap_or(next))
    }).collect();
}

#[derive(Clone)]
struct PostingRooms {
    policy: TextRoleIdentity,
    rooms: BTreeMap<ChatRoomId, u64>,
    since: u64,
}

impl PostingRooms {
    fn install(slot: &mut Option<Self>, group: &ChatGroup) {
        let policy = TextRoleIdentity::for_grant(group, |a| a.can_chat);
        let entry = slot.get_or_insert_with(|| Self {
            policy: policy.clone(), rooms: Default::default(), since: crate::session::community_order(),
        });
        entry.set_policy(policy);
        replace_room_floors(&mut entry.rooms, &group.rooms);
    }

    fn set_policy(&mut self, policy: TextRoleIdentity) {
        if self.policy != policy {
            self.policy = policy;
            self.since = crate::session::community_order();
        }
    }

    // A detail/preview response cannot create a write grant or add a room.
    // Confirmed denial, an ambiguous personal row or a changed rank retires old work.
    fn narrow(&mut self, group: &ChatGroup, me: SteamId) {
        let rooms = unique_text_rooms(&group.rooms);
        self.rooms.retain(|id, _| rooms.contains(id));
        let mut policy = self.policy.clone();
        policy.header_grant(group, |a| a.can_chat);
        let mut mine = group.members.iter().filter(|m| m.steam_id == me);
        if let Some(m) = mine.next() {
            policy.rank = if mine.next().is_none() { m.rank } else { 0 };
            policy.roles = m.role_ids.iter().copied().collect();
        }
        if !self.policy.allows() && policy.allows() { return; }
        self.set_policy(policy);
    }

    fn generation(&self, room: ChatRoomId) -> Option<u64> {
        if !self.policy.allows() { return None; }
        self.rooms.get(&room).map(|v| (*v).max(self.since))
    }
}

// Even when a group ID is reused or a privilege is revoked then restored,
// the original management command must not borrow the new grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManagementKind { Leave, Save, Header, Channel, Invite, Kick, Ban, Message }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ManagementTarget {
    kind: ManagementKind,
    group: GroupChatId,
    room: Option<ChatRoomId>,
}

impl ManagementTarget {
    pub(crate) fn for_command(command: &crate::Command) -> Option<Self> {
        use crate::Command::*;
        use ManagementKind::*;
        let (kind, group, room) = match command {
            LeaveChatGroup { group_id } => (Leave, *group_id, None),
            SaveChatGroup { group_id, .. } => (Save, *group_id, None),
            RenameChatGroup { group_id, .. } | SetChatGroupTagline { group_id, .. } => (Header, *group_id, None),
            CreateChatChannel { group_id, .. } => (Channel, *group_id, None),
            RenameChatChannel { group_id, chat_id, .. } | DeleteChatChannel { group_id, chat_id } =>
                (Channel, *group_id, Some(*chat_id)),
            InviteToChatGroup { group_id, chat_id, .. } | CreateGroupInviteLink { group_id, chat_id, .. } =>
                (Invite, *group_id, *chat_id),
            LoadGroupInviteLinks { group_id } | DeleteGroupInviteLink { group_id, .. } => (Invite, *group_id, None),
            KickGroupMember { group_id, .. } => (Kick, *group_id, None),
            BanGroupMember { group_id, .. } | LoadGroupBanList { group_id } => (Ban, *group_id, None),
            DeleteGroupMessages { group_id, chat_id, .. } => (Message, *group_id, Some(*chat_id)),
            GroupScoped(request) => return Self::for_scoped(&request.action),
            _ => return None,
        };
        Some(Self { kind, group, room })
    }

    fn for_scoped(action: &crate::GroupAction) -> Option<Self> {
        match action {
            crate::GroupAction::InviteFriend { group_id, chat_id, .. } =>
                Some(Self { kind: ManagementKind::Invite, group: *group_id, room: *chat_id }),
            crate::GroupAction::CreateVoiceChannel { group_id, .. } =>
                Some(Self { kind: ManagementKind::Channel, group: *group_id, room: None }),
            _ => None, // resolving, joining or creating a group does not target a current administrator grant
        }
    }
}

const ADMIN_GRANTS: [fn(&ChatRoleActions) -> bool; 4] = [
    |a| a.can_change_tagline_avatar_name, |a| a.can_invite, |a| a.can_kick, |a| a.can_ban,
];

#[derive(Clone, PartialEq, Eq)]
struct ManagementAuthority {
    generation: u64,
    owner: SteamId,
    saved: bool,
    grants: [TextRoleIdentity; 4],
    // Keep a room incarnation separate from the group grant. A legitimate
    // Group-level create must not invalidate its own success by adding a room.
    rooms: BTreeMap<ChatRoomId, ManagementRoom>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ManagementRoom { voice: bool, generation: u64 }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ManagementGeneration { group: u64, channel_admin: u64, room: Option<u64> }

impl ManagementAuthority {
    fn confirmed(g: &ChatGroup, contradicted: bool) -> Self {
        let mut grants = ADMIN_GRANTS.map(|f| TextRoleIdentity::for_grant(g, f));
        if contradicted { for grant in &mut grants { grant.rank = 0; } }
        Self { generation: crate::session::community_order(), owner: g.owner_id,
            saved: g.is_saved(), grants, rooms: Self::exact_rooms(&g.rooms, &BTreeMap::new()) }
    }

    fn exact_rooms(rooms: &[ChatRoomChannel], previous: &BTreeMap<ChatRoomId, ManagementRoom>)
        -> BTreeMap<ChatRoomId, ManagementRoom>
    {
        let mut seen = BTreeSet::new();
        let mut exact = BTreeMap::new();
        for room in rooms.iter().filter(|room| room.id != 0) {
            if seen.insert(room.id) {
                let entry = previous.get(&room.id).filter(|entry| entry.voice == room.voice_allowed).copied()
                    .unwrap_or_else(|| ManagementRoom { voice: room.voice_allowed, generation: crate::session::community_order() });
                exact.insert(room.id, entry);
            } else { exact.remove(&room.id); }
        }
        exact
    }

    fn update(&mut self, mut next: Self) {
        if self.owner == next.owner && self.saved == next.saved && self.grants == next.grants {
            next.generation = self.generation;
        } else {
            next.generation = crate::session::community_order();
        }
        for (id, room) in &mut next.rooms {
            if let Some(old) = self.rooms.get(id).filter(|old| old.voice == room.voice) {
                room.generation = old.generation;
            }
        }
        *self = next;
    }

    fn observe(&mut self, g: &ChatGroup, own: Option<&ChatGroupMember>, denied: bool, detail: bool) {
        let mut next = self.clone();
        if g.owner_id != 0 { next.owner = g.owner_id; }
        if g.is_saved() { next.saved = true; }
        for (grant, f) in next.grants.iter_mut().zip(ADMIN_GRANTS) {
            let original = grant.clone();
            grant.header_grant(g, f);
            if denied { grant.rank = 0; }
            else if let Some(mine) = own {
                grant.rank = mine.rank;
                grant.roles = mine.role_ids.iter().copied().collect();
            }
            // Partial packets may narrow, never turn a denied authority into
            // a new grant. A signed GetMy roster is the sole regrant point.
            if !original.allows() && grant.allows() { *grant = original; }
        }
        if detail { next.rooms = Self::exact_rooms(&g.rooms, &self.rooms); }
        self.update(next);
    }
}

impl GroupSubscriptions {
    fn management_generation(&self, target: ManagementTarget) -> Option<ManagementGeneration> {
        use ManagementKind::*;
        let h = self.history.get(&target.group)?;
        let m = &h.management;
        let identity = &m.grants[0];
        if self.retired || target.group == 0 || identity.joined == 0
            || !matches!(identity.rank, 20 | 30 | 40 | 50)
            || self.members.get(&target.group).is_none_or(|row| row.joined != identity.joined)
        {
            return None;
        }
        let room = if let Some(room) = target.room {
            let entry = m.rooms.get(&room)?;
            if matches!(target.kind, Message | Invite) && entry.voice { return None; }
            Some(entry.generation)
        } else { None };
        let allowed = match target.kind {
            // A regular joined member may leave or delete their own message.
            // The server retains the existing per-message/author decision.
            Leave | Message => true,
            Save => !m.saved,
            Header => m.grants[0].allows(),
            Channel => h.channel_admin.allows(),
            Invite => m.grants[1].allows(),
            Kick => m.grants[2].allows(),
            Ban => m.grants[3].allows(),
        };
        allowed.then_some(ManagementGeneration { group: m.generation, room,
            channel_admin: if target.kind == Channel { h.channel_admin_generation } else { 0 } })
    }
}

#[derive(Clone, Copy, Debug)]
enum ManagementPhase {
    Queued(ManagementGeneration),
    Leaving { joined: u32 },
    ChannelRemoved(ManagementGeneration),
}

/// Carries no credentials or payload; a weak binding never prolongs a login.
#[derive(Clone, Debug)]
pub(crate) struct GroupManagementTicket {
    origin: std::sync::Weak<TextSession>,
    owner: SteamId,
    epoch: u64,
    target: ManagementTarget,
    since: u64,
    phase: ManagementPhase,
}

impl GroupManagementTicket {
    pub(crate) fn admits(&self, current: Option<&Arc<TextSession>>, owner: SteamId, epoch: u64) -> bool {
        self.owner == owner && self.epoch == epoch
            && current.is_some_and(|s| self.origin.ptr_eq(&Arc::downgrade(s)))
            && self.with_current(|_, _| ()).is_some()
    }

    fn current_in(&self, roster: &GroupSubscriptions) -> bool {
        let group = self.target.group;
        match self.phase {
            ManagementPhase::Queued(generation) => roster.management_generation(self.target) == Some(generation)
                && (self.target.kind != ManagementKind::Channel || self.target.room.is_none()
                    || roster.invite_current(group, self.since)),
            ManagementPhase::Leaving { joined } => roster.invite_current(group, self.since)
                && !roster.history.contains_key(&group) && roster.members.get(&group).is_some_and(|m| m.joined == joined),
            ManagementPhase::ChannelRemoved(generation) =>
                roster.management_generation(ManagementTarget { room: None, ..self.target }) == Some(generation)
                    && self.target.room.is_some_and(|room| !roster.history[&group].management.rooms.contains_key(&room)),
        }
    }

    fn with_current<T>(&self, f: impl FnOnce(&TextSession, &mut GroupSubscriptions) -> T) -> Option<T> {
        let session = self.origin.upgrade()?;
        let mut roster = session.active.state.lock().ok()?;
        if session.owner != self.owner || session.epoch != self.epoch
            || !session.management_transport_live() || !self.current_in(&roster)
        {
            return None;
        }
        Some(f(&session, &mut roster))
    }

    // request_with sends on the first poll. Check the exact original stamp
    // at every poll and do not hold the registry lock across Pending.
    async fn call<F: std::future::Future>(&self, call: F) -> Option<F::Output> {
        self.call_guarded(call, |_| true, |_| true).await
    }

    async fn call_guarded<F: std::future::Future>(&self, call: F,
        before_each: impl Fn(&GroupSubscriptions) -> bool, first: impl FnOnce(&GroupSubscriptions) -> bool,
    ) -> Option<F::Output> {
        use std::task::Poll;
        let mut call = std::pin::pin!(call);
        let mut first = Some(first);
        std::future::poll_fn(|cx| self.with_current(|_, roster| {
            if !before_each(roster) || first.take().is_some_and(|check| !check(roster)) {
                Poll::Ready(None)
            } else {
                call.as_mut().poll(cx).map(Some)
            }
        }).unwrap_or(Poll::Ready(None))).await
    }

    pub(crate) fn still_current(&self) -> bool { self.with_current(|_, _| ()).is_some() }

    fn same_readback_membership(&self, group: &ChatGroup) -> bool {
        self.with_current(|_, state| group.id == self.target.group && state.members
            .get(&group.id).is_some_and(|member| group.time_joined != 0 && member.joined == group.time_joined))
            .unwrap_or(false)
    }

    fn publish(&self, sink: &Sink, event: Event) {
        self.with_current(|_, _| {
            sink(Event::GroupManagement(GroupManagementReceipt { stamp: self.clone(), event: Box::new(event) }));
        });
    }

    fn begin_leave(&self) -> Option<Self> {
        self.with_current(|_, state| {
            let mut next = self.clone();
            let group = self.target.group;
            let joined = state.members[&group].joined;
            state.begin_group_leave(group);
            next.since = state.invite_generation;
            next.phase = ManagementPhase::Leaving { joined };
            next
        })
    }

    fn confirm_channel_delete(&self) -> Option<(Self, u64, Vec<GroupChatId>)> {
        let ManagementPhase::Queued(generation) = self.phase else { return None };
        let room = self.target.room?;
        self.with_current(|session, state| {
            let (revision, all) = ActiveGroups::confirm_channel_delete_locked(state, &session.active.changed,
                ChannelDeleteScope { group: self.target.group, room, since: self.since,
                    admin_generation: generation.channel_admin })?;
            let mut next = self.clone();
            next.phase = ManagementPhase::ChannelRemoved(ManagementGeneration { room: None, ..generation });
            Some((next, revision, all))
        }).flatten()
    }

    fn report_error(&self, sink: &Sink, error: String) {
        self.with_current(|_, _| sink(Event::Error(error)));
    }

    fn confirm_leave(&self, sink: &Sink) {
        self.with_current(|session, state| {
            let group = self.target.group;
            state.forget_group(group, true, &session.active.changed);
            // Keep the existing route/composer notification. Serialize its
            // FIFO enqueue with removal and any later accepted membership.
            sink(Event::ChatGroupRemoved(group));
        });
    }
}

/// A local acknowledgment may wait in the UI mailbox after the actor check.
/// Only this module can attach a result to its original authenticated origin.
#[derive(Clone)]
pub struct GroupManagementReceipt {
    stamp: GroupManagementTicket,
    event: Box<Event>,
}

impl std::fmt::Debug for GroupManagementReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroupManagementReceipt").field("target", &self.stamp.target).finish_non_exhaustive()
    }
}

impl GroupManagementReceipt {
    pub(crate) fn apply(&self, owner: SteamId, epoch: u64, consume: impl FnOnce(&Event)) {
        if owner == self.stamp.owner && epoch == self.stamp.epoch {
            self.stamp.with_current(|_, _| consume(&self.event));
        }
    }
}

// One binding per engine, not a global account lookup. A caller
// captures the exact grant before the command enters the actor mailbox. A weak
// origin never keeps a finished/replaced login alive or switches to its successor.
#[derive(Clone, Default)]
pub(crate) struct TextOutbox(Arc<Mutex<std::sync::Weak<TextSession>>>);

pub(crate) struct TextSession {
    active: ActiveGroups,
    owner: SteamId,
    epoch: u64,
    conn: Connection,
    #[cfg(test)]
    test_management_live: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl TextSession {
    fn management_transport_live(&self) -> bool {
        #[cfg(test)]
        if let Some(live) = &self.test_management_live {
            // Tests poll a supplied future, never open this inert connection.
            return live.load(std::sync::atomic::Ordering::Acquire);
        }
        group_transport_current(&self.conn, self.owner)
    }
}

pub(crate) struct TextTicket {
    origin: std::sync::Weak<TextSession>,
    group: GroupChatId,
    room: ChatRoomId,
    generation: u64,
}

impl TextOutbox {
    #[cfg(test)]
    pub(crate) fn install_management_fixture(&self, active: &ActiveGroups, owner: SteamId, epoch: u64,
        live: Arc<std::sync::atomic::AtomicBool>) -> Arc<TextSession>
    {
        let session = Arc::new(TextSession { active: active.clone(), owner, epoch,
            conn: Connection::closed(), test_management_live: Some(live) });
        *self.0.lock().unwrap() = Arc::downgrade(&session);
        session
    }

    pub(crate) fn bind(&self, active: &ActiveGroups, conn: &Connection, owner: SteamId, epoch: u64, live: bool)
        -> Option<Arc<TextSession>>
    {
        let current = (live && group_transport_current(conn, owner)).then(|| Arc::new(TextSession {
            active: active.clone(), owner, epoch, conn: conn.clone(),
            #[cfg(test)]
            test_management_live: None,
        }));
        *self.0.lock().ok()? = current.as_ref().map(Arc::downgrade).unwrap_or_default();
        current
    }

    pub(crate) fn management_ticket(&self, target: ManagementTarget) -> Option<GroupManagementTicket> {
        let origin = self.0.lock().ok()?.clone();
        let session = origin.upgrade()?;
        let roster = session.active.state.lock().ok()?;
        if session.owner == 0 || session.epoch == 0 || !session.management_transport_live() { return None; }
        let generation = roster.management_generation(target)?;
        Some(GroupManagementTicket { origin, owner: session.owner, epoch: session.epoch,
            target, since: roster.invite_generation, phase: ManagementPhase::Queued(generation) })
    }

    pub(crate) fn ticket(&self, group: GroupChatId, room: ChatRoomId) -> Option<TextTicket> {
        let origin = self.0.lock().ok()?.clone();
        let session = origin.upgrade()?;
        let roster = session.active.state.lock().ok()?;
        if !group_transport_current(&session.conn, session.owner) { return None; }
        let generation = roster.post_generation(group, room)?;
        Some(TextTicket { origin, group, room, generation })
    }
}

impl TextTicket {
    pub(crate) fn for_owner(&self, owner: SteamId) -> bool {
        self.with_current(|s| s.owner == owner).unwrap_or(false)
    }

    pub(crate) fn admits(&self, current: Option<&Arc<TextSession>>, owner: SteamId, group: GroupChatId, room: ChatRoomId) -> bool {
        current.is_some_and(|s| s.owner == owner && (self.group, self.room) == (group, room)
            && self.origin.ptr_eq(&Arc::downgrade(s))) && self.with_current(|_| ()).is_some()
    }

    pub(crate) fn with_current<T>(&self, f: impl FnOnce(&TextSession) -> T) -> Option<T> {
        let session = self.origin.upgrade()?;
        let roster = session.active.state.lock().ok()?;
        if !group_transport_current(&session.conn, session.owner)
            || roster.post_generation(self.group, self.room) != Some(self.generation) { return None; }
        Some(f(&session))
    }

    // request_with enqueues synchronously on its first poll. Serialize that poll,
    // and delivery of the terminal result, against registry changes. The lock
    // is released at every Pending; never hold it across network I/O or resend.
    async fn dispatch<F: std::future::Future>(&self, call: F, finish: impl FnOnce(F::Output)) -> bool {
        use std::task::Poll;
        let mut call = std::pin::pin!(call);
        let mut finish = Some(finish);
        std::future::poll_fn(|cx| self.with_current(|_| match call.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(result) => {
                if let Some(finish) = finish.take() { finish(result); }
                Poll::Ready(true)
            }
        }).unwrap_or(Poll::Ready(false))).await
    }
}

pub(crate) struct HistoryRead {
    active: ActiveGroups,
    group: GroupChatId,
    room: ChatRoomId,
    membership: u64,
    view: u64,
}

impl HistoryRead {
    pub(crate) fn turn(&self) -> (GroupChatId, ChatRoomId, u64, u64) {
        (self.group, self.room, self.membership, self.view)
    }

    // No await or transport I/O under the roster lock. Removal, policy and
    // view changes serialize against the synchronous page enqueue.
    fn with_current(&self, f: impl FnOnce()) -> bool {
        let Ok(state) = self.active.state.lock() else { return false };
        if state.history_generation(self.group, self.room) != Some(self.membership)
            || state.history_view != Some((self.group, self.room, self.view)) { return false; }
        f();
        true
    }
}

// A channel administration result must not acquire a new grant from a
// reused group or room ID. This scope cannot authorize on the server.
#[derive(Clone, Copy)]
struct ChannelDeleteScope {
    group: GroupChatId,
    room: ChatRoomId,
    since: u64,
    admin_generation: u64,
}

impl GroupSubscriptions {
    fn channel_delete_current(&self, scope: ChannelDeleteScope) -> bool {
        self.invite_current(scope.group, scope.since)
            && scope.room != 0
            && self.members.get(&scope.group).is_some_and(|m| m.joined != 0)
            && self.history.get(&scope.group).is_some_and(|h| {
                h.channel_admin.allows() && h.channel_admin_generation == scope.admin_generation
                    && (h.rooms.contains_key(&scope.room) || self.lease(scope.group, scope.room).is_some())
            })
    }

    fn post_generation(&self, group: GroupChatId, room: ChatRoomId) -> Option<u64> {
        if self.retired { return None; }
        self.history.get(&group)?.posting.as_ref()?.generation(room)
    }

    fn history_generation(&self, group: GroupChatId, room: ChatRoomId) -> Option<u64> {
        let current = self.history.get(&group)?;
        if self.retired || !current.member.allows() { return None; }
        current.rooms.get(&room).copied()
    }

    fn lease(&self, group: GroupChatId, room: ChatRoomId) -> Option<u64> {
        if self.retired { return None; }
        self.voice_rooms.get(&group)?.get(&room).map(|roster| roster.lease)
    }

    fn changed(&mut self, notify: &tokio::sync::watch::Sender<()>) {
        if self.live_capture.as_ref().is_some_and(|(g, r, v, _)| self.lease(*g, *r) != Some(*v))
            && let Some((_, _, _, revoke)) = self.live_capture.take()
        {
            revoke(); // Cut capture before the asynchronous leave is queued.
        }
        notify.send_modify(|_| {});
    }
}

impl Default for ActiveGroups {
    fn default() -> Self {
        let (changed, _) = tokio::sync::watch::channel(());
        Self { state: Default::default(), changed }
    }
}

type HistoryViews = BTreeMap<(SteamId, u64), std::sync::Weak<Mutex<GroupSubscriptions>>>;

fn history_views() -> &'static Mutex<HistoryViews> {
    static VIEWS: std::sync::OnceLock<Mutex<HistoryViews>> = std::sync::OnceLock::new();
    VIEWS.get_or_init(Default::default)
}

// The GUI receives owner+launch_epoch from its existing connection event.
// This weak, transport-specific link can only retire an outstanding visit.
// Never grant membership, expose rows, start a query, or bind by account alone.
pub fn observe_history_navigation(owner: SteamId, epoch: u64, room: Option<(GroupChatId, ChatRoomId)>, revisit: bool) {
    if owner == 0 || epoch == 0 { return; }
    let state = history_views().lock().ok().and_then(|views| views.get(&(owner, epoch))?.upgrade());
    let Some(state) = state else { return };
    let Ok(mut s) = state.lock() else { return };
    if s.retired || !revisit && s.history_view.map(|(g, r, _)| (g, r)) == room { return; }
    let order = crate::session::community_order();
    s.history_view_order = order;
    s.history_view = room.filter(|(g, r)| *g != 0 && *r != 0).map(|(g, r)| (g, r, order));
}

impl crate::GroupHistoryReadTicket {
    pub(crate) fn current(&self) -> bool {
        let state = history_views().lock().ok()
            .and_then(|views| views.get(&(self.owner, self.epoch))?.upgrade());
        state.is_some_and(|state| state.lock().is_ok_and(|s|
            s.history_generation(self.group, self.room) == Some(self.membership)
                && s.history_view == Some((self.group, self.room, self.visit))))
    }
}

impl ActiveGroups {
    pub(crate) fn bind_history_view(&self, owner: SteamId, epoch: u64) {
        if owner == 0 || epoch == 0 { return; }
        if let Ok(mut views) = history_views().lock() {
            views.retain(|_, old| old.strong_count() != 0);
            views.insert((owner, epoch), Arc::downgrade(&self.state));
        }
    }
    pub(crate) fn observe_friends(&self, friends: &std::collections::HashMap<SteamId, model::Relationship>, complete: bool) {
        let mut s = self.state.lock().unwrap();
        if !s.retired && (complete || s.group_friends.is_some()) {
            s.group_friends = Some(friends.iter().filter_map(|(&id, &relation)|
                (relation == model::Relationship::Friend).then_some(id)).collect());
        }
    }
    fn group_live(&self) -> bool { !self.state.lock().unwrap().retired }
    fn current_generation(&self) -> u64 { self.state.lock().unwrap().revision }
    fn invite_generation(&self) -> u64 { self.state.lock().unwrap().invite_generation }
    fn invite_current(&self, group: GroupChatId, since: u64) -> bool {
        self.state.lock().unwrap().invite_current(group, since)
    }
    fn mark_invite_write(&self, group: GroupChatId, since: u64, revision: u64, invitees: &[SteamId],
        control: &crate::GroupControl) -> bool {
        let s = self.state.lock().unwrap();
        s.invite_current(group, since) && s.revision == revision
            && (invitees.is_empty() || s.group_friends.as_ref().is_some_and(|f| invitees.iter().all(|id| f.contains(id))))
            && control.mark_write()
    }
    // Enqueue while holding the same lock that retires membership. Otherwise
    // a check followed by a later sink call can resurrect a removed group.
    fn publish_invite(&self, group: GroupChatId, since: u64, publish: impl FnOnce()) -> bool {
        let s = self.state.lock().unwrap();
        if !s.invite_current(group, since) { return false; }
        publish();
        true
    }
    fn group_write_allowed(&self, revision: Option<u64>, invitees: &[SteamId], control: &crate::GroupControl) -> bool {
        let s = self.state.lock().unwrap();
        !s.retired && revision.is_none_or(|r| r == s.revision)
            && (invitees.is_empty() || s.group_friends.as_ref().is_some_and(|f| invitees.iter().all(|id| f.contains(id))))
            && control.mark_write()
    }
    pub(crate) fn history_request(&self, group: GroupChatId, room: ChatRoomId, order: u64) -> Option<HistoryRead> {
        let mut s = self.state.lock().ok()?;
        if s.retired || order == 0 || order <= s.history_view_order { return None; }
        let membership = s.history_generation(group, room);
        if membership.is_some_and(|born| order <= born) { return None; }
        s.history_view_order = order;
        if !s.history_view.is_some_and(|(g, r, _)| (g, r) == (group, room)) {
            s.history_view = Some((group, room, order));
        }
        let membership = membership?;
        let (_, _, view) = s.history_view?;
        Some(HistoryRead { active: self.clone(), group, room, membership, view })
    }
    // A different group or a direct history selection can precede its first page.
    pub(crate) fn history_left(&self, group: Option<GroupChatId>, order: u64) {
        let mut s = self.state.lock().unwrap();
        if order > s.history_view_order && s.history_view.is_some_and(|(g, _, _)| Some(g) != group) {
            s.history_view_order = order;
            s.history_view = None;
        }
    }

    fn header_updated(&self, group: &ChatGroup, disabled: bool) {
        let mut s = self.state.lock().unwrap();
        s.revision += 1;
        s.record_invite_change(group.id);
        if let Some(h) = s.history.get_mut(&group.id) {
            let mut identity = h.member.clone();
            identity.header(group);
            h.policy_changed(identity);
            let mut admin = h.channel_admin.clone();
            admin.header_grant(group, |a| a.can_create_rename_delete_channel);
            if disabled { admin.rank = 0; }
            h.update_channel_admin(admin);
            h.management.observe(group, None, disabled, false);
            if disabled {
                h.posting = None;
            } else if let Some(post) = &mut h.posting {
                let mut policy = post.policy.clone();
                policy.header_grant(group, |a| a.can_chat);
                post.set_policy(policy);
            }
        }
    }

    fn retire_text_history(&self, group: GroupChatId) {
        let mut s = self.state.lock().unwrap();
        let revision = s.revision;
        s.history_barrier.insert(group, revision);
        s.history.remove(&group);
    }

    // A subscribed preview or a partial detail row may narrow an existing
    // membership, but never creates one. Serialize detail with the UI event.
    fn publish_details(&self, revision: u64, order: u64, me: SteamId, updates: Vec<(ChatGroup, bool)>, sink: &Sink) -> bool {
        Self::publish_details_locked(&mut self.state.lock().unwrap(), revision, order, me, updates, sink)
    }

    fn publish_details_locked(s: &mut GroupSubscriptions, revision: u64, order: u64, me: SteamId,
        updates: Vec<(ChatGroup, bool)>, sink: &Sink,
    ) -> bool {
        if s.retired || s.revision != revision { return false; }
        for (mut group, deny_post) in updates {
            if s.member_views.get(&group.id).is_some_and(|v| order <= v.order) {
                continue;
            }
            if let Some(h) = s.history.get_mut(&group.id) {
                if order <= h.detail_order { continue; }
                h.detail_order = order;
                let mut admin = h.channel_admin.clone();
                admin.header_grant(&group, |a| a.can_create_rename_delete_channel);
                if deny_post {
                    admin.rank = 0;
                } else if let Some(mine) = group.members.iter().find(|m| m.steam_id == me) {
                    admin.rank = mine.rank;
                    admin.roles = mine.role_ids.iter().copied().collect();
                }
                // Detail may narrow confirmed control, not establish new control.
                if h.channel_admin.allows() || !admin.allows() {
                    h.update_channel_admin(admin);
                }
                h.management.observe(&group, group.members.iter().find(|m| m.steam_id == me), deny_post, true);
                if deny_post { h.posting = None; }
                else if let Some(post) = &mut h.posting { post.narrow(&group, me); }
                let mut identity = h.member.clone();
                identity.header(&group);
                if let Some(mine) = group.members.iter().find(|m| m.steam_id == me) {
                    identity.rank = mine.rank;
                    identity.roles = mine.role_ids.iter().copied().collect();
                }
                let changed = identity != h.member
                    || h.rooms.keys().copied().collect::<BTreeSet<_>>() != unique_text_rooms(&group.rooms);
                h.policy_changed(identity);
                h.replace(&group.rooms);
                if changed { s.record_invite_change(group.id); }
            }
            if !group.virtualized_members && let Some(view) = s.member_views.get_mut(&group.id) {
                *view = MemberListView { order, client_change: None, server_change: None };
            }
            // Details may present the current roster only when the existing
            // accepted registry corroborates each exact row in this revision.
            stamp_voice_roster(&mut group.rooms, s.voice_rooms.get(&group.id));
            sink(Event::ChatGroupUpdated(group));
        }
        true
    }

    fn request_member_view(&self, revision: u64, order: u64, group: GroupChatId,
        send: impl FnOnce(&CChatRoomUpdateMemberListViewNotification) -> bool) -> bool {
        let mut s = self.state.lock().unwrap();
        if s.retired || s.revision != revision || group == 0 || !s.interested.contains(&group)
            || s.member_views.get(&group).is_some_and(|v| order <= v.order)
            || s.history.get(&group).is_some_and(|h| order < h.detail_order)
        {
            return false;
        }
        let Some(change) = next_member_view_change() else { return false; };
        let request = CChatRoomUpdateMemberListViewNotification {
            chat_group_id: Some(group),
            view_id: Some(group),
            start: Some(0),
            end: Some(100),
            client_changenumber: Some(change),
            ..Default::default()
        };
        if !send(&request) { return false; }
        s.member_views.insert(group, MemberListView {
            order, client_change: Some(change), server_change: None,
        });
        true
    }

    fn publish_member_view(&self, notification: CChatRoomClientMemberListViewUpdatedNotification,
        sink: &Sink) -> bool {
        let mut s = self.state.lock().unwrap();
        let gid = notification.chat_group_id();
        if s.retired || gid == 0 || notification.view_id != Some(gid) { return false; }
        let Some(observed) = notification.view.as_ref() else { return false; };
        let Some(view) = s.member_views.get_mut(&gid) else { return false; };
        let (Some(client), Some(server)) = (observed.client_changenumber, observed.server_changenumber) else {
            return false;
        };
        if view.client_change != Some(client) || server < 0
            || view.server_change.is_some_and(|old| server <= old)
        {
            return false;
        }
        view.server_change = Some(server);
        let mut personas = notification.subscribed_personas.iter().map(persona_from_proto).collect::<Vec<_>>();
        let mut members = Vec::new();
        for row in &notification.members {
            let acct = row.accountid();
            if let Some(p) = &row.persona {
                personas.push(persona_from_proto(p));
            }
            // In MemberListViewEntry, rank is a sorted list index, not a group rank.
            members.push(ChatGroupMember {
                steam_id: account_to_steam_id(acct),
                account_id: acct,
                rank: 20,
                state: 2,
                time_kick_expire: 0,
                role_ids: Vec::new(),
            });
        }
        // Serialize these readbacks with leave/disconnect/replacement so a
        // validated old worker cannot enqueue after its group was removed.
        if !personas.is_empty() {
            sink(Event::Personas(personas));
        }
        if !members.is_empty() {
            let total = notification.member_summary.as_ref()
                .map(|sum| (i64::from(sum.ingame()) + i64::from(sum.online()) + i64::from(sum.offline()))
                    .clamp(0, i64::from(u32::MAX)) as u32);
            sink(Event::GroupMembersUpdated { group_id: gid, members, total, virtualized: true });
        }
        true
    }

    fn publish_member_summary(&self, group: ChatGroup, sink: &Sink) -> bool {
        let s = self.state.lock().unwrap();
        // A summary push has no local request generation. It can update an
        // exact confirmed membership, but cannot recreate a departed group
        // or install a new membership before the authoritative GetMy roster.
        if s.retired || group.id == 0 || group.time_joined == 0
            || s.members.get(&group.id).is_none_or(|m| m.joined != group.time_joined)
        {
            return false;
        }
        sink(Event::ChatGroupUpdated(group));
        true
    }

    #[cfg(test)]
    fn begin_group_leave(&self, group: GroupChatId) {
        // One fence retires member views and the existing invite/text reads
        // before the asynchronous local leave starts.
        self.state.lock().unwrap().begin_group_leave(group);
    }

    /// Opening or previewing any group is not proof of membership.
    pub(crate) fn allows_voice(&self, group: GroupChatId, room: ChatRoomId) -> bool {
        self.voice_room_lease(group, room).is_some()
    }

    pub(crate) fn voice_room_lease(&self, group: GroupChatId, room: ChatRoomId) -> Option<u64> {
        self.state.lock().unwrap().lease(group, room)
    }

    /// Display-only corroboration against one current room. No lease is
    /// granted or replaced, and no participant identities cross this API.
    pub(crate) fn voice_room_member_count(&self, ticket: model::voice::VoiceRoomTicket,
        observed: &ChatRoomChannel) -> Option<usize>
    {
        let state = self.state.lock().ok()?;
        if state.lease(ticket.group, ticket.room) != Some(ticket.lease) || observed.id != ticket.room { return None; }
        let roster = state.voice_rooms.get(&ticket.group)?.get(&ticket.room)?;
        roster.corroborates(observed).then_some(roster.members.len())
    }

    /// A group aggregate is all-or-nothing across its currently admitted
    /// rooms, under the same registry lock. A partially updated State cannot
    /// display a misleading partial total or double-count a single person.
    pub(crate) fn voice_group_member_count(&self, group: GroupChatId, observed: &[ChatRoomChannel]) -> Option<usize> {
        let state = self.state.lock().ok()?;
        if state.retired || group == 0 { return None; }
        let roster = state.voice_rooms.get(&group)?;
        if roster.is_empty() { return None; }
        let mut members = BTreeSet::new();
        for (&room, live) in roster {
            let mut matches = observed.iter().filter(|channel| channel.id == room);
            let snapshot = matches.next()?;
            if matches.next().is_some() || !live.corroborates(snapshot) { return None; }
            members.extend(live.members.iter().copied());
        }
        Some(members.len())
    }

    /// A queued action never refreshes an originally observed membership lease.
    pub(crate) fn matches_voice_ticket(&self, session: model::voice::VoiceSessionScope,
        ticket: model::voice::VoiceRoomTicket) -> bool {
        ticket.identifies(session) && self.voice_room_lease(ticket.group, ticket.room) == Some(ticket.lease)
    }

    #[cfg(any(test, feature = "desktop-chat-roster-test"))]
    pub(crate) fn test_replace_voice_room(&self, group: u64, room: u64) {
        let revision = self.snapshot_revision();
        assert!(replace_active(self, revision, &[ChatGroup { id: group,
            rooms: vec![ChatRoomChannel { id: room, voice_allowed: true, ..Default::default() }],
            ..Default::default() }]));
    }

    // Use the actual install and stamped synchronous publication, with a
    // synthetic sink instead of any connection or audio subsystem.
    #[cfg(any(test, feature = "desktop-chat-roster-test"))]
    pub(crate) fn test_voice_roster_event(&self, groups: Vec<ChatGroup>) -> Option<Event> {
        let revision = self.snapshot_revision();
        let history_ids = groups.iter().map(|g| g.id).collect();
        if !install_roster(self, revision, &groups, &history_ids) { return None; }
        let (tx, rx) = std::sync::mpsc::channel();
        let sink: Sink = Arc::new(move |event| { let _ = tx.send(event); });
        if !self.publish_voice_snapshot(revision, groups, &sink) { return None; }
        rx.try_recv().ok()
    }

    pub(crate) fn arm_voice_capture_stop(&self, group: GroupChatId, room: ChatRoomId, lease: u64,
        revoke: impl Fn() + Send + Sync + 'static) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.lease(group, room) != Some(lease) { return false; }
        state.live_capture = Some((group, room, lease, Box::new(revoke)));
        true
    }

    /// Lock order: roster, then capture. Revocation and authorization cannot
    /// race a check followed by a microphone grant on another thread.
    pub(crate) fn with_voice_lease(&self, group: GroupChatId, room: ChatRoomId, lease: u64, f: impl FnOnce()) -> bool {
        let state = self.state.lock().unwrap();
        if state.lease(group, room) != Some(lease) { return false; }
        f();
        true
    }

    pub(crate) fn watch_voice_rooms(&self) -> tokio::sync::watch::Receiver<()> {
        self.changed.subscribe()
    }

    /// Closing an authenticated registry is permanent. An old in-flight
    /// roster reply or clone must never grant membership to a new transport.
    pub(crate) fn retire(&self) {
        let mut state = self.state.lock().unwrap();
        if state.retired { return; }
        state.retired = true;
        state.interested.clear();
        state.history.clear();
        state.history_barrier.clear();
        state.members.clear();
        state.member_views.clear();
        state.invite_barriers.clear();
        state.voice_rooms.clear();
        state.group_friends = None;
        state.changed(&self.changed);
        drop(state);
        let here = Arc::downgrade(&self.state);
        if let Ok(mut views) = history_views().lock() {
            views.retain(|_, entry| !entry.ptr_eq(&here) && entry.strong_count() != 0);
        }
    }

    // Enqueue while holding the same lock that retires membership. A
    // completed worker must not check, pause, then restore a departed group.
    fn publish_snapshot(&self, revision: u64, publish: impl FnOnce()) -> bool {
        let state = self.state.lock().unwrap();
        if state.retired || revision != state.revision {
            return false;
        }
        publish();
        true
    }

    // Bind the version to the exact accepted presentation rows before
    // enqueue while the registry revision is still current.
    fn publish_voice_snapshot(&self, revision: u64, mut groups: Vec<ChatGroup>, sink: &Sink) -> bool {
        let state = self.state.lock().unwrap();
        if state.retired || revision != state.revision { return false; }
        for group in &mut groups {
            stamp_voice_roster(&mut group.rooms, state.voice_rooms.get(&group.id));
        }
        sink(Event::ChatGroups(groups));
        true
    }

    fn snapshot_revision(&self) -> u64 {
        let mut state = self.state.lock().unwrap();
        state.revision += 1;
        state.revision
    }

    fn update_voice_rooms(&self, group: GroupChatId, rooms: &[ChatRoomChannel]) -> BTreeMap<ChatRoomId, u64> {
        let mut state = self.state.lock().unwrap();
        // Invalidate in-flight membership reads even if the group is new.
        state.revision += 1;
        state.record_invite_change(group);
        let revision = state.revision;
        if let Some(h) = state.history.get_mut(&group) {
            h.replace(rooms);
            // A push is an authoritative topology change only for a group
            // with an existing signed membership. It cannot grant a role.
            h.management.rooms = ManagementAuthority::exact_rooms(rooms, &h.management.rooms);
            if let Some(post) = &mut h.posting { replace_room_floors(&mut post.rooms, rooms); }
        }
        if let Some(existing) = state.voice_rooms.get_mut(&group) {
            *existing = voice_room_leases(rooms, Some(existing), revision);
            let versions = existing.iter().map(|(&id, roster)| (id, roster.version)).collect();
            state.changed(&self.changed);
            return versions;
        }
        BTreeMap::new()
    }

    fn voice_rooms_changed_event(&self, group: GroupChatId, default_chat_id: ChatRoomId,
        mut rooms: Vec<ChatRoomChannel>) -> Event {
        let versions = self.update_voice_rooms(group, &rooms);
        // These versions belong to this exact packet's accepted registry
        // update, not a later read of a potentially replaced membership.
        for room in &mut rooms {
            room.voice_roster_version = versions.get(&room.id).copied().unwrap_or(0);
        }
        Event::GroupRoomsChanged { group_id: group, default_chat_id, rooms }
    }

    #[cfg(test)]
    fn channel_delete_scope(&self, group: GroupChatId, room: ChatRoomId) -> Option<ChannelDeleteScope> {
        let state = self.state.lock().ok()?;
        let admin_generation = state.history.get(&group)?.channel_admin_generation;
        let scope = ChannelDeleteScope { group, room, since: state.invite_generation, admin_generation };
        state.channel_delete_current(scope).then_some(scope)
    }

    #[cfg(test)]
    fn with_channel_delete<T>(&self, scope: ChannelDeleteScope, f: impl FnOnce() -> T) -> Option<T> {
        let state = self.state.lock().ok()?;
        state.channel_delete_current(scope).then(f)
    }

    #[cfg(test)]
    async fn channel_delete_call<F: std::future::Future>(
        &self, scope: ChannelDeleteScope, current_transport: impl Fn() -> bool, call: F,
    ) -> Option<F::Output> {
        use std::task::Poll;
        let mut call = std::pin::pin!(call);
        // Like text dispatch, validate on the poll that can enqueue the RPC.
        // Never hold the registry across Pending or retry on a new membership.
        std::future::poll_fn(|cx| {
            self.with_channel_delete(scope, || {
                if current_transport() { call.as_mut().poll(cx).map(Some) }
                else { Poll::Ready(None) }
            }).unwrap_or(Poll::Ready(None))
        }).await
    }

    #[cfg(test)]
    fn confirm_channel_delete(&self, scope: ChannelDeleteScope) -> Option<(u64, Vec<GroupChatId>)> {
        let mut state = self.state.lock().ok()?;
        Self::confirm_channel_delete_locked(&mut state, &self.changed, scope)
    }

    fn confirm_channel_delete_locked(state: &mut GroupSubscriptions, changed: &tokio::sync::watch::Sender<()>,
        scope: ChannelDeleteScope) -> Option<(u64, Vec<GroupChatId>)>
    {
        if !state.channel_delete_current(scope) { return None; }
        let ChannelDeleteScope { group, room, .. } = scope;
        state.revision += 1;
        state.record_invite_change(group);
        if let Some(h) = state.history.get_mut(&group) {
            h.rooms.remove(&room);
            h.management.rooms.remove(&room);
            if let Some(post) = &mut h.posting { post.rooms.remove(&room); }
        }
        if let Some(existing) = state.voice_rooms.get_mut(&group)
            && existing.remove(&room).is_some()
        {
            state.changed(changed);
        }
        // Carry the very same accepted registry turn to refresh. Calling the
        // unscoped opener later would re-read and subscribe a successor.
        Some((state.revision, state.interested.iter().copied().collect()))
    }

    fn apply_disconnect(&self, packet: &net::Packet, authenticated_owner: Option<SteamId>) {
        // Narrow the fence only for the known push on this authenticated
        // session. A transport loss or an unknown future schema is not scoped.
        let known = authenticated_owner.is_some_and(|me| me != 0
            && packet.header.steamid.is_none_or(|id| id == 0 || id == me))
            && packet.emsg == emsg::SERVICE_METHOD
            && matches!(packet.header.target_job_name(),
                "ChatRoomClient.NotifyChatRoomDisconnect" | "ChatRoomClient.NotifyChatRoomDisconnect#1");
        let notice = if known { packet.body::<ChatRoomClientNotifyChatRoomDisconnectNotification>().ok() } else { None };
        self.disconnect_rooms(notice.as_ref().map_or(&[], |n| n.chat_group_ids.as_slice()));
    }

    fn disconnect_rooms(&self, group_ids: &[GroupChatId]) {
        let mut state = self.state.lock().unwrap();
        // A delayed full roster must not publish across even one scoped disconnect.
        state.revision += 1;
        if !group_ids.is_empty() && !group_ids.contains(&0) {
            // Disconnect is not a membership leave. Keep subscriptions for the
            // normal roster refresh, but retire the named groups' authority now.
            for group in group_ids.iter().copied().collect::<BTreeSet<_>>() {
                state.record_invite_change(group);
                state.history.remove(&group);
                state.voice_rooms.remove(&group);
                state.members.remove(&group);
                state.member_views.remove(&group);
            }
        } else {
            state.invite_generation += 1;
            state.invite_disconnect = state.invite_generation;
            state.invite_barriers.clear();
            state.history.clear();
            state.voice_rooms.clear();
            state.members.clear();
            state.member_views.clear();
        }
        state.changed(&self.changed);
    }
}

impl GroupSubscriptions {
    fn begin_group_leave(&mut self, group: GroupChatId) {
        self.revision += 1;
        self.record_invite_change(group);
        self.history_barrier.insert(group, self.revision);
        self.history.remove(&group);
        self.member_views.remove(&group);
    }

    fn forget_group(&mut self, group: GroupChatId, invalidate_invites: bool, changed: &tokio::sync::watch::Sender<()>) {
        self.revision += 1;
        if invalidate_invites || self.members.get(&group).is_some_and(|member| member.joined != 0) {
            self.record_invite_change(group);
        }
        self.interested.remove(&group);
        self.history.remove(&group);
        self.voice_rooms.remove(&group);
        self.members.remove(&group);
        self.member_views.remove(&group);
        self.changed(changed);
    }

    fn record_invite_change(&mut self, group: GroupChatId) {
        if group != 0 {
            self.invite_generation += 1;
            self.invite_barriers.insert(group, self.invite_generation);
        }
    }
    fn invite_current(&self, group: GroupChatId, since: u64) -> bool {
        !self.retired && group != 0 && since >= self.invite_disconnect
            && self.invite_barriers.get(&group).is_none_or(|&changed| since >= changed)
    }
}

fn voice_room_leases(
    rooms: &[ChatRoomChannel],
    previous: Option<&BTreeMap<ChatRoomId, VoiceRoomRoster>>,
    revision: u64,
) -> BTreeMap<ChatRoomId, VoiceRoomRoster> {
    // Repeated/conflicting room IDs cannot identify a unique voice target.
    let mut seen = BTreeSet::new();
    let mut next = BTreeMap::new();
    for room in rooms {
        if !seen.insert(room.id) { next.remove(&room.id); continue; }
        if room.id != 0 && room.voice_allowed {
            next.insert(room.id, VoiceRoomRoster {
                lease: previous.and_then(|old| old.get(&room.id)).map(|old| old.lease).unwrap_or(revision),
                version: next_voice_roster_version(),
                members: voice_roster_members(&room.members_in_voice),
            });
        }
    }
    next
}

fn active_snapshot(active: &ActiveGroups, extra: Option<GroupChatId>) -> Option<(u64, Vec<GroupChatId>)> {
    let mut guard = active.state.lock().unwrap();
    if guard.retired { return None; }
    if let Some(id) = extra.filter(|id| *id != 0) {
        guard.interested.insert(id);
    }
    Some((guard.revision, guard.interested.iter().copied().collect()))
}

#[cfg(any(test, feature = "desktop-chat-roster-test"))]
fn replace_active(active: &ActiveGroups, revision: u64, groups: &[ChatGroup]) -> bool {
    install_roster(active, revision, groups, &groups.iter().map(|g| g.id).collect())
}

#[cfg(any(test, feature = "desktop-chat-roster-test"))]
fn install_roster(active: &ActiveGroups, revision: u64, groups: &[ChatGroup], history_ids: &BTreeSet<GroupChatId>) -> bool {
    install_roster_checked(active, revision, groups, history_ids, &BTreeSet::new())
}

fn install_roster_checked(active: &ActiveGroups, revision: u64, groups: &[ChatGroup],
    history_ids: &BTreeSet<GroupChatId>, contradictory: &BTreeSet<GroupChatId>) -> bool {
    let mut guard = active.state.lock().unwrap();
    if guard.retired || revision != guard.revision {
        return false;
    }
    guard.interested = groups.iter().map(|g| g.id).filter(|id| *id != 0).collect();
    let old = std::mem::take(&mut guard.voice_rooms);
    let members = std::mem::take(&mut guard.members);
    let mut histories = std::mem::take(&mut guard.history);
    guard.history_barrier.retain(|_, floor| revision <= *floor);
    let mut seen = BTreeSet::new();
    for group in groups.iter().filter(|group| group.id != 0) {
        if !seen.insert(group.id) {
            guard.members.remove(&group.id);
            guard.history.remove(&group.id);
            guard.voice_rooms.remove(&group.id);
            continue;
        }
        if history_ids.contains(&group.id) && !guard.history_barrier.contains_key(&group.id) && group.time_joined != 0 {
            let identity = TextRoleIdentity::new(group);
            let previous = histories.remove(&group.id);
            if previous.as_ref().is_some_and(|h| h.member != identity
                || h.rooms.keys().copied().collect::<BTreeSet<_>>() != unique_text_rooms(&group.rooms)) {
                guard.record_invite_change(group.id);
            }
            let mut channel_admin = TextRoleIdentity::for_grant(group, |a| a.can_create_rename_delete_channel);
            if contradictory.contains(&group.id) { channel_admin.rank = 0; }
            let management = ManagementAuthority::confirmed(group, contradictory.contains(&group.id));
            let mut entry = previous.unwrap_or_else(|| TextHistoryRooms {
                member: identity.clone(), rooms: BTreeMap::new(), posting: None, detail_order: 0,
                channel_admin: channel_admin.clone(), channel_admin_generation: crate::session::community_order(),
                management: management.clone(),
            });
            entry.update_channel_admin(channel_admin);
            entry.management.update(management);
            if contradictory.contains(&group.id) { entry.posting = None; }
            else { PostingRooms::install(&mut entry.posting, group); }
            entry.policy_changed(identity);
            entry.replace(&group.rooms);
            guard.history.insert(group.id, entry);
        }
        let key = MemberEpoch::from(group);
        let previous = if members.get(&group.id) == Some(&key) { old.get(&group.id) } else { None };
        guard.voice_rooms.insert(group.id, voice_room_leases(&group.rooms, previous, revision));
        guard.members.insert(group.id, key);
    }
    let mut member_views = std::mem::take(&mut guard.member_views);
    member_views.retain(|gid, _| guard.members.get(gid).is_some_and(|now| members.get(gid) == Some(now)));
    guard.member_views = member_views;
    for (&gid, old) in &members {
        if old.joined != 0 && (guard.members.get(&gid) != Some(old) || histories.contains_key(&gid)) {
            guard.record_invite_change(gid);
        }
    }
    guard.changed(&active.changed);
    true
}

fn remove_active(active: &ActiveGroups, id: GroupChatId) {
    forget_active(active, id, true);
}

fn publish_peer_removal(active: &ActiveGroups, id: GroupChatId, sink: &Sink) {
    let mut state = active.state.lock().unwrap();
    if state.retired || id == 0 { return; }
    state.forget_group(id, true, &active.changed);
    sink(Event::ChatGroupRemoved(id));
}

fn forget_active(active: &ActiveGroups, id: GroupChatId, invalidate_invites: bool) {
    active.state.lock().unwrap().forget_group(id, invalidate_invites, &active.changed);
}

const PERSONA_FLAGS: u32 = 1 | 2 | 4 | 8 | 16 | 64 | 128 | 256 | 512 | 4096;

fn is_trusted_steam_avatar_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\\') || trimmed.chars().any(|c| c.is_control()) {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let trusted = matches!(
        host.as_str(),
        "steamusercontent-a.akamaihd.net"
            | "steamuserimages-a.akamaihd.net"
            | "steamcdn-a.akamaihd.net"
            | "media.steampowered.com"
            | "avatars.akamai.steamstatic.com"
            | "avatars.fastly.steamstatic.com"
            | "avatars.steamstatic.com"
    ) || host.ends_with(".steamusercontent.com")
        || host.ends_with(".steamstatic.com");
    trusted.then(|| parsed.into())
}

/// Avatar URL for a group chat: validated Steam UGC upload, chaticon SHA, or associated app header.
pub fn avatar_url(avatar_sha: &[u8], ugc_url: &str, app_id: AppId) -> Option<String> {
    if let Some(url) = is_trusted_steam_avatar_url(ugc_url) {
        return Some(url);
    }
    if let Some(url) = model::art::group_chat_avatar(avatar_sha) {
        return Some(url);
    }
    (app_id != 0).then(|| model::art::header(app_id))
}

pub fn role_actions_from_proto(a: &CChatRoleActions) -> ChatRoleActions {
    ChatRoleActions {
        role_id: a.role_id(),
        can_create_rename_delete_channel: a.can_create_rename_delete_channel(),
        can_kick: a.can_kick(),
        can_ban: a.can_ban(),
        can_invite: a.can_invite(),
        can_change_tagline_avatar_name: a.can_change_tagline_avatar_name(),
        can_chat: a.can_chat(),
        can_view_history: a.can_view_history(),
        can_change_group_roles: a.can_change_group_roles(),
        can_change_user_roles: a.can_change_user_roles(),
        can_mention_all: a.can_mention_all(),
        can_set_watching_broadcast: a.can_set_watching_broadcast(),
    }
}

pub fn channel_from_proto(r: &CChatRoomState, user: Option<&CUserChatRoomState>) -> ChatRoomChannel {
    ChatRoomChannel {
        id: r.chat_id(),
        name: if r.chat_name().trim().is_empty() { "General".into() } else { r.chat_name().to_string() },
        voice_allowed: r.voice_allowed(),
        members_in_voice: r.members_in_voice.clone(),
        voice_roster_version: 0,
        sort_order: r.sort_order(),
        time_last_message: r.time_last_message(),
        last_message: r.last_message().to_string(),
        accountid_last_message: r.accountid_last_message(),
        time_last_ack: user.map(|u| u.time_last_ack()).unwrap_or(0),
        time_first_unread: user.map(|u| u.time_first_unread()).unwrap_or(0),
        time_last_mention: user.map(|u| u.time_last_mention()).unwrap_or(0),
        unread_muted: user.is_some_and(|u| u.unread_indicator_muted()),
        unread: 0,
    }
}

pub fn member_from_proto(m: &CChatRoomMember) -> ChatGroupMember {
    ChatGroupMember {
        steam_id: account_to_steam_id(m.accountid()),
        account_id: m.accountid(),
        rank: m.rank().into(),
        state: m.state().into(),
        time_kick_expire: m.time_kick_expire(),
        role_ids: m.role_ids.clone(),
    }
}

pub fn group_from_summary(summary: &CChatRoomGetChatRoomGroupSummaryResponse, user: Option<&CUserChatRoomGroupState>) -> ChatGroup {
    let mut rooms: Vec<ChatRoomChannel> = summary
        .chat_rooms
        .iter()
        .map(|r| {
            let u = user.and_then(|us| us.user_chat_room_state.iter().find(|x| x.chat_id() == r.chat_id()));
            channel_from_proto(r, u)
        })
        .collect();
    rooms.sort_by_key(|r| (r.sort_order, r.id));

    ChatGroup {
        id: summary.chat_group_id(),
        name: summary.chat_group_name().to_string(),
        tagline: summary.chat_group_tagline().to_string(),
        avatar_url: avatar_url(summary.chat_group_avatar_sha(), summary.avatar_ugc_url(), summary.appid()),
        owner_id: (summary.accountid_owner() != 0).then(|| account_to_steam_id(summary.accountid_owner())).unwrap_or(0),
        clan_id: summary.clanid(),
        app_id: summary.appid(),
        default_chat_id: summary.default_chat_id(),
        rooms,
        members: Vec::new(),
        top_members: summary.top_members.iter().copied().map(account_to_steam_id).collect(),
        active_member_count: summary.active_member_count(),
        active_voice_member_count: summary.active_voice_member_count(),
        my_rank: summary.rank().into(),
        my_role_ids: summary.role_ids.clone(),
        roles: Vec::new(),
        role_actions: summary.role_actions.iter().map(role_actions_from_proto).collect(),
        default_role_id: summary.default_role_id(),
        time_joined: user.map(|u| u.time_joined()).unwrap_or(0),
        time_last_group_ack: user.map(|u| u.time_last_group_ack()).unwrap_or(0),
        unread_muted: user.is_some_and(|u| u.unread_indicator_muted()),
        desktop_notification_level: user.map(|u| i32::from(u.desktop_notification_level())).unwrap_or(0),
        full_loaded: false,
        virtualized_members: false,
    }
}

pub fn apply_header(group: &mut ChatGroup, h: &CChatRoomGroupHeaderState) {
    if h.chat_group_id() != 0 {
        group.id = h.chat_group_id();
    }
    if !h.chat_name().trim().is_empty() {
        group.name = h.chat_name().to_string();
    }
    if !h.tagline().trim().is_empty() {
        group.tagline = h.tagline().to_string();
    }
    if h.clanid() != 0 {
        group.clan_id = h.clanid();
    }
    if h.appid() != 0 {
        group.app_id = h.appid();
    }
    if h.accountid_owner() != 0 {
        group.owner_id = account_to_steam_id(h.accountid_owner());
    }
    if let Some(url) = avatar_url(h.avatar_sha(), h.avatar_ugc_url(), group.app_id) {
        group.avatar_url = Some(url);
    }
    if h.default_role_id() != 0 {
        group.default_role_id = h.default_role_id();
    }
    if !h.roles.is_empty() {
        group.roles = h
            .roles
            .iter()
            .map(|r| ChatRole { role_id: r.role_id(), name: r.name().to_string(), ordinal: r.ordinal() })
            .collect();
        group.roles.sort_by_key(|r| r.ordinal);
    }
    if !h.role_actions.is_empty() {
        group.role_actions = h.role_actions.iter().map(role_actions_from_proto).collect();
    }
}

fn active_voice_count(rooms: &[ChatRoomChannel]) -> u32 {
    let present: HashSet<_> = rooms.iter().filter(|r| r.voice_allowed)
        .flat_map(|r| r.members_in_voice.iter().copied()).filter(|id| *id != 0).collect();
    u32::try_from(present.len()).unwrap_or(u32::MAX)
}

fn known_voice_target(summary: Option<&CChatRoomGetChatRoomGroupSummaryResponse>, room: ChatRoomId) -> bool {
    room != 0 && summary.is_some_and(|s| s.chat_rooms.iter().any(|r| r.chat_id() == room && r.voice_allowed()))
}

pub fn apply_rooms(group: &mut ChatGroup, default_chat_id: ChatRoomId, rooms: &[CChatRoomState]) {
    let old = std::mem::take(&mut group.rooms);
    let mut next: Vec<ChatRoomChannel> = rooms
        .iter()
        .map(|r| {
            let mut ch = channel_from_proto(r, None);
            if let Some(prev) = old.iter().find(|p| p.id == ch.id) {
                if r.chat_name().trim().is_empty() && !prev.name.trim().is_empty() {
                    ch.name = prev.name.clone();
                }
                ch.time_last_ack = prev.time_last_ack;
                ch.time_first_unread = prev.time_first_unread;
                ch.time_last_mention = prev.time_last_mention;
                ch.unread_muted = prev.unread_muted;
                ch.unread = prev.unread;
            }
            ch
        })
        .collect();
    next.sort_by_key(|r| (r.sort_order, r.id));
    group.rooms = next;
    if default_chat_id != 0 {
        group.default_chat_id = default_chat_id;
    }
    group.active_voice_member_count = active_voice_count(&group.rooms);
}

pub fn apply_group_state(group: &mut ChatGroup, state: &CChatRoomGroupState, user: Option<&CUserChatRoomGroupState>, me: SteamId) {
    if let Some(h) = &state.header_state {
        apply_header(group, h);
    }
    apply_rooms(group, state.default_chat_id(), &state.chat_rooms);
    if !state.members.is_empty() {
        let joined: Vec<ChatGroupMember> = state
            .members
            .iter()
            .filter(|m| matches!(m.state(), EChatRoomJoinState::KEChatRoomJoinStateJoined | EChatRoomJoinState::KEChatRoomJoinStateDefault))
            .map(member_from_proto)
            .collect();
        group.active_member_count = group.active_member_count.max(joined.len() as u32);
        if let Some(mine) = joined.iter().find(|m| m.steam_id == me) {
            group.my_rank = mine.rank;
            group.my_role_ids = mine.role_ids.clone();
        }
        group.members = joined;
    }
    if let Some(u) = user {
        group.time_joined = u.time_joined();
        group.time_last_group_ack = u.time_last_group_ack();
        group.unread_muted = u.unread_indicator_muted();
        group.desktop_notification_level = u.desktop_notification_level().into();
        for us in &u.user_chat_room_state {
            if let Some(ch) = group.channel_mut(us.chat_id()) {
                ch.time_last_ack = us.time_last_ack();
                ch.time_first_unread = us.time_first_unread();
                ch.time_last_mention = us.time_last_mention();
                ch.unread_muted = us.unread_indicator_muted();
            }
        }
    }
    group.full_loaded = true;
}

pub fn message_from_history(group_id: GroupChatId, chat_id: ChatRoomId, m: &c_chat_room_get_message_history_response::ChatMessage) -> GroupMessage {
    let parsed = model::chat::parse_message(m.message());
    let server_msg = m
        .server_message
        .as_ref()
        .filter(|s| s.message() != EChatRoomServerMessage::KEChatRoomServerMsgInvalid)
        .map(|s| GroupServerMessage {
            kind: s.message().into(),
            string_param: s.string_param().to_string(),
            account_id_param: s.accountid_param(),
        });
    GroupMessage {
        group_id,
        chat_id,
        from: account_to_steam_id(m.sender()),
        text: parsed.text,
        time: m.server_timestamp() as u64,
        ordinal: m.ordinal(),
        invite: parsed.invite,
        group_invite: parsed.group_invite,
        deleted: m.deleted(),
        server_msg,
        reactions: m
            .reactions
            .iter()
            .map(|r| MessageReaction {
                reaction_type: r.reaction_type().into(),
                reaction: r.reaction().to_string(),
                count: r.num_reactors(),
                reacted: r.has_user_reacted(),
            })
            .collect(),
        mentioned_me: false,
        media: parsed.media,
    }
}

pub fn message_from_notification(me: SteamId, n: &CChatRoomIncomingChatMessageNotification) -> GroupMessage {
    let raw = if n.message().is_empty() { n.message_no_bbcode() } else { n.message() };
    let parsed = model::chat::parse_message(raw);
    let text = if parsed.text.is_empty() && parsed.invite.is_none() && parsed.group_invite.is_none() && parsed.media.is_empty() {
        n.message_no_bbcode().to_string()
    } else {
        parsed.text
    };
    let me_acct = steam_id_to_account(me);
    let mentioned_me = n.mentions.as_ref().is_some_and(|m| {
        m.mention_all() || m.mention_here() || m.mention_accountids.contains(&me_acct)
    });
    let server_msg = n
        .server_message
        .as_ref()
        .filter(|s| s.message() != EChatRoomServerMessage::KEChatRoomServerMsgInvalid)
        .map(|s| GroupServerMessage {
            kind: s.message().into(),
            string_param: s.string_param().to_string(),
            account_id_param: s.accountid_param(),
        });
    GroupMessage {
        group_id: n.chat_group_id(),
        chat_id: n.chat_id(),
        from: n.steamid_sender(),
        text,
        time: n.timestamp() as u64,
        ordinal: n.ordinal(),
        invite: parsed.invite,
        group_invite: parsed.group_invite,
        deleted: false,
        server_msg,
        reactions: Vec::new(),
        mentioned_me,
        media: parsed.media,
    }
}

pub fn persona_from_proto(f: &c_msg_client_persona_state::Friend) -> Persona {
    let id = f.friendid();
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let mut game_app_id = f.game_played_app_id.filter(|g| *g != 0);
    if game_app_id.is_none() {
        if let Some(gid) = f.gameid.filter(|g| *g != 0) {
            let app = (gid & 0xFF_FFFF) as AppId;
            game_app_id = (app != 0 && (gid >> 56) == 0).then_some(app);
        }
    }
    Persona {
        steam_id: id,
        name: f.player_name.clone().unwrap_or_default(),
        state: f.persona_state.map(PersonaState::from_u32).unwrap_or_default(),
        game_app_id,
        game_name: f.game_name.clone().filter(|s| !s.is_empty()),
        rich_status: f.rich_presence.iter().find(|kv| kv.key() == "status").map(|kv| kv.value().trim().to_string()).filter(|s| !s.is_empty()),
        connect: f.rich_presence.iter().find(|kv| kv.key() == "connect").map(|kv| kv.value().trim().to_string()).filter(|c| !c.is_empty()),
        server: match (f.game_server_ip.unwrap_or(0), f.game_server_port.unwrap_or(0)) {
            (ip, port) if ip != 0 && port != 0 => Some(format!("{}:{port}", std::net::Ipv4Addr::from(ip))),
            _ => None,
        },
        lobby: f.game_lobby_id.filter(|l| *l != 0),
        broadcasting: f.broadcast_id.is_some_and(|b| b != 0),
        nickname: None,
        avatar_hash: f.avatar_hash.as_deref().map(hex),
        last_logoff: f.last_logoff.map(|t| t as u64),
    }
}

pub fn request_personas(conn: &Connection, me: SteamId, ids: impl IntoIterator<Item = SteamId>) {
    let mut list: Vec<SteamId> = ids.into_iter().filter(|id| *id != 0 && *id != me).collect();
    list.sort_unstable();
    list.dedup();
    for chunk in list.chunks(100) {
        let _ = conn.send(
            emsg::CLIENT_REQUEST_FRIEND_DATA,
            &CMsgClientRequestFriendData {
                persona_state_requested: Some(PERSONA_FLAGS),
                friends: chunk.to_vec(),
            },
        );
    }
}

fn group_transport_current(conn: &Connection, owner: SteamId) -> bool {
    owner != 0 && conn.steam_id() == owner && conn.is_logged_on() && !conn.is_closed()
}

pub fn load_my_groups(conn: Connection, me: SteamId, active: ActiveGroups, sink: Sink) {
    if !group_transport_current(&conn, me) { return; }
    let revision = active.snapshot_revision();
    tokio::spawn(async move {
        let r: Result<CChatRoomGetMyChatRoomGroupsResponse, _> = conn
            .call("ChatRoom.GetMyChatRoomGroups#1", &CChatRoomGetMyChatRoomGroupsRequest::default())
            .await;
        match r {
            Ok(r) => {
                let mut groups = Vec::with_capacity(r.chat_room_groups.len());
                let mut history_ids = BTreeSet::new();
                let mut seen_groups = BTreeSet::new();
                let mut contradictory = BTreeSet::new();
                let mut need_personas = HashSet::new();
                for pair in &r.chat_room_groups {
                    let Some(summary) = &pair.group_summary else { continue };
                    if !seen_groups.insert(summary.chat_group_id()) { contradictory.insert(summary.chat_group_id()); }
                    if summary.disabled() || summary.chat_group_id() == 0 { continue; }
                    let g = group_from_summary(summary, pair.user_chat_group_state.as_ref());
                    if pair.user_chat_group_state.as_ref().is_some_and(|u| u.chat_group_id() == g.id && u.time_joined() != 0) {
                        history_ids.insert(g.id);
                    }
                    need_personas.extend(g.top_members.iter().copied());
                    for ch in &g.rooms {
                        if ch.accountid_last_message != 0 {
                            need_personas.insert(account_to_steam_id(ch.accountid_last_message));
                        }
                    }
                    groups.push(g);
                }
                let ids: Vec<u64> = groups.iter().map(|g| g.id).collect();
                if !group_transport_current(&conn, me) || !install_roster_checked(&active, revision, &groups, &history_ids, &contradictory)
                    || !active.publish_voice_snapshot(revision, groups, &sink)
                {
                    return; // A newer membership read or a live revocation superseded this.
                }
                request_personas(&conn, me, need_personas);
                // Subscribe to live notifications across all joined groups.
                if !ids.is_empty() {
                    activate_groups(conn, me, active, revision, ids, Vec::new(), sink).await;
                }
            }
            Err(e) => tracing::warn!("load chat groups: {e}"),
        }
    });
}

async fn activate_groups(
    conn: Connection, me: SteamId, active: ActiveGroups, revision: u64,
    all_ids: Vec<u64>, data_ids: Vec<u64>, sink: Sink,
) {
    activate_groups_checked(conn, me, active, revision, all_ids, data_ids, sink, None).await
}

async fn activate_groups_checked(
    conn: Connection, me: SteamId, active: ActiveGroups, revision: u64,
    all_ids: Vec<u64>, data_ids: Vec<u64>, sink: Sink, management: Option<GroupManagementTicket>,
) {
    if !group_transport_current(&conn, me) || !active.publish_snapshot(revision, || {}) {
        return;
    }
    let detail_order = crate::session::community_order();
    let subscribed: BTreeSet<_> = all_ids.iter().copied().collect();
    let requested: BTreeSet<_> = data_ids.iter().copied().collect();
    let req = CChatRoomSetSessionActiveChatRoomGroupsRequest {
        chat_group_ids: all_ids,
        chat_groups_data_requested: data_ids,
        virtualize_members_threshold: Some(100),
    };
    let call = conn.call::<_, CChatRoomSetSessionActiveChatRoomGroupsResponse>("ChatRoom.SetSessionActiveChatRoomGroups#1", &req);
    let result = if let Some(ticket) = &management {
        use std::task::Poll;
        let mut call = std::pin::pin!(call);
        let result = std::future::poll_fn(|cx| ticket.with_current(|_, roster| {
            if roster.revision == revision { call.as_mut().poll(cx).map(Some) } else { Poll::Ready(None) }
        }).unwrap_or(Poll::Ready(None))).await;
        let Some(result) = result else { return };
        result
    } else {
        call.await
    };
    match result {
        Ok(resp) => {
            let virtualized: HashSet<u64> = resp.virtualize_members_chat_group_ids.iter().copied().collect();
            let mut need_personas = HashSet::new();
            let mut updates = Vec::new();
            for st in &resp.chat_states {
                let gid = st.header_state.as_ref().map(|h| h.chat_group_id()).unwrap_or(0);
                if gid == 0 || !subscribed.contains(&gid)
                    || (!requested.is_empty() && !requested.contains(&gid))
                {
                    continue;
                }
                let mut g = ChatGroup { id: gid, virtualized_members: virtualized.contains(&gid), ..Default::default() };
                apply_group_state(&mut g, st, None, me);
                need_personas.extend(g.members.iter().map(|m| m.steam_id));
                // Inspect the raw member rows before the presentation conversion drops
                // non-joined entries. An omitted virtualized row is not a leave.
                let mut mine = st.members.iter().filter(|m| account_to_steam_id(m.accountid()) == me);
                let member = mine.next();
                let deny_post = st.header_state.as_ref().is_some_and(|h| h.disabled())
                    || st.kicked.iter().any(|m| account_to_steam_id(m.accountid()) == me)
                    || mine.next().is_some() || member.is_some_and(|m|
                        !matches!(m.state(), EChatRoomJoinState::KEChatRoomJoinStateJoined | EChatRoomJoinState::KEChatRoomJoinStateDefault))
                    || (!g.virtualized_members && !st.members.is_empty() && member.is_none());
                updates.push((g, deny_post));
            }
            if !group_transport_current(&conn, me) { return; }
            let published = if let Some(ticket) = &management {
                ticket.with_current(|_, state| ActiveGroups::publish_details_locked(
                    state, revision, detail_order, me, updates, &sink)).unwrap_or(false)
            } else {
                active.publish_details(revision, detail_order, me, updates, &sink)
            };
            if !published { return; }
            for gid in virtualized.into_iter().filter(|gid| subscribed.contains(gid)
                && (requested.is_empty() || requested.contains(gid)))
            {
                active.request_member_view(revision, detail_order, gid, |request|
                    group_transport_current(&conn, me)
                        && conn.notify_service("ChatRoom.UpdateMemberListView#1", request).is_ok());
            }
            request_personas(&conn, me, need_personas);
        }
        Err(e) => tracing::debug!("SetSessionActiveChatRoomGroups: {e}"),
    }
}

pub fn load_group_state(conn: Connection, me: SteamId, group_id: GroupChatId, active: ActiveGroups, sink: Sink) {
    if group_id == 0 || !group_transport_current(&conn, me) { return; }
    let Some((revision, all_active)) = active_snapshot(&active, Some(group_id)) else { return };
    tokio::spawn(activate_groups(conn, me, active, revision, all_active, vec![group_id], sink));
}

pub(crate) type HistorySink = Arc<dyn Fn(crate::GroupHistoryOutcome) + Send + Sync>;

pub(crate) fn load_history(conn: Connection, me: SteamId, read: HistoryRead, before: Option<(u32, u32)>, sink: HistorySink) {
    let (group_id, chat_id) = (read.group, read.room);
    tokio::spawn(async move {
        if !group_transport_current(&conn, me)
            || !read.with_current(|| sink(crate::GroupHistoryOutcome::Loading)) { return; }
        let req = CChatRoomGetMessageHistoryRequest {
            chat_group_id: Some(group_id),
            chat_id: Some(chat_id),
            last_time: before.map(|(t, _)| t),
            last_ordinal: before.map(|(_, o)| o),
            max_count: Some(50),
            ..Default::default()
        };
        let response = tokio::time::timeout(std::time::Duration::from_secs(15),
            conn.call::<_, CChatRoomGetMessageHistoryResponse>("ChatRoom.GetMessageHistory#1", &req)).await;
        if !group_transport_current(&conn, me) { return; }
        match response {
            Ok(Ok(r)) => {
                let mut messages: Vec<GroupMessage> = r.messages.iter().map(|m| message_from_history(group_id, chat_id, m)).collect();
                messages.sort_by_key(|m| (m.time, m.ordinal));
                let senders: Vec<SteamId> = messages.iter().map(|m| m.from).collect();
                let delivered = read.with_current(|| sink(crate::GroupHistoryOutcome::Page {
                    more: r.more_available(),
                    messages,
                }));
                if delivered { request_personas(&conn, me, senders); }
            }
            Ok(Err(_)) | Err(_) => {
                // A failure (including deadline) is not an empty page or
                // exhausted frontier, and uses precisely the success gate.
                read.with_current(|| sink(crate::GroupHistoryOutcome::Failed));
            }
        }
    });
}

pub(crate) fn send_message(ticket: TextTicket, text: String, sink: Sink) {
    tokio::spawn(async move {
        let Some((conn, me)) = ticket.with_current(|s| (s.conn.clone(), s.owner)) else {
            sink(Event::ChatTextUnconfirmed); return;
        };
        let (group_id, chat_id) = (ticket.group, ticket.room);
        let req = CChatRoomSendChatMessageRequest {
            chat_group_id: Some(group_id),
            chat_id: Some(chat_id),
            message: Some(text.clone()),
            // The scoped RPC receipt is the local echo. A second uncorrelated
            // self-echo could arrive after a leave/rejoin of these numeric IDs.
            echo_to_sender: Some(false),
        };
        // Never select the unauthenticated service opcode for this write.
        let call = async {
            let header = CMsgProtoBufHeader { target_job_name: Some("ChatRoom.SendChatMessage#1".into()), steamid: Some(me), ..Default::default() };
            let reply = conn.request_with(emsg::SERVICE_METHOD_CALL_FROM_CLIENT, header, &req).await?;
            reply.check()?.body::<CChatRoomSendChatMessageResponse>()
        };
        if !ticket.dispatch(call, |result| match result {
            Ok(r) => {
                let raw = if r.modified_message().is_empty() { &text } else { r.modified_message() };
                let parsed = model::chat::parse_message(raw);
                sink(Event::GroupMessage(GroupMessage {
                    group_id,
                    chat_id,
                    from: me,
                    text: parsed.text,
                    time: r.server_timestamp() as u64,
                    ordinal: r.ordinal(),
                    invite: parsed.invite,
                    group_invite: parsed.group_invite,
                    deleted: false,
                    server_msg: None,
                    reactions: Vec::new(),
                    mentioned_me: false,
                    media: parsed.media,
                }));
            }
            Err(e) => sink(Event::Error(format!("Message not sent: {e}"))),
        }).await { sink(Event::ChatTextUnconfirmed); }
    });
}

pub fn create_group(conn: Connection, me: SteamId, active: ActiveGroups, name: Option<String>, invitees: Vec<SteamId>, sink: Sink) {
    tokio::spawn(async move {
        let req = CChatRoomCreateChatRoomGroupRequest {
            name: name.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
            steamid_invitees: invitees,
            ..Default::default()
        };
        match conn.call::<_, CChatRoomCreateChatRoomGroupResponse>("ChatRoom.CreateChatRoomGroup#1", &req).await {
            Ok(r) => {
                let gid = r.chat_group_id();
                let mut g = ChatGroup { id: gid, ..Default::default() };
                if let Some(st) = &r.state {
                    apply_group_state(&mut g, st, r.user_chat_state.as_ref(), me);
                }
                if let Some(save_name) = name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let _ = conn
                        .call::<_, CChatRoomSaveChatRoomGroupResponse>(
                            "ChatRoom.SaveChatRoomGroup#1",
                            &CChatRoomSaveChatRoomGroupRequest { chat_group_id: Some(gid), name: Some(save_name.to_string()) },
                        )
                        .await;
                    g.name = save_name.to_string();
                }
                let ids: Vec<SteamId> = g.members.iter().map(|m| m.steam_id).collect();
                sink(Event::ChatGroupUpdated(g));
                sink(Event::GroupJoined(gid));
                request_personas(&conn, me, ids);
                load_my_groups(conn, me, active, sink);
            }
            Err(e) => sink(Event::Error(format!("Couldn't create group chat: {e}"))),
        }
    });
}

/// An invitation is not permission to write. Both preview and explicit join
/// use the same authoritative read, irrespective of whether a caller supplied
/// a resolved group id. The room must be a unique, explicitly text target.
fn invite_text_room(summary: &CChatRoomGetChatRoomGroupSummaryResponse, requested: ChatRoomId) -> Result<ChatRoomId, String> {
    if summary.chat_group_id() == 0 || summary.disabled() {
        return Err("Group invitation unavailable".into());
    }
    let room = if requested != 0 { requested } else { summary.default_chat_id() };
    let mut matches = summary.chat_rooms.iter().filter(|r| r.chat_id() == room && room != 0);
    let Some(channel) = matches.next() else { return Err("Group invitation channel unavailable".into()); };
    // Proto2's omitted voice_allowed has the defined false default; a
    // missing channel or conflicting duplicate is still not a text target.
    if matches.next().is_some() || channel.voice_allowed() {
        return Err("Voice or unknown channel is unavailable".into());
    }
    Ok(room)
}

fn invite_time_valid(expires: u32, kick_expires: u32, now: Option<u64>) -> bool {
    now.is_some_and(|now| now != 0 && (expires == 0 || now < u64::from(expires))
        && (kick_expires == 0 || now >= u64::from(kick_expires)))
}

fn unix_now() -> Option<u64> {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs())
}

fn invite_info_from_summary(
    key: String,
    summary: Option<&CChatRoomGetChatRoomGroupSummaryResponse>,
    chat_id: ChatRoomId,
    banned: bool,
    kick_expires: u32,
    expires: u32,
    already_member: bool,
) -> Result<GroupInviteInfo, String> {
    let summary = summary.ok_or("Group invitation unavailable")?;
    // Keep the existing explicit voice rejection even when its flag is set
    // but other summary details are absent.
    if known_voice_target(Some(summary), chat_id) { return Err("Voice channel is read-only".into()); }
    let gid = summary.chat_group_id();
    let room = invite_text_room(summary, chat_id)?;
    // The fresh server summary is authoritative. If it supplies applicable
    // role permissions, an invitation is not a way around a denied text role.
    let rank: i32 = summary.rank().into();
    let applicable: Vec<_> = summary.role_actions.iter().filter(|r|
        summary.role_ids.contains(&r.role_id()) || (summary.role_ids.is_empty()
            && summary.default_role_id() != 0 && r.role_id() == summary.default_role_id())).collect();
    if rank == 99 || (rank < 50 && !applicable.is_empty()
        && !applicable.iter().any(|a| a.can_chat() || a.can_view_history())) {
        return Err("Group text permission unavailable".into());
    }
    let raw_name = summary.chat_group_name();
    let name = if raw_name.trim().is_empty() { format!("Group #{gid}") } else { raw_name.to_string() };
    Ok(GroupInviteInfo {
        key,
        group_id: gid,
        chat_id: room,
        name,
        avatar_url: avatar_url(summary.chat_group_avatar_sha(), summary.avatar_ugc_url(), summary.appid()),
        member_count: summary.active_member_count(),
        banned,
        kick_expires,
        expires,
        already_member,
    })
}

fn invite_matches(invite: &GroupInviteRef, info: &GroupInviteInfo,
    group: Option<GroupChatId>, room: Option<ChatRoomId>) -> bool
{
    info.group_id != 0 && info.chat_id != 0 && info.key == invite.key()
        && group.is_none_or(|g| g != 0 && g == info.group_id)
        && room.is_none_or(|r| r != 0 && r == info.chat_id)
        && match invite {
            GroupInviteRef::Direct { group_id, chat_id } => *group_id == info.group_id
                && (*chat_id == 0 || *chat_id == info.chat_id),
            GroupInviteRef::Link { code } => !code.is_empty(),
        }
}

async fn read_invite(conn: &Connection, me: SteamId, invite: &GroupInviteRef) -> Result<GroupInviteInfo, String> {
    if me == 0 { return Err("Group invitation unavailable".into()); }
    let key = invite.key();
    let info = match invite {
        GroupInviteRef::Link { code } if !code.is_empty() => conn
            .call::<_, CChatRoomGetInviteLinkInfoResponse>(
                "ChatRoom.GetInviteLinkInfo#1",
                &CChatRoomGetInviteLinkInfoRequest { invite_code: Some(code.clone()) },
            ).await
            .map_err(|_| "Group invitation unavailable".to_string())
            .and_then(|r| {
                if r.user_chat_group_state.as_ref().is_some_and(|u|
                    !r.group_summary.as_ref().is_some_and(|s| u.chat_group_id() == s.chat_group_id()
                        && s.chat_group_id() != 0)) {
                    return Err("Group membership target changed".into());
                }
                invite_info_from_summary(key, r.group_summary.as_ref(), r.chat_id(),
                    r.banned(), r.time_kick_expire(), r.time_expires(), r.user_chat_group_state.is_some())
            })?,
        GroupInviteRef::Direct { group_id, chat_id } if *group_id != 0 => conn
            .call::<_, CChatRoomGetInviteInfoResponse>(
                "ChatRoom.GetInviteInfo#1",
                &CChatRoomGetInviteInfoRequest {
                    steamid_invitee: Some(me),
                    chat_group_id: Some(*group_id),
                    chat_id: (*chat_id != 0).then_some(*chat_id),
                    invite_code: None,
                },
            ).await
            .map_err(|_| "Group invitation unavailable".to_string())
            .and_then(|r| {
                let member = r.group_summary.as_ref().is_some_and(|s| {
                    let rank: i32 = s.rank().into();
                    matches!(rank, 20 | 30 | 40 | 50)
                });
                invite_info_from_summary(key, r.group_summary.as_ref(), *chat_id,
                    r.banned(), r.time_kick_expire(), 0, member)
            })?,
        _ => return Err("Invalid group invitation".into()),
    };
    if !invite_matches(invite, &info, None, None) {
        return Err("Group invitation target changed".into());
    }
    Ok(info)
}

pub fn join_group(conn: Connection, me: SteamId, active: ActiveGroups, group_id: Option<GroupChatId>, chat_id: Option<ChatRoomId>, invite_code: Option<String>, sink: Sink) {
    tokio::spawn(async move {
        // Preserve the original Link vs Direct distinction, even when the UI
        // supplied a resolved gid/cid. Never trust the preview as a join grant.
        let invite = match invite_code {
            Some(code) if !code.is_empty() => GroupInviteRef::Link { code },
            None if group_id.is_some_and(|g| g != 0) => GroupInviteRef::Direct {
                group_id: group_id.unwrap(), chat_id: chat_id.unwrap_or(0),
            },
            _ => { sink(Event::Error("Invalid group invitation".into())); return; }
        };
        let since = active.invite_generation();
        let info = match read_invite(&conn, me, &invite).await {
            Ok(info) if invite_matches(&invite, &info, group_id, chat_id)
                && !info.banned && invite_time_valid(info.expires, info.kick_expires, unix_now()) => info,
            _ => { sink(Event::Error("Group invitation unavailable or changed".into())); return; }
        };
        let gid = info.group_id;
        let cid = info.chat_id;
        // The active registry belongs to this authenticated transport. Never
        // queue a write for a retired one or join an already known member.
        let existing = {
            let guard = active.state.lock().unwrap();
            if !guard.invite_current(gid, since) || !group_transport_current(&conn, me) { return; }
            info.already_member || guard.members.contains_key(&gid)
        };
        if existing {
            // Refresh membership only; UI decides explicitly where to navigate.
            load_my_groups(conn, me, active, sink);
            return;
        }
        let code = match invite {
            GroupInviteRef::Link { code } => Some(code),
            GroupInviteRef::Direct { .. } => None,
        };
        let req = CChatRoomJoinChatRoomGroupRequest {
            chat_group_id: Some(gid), invite_code: code, chat_id: Some(cid),
        };
        // The invite's authoritative read may have taken long enough for an
        // expiry or session retirement. Check again at the write boundary.
        if !active.invite_current(gid, since) || !group_transport_current(&conn, me)
            || !invite_time_valid(info.expires, info.kick_expires, unix_now()) {
            sink(Event::Error("Group invitation expired or session changed".into()));
            return;
        }
        match conn.call::<_, CChatRoomJoinChatRoomGroupResponse>("ChatRoom.JoinChatRoomGroup#1", &req).await {
            Ok(r) => {
                if !active.invite_current(gid, since) || !group_transport_current(&conn, me) { return; }
                // RPC success without a matching membership receipt is not
                // evidence of a joined group or a correct text channel.
                let valid = r.state.as_ref().is_some_and(|s| s.header_state.as_ref().is_some_and(|h|
                    h.chat_group_id() == gid && !h.disabled())
                    && s.chat_rooms.iter().filter(|c| c.chat_id() == cid).count() == 1
                    && s.chat_rooms.iter().any(|c| c.chat_id() == cid && !c.voice_allowed()))
                    && r.user_chat_state.as_ref().is_some_and(|u| u.chat_group_id() == gid && u.time_joined() != 0)
                    && (r.join_chat_id() == 0 || r.join_chat_id() == cid);
                if !valid {
                    sink(Event::Error("Could not verify joined group membership".into()));
                    load_my_groups(conn, me, active, sink);
                    return;
                }
                let mut g = ChatGroup { id: gid, ..Default::default() };
                if let Some(st) = &r.state { apply_group_state(&mut g, st, r.user_chat_state.as_ref(), me); }
                let ids: Vec<SteamId> = g.members.iter().map(|m| m.steam_id).collect();
                if !active.publish_invite(gid, since, || {
                    sink(Event::ChatGroupUpdated(g));
                    sink(Event::GroupJoined(gid));
                }) { return; }
                request_personas(&conn, me, ids);
                load_my_groups(conn, me, active, sink);
            }
            Err(_) => sink(Event::Error("Couldn't join group chat".into())),
        }
    });
}

// The existing GroupInviteResolved API is reference-keyed. Expose a narrow,
// non-secret local observation of actual resolver starts/completions so a
// native review can reject preexisting or concurrent same-key responses.
// This does not replace a future actor-carried per-command nonce.
#[derive(Default)]
struct InviteResolveObservation { issued: u64, completed: u64, active: usize }

type InviteResolveKey = (SteamId, u64);
fn invite_observations() -> &'static Mutex<BTreeMap<InviteResolveKey, InviteResolveObservation>> {
    static OBSERVATIONS: std::sync::OnceLock<Mutex<BTreeMap<InviteResolveKey, InviteResolveObservation>>> = std::sync::OnceLock::new();
    OBSERVATIONS.get_or_init(Default::default)
}

fn invite_resolve_key(owner: SteamId, invite: &GroupInviteRef) -> InviteResolveKey {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    invite.key().hash(&mut hash);
    (owner, hash.finish())
}

#[derive(Clone, Copy)]
pub struct GroupInviteResolveFence { key: InviteResolveKey, before: u64 }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupInviteResolveStatus { Waiting, Ready, Ambiguous }

impl GroupInviteResolveFence {
    pub fn observe(self) -> GroupInviteResolveStatus {
        let Ok(all) = invite_observations().lock() else { return GroupInviteResolveStatus::Ambiguous; };
        let Some(observation) = all.get(&self.key) else { return GroupInviteResolveStatus::Waiting; };
        let Some(next) = self.before.checked_add(1) else { return GroupInviteResolveStatus::Ambiguous; };
        if observation.issued > next || observation.completed > next {
            GroupInviteResolveStatus::Ambiguous
        } else if observation.issued == next && observation.completed == next && observation.active == 0 {
            GroupInviteResolveStatus::Ready
        } else { GroupInviteResolveStatus::Waiting }
    }
}

pub fn group_invite_resolve_fence(owner: SteamId, invite: &GroupInviteRef) -> Option<GroupInviteResolveFence> {
    if owner == 0 { return None; }
    let key = invite_resolve_key(owner, invite);
    let mut all = invite_observations().lock().ok()?;
    if !all.contains_key(&key) && all.len() >= 1024 { return None; }
    let observation = all.entry(key).or_default();
    if observation.active != 0 || observation.issued == u64::MAX { return None; }
    Some(GroupInviteResolveFence { key, before: observation.issued })
}

struct InviteResolveCall { key: InviteResolveKey, serial: u64 }
impl InviteResolveCall {
    fn start(owner: SteamId, invite: &GroupInviteRef) -> Option<Self> {
        let key = invite_resolve_key(owner, invite);
        let mut all = invite_observations().lock().ok()?;
        if !all.contains_key(&key) && all.len() >= 1024 { return None; }
        let o = all.entry(key).or_default();
        o.issued = o.issued.checked_add(1)?;
        o.active = o.active.saturating_add(1);
        Some(Self { key, serial: o.issued })
    }
    fn complete(&self, publish: impl FnOnce()) -> bool {
        let Ok(mut all) = invite_observations().lock() else { return false; };
        let Some(o) = all.get_mut(&self.key) else { return false; };
        if o.issued == self.serial {
            // Publish into the existing event sink before a newer same-key
            // start can overtake this receipt. No network or disk under lock.
            publish();
            o.completed = self.serial;
            true
        } else { false }
    }
}
impl Drop for InviteResolveCall {
    fn drop(&mut self) {
        if let Ok(mut all) = invite_observations().lock()
            && let Some(o) = all.get_mut(&self.key) {
            o.active = o.active.saturating_sub(1);
        }
    }
}

pub fn resolve_invite(conn: Connection, me: SteamId, invite: GroupInviteRef, sink: Sink) {
    let observation = InviteResolveCall::start(me, &invite);
    tokio::spawn(async move {
        let key = invite.key();
        let result = read_invite(&conn, me, &invite).await;
        // An earlier in-flight resolve must not overwrite a newer preview.
        if let Some(call) = observation {
            call.complete(|| sink(Event::GroupInviteResolved { key, result }));
        } else {
            sink(Event::GroupInviteResolved { key, result });
        }
    });
}
// Scoped receipts deliberately bypass the legacy reference-keyed Event cache.
// The actor owns all preview nonces and one write lane on this actual connection.
#[derive(Clone, PartialEq, Eq)]
enum MutationKey {
    Join(GroupChatId, ChatRoomId), Create(Option<String>, Vec<SteamId>),
    Invite(GroupChatId, Option<ChatRoomId>, SteamId), Channel(GroupChatId, String),
}
impl MutationKey {
    fn from_action(action: &crate::GroupAction) -> Option<Self> {
        use crate::GroupAction::*;
        Some(match action {
            Resolve { .. } => return None,
            Join { group_id, chat_id, .. } => Self::Join(*group_id, *chat_id),
            CreateGroup { name, invitees } => {
                let mut ids = invitees.clone(); ids.sort_unstable(); ids.dedup();
                Self::Create(name.as_ref().map(|n| n.trim().to_string()), ids)
            }
            InviteFriend { group_id, chat_id, friend } => Self::Invite(*group_id, *chat_id, *friend),
            CreateVoiceChannel { group_id, name } => Self::Channel(*group_id, name.trim().to_string()),
        })
    }
}
struct GroupPreview {
    ticket: crate::GroupRequestTicket, invite: GroupInviteRef, info: GroupInviteInfo,
    control: crate::GroupControl, until: std::time::Instant, since: u64,
}
impl GroupPreview {
    fn matches(&self, ticket: crate::GroupRequestTicket, invite: &GroupInviteRef, gid: GroupChatId, cid: ChatRoomId) -> bool {
        self.ticket.owner == ticket.owner && self.ticket.launch_epoch == ticket.launch_epoch
            && self.ticket.op == crate::GroupOp::Resolve && self.control.resolved()
            && std::time::Instant::now() < self.until && &self.invite == invite
            && invite_matches(invite, &self.info, Some(gid), Some(cid)) && !self.info.banned
            && invite_time_valid(self.info.expires, self.info.kick_expires, unix_now())
    }
}
#[derive(Default)]
pub(crate) struct GroupWindow {
    last: u64,
    active: Vec<(crate::GroupOp, crate::GroupControl)>,
    previews: Arc<Mutex<BTreeMap<u64, GroupPreview>>>,
    mutations: Vec<(MutationKey, crate::GroupControl)>,
}
impl GroupWindow {
    pub(crate) fn retire(&mut self) {
        for (_, c) in self.active.drain(..) { c.revoke(); }
        self.previews.lock().unwrap().clear();
        self.mutations.clear();
    }
    pub(crate) fn submit(&mut self, request: crate::GroupRequest, conn: Connection, me: SteamId,
        epoch: u64, live: bool, active: ActiveGroups, management: Option<GroupManagementTicket>, sink: Sink) {
        use crate::{GroupAction as A, GroupOp as O, GroupReceipt as R};
        let ticket = request.ticket;
        let c = &request.control;
        if self.active.iter().any(|(_, a)| a.same(c)) { return; }
        if !live || !active.group_live() || me == 0 || epoch == 0 || ticket.owner != me
            || ticket.launch_epoch != epoch || ticket.nonce == 0 || ticket.nonce <= self.last {
            c.revoke(); return;
        }
        if let Some(target) = ManagementTarget::for_scoped(&request.action)
            && management.as_ref().is_none_or(|stamp| stamp.target != target || !stamp.still_current())
        {
            c.reject("Group membership or management permission changed before dispatch.");
            return;
        }
        self.last = ticket.nonce;
        self.active.retain(|(_, a)| a.running());
        self.mutations.retain(|(_, a)| a.running() || a.uncertain_write());
        let mutation = MutationKey::from_action(&request.action);
        let unknown = mutation.as_ref().is_some_and(|key| self.mutations.iter().any(|(k,a)| k == key && a.uncertain_write()));
        if self.active.len() >= 32 || (mutation.is_some() && (self.mutations.len() >= 128
            || self.active.iter().any(|(op,_)| *op != O::Resolve))) {
            c.reject("Another group request is still pending."); return;
        }
        if unknown && ticket.op != O::Join {
            c.reject("Previous write is unconfirmed; inspect current group state before continuing."); return;
        }
        let preview = if let A::Join { resolve_nonce, invite, group_id, chat_id } = &request.action {
            let mut p = self.previews.lock().unwrap();
            if !p.get(resolve_nonce).is_some_and(|old|
                old.matches(ticket, invite, *group_id, *chat_id)
                    && active.invite_current(*group_id, old.since)) {
                c.reject("Invitation review expired or changed."); return;
            }
            p.remove(resolve_nonce)
        } else { None };
        if !c.begin() { c.revoke(); return; }
        if let Some(stamp) = &management { c.bind_management(stamp.clone()); }
        self.active.push((ticket.op, c.clone()));
        if let Some(key) = mutation { self.mutations.push((key, c.clone())); }
        let previews = self.previews.clone();
        tokio::spawn(async move {
            let control = request.control.clone();
            let authority = || control.live() && active.group_live() && conn.steam_id() == me
                && conn.is_logged_on() && !conn.is_closed();
            let result = tokio::time::timeout(control.remaining(), async {
                if !authority() { return R::Rejected("Group session changed."); }
                match &request.action {
                    A::Resolve { invite } => {
                        let since = active.invite_generation();
                        let Ok(info) = read_invite(&conn, me, invite).await else { return R::Rejected("Group invitation unavailable."); };
                        if !authority() { return R::Rejected("Group session changed."); }
                        let mut map = previews.lock().unwrap();
                        if !authority() || !active.invite_current(info.group_id, since) {
                            return R::Rejected("Group invitation unavailable.");
                        }
                        map.retain(|_, p| std::time::Instant::now() < p.until && (p.control.running() || p.control.resolved()));
                        if map.len() >= 128 { return R::Rejected("Too many invitation previews; reopen the invitation."); }
                        map.insert(ticket.nonce, GroupPreview { ticket, invite: invite.clone(), info: info.clone(),
                            control: control.clone(), until: std::time::Instant::now() + std::time::Duration::from_secs(120), since });
                        R::Resolved(info)
                    }
                    A::Join { invite, group_id, chat_id, .. } => {
                        let Some(preview) = preview else { return R::Rejected("Invitation review expired."); };
                        scoped_join(&conn, me, &active, &control, &authority, invite, *group_id, *chat_id,
                            &preview, unknown, &sink).await
                    }
                    A::CreateGroup { name, invitees } => scoped_create_group(&conn, me, &active,
                        &control, &authority, name.as_deref(), invitees, &sink).await,
                    A::InviteFriend { group_id, chat_id, friend } => {
                        let Some(stamp) = &management else { return R::Rejected("Missing original invitation authority.") };
                        scoped_invite_friend(&conn, me, &active, &control, stamp, *group_id, *chat_id, *friend).await
                    }
                    A::CreateVoiceChannel { group_id, name } => {
                        let Some(stamp) = &management else { return R::Rejected("Missing original channel authority.") };
                        scoped_create_channel(&conn, me, &active, &control, stamp, *group_id, name, &sink).await
                    }
                }
            }).await;
            if !authority() || result.is_err() || management.as_ref().is_some_and(|stamp| !stamp.still_current()) {
                control.revoke();
                control.finish(R::Unknown("Group result unconfirmed."));
            } else {
                control.finish(result.unwrap());
            }
        });
    }
}
impl Drop for GroupWindow { fn drop(&mut self) { self.retire(); } }

fn valid_group_name(name: &str) -> bool { !name.trim().is_empty() && name.trim().chars().count() <= 100 }
fn valid_invitees(me: SteamId, invitees: &[SteamId]) -> bool {
    invitees.len() <= 64 && invitees.iter().all(|id| *id != 0 && *id != me)
        && invitees.iter().copied().collect::<BTreeSet<_>>().len() == invitees.len()
}
fn mutation_error(error: net::Error) -> crate::GroupReceipt {
    // Only an explicit server denial is definitive. Transport/timeouts and
    // unclassified service errors may have executed; never blindly replay.
    match error {
        net::Error::EResult(15 | 8, _) => crate::GroupReceipt::Rejected("Steam refused the group operation."),
        _ => crate::GroupReceipt::Unknown("Group operation unconfirmed; refresh current membership or channels."),
    }
}

async fn read_member_group(conn: &Connection, gid: GroupChatId) -> Option<ChatGroup> {
    read_member_group_checked(conn, gid, None).await
}

async fn read_member_group_checked(conn: &Connection, gid: GroupChatId,
    original: Option<(&GroupManagementTicket, &crate::GroupControl)>,
) -> Option<ChatGroup> {
    if gid == 0 { return None; }
    let req = CChatRoomGetMyChatRoomGroupsRequest::default();
    let call = conn.call::<_, CChatRoomGetMyChatRoomGroupsResponse>("ChatRoom.GetMyChatRoomGroups#1", &req);
    let reply = if let Some((stamp, control)) = original {
        stamp.call_guarded(call, |_| control.live(), |_| true).await?.ok()?
    } else { call.await.ok()? };
    let mut rows = reply.chat_room_groups.iter().filter(|p|
        p.group_summary.as_ref().is_some_and(|s| s.chat_group_id() == gid));
    let row = rows.next()?;
    if rows.next().is_some() { return None; }
    let summary = row.group_summary.as_ref()?;
    let user = row.user_chat_group_state.as_ref()?;
    if summary.disabled() || user.chat_group_id() != gid || user.time_joined() == 0
        || !matches!(i32::from(summary.rank()), 20 | 30 | 40 | 50) { return None; }
    let group = group_from_summary(summary, Some(user));
    if original.is_some_and(|(stamp, _)| !stamp.same_readback_membership(&group)) { return None; }
    Some(group)
}
fn exact_room(g: &ChatGroup, cid: ChatRoomId, voice: bool) -> bool {
    cid != 0 && g.rooms.iter().filter(|r| r.id == cid).count() == 1
        && g.rooms.iter().any(|r| r.id == cid && r.voice_allowed == voice)
}
fn write_boundary(conn: &Connection, me: SteamId, active: &ActiveGroups, control: &crate::GroupControl,
    authority: &impl Fn() -> bool, revision: Option<u64>, invitees: &[SteamId]) -> bool {
    authority() && conn.steam_id() == me && active.group_write_allowed(revision, invitees, control)
}

async fn scoped_join(conn: &Connection, me: SteamId, active: &ActiveGroups, control: &crate::GroupControl,
    authority: &impl Fn() -> bool, invite: &GroupInviteRef, gid: GroupChatId, cid: ChatRoomId,
    preview: &GroupPreview, unknown: bool, sink: &Sink) -> crate::GroupReceipt {
    use crate::GroupReceipt as R;
    let revision = active.current_generation();
    let Ok(info) = read_invite(conn, me, invite).await else { return R::Rejected("Invitation unavailable."); };
    if !authority() || !active.invite_current(gid, preview.since)
        || std::time::Instant::now() >= preview.until
        || !invite_matches(invite, &info, Some(gid), Some(cid)) || info.banned
        || !invite_time_valid(info.expires, info.kick_expires, unix_now())
    { return R::Rejected("Invitation expired, denied or changed."); }
    // A confirmed existing member only needs navigation; never convert an
    // already-member preview into a new join, even if stale cache disagrees.
    if info.already_member || preview.info.already_member || unknown {
        if let Some(g) = read_member_group(conn, gid).await
            && authority() && exact_room(&g, cid, false)
            && active.publish_invite(gid, preview.since, || sink(Event::ChatGroupUpdated(g)))
        {
            load_my_groups(conn.clone(), me, active.clone(), sink.clone());
            return R::Joined { group_id: gid, chat_id: cid, already_member: true };
        }
        return if unknown { R::Unknown("Previous join unconfirmed; membership not verified.") }
            else { R::Rejected("Current group membership could not be verified.") };
    }
    if active.state.lock().unwrap().members.contains_key(&gid) {
        if let Some(g) = read_member_group(conn, gid).await
            && authority() && exact_room(&g, cid, false)
            && active.publish_invite(gid, preview.since, || sink(Event::ChatGroupUpdated(g)))
        {
            return R::Joined { group_id: gid, chat_id: cid, already_member: true };
        }
        return R::Rejected("Membership changed; reopen the invitation.");
    }
    if !invite_time_valid(info.expires, info.kick_expires, unix_now()) || !authority()
        || !active.mark_invite_write(gid, preview.since, revision, &[], control) {
        return R::Rejected("Invitation/session changed before joining.");
    }
    let req = CChatRoomJoinChatRoomGroupRequest { chat_group_id: Some(gid), chat_id: Some(cid),
        invite_code: match invite { GroupInviteRef::Link { code } => Some(code.clone()), _ => None } };
    let result: Result<CChatRoomJoinChatRoomGroupResponse, _> = conn.call("ChatRoom.JoinChatRoomGroup#1", &req).await;
    if !authority() || !active.invite_current(gid, preview.since) {
        return R::Unknown("Join result unconfirmed.");
    }
    if let Ok(r) = &result {
        let valid = r.state.as_ref().is_some_and(|s| s.header_state.as_ref().is_some_and(|h|
            h.chat_group_id() == gid && !h.disabled())
            && s.chat_rooms.iter().filter(|c| c.chat_id() == cid).count() == 1
            && s.chat_rooms.iter().any(|c| c.chat_id() == cid && !c.voice_allowed()))
            && r.user_chat_state.as_ref().is_some_and(|u| u.chat_group_id() == gid && u.time_joined() != 0)
            && (r.join_chat_id() == 0 || r.join_chat_id() == cid);
        if valid {
            let mut g = ChatGroup { id: gid, ..Default::default() };
            if let Some(st) = &r.state { apply_group_state(&mut g, st, r.user_chat_state.as_ref(), me); }
            if !active.publish_invite(gid, preview.since, || {
                sink(Event::ChatGroupUpdated(g)); sink(Event::GroupJoined(gid));
            }) { return R::Unknown("Join result unconfirmed."); }
            load_my_groups(conn.clone(), me, active.clone(), sink.clone());
            return R::Joined { group_id: gid, chat_id: cid, already_member: false };
        }
    }
    if let Some(g) = read_member_group(conn, gid).await
        && authority() && exact_room(&g, cid, false)
    {
        if !active.publish_invite(gid, preview.since, || {
            sink(Event::ChatGroupUpdated(g)); sink(Event::GroupJoined(gid));
        }) { return R::Unknown("Join result unconfirmed."); }
        load_my_groups(conn.clone(), me, active.clone(), sink.clone());
        return R::Joined { group_id: gid, chat_id: cid, already_member: false };
    }
    if !authority() || !active.invite_current(gid, preview.since) {
        return R::Unknown("Join result unconfirmed.");
    }
    match result {
        Err(e) => mutation_error(e),
        Ok(_) => R::Unknown("Join accepted, but exact membership was not verified."),
    }
}

async fn scoped_create_group(conn: &Connection, me: SteamId, active: &ActiveGroups, control: &crate::GroupControl,
    authority: &impl Fn() -> bool, name: Option<&str>, invitees: &[SteamId], sink: &Sink) -> crate::GroupReceipt {
    use crate::GroupReceipt as R;
    if name.is_some_and(|n| !valid_group_name(n)) || !valid_invitees(me, invitees)
        || !write_boundary(conn, me, active, control, authority, None, invitees) {
        return R::Rejected("Invalid or no longer authorized group creation.");
    }
    let req = CChatRoomCreateChatRoomGroupRequest { name: name.map(|n| n.trim().to_string()),
        steamid_invitees: invitees.to_vec(), ..Default::default() };
    let r: CChatRoomCreateChatRoomGroupResponse = match conn.call("ChatRoom.CreateChatRoomGroup#1", &req).await {
        Ok(r) => r, Err(e) => return mutation_error(e),
    };
    let gid = r.chat_group_id();
    if !authority() || gid == 0 { return R::Unknown("Created group ID unconfirmed."); }
    let supplied = r.state.as_ref().is_some_and(|s| s.header_state.as_ref().is_some_and(|h|
        h.chat_group_id() == gid && !h.disabled()))
        && r.user_chat_state.as_ref().is_some_and(|u| u.chat_group_id() == gid && u.time_joined() != 0);
    let mut group = if supplied {
        let mut g = ChatGroup { id: gid, ..Default::default() };
        apply_group_state(&mut g, r.state.as_ref().unwrap(), r.user_chat_state.as_ref(), me);
        g
    } else {
        let Some(g) = read_member_group(conn, gid).await else { return R::Unknown("Created group membership unconfirmed."); };
        g
    };
    if !authority() { return R::Unknown("Group session changed."); }
    control.created(gid);
    sink(Event::ChatGroupUpdated(group.clone())); sink(Event::GroupJoined(gid));
    let mut name_saved = name.is_none();
    if let Some(name) = name.map(str::trim) {
        // Creating and naming are two distinct real requests. Never claim
        // naming success from the draft or retry the group creation.
        let revision = active.current_generation();
        if let Some(current) = read_member_group(conn, gid).await
            && current.effective_permissions(model::account_id(me)).can_change_tagline_avatar_name
            && write_boundary(conn, me, active, control, authority, Some(revision), &[])
        {
            let saved: Result<CChatRoomSaveChatRoomGroupResponse, _> = conn.call("ChatRoom.SaveChatRoomGroup#1",
                &CChatRoomSaveChatRoomGroupRequest { chat_group_id: Some(gid), name: Some(name.to_string()) }).await;
            if saved.is_ok() && let Some(g) = read_member_group(conn, gid).await
                && authority() && g.name == name {
                name_saved = true; group = g; sink(Event::ChatGroupUpdated(group));
            }
        }
    }
    if authority() { load_my_groups(conn.clone(), me, active.clone(), sink.clone()); }
    R::GroupCreated { group_id: gid, name_saved }
}

async fn scoped_invite_friend(conn: &Connection, me: SteamId, active: &ActiveGroups, control: &crate::GroupControl,
    stamp: &GroupManagementTicket, gid: GroupChatId, cid: Option<ChatRoomId>, friend: SteamId) -> crate::GroupReceipt {
    use crate::GroupReceipt as R;
    let revision = active.current_generation();
    let Some(g) = read_member_group_checked(conn, gid, Some((stamp, control))).await
        else { return R::Rejected("Current group membership unavailable."); };
    if !valid_invitees(me, &[friend]) || !g.effective_permissions(model::account_id(me)).can_invite
        || cid.is_some_and(|id| !exact_room(&g, id, false))
    {
        return R::Rejected("Friend, group, room or invitation permission changed.");
    }
    let req = CChatRoomInviteFriendToChatRoomGroupRequest { chat_group_id: Some(gid), steamid: Some(friend),
        chat_id: cid, skip_friendsui_check: Some(false) };
    let eligible_friend = |state: &GroupSubscriptions| state.group_friends.as_ref().is_some_and(|f| f.contains(&friend));
    let call = conn.call::<_, CChatRoomInviteFriendToChatRoomGroupResponse>("ChatRoom.InviteFriendToChatRoomGroup#1", &req);
    match stamp.call_guarded(call, |state| control.live() && eligible_friend(state),
        |state| state.revision == revision && control.mark_write()).await
    {
        Some(Ok(_)) => R::InviteAccepted { group_id: gid, chat_id: cid, friend },
        Some(Err(e)) => mutation_error(e),
        None => R::Unknown("Invitation result unconfirmed."),
    }
}

async fn scoped_create_channel(conn: &Connection, me: SteamId, active: &ActiveGroups, control: &crate::GroupControl,
    stamp: &GroupManagementTicket, gid: GroupChatId, name: &str, sink: &Sink) -> crate::GroupReceipt {
    use crate::GroupReceipt as R;
    let revision = active.current_generation();
    let Some(g) = read_member_group_checked(conn, gid, Some((stamp, control))).await
        else { return R::Rejected("Current group membership unavailable."); };
    if !valid_group_name(name) || !g.effective_permissions(model::account_id(me)).can_create_rename_delete_channel {
        return R::Rejected("Channel name or current group permission unavailable.");
    }
    let req = CChatRoomCreateChatRoomRequest { chat_group_id: Some(gid), name: Some(name.trim().to_string()), allow_voice: Some(true) };
    let call = conn.call::<_, CChatRoomCreateChatRoomResponse>("ChatRoom.CreateChatRoom#1", &req);
    let r = match stamp.call_guarded(call, |_| control.live(),
        |state| state.revision == revision && control.mark_write()).await {
        Some(Ok(r)) => r,
        Some(Err(e)) => return mutation_error(e),
        None => return R::Unknown("Channel creation result unconfirmed."),
    };
    let Some(room) = r.chat_room else { return R::Unknown("Created channel ID unavailable."); };
    let id = room.chat_id();
    if id == 0 || !room.voice_allowed() { return R::Unknown("Created channel identity unconfirmed."); }
    // Preserve the original requirement to verify Steam's returned ID, not
    // to infer it by name or to skip the publish boundary after verification.
    let Some(g) = read_member_group_checked(conn, gid, Some((stamp, control))).await
        else { return R::Unknown("Created channel readback unavailable."); };
    if !exact_room(&g, id, true) || !g.rooms.iter().any(|room| room.id == id && room.name == name.trim())
        || stamp.with_current(|_, _| {
            if !control.live() { return false; }
            sink(Event::ChatGroupUpdated(g));
            true
        }) != Some(true)
    {
        return R::Unknown("Created voice channel not verified in its group.");
    }
    // Existing normal roster refresh is not a second write. Its ordinary
    // revision/signed-owner fences remain unchanged.
    if stamp.still_current() { load_my_groups(conn.clone(), me, active.clone(), sink.clone()); }
    R::VoiceChannelCreated { group_id: gid, chat_id: id }
}

#[cfg(test)]
mod w32_group_scope_tests {
    use super::*;

    #[test]
    fn m28o_late_invite_reply_does_not_restore_removed_or_reused_group() {
        let active = ActiveGroups::default();
        let mut published = 0;
        let group = ChatGroup { id: 12, time_joined: 10, ..Default::default() };
        // The Join notification may precede the reply for a new member.
        let first = active.invite_generation();
        forget_active(&active, group.id, false);
        assert!(active.publish_invite(group.id, first, || published += 1));
        let rev = active.snapshot_revision();
        assert!(replace_active(&active, rev, std::slice::from_ref(&group)));
        remove_active(&active, group.id);
        assert!(!active.publish_invite(group.id, first, || published += 1));
        // A fresh read can be admitted; reinstating the same numeric IDs does
        // not renew the preview or receipt that predated removal.
        let fresh = active.invite_generation();
        let rev = active.snapshot_revision();
        assert!(replace_active(&active, rev, &[ChatGroup { time_joined: 11, ..group }]));
        assert!(!active.publish_invite(12, first, || published += 1));
        assert!(active.publish_invite(12, fresh, || published += 1));
        assert_eq!(published, 2);
    }

    #[test]
    fn m28o_invite_room_revision_is_targeted_and_invalidates_write_handoff() {
        let active = ActiveGroups::default();
        let group = ChatGroup { id: 12, time_joined: 10, rooms: vec![
            ChatRoomChannel { id: 13, ..Default::default() },
        ], ..Default::default() };
        let revision = active.snapshot_revision();
        assert!(replace_active(&active, revision, std::slice::from_ref(&group)));
        let since = active.invite_generation();
        remove_active(&active, 99);
        assert!(active.invite_current(12, since));
        // Start invite work after the roster request, but before its changed
        // reply. A separate generation still distinguishes those observations.
        let revision = active.snapshot_revision();
        let since = active.invite_generation();
        let room = ChatRoomChannel { id: 13, voice_allowed: true, ..Default::default() };
        let (request, _pending) = crate::GroupRequest::new(4, 5, 6, crate::GroupAction::Join {
            resolve_nonce: 1, group_id: 12, chat_id: 13,
            invite: GroupInviteRef::Direct { group_id: 12, chat_id: 13 },
        }, || {});
        assert!(request.control.begin());
        assert!(replace_active(&active, revision, &[ChatGroup { rooms: vec![room], ..group }]));
        assert!(!active.mark_invite_write(12, since, revision, &[], &request.control));
        assert!(!active.publish_invite(12, since, || panic!("superseded reply published")));
        assert!(active.invite_current(99, since));

        let since = active.invite_generation();
        active.disconnect_rooms(&[]);
        assert!(!active.invite_current(12, since));
        assert!(!active.invite_current(99, since));
        let fresh = active.invite_generation();
        assert!(active.invite_current(12, fresh));
        active.retire();
        assert!(!active.invite_current(12, fresh));
        assert!(ActiveGroups::default().invite_current(12, 0));
    }

    #[test]
    fn w32_exact_group_preview_and_membership_source() {
        let invite = GroupInviteRef::Direct { group_id: 12, chat_id: 0 };
        let info = GroupInviteInfo { key: invite.key(), group_id: 12, chat_id: 13,
            name: "fixture".into(), avatar_url: None, member_count: 1, banned: false,
            kick_expires: 0, expires: 0, already_member: false };
        let action = crate::GroupAction::Resolve { invite: invite.clone() };
        let (r, mut pending) = crate::GroupRequest::new(4, 5, 6, action, || {});
        assert!(r.control.begin()); r.control.finish(crate::GroupReceipt::Resolved(info.clone()));
        assert!(pending.try_recv().is_some());
        let mut p = GroupPreview { ticket: r.ticket, invite: invite.clone(), info, control: r.control,
            until: std::time::Instant::now() + std::time::Duration::from_secs(10), since: 0 };
        let mut join = crate::GroupRequestTicket { owner: 4, launch_epoch: 5, nonce: 7, op: crate::GroupOp::Join };
        assert!(p.matches(join, &invite, 12, 13)); assert!(!p.matches(join, &invite, 12, 14));
        assert!(!p.matches(join, &GroupInviteRef::Link { code: "fixture".into() }, 12, 13));
        join.launch_epoch = 6; assert!(!p.matches(join, &invite, 12, 13)); join.launch_epoch = 5;
        p.until = std::time::Instant::now(); assert!(!p.matches(join, &invite, 12, 13));
        let mut g = ChatGroup { id: 12, rooms: vec![ChatRoomChannel { id: 13, voice_allowed: true, ..Default::default() }], ..Default::default() };
        assert!(exact_room(&g, 13, true)); assert!(!exact_room(&g, 13, false));
        g.rooms.push(g.rooms[0].clone()); assert!(!exact_room(&g, 13, true));
        assert!(!valid_invitees(4, &[4])); assert!(!valid_invitees(4, &[5,5]));
    }
}
pub fn ack_message(conn: &Connection, group_id: GroupChatId, chat_id: ChatRoomId, timestamp: u32) {
    let _ = conn.notify_service(
        "ChatRoom.AckChatMessage#1",
        &CChatRoomAckChatMessageNotification {
            chat_group_id: Some(group_id),
            chat_id: Some(chat_id),
            timestamp: Some(timestamp),
        },
    );
}

/// The only consumer for the classified bare UI management commands. Its
/// request arguments are the original ones; no queued action is replayed or
/// re-admitted using the successor's account, room or capability.
pub(crate) fn run_queued_management(command: crate::Command, ticket: GroupManagementTicket, sink: Sink) {
    use crate::Command::*;
    if ManagementTarget::for_command(&command) != Some(ticket.target) { return; }
    tokio::spawn(async move {
        let Some((conn, me, active)) = ticket.with_current(|s, _| (s.conn.clone(), s.owner, s.active.clone())) else { return };
        let group_id = ticket.target.group;
        macro_rules! call {
            ($stamp:expr, $response:ty, $method:literal, $req:expr) => {{
                let req = $req;
                $stamp.call(conn.call::<_, $response>($method, &req)).await
            }};
        }
        macro_rules! refresh {
            ($res:expr, $label:literal) => {
                match $res {
                    Some(Ok(_)) => {
                        if let Some((revision, all)) = ticket.with_current(|_, state|
                            (state.revision, state.interested.iter().copied().collect()))
                        {
                            activate_groups_checked(conn, me, active, revision, all,
                                vec![group_id], sink, Some(ticket)).await;
                        }
                    }
                    Some(Err(e)) => ticket.report_error(&sink, format!("{}: {e}", $label)),
                    None => {}
                }
            };
        }
        match command {
            InviteToChatGroup { chat_id, friend, .. } => {
                if let Some(Err(e)) = call!(ticket, CChatRoomInviteFriendToChatRoomGroupResponse,
                    "ChatRoom.InviteFriendToChatRoomGroup#1", CChatRoomInviteFriendToChatRoomGroupRequest {
                        chat_group_id: Some(group_id), steamid: Some(friend), chat_id, skip_friendsui_check: Some(true),
                    })
                { ticket.report_error(&sink, format!("Couldn't invite friend to group: {e}")); }
            }
            LeaveChatGroup { .. } => {
                let Some(leaving) = ticket.begin_leave() else { return };
                match call!(leaving, CChatRoomLeaveChatRoomGroupResponse, "ChatRoom.LeaveChatRoomGroup#1",
                    CChatRoomLeaveChatRoomGroupRequest { chat_group_id: Some(group_id) })
                {
                    Some(Ok(_)) => leaving.confirm_leave(&sink),
                    Some(Err(e)) => leaving.report_error(&sink, format!("Couldn't leave group chat: {e}")),
                    None => {}
                }
            }
            SaveChatGroup { name, .. } => refresh!(
                call!(ticket, CChatRoomSaveChatRoomGroupResponse, "ChatRoom.SaveChatRoomGroup#1",
                    CChatRoomSaveChatRoomGroupRequest { chat_group_id: Some(group_id), name: Some(name) }),
                "Couldn't save group chat"),
            RenameChatGroup { name, .. } => refresh!(
                call!(ticket, CChatRoomRenameChatRoomGroupResponse, "ChatRoom.RenameChatRoomGroup#1",
                    CChatRoomRenameChatRoomGroupRequest { chat_group_id: Some(group_id), name: Some(name) }),
                "Couldn't rename group chat"),
            SetChatGroupTagline { tagline, .. } => refresh!(
                call!(ticket, CChatRoomSetChatRoomGroupTaglineResponse, "ChatRoom.SetChatRoomGroupTagline#1",
                    CChatRoomSetChatRoomGroupTaglineRequest { chat_group_id: Some(group_id), tagline: Some(tagline) }),
                "Couldn't update group tagline"),
            CreateChatChannel { name, allow_voice, .. } => refresh!(
                call!(ticket, CChatRoomCreateChatRoomResponse, "ChatRoom.CreateChatRoom#1",
                    CChatRoomCreateChatRoomRequest { chat_group_id: Some(group_id), name: Some(name), allow_voice: Some(allow_voice) }),
                "Couldn't create channel"),
            RenameChatChannel { chat_id, name, .. } => refresh!(
                call!(ticket, CChatRoomRenameChatRoomResponse, "ChatRoom.RenameChatRoom#1",
                    CChatRoomRenameChatRoomRequest { chat_group_id: Some(group_id), chat_id: Some(chat_id), name: Some(name) }),
                "Couldn't rename channel"),
            DeleteChatChannel { chat_id, .. } => {
                match call!(ticket, CChatRoomDeleteChatRoomResponse, "ChatRoom.DeleteChatRoom#1",
                    CChatRoomDeleteChatRoomRequest { chat_group_id: Some(group_id), chat_id: Some(chat_id) })
                {
                    Some(Ok(_)) => if let Some((confirmed, revision, all)) = ticket.confirm_channel_delete() {
                        activate_groups_checked(conn, me, active, revision, all,
                            vec![group_id], sink, Some(confirmed)).await;
                    },
                    Some(Err(e)) => ticket.report_error(&sink, format!("Couldn't delete channel: {e}")),
                    None => {}
                }
            }
            CreateGroupInviteLink { chat_id, seconds_valid, .. } => {
                match call!(ticket, CChatRoomCreateInviteLinkResponse, "ChatRoom.CreateInviteLink#1",
                    CChatRoomCreateInviteLinkRequest { chat_group_id: Some(group_id), seconds_valid: Some(seconds_valid), chat_id })
                {
                    Some(Ok(_)) => load_invite_links(&conn, &ticket, &sink).await,
                    Some(Err(e)) => ticket.report_error(&sink, format!("Couldn't create invite link: {e}")),
                    None => {}
                }
            }
            DeleteGroupInviteLink { code, .. } => {
                match call!(ticket, CChatRoomDeleteInviteLinkResponse, "ChatRoom.DeleteInviteLink#1",
                    CChatRoomDeleteInviteLinkRequest { chat_group_id: Some(group_id), invite_code: Some(code) })
                {
                    Some(Ok(_)) => load_invite_links(&conn, &ticket, &sink).await,
                    Some(Err(e)) => ticket.report_error(&sink, format!("Couldn't delete invite link: {e}")),
                    None => {}
                }
            }
            LoadGroupInviteLinks { .. } => load_invite_links(&conn, &ticket, &sink).await,
            KickGroupMember { steam_id, expiration_secs, .. } => {
                if let Some(Err(e)) = call!(ticket, CChatRoomKickUserResponse, "ChatRoom.KickUserFromGroup#1",
                    CChatRoomKickUserRequest { chat_group_id: Some(group_id), steamid: Some(steam_id), expiration: Some(expiration_secs) })
                { ticket.report_error(&sink, format!("Couldn't kick member: {e}")); }
            }
            BanGroupMember { steam_id, ban, .. } => {
                match call!(ticket, CChatRoomSetUserBanStateResponse, "ChatRoom.SetUserBanState#1",
                    CChatRoomSetUserBanStateRequest { chat_group_id: Some(group_id), steamid: Some(steam_id), ban_state: Some(ban) })
                {
                    Some(Ok(_)) => load_ban_list(&conn, &ticket, &sink).await,
                    Some(Err(e)) => ticket.report_error(&sink, format!("Couldn't update ban state: {e}")),
                    None => {}
                }
            }
            LoadGroupBanList { .. } => load_ban_list(&conn, &ticket, &sink).await,
            DeleteGroupMessages { chat_id, messages, .. } => {
                match call!(ticket, CChatRoomDeleteChatMessagesResponse, "ChatRoom.DeleteChatMessages#1",
                    CChatRoomDeleteChatMessagesRequest { chat_group_id: Some(group_id), chat_id: Some(chat_id),
                        messages: messages.iter().map(|&(t, o)| c_chat_room_delete_chat_messages_request::Message {
                            server_timestamp: Some(t), ordinal: Some(o),
                        }).collect() })
                {
                    Some(Ok(_)) => ticket.publish(&sink, Event::GroupMessageDeleted { group_id, chat_id, messages }),
                    Some(Err(e)) => ticket.report_error(&sink, format!("Couldn't delete messages: {e}")),
                    None => {}
                }
            }
            _ => unreachable!("management command classification must match dispatcher"),
        };
    });
}

async fn load_invite_links(conn: &Connection, ticket: &GroupManagementTicket, sink: &Sink) {
    let group_id = ticket.target.group;
    let req = CChatRoomGetInviteLinksForGroupRequest { chat_group_id: Some(group_id) };
    let call = conn.call::<_, CChatRoomGetInviteLinksForGroupResponse>("ChatRoom.GetInviteLinksForGroup#1", &req);
    if let Some(result) = ticket.call(call).await {
        let result = result.map(|r| r.invite_links.iter().map(|l| GroupInviteLink {
            code: l.invite_code().to_string(), creator: l.steamid_creator(),
            expires: l.time_expires(), chat_id: l.chat_id(),
        }).collect()).map_err(|e| e.to_string());
        ticket.publish(sink, Event::GroupInviteLinks { group_id, result });
    }
}

async fn load_ban_list(conn: &Connection, ticket: &GroupManagementTicket, sink: &Sink) {
    let group_id = ticket.target.group;
    let req = CChatRoomGetBanListRequest { chat_group_id: Some(group_id) };
    let call = conn.call::<_, CChatRoomGetBanListResponse>("ChatRoom.GetBanList#1", &req);
    if let Some(result) = ticket.call(call).await {
        let result = result.map(|r| r.bans.iter().map(|b| GroupBanInfo {
            steam_id: account_to_steam_id(b.accountid()), actor: account_to_steam_id(b.accountid_actor()),
            time_banned: b.time_banned(), reason: b.ban_reason().to_string(),
        }).collect()).map_err(|e| e.to_string());
        ticket.publish(sink, Event::GroupBanList { group_id, result });
    }
}

#[allow(clippy::too_many_arguments)]
pub fn update_reaction(
    conn: Connection,
    me: SteamId,
    group_id: GroupChatId,
    chat_id: ChatRoomId,
    timestamp: u32,
    ordinal: u32,
    reaction_type: i32,
    reaction: String,
    add: bool,
    sink: Sink,
) {
    tokio::spawn(async move {
        let req = CChatRoomUpdateMessageReactionRequest {
            chat_group_id: Some(group_id),
            chat_id: Some(chat_id),
            server_timestamp: Some(timestamp),
            ordinal: Some(ordinal),
            reaction_type: Some(reaction_type),
            reaction: Some(reaction.clone()),
            is_add: Some(add),
        };
        match conn.call::<_, CChatRoomUpdateMessageReactionResponse>("ChatRoom.UpdateMessageReaction#1", &req).await {
            Ok(_) => sink(Event::GroupMessageReaction {
                group_id,
                chat_id,
                timestamp,
                ordinal,
                reaction_type,
                reaction,
                reactor: me,
                is_add: add,
            }),
            Err(e) => sink(Event::Error(format!("Couldn't update reaction: {e}"))),
        }
    });
}

pub fn set_preferences(conn: Connection, me: SteamId, active: ActiveGroups, group_id: GroupChatId, unread_muted: bool, desktop_level: Option<i32>, sink: Sink) {
    tokio::spawn(async move {
        let req = CChatRoomSetUserChatGroupPreferencesRequest {
            chat_group_id: Some(group_id),
            chat_group_preferences: Some(c_chat_room_set_user_chat_group_preferences_request::ChatGroupPreferences {
                unread_indicator_muted: Some(unread_muted),
                desktop_notification_level: desktop_level,
                ..Default::default()
            }),
            ..Default::default()
        };
        if let Err(e) = conn.call::<_, CChatRoomSetUserChatGroupPreferencesResponse>("ChatRoom.SetUserChatGroupPreferences#1", &req).await {
            sink(Event::Error(format!("Couldn't save group notification settings: {e}")));
        } else {
            load_my_groups(conn, me, active, sink);
        }
    });
}

pub fn search_members(conn: Connection, group_id: GroupChatId, query: String, sink: Sink) {
    tokio::spawn(async move {
        let req = CChatRoomSearchMembersRequest {
            chat_group_id: Some(group_id),
            search_id: Some(1),
            search_text: Some(query),
            max_results: Some(50),
        };
        if let Ok(resp) = conn.call::<_, CChatRoomSearchMembersResponse>("ChatRoom.SearchMembers#1", &req).await {
            let mut results = Vec::new();
            for m in &resp.matching_members {
                if let Some(p) = &m.persona {
                    results.push(persona_from_proto(p));
                } else {
                    results.push(Persona { steam_id: account_to_steam_id(m.accountid() as u32), ..Default::default() });
                }
            }
            if !results.is_empty() {
                sink(Event::Personas(results.clone()));
            }
            sink(Event::GroupMemberSearch { group_id, results });
        }
    });
}

/// Handle incoming `ChatRoomClient.*` service notifications pushed by Steam CM.
pub fn handle_notification(conn: &Connection, me: SteamId, active: &ActiveGroups, name: &str, p: &net::Packet, sink: &Sink) -> net::Result<()> {
    if name.starts_with("ChatRoomClient.NotifyIncomingChatMessage") {
        let n: CChatRoomIncomingChatMessageNotification = p.body()?;
        let msg = message_from_notification(me, &n);
        let sender = msg.from;
        sink(Event::GroupMessage(msg));
        request_personas(conn, me, [sender]);
    } else if name.starts_with("ChatRoomClient.NotifyChatMessageModified") {
        let n: CChatRoomChatMessageModifiedNotification = p.body()?;
        let deleted: Vec<(u32, u32)> = n
            .messages
            .iter()
            .filter(|m| m.deleted())
            .map(|m| (m.server_timestamp(), m.ordinal()))
            .collect();
        if !deleted.is_empty() {
            sink(Event::GroupMessageDeleted {
                group_id: n.chat_group_id(),
                chat_id: n.chat_id(),
                messages: deleted,
            });
        }
    } else if name.starts_with("ChatRoomClient.NotifyMessageReaction") {
        let n: CChatRoomMessageReactionNotification = p.body()?;
        sink(Event::GroupMessageReaction {
            group_id: n.chat_group_id(),
            chat_id: n.chat_id(),
            timestamp: n.server_timestamp(),
            ordinal: n.ordinal(),
            reaction_type: n.reaction_type().into(),
            reaction: n.reaction().to_string(),
            reactor: n.reactor(),
            is_add: n.is_add(),
        });
    } else if name.starts_with("ChatRoomClient.NotifyAckChatMessageEcho") {
        let n: CChatRoomAckChatMessageNotification = p.body()?;
        sink(Event::GroupAck {
            group_id: n.chat_group_id(),
            chat_id: n.chat_id(),
            timestamp: n.timestamp(),
        });
    } else if name.starts_with("ChatRoomClient.NotifyMemberStateChange") {
        let n: CChatRoomMemberStateChangeNotification = p.body()?;
        if let Some(m) = &n.member {
            let member = member_from_proto(m);
            let id = member.steam_id;
            // EChatRoomMemberStateChange: 2 Parted, 3 Kicked, 10 Banned.
            if id == me {
                match n.change() as i32 {
                    2 | 3 | 10 => {
                        // Close the editor and drop caches in the same FIFO
                        // turn that retires actor-side authority.
                        publish_peer_removal(active, n.chat_group_id(), sink);
                        return Ok(());
                    }
                    // Joined, rank/role change, or mute. An old lease never
                    // crosses this membership transition even when IDs match.
                    1 | 7 | 9 | 12 => {
                        // The first positive Join notification may precede its
                        // own reply. It does not invalidate that pending Join.
                        forget_active(active, n.chat_group_id(), n.change() as i32 != 1);
                        load_my_groups(conn.clone(), me, active.clone(), sink.clone());
                    }
                    _ => {}
                }
            }
            sink(Event::GroupMemberChanged {
                group_id: n.chat_group_id(),
                member,
                change: n.change().into(),
            });
            request_personas(conn, me, [id]);
        }
    } else if name.starts_with("ChatRoomClient.NotifyChatRoomHeaderStateChange") {
        let n: CChatRoomChatRoomHeaderStateNotification = p.body()?;
        if let Some(h) = &n.header_state {
            // Role-action/header changes invalidate a concurrent group-management read.
            let mut g = ChatGroup { id: h.chat_group_id(), ..Default::default() };
            apply_header(&mut g, h);
            active.header_updated(&g, h.disabled());
            sink(Event::GroupHeaderUpdated(g));
        }
    } else if name.starts_with("ChatRoomClient.NotifyChatRoomGroupRoomsChange") {
        let n: CChatRoomChatRoomGroupRoomsChangeNotification = p.body()?;
        let mut g = ChatGroup::default();
        apply_rooms(&mut g, n.default_chat_id(), &n.chat_rooms);
        sink(active.voice_rooms_changed_event(n.chat_group_id(), n.default_chat_id(), g.rooms));
    } else if name.starts_with("ChatRoomClient.NotifyChatGroupUserStateChanged") {
        let n: ChatRoomClientNotifyChatGroupUserStateChangedNotification = p.body()?;
        let gid = n.chat_group_id();
        // EChatRoomMemberStateChange: 2 Parted, 3 Kicked, 10 Banned.
        if matches!(n.user_action() as i32, 1 | 7 | 9 | 12) {
            forget_active(active, gid, n.user_action() as i32 != 1);
        }
        if matches!(n.user_action() as i32, 2 | 3 | 10) || n.group_summary.as_ref().is_some_and(|g| g.disabled()) {
            publish_peer_removal(active, gid, sink);
        } else if let Some(summary) = &n.group_summary {
            // This notification is not the signed GetMy roster. Refetch below;
            // no reply from the superseded policy may publish in that window.
            active.retire_text_history(gid);
            let g = group_from_summary(summary, n.user_chat_group_state.as_ref());
            let ids = g.top_members.clone();
            if g.id == gid && group_transport_current(conn, me)
                && p.header.steamid.is_none_or(|id| id == 0 || id == me)
                && active.publish_member_summary(g, sink)
            {
                request_personas(conn, me, ids);
            }
            // Activate the newly joined group for live messages.
            load_my_groups(conn.clone(), me, active.clone(), sink.clone());
        } else {
            load_my_groups(conn.clone(), me, active.clone(), sink.clone());
        }
    } else if name.starts_with("ChatRoomClient.NotifyChatRoomDisconnect") {
        active.apply_disconnect(p, group_transport_current(conn, me).then_some(me));
        load_my_groups(conn.clone(), me, active.clone(), sink.clone());
    } else if name.starts_with("ChatRoomClient.NotifyMemberListViewUpdated") {
        if group_transport_current(conn, me)
            && p.header.steamid.is_none_or(|id| id == 0 || id == me)
        {
            active.publish_member_view(p.body()?, sink);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn m29l_group_history_reducer_retains_server_frontier_on_failure_and_drops_retired_reads() {
        use crate::{Event, GroupHistoryOutcome as O, GroupHistoryReadTicket as Ticket, GroupHistoryStatus as S};
        let active = super::ActiveGroups::default();
        let owner = 771;
        let epoch = crate::session::community_order();
        let g = model::ChatGroup { id: 4, time_joined: 10, my_rank: 20, default_role_id: 7,
            role_actions: vec![model::ChatRoleActions { role_id: 7, can_chat: true, can_view_history: true, ..Default::default() }],
            rooms: vec![model::ChatRoomChannel { id: 2, ..Default::default() },
                model::ChatRoomChannel { id: 3, ..Default::default() }], ..Default::default() };
        assert!(super::replace_active(&active, active.snapshot_revision(), std::slice::from_ref(&g)));
        active.bind_history_view(owner, epoch);
        super::observe_history_navigation(owner,epoch,Some((4,2)),false);
        let request = |before| {
            let order = crate::session::community_order();
            let read = active.history_request(4, 2, order).unwrap();
            let (group, room, membership, visit) = read.turn();
            Ticket { owner, epoch, group, room, before, membership, visit, order }
        };
        let row = |time| model::GroupMessage { group_id: 4, chat_id: 2, from: 12, time, ordinal: 1,
            text: "synthetic".into(), invite: None, group_invite: None, deleted: false,
            server_msg: None, reactions: vec![], mentioned_me: false, media: vec![] };
        let mut state = crate::State::default();
        state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner, epoch });
        state.apply(&Event::Link(crate::Link::Online));
        state.apply(&Event::ChatGroups(vec![g.clone()]));
        let send = |state:&mut crate::State, ticket, outcome| state.apply(&Event::GroupHistoryReadback { ticket, outcome });

        let first = request(None);
        send(&mut state,first,O::Loading);
        send(&mut state,first,O::Failed);
        assert_eq!(state.group_history_status(4,2,None),Some((first.order,S::Failed)));
        assert!(!state.group_messages.contains_key(&(4,2)));
        assert!(!state.group_more_history.contains_key(&(4,2)));
        let retry = request(None);
        send(&mut state,retry,O::Loading);
        send(&mut state,first,O::Page{more:false,messages:vec![]});
        send(&mut state,retry,O::Page{more:true,messages:vec![row(40)]});
        state.apply(&Event::GroupMessage(row(30))); // live row is not a server-page boundary
        let before = (40,1);
        assert_eq!(state.group_history_cursor(4,2),Some(before));
        assert!(state.older_group_history(4,2,(30,1)).is_none());
        let older = request(Some(before));
        send(&mut state,older,O::Loading);
        assert!(state.older_group_history(4,2,before).is_none());
        send(&mut state,older,O::Failed);
        assert_eq!(state.group_history_cursor(4,2),Some(before));
        assert_eq!(state.group_more_history.get(&(4,2)),Some(&true));
        assert_eq!(state.group_messages.get(&(4,2)).unwrap().len(),2);
        assert!(state.older_group_history(4,2,before).is_some());
        let next = request(Some(before));
        send(&mut state,next,O::Loading);
        send(&mut state,older,O::Failed);
        assert_eq!(state.group_history_status(4,2,Some(before)),Some((next.order,S::Loading)));

        super::observe_history_navigation(owner,epoch,Some((4,3)),false);
        super::observe_history_navigation(owner,epoch,Some((4,2)),false);
        send(&mut state,next,O::Page{more:false,messages:vec![row(20)]});
        send(&mut state,next,O::Failed);
        assert_eq!(state.group_history_cursor(4,2),Some(before));
        let new = request(Some(before));
        send(&mut state,new,O::Loading);
        let mut deny = g.clone();
        deny.role_actions[0].can_view_history = false;
        active.header_updated(&deny, false);
        send(&mut state,new,O::Failed);
        send(&mut state,new,O::Page{more:false,messages:vec![row(20)]});
        assert!(state.group_history_status(4,2,Some(before)).is_none());
        assert_eq!(state.group_history_cursor(4,2),Some(before));
        state.apply(&Event::Link(crate::Link::Offline));
        assert!(state.older_group_history(4,2,before).is_none());
        assert!(state.group_history_reads.is_empty());
    }

    #[test]
    fn w52_history_binds_queued_and_pending_reads_to_one_text_membership() {
        let active = super::ActiveGroups::default();
        let order = crate::session::community_order;
        let mut g = model::ChatGroup { id: 4, time_joined: 10, my_rank: 20, default_role_id: 7,
            role_actions: vec![model::ChatRoleActions { role_id: 7, can_chat: true, can_view_history: true,
                can_create_rename_delete_channel: true, ..Default::default() }],
            rooms: vec![model::ChatRoomChannel { id: 2, ..Default::default() },
                model::ChatRoomChannel { id: 3, ..Default::default() },
                model::ChatRoomChannel { id: 5, voice_allowed: true, ..Default::default() }], ..Default::default() };
        let register = |g: &model::ChatGroup| {
            assert!(super::replace_active(&active, active.snapshot_revision(), std::slice::from_ref(g)));
        };
        // A preview/unauthenticated roster row cannot establish a text ticket.
        assert!(super::install_roster(&active, active.snapshot_revision(), &[g.clone()], &Default::default()));
        assert!(active.history_request(4, 2, order()).is_none());
        register(&g);
        assert!(active.history_request(4, 5, order()).is_none()); // voice lease is not a text lease
        let origin = (17, crate::session::community_order());
        active.bind_history_view(origin.0, origin.1);
        super::observe_history_navigation(origin.0, origin.1, Some((4, 2)), false);
        let recent = active.history_request(4, 2, order()).unwrap();
        super::observe_history_navigation(origin.0 + 1, origin.1, Some((4, 3)), false);
        let older = active.history_request(4, 2, order()).unwrap();
        register(&g); // unchanged authoritative roster preserves both independent cursor requests
        let mut rows = Vec::new();
        assert!(older.with_current(|| rows.push(1)));
        assert!(recent.with_current(|| rows.push(2)));
        let queued_old = order();
        super::remove_active(&active, 4);
        assert!(!older.with_current(|| rows.push(9)));
        register(&g); // same connection, IDs, join timestamp, roles and cursor (ABA)
        assert!(active.history_request(4, 2, queued_old).is_none());
        assert!(!recent.with_current(|| rows.push(9)));
        let current = active.history_request(4, 2, order()).unwrap();
        let mut deny = g.clone();
        deny.role_actions[0].can_view_history = false; // can_chat remains true
        active.header_updated(&deny, false);
        assert!(active.history_request(4, 2, order()).is_none());
        active.header_updated(&g, false);
        assert!(!current.with_current(|| rows.push(9)));
        let home = active.history_request(4, 2, order()).unwrap();
        let away = active.history_request(4, 3, order()).unwrap();
        assert!(!home.with_current(|| rows.push(9)));
        let back = active.history_request(4, 2, order()).unwrap();
        assert!(!away.with_current(|| rows.push(9)));
        assert!(!home.with_current(|| rows.push(9)));
        assert!(back.with_current(|| rows.push(3)));
        // Cached GUI visits produce no network request; still retire a pending
        // callback even if the user returns to the original cached room.
        super::observe_history_navigation(origin.0, origin.1, Some((4, 3)), false);
        super::observe_history_navigation(origin.0, origin.1, Some((4, 2)), false);
        assert!(!back.with_current(|| rows.push(9)));
        let back = active.history_request(4, 2, order()).unwrap();
        active.history_left(None, order()); // direct-message navigation
        assert!(!back.with_current(|| rows.push(9)));
        let old_room = active.history_request(4, 2, order()).unwrap();
        let queued_room = order();
        let scope = active.channel_delete_scope(4, 2).unwrap();
        assert!(active.confirm_channel_delete(scope).is_some()); // confirmed deletion
        active.update_voice_rooms(4, &g.rooms);
        assert!(active.history_request(4, 2, queued_room).is_none());
        assert!(!old_room.with_current(|| rows.push(9)));
        let current = active.history_request(4, 2, order()).unwrap();
        active.retire(); // owner/transport swap is permanent
        assert!(!current.with_current(|| rows.push(9)));
        assert!(active.history_request(4, 2, order()).is_none());
        assert_eq!(rows, vec![1, 2, 3]);
        g.rooms.push(g.rooms[0].clone()); // ambiguous duplicate is not an addressable room
        assert!(!super::confirmed_room_history(&g, 2));
    }
    use super::*;

    #[test]
    fn persona_retains_rich_presence_token_for_localization() {
        use c_msg_client_persona_state::{Friend, friend::Kv};
        for (wire, expected) in [
            (" #Status_InMatch ", Some("#Status_InMatch")),
            (" In a match ", Some("In a match")),
            ("   ", None),
        ] {
            let persona = persona_from_proto(&Friend {
                game_played_app_id: Some(440),
                rich_presence: vec![Kv { key: Some("status".into()), value: Some(wire.into()) }],
                ..Default::default()
            });
            assert_eq!(persona.game_app_id, Some(440));
            assert_eq!(persona.rich_status.as_deref(), expected);
        }
    }

    #[test]
    fn m30a_group_disconnect_keeps_only_unlisted_live_room() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        const ME: u64 = 7;
        const METHOD: &str = "ChatRoomClient.NotifyChatRoomDisconnect#1";
        let packet = |ids: &[u64]| {
            let wire = net::Packet::encode(emsg::SERVICE_METHOD,
                &CMsgProtoBufHeader { target_job_name: Some(METHOD.into()), steamid: Some(ME), ..Default::default() },
                &ChatRoomClientNotifyChatRoomDisconnectNotification { chat_group_ids: ids.to_vec() });
            net::Packet::decode(&wire).unwrap().unwrap()
        };
        let roster: Vec<_> = [31, 32].into_iter().map(|id| ChatGroup { id, time_joined: 1, my_rank: 50,
            rooms: vec![ChatRoomChannel { id: 8, voice_allowed: true, ..Default::default() },
                ChatRoomChannel { id: 9, ..Default::default() }], ..Default::default() }).collect();
        let active = ActiveGroups::default();
        assert!(replace_active(&active, active.snapshot_revision(), &roster));
        let a = active.voice_room_lease(31, 8).unwrap();
        let b = active.voice_room_lease(32, 8).unwrap();
        let history_b = active.state.lock().unwrap().history_generation(32, 9).unwrap();
        let since = active.invite_generation();
        let cuts = Arc::new(AtomicUsize::new(0));
        let count = cuts.clone();
        assert!(active.arm_voice_capture_stop(32, 8, b, move || { count.fetch_add(1, Ordering::SeqCst); }));
        let stale = active.snapshot_revision();
        active.apply_disconnect(&packet(&[31, 31]), Some(ME));
        assert!(active.voice_room_lease(31, 8).is_none());
        assert_eq!(active.voice_room_lease(32, 8), Some(b));
        assert_eq!(cuts.load(Ordering::SeqCst), 0);
        assert_eq!(active.state.lock().unwrap().history_generation(32, 9), Some(history_b));
        assert!(active.state.lock().unwrap().history_generation(31, 9).is_none());
        assert!(!active.invite_current(31, since) && active.invite_current(32, since));
        assert!(!replace_active(&active, stale, &roster));
        assert!(!active.arm_voice_capture_stop(31, 8, a, || panic!("old A lease rearmed")));
        assert!(replace_active(&active, active.snapshot_revision(), &roster));
        assert_ne!(active.voice_room_lease(31, 8), Some(a));
        assert_eq!(active.voice_room_lease(32, 8), Some(b));
        active.apply_disconnect(&packet(&[31, 32]), Some(ME));
        assert_eq!(cuts.load(Ordering::SeqCst), 1);
        assert!(!active.arm_voice_capture_stop(32, 8, b, || panic!("old B lease rearmed")));

        // Indeterminate payload, owner, method version, and real transport
        // loss all keep the conservative policy, never a guessed subset.
        let mut malformed = packet(&[31]); malformed.body = vec![0x80];
        let mut future = packet(&[31]); future.header.target_job_name = Some(format!("{METHOD}0"));
        for (notice, owner) in [(packet(&[]), Some(ME)), (packet(&[31, 0]), Some(ME)),
            (malformed, Some(ME)), (future, Some(ME)), (packet(&[31]), Some(ME + 1))] {
            assert!(replace_active(&active, active.snapshot_revision(), &roster));
            active.apply_disconnect(&notice, owner);
            assert!(!active.allows_voice(31, 8) && !active.allows_voice(32, 8));
        }
        assert!(replace_active(&active, active.snapshot_revision(), &roster));
        let conn = Connection::closed();
        conn.set_session(ME, 1);
        let sink: Sink = Arc::new(|_| panic!("closed transport must not publish a refresh"));
        handle_notification(&conn, ME, &active, METHOD, &packet(&[31]), &sink).unwrap();
        assert!(!active.allows_voice(31, 8) && !active.allows_voice(32, 8));
    }

    #[test]
    fn voice_membership_is_not_granted_by_preview_or_stale_snapshot() {
        let active = ActiveGroups::default();
        let mut changed = active.watch_voice_rooms();
        let room = ChatRoomChannel { id: 8, voice_allowed: true, ..Default::default() };
        let group = ChatGroup { id: 7, rooms: vec![room.clone()], ..Default::default() };

        assert_eq!(active_snapshot(&active, Some(7)).unwrap().1, [7]);
        active.update_voice_rooms(7, &[room.clone()]);
        assert!(!active.allows_voice(7, 8));
        let revision = active.snapshot_revision();
        assert!(replace_active(&active, revision, &[group.clone()]));
        assert!(changed.has_changed().unwrap());
        changed.borrow_and_update();
        assert!(active.allows_voice(7, 8));
        assert!(!active.allows_voice(8, 8));

        let original_lease = active.voice_room_lease(7, 8).unwrap();
        let old = active.snapshot_revision();
        remove_active(&active, 7);
        assert!(changed.has_changed().unwrap());
        assert!(!replace_active(&active, old, &[group.clone()]));
        active.update_voice_rooms(7, &[room]);
        assert!(!active.allows_voice(7, 8));

        let new = active.snapshot_revision();
        assert!(replace_active(&active, new, &[group]));
        assert_ne!(active.voice_room_lease(7, 8), Some(original_lease));
    }

    #[test]
    fn m47k_posting_has_independent_permission_and_exact_room_generations() {
        let a = ActiveGroups::default();
        let room = |id| ChatRoomChannel { id, ..Default::default() };
        let mut group = ChatGroup { id: 7, time_joined: 2, my_rank: 20, default_role_id: 4,
            role_actions: vec![ChatRoleActions { role_id: 4, can_chat: true, ..Default::default() }],
            rooms: vec![room(8), room(9)], ..Default::default() };
        let post = |room| a.state.lock().unwrap().post_generation(7, room);
        let install = |g: &ChatGroup| assert!(replace_active(&a, a.snapshot_revision(), std::slice::from_ref(g)));
        assert!(install_roster(&a, a.snapshot_revision(), &[group.clone()], &Default::default()));
        assert!(post(8).is_none()); // subscription/preview without matching joined user state
        install(&group);
        let first = post(8).unwrap();
        assert!(a.state.lock().unwrap().history_generation(7, 8).is_none()); // send-only role
        let sibling = post(9).unwrap();
        a.update_voice_rooms(7, &[room(8), room(8), room(9)]);
        assert!(post(8).is_none());
        assert_eq!(post(9), Some(sibling));
        a.update_voice_rooms(7, &group.rooms);
        assert_ne!(post(8), Some(first));
        let before = post(8).unwrap();
        group.role_actions[0].can_view_history = true;
        a.header_updated(&group, false);
        assert_eq!(post(8), Some(before)); // a history-only change is not a post transition
        group.role_actions[0].can_chat = false;
        a.header_updated(&group, false);
        assert!(post(8).is_none());
        assert!(a.state.lock().unwrap().history_generation(7, 8).is_some());
        group.role_actions[0].can_chat = true;
        a.header_updated(&group, false);
        assert_ne!(post(8), Some(before));
        let before_leave = post(8).unwrap();
        a.retire_text_history(7);
        assert!(post(8).is_none());
        install(&group);
        assert!(post(8).is_some_and(|v| v != before_leave));
        let before_disconnect = post(8).unwrap();
        a.disconnect_rooms(&[7]);
        assert!(post(8).is_none());
        install(&group);
        assert!(post(8).is_some_and(|v| v != before_disconnect));
        a.header_updated(&group, true);
        assert!(post(8).is_none());
    }

    #[tokio::test]
    async fn w52_closed_group_transport_reports_unconfirmed_not_success_or_retry() {
        let conn = Connection::closed();
        conn.set_session(5, 1); // A remembered owner/session does not make a closed transport live.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let output: Sink = Arc::new(move |event| { tx.send(event).unwrap(); });
        let active = ActiveGroups::default();
        let g = ChatGroup { id: 7, time_joined: 1, my_rank: 50,
            rooms: vec![ChatRoomChannel { id: 8, ..Default::default() }], ..Default::default() };
        assert!(replace_active(&active, active.snapshot_revision(), &[g]));
        let generation = active.state.lock().unwrap().history[&7].posting.as_ref().unwrap().generation(8).unwrap();
        let origin = Arc::new(TextSession { active, owner: 5, epoch: 1, conn, test_management_live: None });
        let ticket = TextTicket { origin: Arc::downgrade(&origin), group: 7, room: 8, generation };
        send_message(ticket, "synthetic".into(), output);

        assert!(matches!(rx.recv().await, Some(Event::ChatTextUnconfirmed)));
        assert!(rx.recv().await.is_none());
    }

    #[test]
    fn w52_group_detail_never_publishes_across_room_change_leave_or_retire() {
        let active = ActiveGroups::default();
        let group = ChatGroup { id: 7, ..Default::default() };
        assert!(replace_active(&active, active.snapshot_revision(), &[group.clone()]));
        let (before_rooms, ids) = active_snapshot(&active, Some(7)).unwrap();
        assert_eq!(ids, [7]);
        let mut published = Vec::new();
        assert!(active.publish_snapshot(before_rooms, || published.push(1)));

        active.update_voice_rooms(7, &[]);
        assert!(!active.publish_snapshot(before_rooms, || published.push(2)));
        let (before_leave, _) = active_snapshot(&active, Some(7)).unwrap();
        remove_active(&active, 7);
        let (before_rejoin, _) = active_snapshot(&active, None).unwrap();
        assert!(replace_active(&active, active.snapshot_revision(), &[group]));
        assert!(!active.publish_snapshot(before_leave, || published.push(3)));
        assert!(!active.publish_snapshot(before_rejoin, || published.push(4)));
        let (current, _) = active_snapshot(&active, Some(7)).unwrap();
        assert!(active.publish_snapshot(current, || published.push(5)));

        active.retire();
        assert!(active_snapshot(&active, Some(7)).is_none());
        assert!(!active.publish_snapshot(current, || published.push(6)));
        assert_eq!(published, [1, 5]);
    }

    #[test]
    fn w53_voice_roster_readback_fences_actor_ahead_and_same_id_reentry() {
        use model::voice::{VoiceRoomTicket, VoiceSessionScope};
        let actor = ActiveGroups::default();
        let session = VoiceSessionScope { account: 7, epoch: 9 };
        let group = |id, members: Vec<u32>| ChatGroup { id, rooms: vec![
            ChatRoomChannel { id: 8, voice_allowed: true, members_in_voice: members, ..Default::default() }
        ], ..Default::default() };
        let both = |a: Vec<u32>| vec![group(22, a), group(23, vec![55])];
        let rooms = |event| match event { Event::ChatGroups(groups) => groups, _ => panic!("unexpected event") };
        let first = rooms(actor.test_voice_roster_event(both(vec![0, 1, 1, 2])).unwrap());
        let lease = actor.voice_room_lease(22, 8).unwrap();
        let ticket = VoiceRoomTicket { session, group: 22, room: 8, lease };
        assert_eq!(actor.voice_room_member_count(ticket, &first[0].rooms[0]), Some(2));
        assert_eq!(actor.voice_group_member_count(22, &first[0].rooms), Some(2));
        assert!(first[0].rooms[0].voice_roster_version != 0);
        assert_eq!(actor.voice_room_member_count(ticket, &first[1].rooms[0]), None);
        let old = first[0].rooms[0].clone();
        let cached = serde_json::from_value::<ChatRoomChannel>(serde_json::to_value(&old).unwrap()).unwrap();
        assert_eq!(cached.voice_roster_version, 0);
        assert_eq!(actor.voice_room_member_count(ticket, &cached), None);
        let mut altered = old.clone();
        altered.members_in_voice = vec![3,4]; // same headcount is not the same current roster
        assert_eq!(actor.voice_room_member_count(ticket, &altered), None);
        // The real notification first updates the registry; deliberately
        // keep the prior State row, then apply the stamped event rows.
        let event = actor.voice_rooms_changed_event(22, 8, group(22, vec![7, 7, 0]).rooms);
        let Event::GroupRoomsChanged { rooms: updated, .. } = event else { panic!("expected roster event") };
        assert_eq!(actor.voice_room_lease(22, 8), Some(lease));
        assert_eq!(actor.voice_room_member_count(ticket, &old), None);
        assert_eq!(actor.voice_group_member_count(22, &first[0].rooms), None);
        assert_eq!(actor.voice_room_member_count(ticket, &updated[0]), Some(1));
        assert_eq!(actor.voice_group_member_count(23, &first[1].rooms), Some(1));
        // Explicit empty is different from an unknown witness.
        let event = actor.voice_rooms_changed_event(22, 8, group(22, Vec::new()).rooms);
        let Event::GroupRoomsChanged { rooms: empty, .. } = event else { panic!("expected roster event") };
        assert_eq!(actor.voice_room_member_count(ticket, &updated[0]), None);
        assert_eq!(actor.voice_room_member_count(ticket, &empty[0]), Some(0));
        assert_eq!(actor.voice_group_member_count(22, &empty), Some(0));
        actor.disconnect_rooms(&[22]);
        assert_eq!(actor.voice_room_member_count(ticket, &empty[0]), None);
        let fresh = rooms(actor.test_voice_roster_event(both(Vec::new())).unwrap());
        let new = VoiceRoomTicket { lease: actor.voice_room_lease(22, 8).unwrap(), ..ticket };
        assert_ne!(new, ticket);
        assert_eq!(actor.voice_room_member_count(new, &empty[0]), None,
            "same ID and identical empty membership from the previous lease are unknown");
        assert_eq!(actor.voice_room_member_count(ticket, &fresh[0].rooms[0]), None);
        assert_eq!(actor.voice_room_member_count(new, &fresh[0].rooms[0]), Some(0));
        let mut duplicate = fresh[0].rooms.clone();
        duplicate.push(duplicate[0].clone());
        assert_eq!(actor.voice_group_member_count(22, &duplicate), None);
        let mut ambiguous = group(22, vec![1]);
        ambiguous.rooms.push(ChatRoomChannel { id:8, ..Default::default() });
        ambiguous.rooms.push(ChatRoomChannel { id:0, voice_allowed:true, ..Default::default() });
        let bad = rooms(actor.test_voice_roster_event(vec![ambiguous]).unwrap());
        assert!(bad[0].rooms.iter().all(|room| room.voice_roster_version == 0));
        assert_eq!(actor.voice_group_member_count(22, &bad[0].rooms), None);
        actor.retire();
        assert!(actor.test_voice_roster_event(both(vec![3])).is_none());
    }

    #[test]
    fn ui_w13_voice_room_ticket_dies_on_same_id_reentry_even_before_actor_dispatch() {
        use model::voice::{VoiceRoomTicket, VoiceSessionScope};
        let registry = ActiveGroups::default();
        let scope = VoiceSessionScope { account: 123, epoch: 4 };
        let group = ChatGroup { id: 7, rooms: vec![ChatRoomChannel { id: 8,
            voice_allowed: true, ..Default::default() }], ..Default::default() };
        assert!(replace_active(&registry, registry.snapshot_revision(), &[group.clone()]));
        let old = VoiceRoomTicket { session: scope, group: 7, room: 8,
            lease: registry.voice_room_lease(7, 8).unwrap() };
        assert!(registry.matches_voice_ticket(scope, old));
        assert!(!registry.matches_voice_ticket(VoiceSessionScope { epoch: 5, ..scope }, old));
        assert!(!registry.matches_voice_ticket(scope, VoiceRoomTicket { room: 9, ..old }));
        remove_active(&registry, 7);
        assert!(!registry.matches_voice_ticket(scope, old));
        assert!(replace_active(&registry, registry.snapshot_revision(), &[group]));
        let new = VoiceRoomTicket { lease: registry.voice_room_lease(7, 8).unwrap(), ..old };
        assert_ne!(old, new);
        assert!(!registry.matches_voice_ticket(scope, old));
        assert!(registry.matches_voice_ticket(scope, new));
        registry.retire();
        assert!(!registry.matches_voice_ticket(scope, new));
    }

    #[test]
    fn ui_w12_changed_self_membership_renews_even_if_room_id_matches() {
        let registry = ActiveGroups::default();
        let mut group = ChatGroup { id: 1, rooms: vec![ChatRoomChannel { id: 2, voice_allowed: true,
            ..Default::default() }], my_role_ids: vec![3, 4], time_joined: 7, ..Default::default() };
        let snapshot = |g: &ChatGroup| {
            assert!(replace_active(&registry, registry.snapshot_revision(), std::slice::from_ref(g)));
            registry.voice_room_lease(1, 2).unwrap()
        };
        let first = snapshot(&group);
        group.my_role_ids.reverse();
        assert_eq!(snapshot(&group), first);
        group.my_role_ids.pop();
        let new_role = snapshot(&group);
        assert_ne!(new_role, first);
        group.time_joined += 1;
        assert_ne!(snapshot(&group), new_role);
        assert!(replace_active(&registry, registry.snapshot_revision(), &[group.clone(), group]));
        assert_eq!(registry.voice_room_lease(1, 2), None);
    }

    #[test]
    fn ui_w12_synchronous_voice_revoke_and_old_lease_cannot_rearm() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let active = ActiveGroups::default();
        let room = ChatRoomChannel { id: 3, voice_allowed: true, ..Default::default() };
        let group = ChatGroup { id: 7, rooms: vec![room.clone()], ..Default::default() };
        let count = Arc::new(AtomicUsize::new(0));
        assert!(replace_active(&active, active.snapshot_revision(), &[group.clone()]));
        let lease = active.voice_room_lease(7, 3).unwrap();
        let seen = count.clone();
        assert!(active.arm_voice_capture_stop(7, 3, lease, move || { seen.fetch_add(1, Ordering::SeqCst); }));
        assert!(active.with_voice_lease(7, 3, lease, || ()));
        // Same ID now denotes a text room as well; ambiguity cannot authorize.
        active.update_voice_rooms(7, &[room.clone(), ChatRoomChannel { id: 3, ..Default::default() }]);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert!(!active.with_voice_lease(7, 3, lease, || panic!("old authorization")));
        assert!(replace_active(&active, active.snapshot_revision(), &[group]));
        let fresh = active.voice_room_lease(7, 3).unwrap();
        assert_ne!(lease, fresh);
        assert!(!active.arm_voice_capture_stop(7, 3, lease, || panic!("stale hook")));
        let seen = count.clone();
        assert!(active.arm_voice_capture_stop(7, 3, fresh, move || { seen.fetch_add(1, Ordering::SeqCst); }));
        active.retire();
        assert_eq!(count.load(Ordering::SeqCst), 2);
        assert!(!active.with_voice_lease(7, 3, fresh, || panic!("retired")));
    }

    #[test]
    fn ui_w08_retired_voice_registry_cannot_restore_membership() {
        let old = ActiveGroups::default();
        let late = old.clone();
        let room = ChatRoomChannel { id: 8, voice_allowed: true, ..Default::default() };
        let group = ChatGroup { id: 7, rooms: vec![room.clone()], ..Default::default() };
        assert!(replace_active(&old, old.snapshot_revision(), &[group.clone()]));
        assert!(late.allows_voice(7, 8));
        let pending = late.snapshot_revision();
        let mut changed = old.watch_voice_rooms();
        old.retire();
        assert!(changed.has_changed().unwrap());
        assert!(!late.allows_voice(7, 8));
        assert!(!replace_active(&late, pending, &[group.clone()]));
        assert!(!replace_active(&late, late.snapshot_revision(), &[group.clone()]));
        assert!(active_snapshot(&late, Some(7)).is_none());
        late.update_voice_rooms(7, &[room]);
        assert!(!late.allows_voice(7, 8));
        let current = ActiveGroups::default();
        assert!(!current.allows_voice(7, 8));
        assert!(replace_active(&current, current.snapshot_revision(), &[group]));
        assert!(current.allows_voice(7, 8));
        assert!(!late.allows_voice(7, 8));
    }

    #[test]
    fn w31_invite_target_is_unique_text_not_voice_or_absent_or_disabled() {
        let text = CChatRoomState { chat_id: Some(8), ..Default::default() };
        let voice = CChatRoomState { chat_id: Some(9), voice_allowed: Some(true), ..Default::default() };
        let mut summary = CChatRoomGetChatRoomGroupSummaryResponse {
            chat_group_id: Some(7), default_chat_id: Some(8), chat_rooms: vec![text.clone(), voice],
            ..Default::default()
        };
        assert_eq!(invite_text_room(&summary, 0).unwrap(), 8);
        assert_eq!(invite_text_room(&summary, 8).unwrap(), 8);
        assert!(invite_text_room(&summary, 9).is_err());
        assert!(invite_text_room(&summary, 10).is_err());
        summary.chat_rooms.push(text);
        assert!(invite_text_room(&summary, 8).is_err());
        summary.chat_rooms.pop();
        summary.disabled = Some(true);
        assert!(invite_text_room(&summary, 8).is_err());
        summary.disabled = Some(false);
        summary.default_role_id = Some(5);
        summary.role_actions = vec![CChatRoleActions { role_id: Some(5),
            can_chat: Some(false), can_view_history: Some(false), ..Default::default() }];
        assert!(invite_info_from_summary("fixture".into(), Some(&summary), 8, false, 0, 0, false).is_err());
    }

    #[test]
    fn w31_link_still_checks_server_group_and_room_when_caller_passes_gid() {
        let link = GroupInviteRef::Link { code: "fixture".into() };
        let mut info = GroupInviteInfo {
            key: link.key(), group_id: 7, chat_id: 8, name: "fixture".into(),
            avatar_url: None, member_count: 0, banned: false, kick_expires: 0, expires: 20, already_member: false,
        };
        assert!(invite_matches(&link, &info, Some(7), Some(8)));
        assert!(!invite_matches(&link, &info, Some(6), Some(8)));
        assert!(!invite_matches(&link, &info, Some(7), Some(9)));
        let direct = GroupInviteRef::Direct { group_id: 7, chat_id: 8 };
        assert!(!invite_matches(&direct, &info, Some(7), Some(8)));
        info.key = direct.key();
        assert!(invite_matches(&direct, &info, Some(7), Some(8)));
        assert!(invite_time_valid(20, 0, Some(19)));
        assert!(!invite_time_valid(20, 0, Some(20)));
        assert!(!invite_time_valid(0, 21, Some(20)));
        assert!(!invite_time_valid(0, 0, None));
        assert!(invite_time_valid(0, 20, Some(20)));
    }

    #[test]
    fn w31_group_resolver_fence_denies_prior_active_and_concurrent_same_key() {
        let owner = 931_001;
        let a = GroupInviteRef::Direct { group_id: 90, chat_id: 91 };
        let b = GroupInviteRef::Direct { group_id: 90, chat_id: 92 };
        let fence = group_invite_resolve_fence(owner, &a).unwrap();
        let old = InviteResolveCall::start(owner, &a).unwrap();
        assert_eq!(fence.observe(), GroupInviteResolveStatus::Waiting);
        assert!(group_invite_resolve_fence(owner, &a).is_none());
        let newer = InviteResolveCall::start(owner, &a).unwrap();
        assert!(!old.complete(|| panic!("old same-key response published")));
        drop(old);
        assert!(newer.complete(|| {}));
        drop(newer);
        assert_eq!(fence.observe(), GroupInviteResolveStatus::Ambiguous);
        let fresh = group_invite_resolve_fence(owner, &b).unwrap();
        let call = InviteResolveCall::start(owner, &b).unwrap();
        assert!(call.complete(|| {}));
        assert_eq!(fresh.observe(), GroupInviteResolveStatus::Waiting);
        drop(call);
        assert_eq!(fresh.observe(), GroupInviteResolveStatus::Ready);
    }

    #[test]
    fn voice_roster_and_invite_targets_are_room_typed() {
        let room = |voice_allowed, members_in_voice| ChatRoomChannel { voice_allowed, members_in_voice, ..Default::default() };
        assert_eq!(active_voice_count(&[room(true, vec![2, 2, 0]), room(true, vec![2, 3]), room(false, vec![9])]), 2);
        let summary = CChatRoomGetChatRoomGroupSummaryResponse {
            chat_rooms: vec![CChatRoomState { chat_id: Some(8), voice_allowed: Some(true), ..Default::default() }],
            ..Default::default()
        };
        assert!(known_voice_target(Some(&summary), 8));
        assert!(!known_voice_target(Some(&summary), 0));
        assert!(!known_voice_target(Some(&summary), 9));
        assert!(invite_info_from_summary(String::new(), Some(&summary), 8, false, 0, 0, false).is_err());
    }

    #[test]
    fn avatar_url_restricts_ugc_urls_to_trusted_steam_https_hosts() {
        let trusted = "https://steamusercontent-a.akamaihd.net/ugc/12345/abc/";
        assert_eq!(avatar_url(&[], trusted, 0).as_deref(), Some(trusted));
        // Arbitrary third-party URLs or HTTP URLs must be rejected and fall back.
        assert_eq!(avatar_url(&[], "https://tracker.evil.example/pixel.png", 0), None);
        assert_eq!(avatar_url(&[], "http://steamusercontent-a.akamaihd.net/ugc/1/", 0), None);
        assert_eq!(
            avatar_url(&[], "https://tracker.evil.example/pixel.png", 440),
            Some(model::art::header(440))
        );
    }
}


#[cfg(test)]
mod m48h_member_view_tests {
    use super::*;
    use proto::Message;

    fn group(id: GroupChatId, joined: u32) -> ChatGroup {
        ChatGroup { id, time_joined: joined, ..Default::default() }
    }

    fn view(active: &ActiveGroups, revision: u64, order: u64, group: GroupChatId) -> i32 {
        let mut change = None;
        assert!(active.request_member_view(revision, order, group, |request| {
            assert_eq!((request.chat_group_id, request.view_id), (Some(group), Some(group)));
            assert_eq!((request.start, request.end), (Some(0), Some(100)));
            change = request.client_changenumber;
            true
        }));
        change.unwrap()
    }

    fn sink() -> (Sink, Arc<Mutex<Vec<(GroupChatId, Vec<u32>)>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let out = seen.clone();
        (Arc::new(move |event| {
            if let Event::GroupMembersUpdated { group_id, members, virtualized: true, .. } = event {
                out.lock().unwrap().push((group_id, members.iter().map(|m| m.account_id).collect()));
            }
        }), seen)
    }

    fn inbound(active: &ActiveGroups, group: GroupChatId, view: GroupChatId,
        request: i32, server: i32, account: u32, sink: &Sink) -> bool {
        use c_chat_room_client_member_list_view_updated_notification::MemberListViewEntry;
        let n = CChatRoomClientMemberListViewUpdatedNotification {
            chat_group_id: Some(group),
            view_id: Some(view),
            view: Some(CChatRoomMemberListView {
                client_changenumber: Some(request),
                server_changenumber: Some(server),
                ..Default::default()
            }),
            members: vec![MemberListViewEntry { accountid: Some(account), ..Default::default() }],
            ..Default::default()
        };
        let bytes = n.encode_to_vec();
        active.publish_member_view(CChatRoomClientMemberListViewUpdatedNotification::decode(bytes.as_slice()).unwrap(), sink)
    }

    #[test]
    fn m48h_rejoined_group_accepts_only_its_new_view_and_preleave_refresh_cannot_install() {
        let active = ActiveGroups::default();
        let (sink, seen) = sink();
        let rev = active.snapshot_revision();
        assert!(replace_active(&active, rev, &[group(7, 1), group(8, 1)]));
        let old = view(&active, rev, 1, 7);
        let other = view(&active, rev, 2, 8);
        assert!(inbound(&active, 7, 7, old, 8, 11, &sink));

        active.begin_group_leave(7);
        assert!(!install_roster_checked(&active, rev, &[group(7, 1)], &BTreeSet::from([7]), &BTreeSet::new()));
        assert!(!inbound(&active, 7, 7, old, 9, 12, &sink));
        assert!(inbound(&active, 8, 8, other, 4, 21, &sink));
        remove_active(&active, 7);
        assert!(!inbound(&active, 7, 7, old, 10, 13, &sink));

        let rejoin = active.snapshot_revision();
        assert!(replace_active(&active, rejoin, &[group(7, 2), group(8, 1)]));
        let current = view(&active, rejoin, 3, 7);
        assert_ne!(old, current);
        assert!(inbound(&active, 7, 7, current, 1, 31, &sink));
        assert!(!inbound(&active, 7, 7, old, 100, 14, &sink));
        assert!(inbound(&active, 8, 8, other, 5, 22, &sink));
        assert_eq!(*seen.lock().unwrap(), vec![(7, vec![11]), (8, vec![21]), (7, vec![31]), (8, vec![22])]);
    }

    #[test]
    fn m48h_failed_request_retains_current_view_but_new_view_rejects_replay_and_wrong_view() {
        let active = ActiveGroups::default();
        let (sink, seen) = sink();
        let rev = active.snapshot_revision();
        assert!(replace_active(&active, rev, &[group(7, 1)]));
        let old = view(&active, rev, 1, 7);
        assert!(inbound(&active, 7, 7, old, 3, 10, &sink));
        assert!(!active.request_member_view(rev, 2, 7, |_| false));
        assert!(inbound(&active, 7, 7, old, 4, 11, &sink));

        let current = view(&active, rev, 3, 7);
        assert!(!active.request_member_view(rev, 2, 7, |_| panic!("old activation issued a new view")));
        assert!(!inbound(&active, 7, 99, current, 10, 90, &sink));
        assert!(!inbound(&active, 7, 7, old, 10, 91, &sink));
        assert!(inbound(&active, 7, 7, current, 2, 20, &sink));
        assert!(!inbound(&active, 7, 7, current, 1, 92, &sink));
        assert!(!inbound(&active, 7, 7, current, 2, 93, &sink));
        assert!(inbound(&active, 7, 7, current, 3, 21, &sink));
        assert_eq!(*seen.lock().unwrap(), vec![(7, vec![10]), (7, vec![11]), (7, vec![20]), (7, vec![21])]);
    }

    #[test]
    fn m48h_scoped_disconnect_and_new_authentication_do_not_share_a_view() {
        let active = ActiveGroups::default();
        let (sink, seen) = sink();
        let rev = active.snapshot_revision();
        assert!(replace_active(&active, rev, &[group(7, 1), group(8, 1)]));
        let old = view(&active, rev, 1, 7);
        let other = view(&active, rev, 2, 8);
        active.disconnect_rooms(&[7]);
        assert!(!inbound(&active, 7, 7, old, 1, 11, &sink));
        assert!(inbound(&active, 8, 8, other, 1, 21, &sink));
        assert!(!active.request_member_view(rev, 3, 7, |_| panic!("disconnected view sent")));

        let rev = active.snapshot_revision();
        assert!(replace_active(&active, rev, &[group(7, 1), group(8, 1)]));
        let reconnected = view(&active, rev, 3, 7);
        assert!(inbound(&active, 7, 7, reconnected, 1, 31, &sink));
        active.retire();

        let next = ActiveGroups::default();
        let rev = next.snapshot_revision();
        assert!(replace_active(&next, rev, &[group(7, 1)]));
        let current = view(&next, rev, 4, 7);
        assert!(inbound(&next, 7, 7, current, 1, 41, &sink));
        assert!(!inbound(&active, 7, 7, reconnected, 2, 91, &sink));
        assert!(!inbound(&next, 7, 7, reconnected, 2, 92, &sink));
        assert_eq!(*seen.lock().unwrap(), vec![(8, vec![21]), (7, vec![31]), (7, vec![41])]);
    }

    #[test]
    fn m48h_nonvirtualized_refresh_keeps_current_detail_without_old_virtualized_push() {
        let active = ActiveGroups::default();
        let (sink, seen) = sink();
        let rev = active.snapshot_revision();
        assert!(replace_active(&active, rev, &[group(7, 1)]));
        let old = view(&active, rev, 1, 7);
        assert!(inbound(&active, 7, 7, old, 1, 10, &sink));
        let detail = ChatGroup { full_loaded: true, virtualized_members: false, ..group(7, 1) };
        assert!(active.publish_details(rev, 2, 1, vec![(detail, false)], &sink));
        assert!(!active.request_member_view(rev, 1, 7, |_| panic!("superseded view sent")));
        assert!(!inbound(&active, 7, 7, old, 2, 91, &sink));
        let current = view(&active, rev, 3, 7);
        assert!(inbound(&active, 7, 7, current, 1, 20, &sink));
        assert_eq!(*seen.lock().unwrap(), vec![(7, vec![10]), (7, vec![20])]);
    }
    #[test]
    fn m48h_unversioned_summary_cannot_restore_a_departed_membership() {
        let active = ActiveGroups::default();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let output = seen.clone();
        let sink: Sink = Arc::new(move |event| {
            if let Event::ChatGroupUpdated(group) = event {
                output.lock().unwrap().push((group.id, group.time_joined));
            }
        });
        assert!(replace_active(&active, active.snapshot_revision(), &[group(7, 1), group(8, 1)]));
        assert!(active.publish_member_summary(group(7, 1), &sink));
        remove_active(&active, 7);
        assert!(!active.publish_member_summary(group(7, 1), &sink));
        assert!(active.publish_member_summary(group(8, 1), &sink));
        assert!(replace_active(&active, active.snapshot_revision(), &[group(7, 2), group(8, 1)]));
        assert!(!active.publish_member_summary(group(7, 1), &sink));
        assert!(!active.publish_member_summary(group(7, 0), &sink));
        assert!(active.publish_member_summary(group(7, 2), &sink));
        active.retire();
        assert!(!active.publish_member_summary(group(7, 2), &sink));
        assert_eq!(*seen.lock().unwrap(), vec![(7, 1), (8, 1), (7, 2)]);
    }


    #[test]
    fn m48k_late_same_id_rows_and_empty_snapshot_are_retired_at_reconnect() {
        let active = ActiveGroups::default();
        let (sink, seen) = sink();
        let snapshots = Arc::new(Mutex::new(Vec::new()));
        let recorded = snapshots.clone();
        let roster_sink: Sink = Arc::new(move |event| {
            if let Event::ChatGroups(rows) = event {
                recorded.lock().unwrap().push(rows.iter().map(|g| (g.id, g.time_joined)).collect::<Vec<_>>());
            }
        });
        let initial = active.snapshot_revision();
        assert!(replace_active(&active, initial, &[group(7, 100), group(8, 900)]));
        assert!(active.publish_voice_snapshot(initial, vec![group(7, 100), group(8, 900)], &roster_sink));
        let old = view(&active, initial, 1, 7);
        let other = view(&active, initial, 2, 8);
        assert!(inbound(&active, 7, 7, old, 1, 11, &sink));

        let same = active.snapshot_revision();
        assert!(replace_active(&active, same, &[group(7, 100), group(8, 900)]));
        assert!(inbound(&active, 7, 7, old, 2, 12, &sink));
        let new = active.snapshot_revision();
        assert!(replace_active(&active, new, &[group(7, 200), group(8, 900)]));
        assert!(active.publish_voice_snapshot(new, vec![group(7, 200), group(8, 900)], &roster_sink));
        // No leave/removal event precedes the changed authoritative row.
        assert!(!inbound(&active, 7, 7, old, 99, 91, &sink));
        assert!(!active.publish_member_summary(group(7, 100), &sink));
        assert!(!replace_active(&active, same, &[]));
        assert!(!active.publish_voice_snapshot(same, vec![], &roster_sink));
        assert!(!active.publish_voice_snapshot(same, vec![group(7, 100)], &roster_sink));
        assert!(inbound(&active, 8, 8, other, 1, 81, &sink));
        let changed = view(&active, new, 3, 7);
        assert!(inbound(&active, 7, 7, changed, 1, 21, &sink));

        // A confirmed empty list retires both old view tokens.
        let empty = active.snapshot_revision();
        assert!(replace_active(&active, empty, &[]));
        assert!(active.publish_voice_snapshot(empty, vec![], &roster_sink));
        assert!(!inbound(&active, 7, 7, changed, 2, 92, &sink));
        assert!(!inbound(&active, 8, 8, other, 2, 93, &sink));
        active.retire();

        let reconnected = ActiveGroups::default();
        let fresh = reconnected.snapshot_revision();
        assert!(replace_active(&reconnected, fresh, &[group(7, 200)]));
        let current = view(&reconnected, fresh, 4, 7);
        assert!(!replace_active(&active, empty, &[]));
        assert!(!active.publish_voice_snapshot(empty, vec![], &roster_sink));
        assert!(reconnected.publish_voice_snapshot(fresh, vec![group(7, 200)], &roster_sink));
        assert!(!inbound(&reconnected, 7, 7, changed, 100, 94, &sink));
        assert!(inbound(&reconnected, 7, 7, current, 1, 31, &sink));
        assert_eq!(*snapshots.lock().unwrap(), vec![vec![(7, 100), (8, 900)], vec![(7, 200), (8, 900)], vec![], vec![(7, 200)]]);
        assert_eq!(*seen.lock().unwrap(), vec![(7, vec![11]), (7, vec![12]), (8, vec![81]), (7, vec![21]), (7, vec![31])]);
    }
}

#[cfg(test)]
pub(crate) fn install_synthetic_history_roster(active: &ActiveGroups, groups: &[ChatGroup]) -> bool {
    replace_active(active, active.snapshot_revision(), groups)
}

#[cfg(test)]
mod m55b_room_delete_regressions {
    use super::*;
    use std::task::{Context, Poll, Waker};
    use std::future::Future;

    fn group(id: GroupChatId) -> ChatGroup {
        ChatGroup { id, name: "same synthetic name".into(), time_joined: 10,
            my_rank: 20, default_role_id: 7,
            role_actions: vec![ChatRoleActions { role_id: 7, can_chat: true,
                can_view_history: true, can_create_rename_delete_channel: true, ..Default::default() }],
            rooms: vec![ChatRoomChannel { id: 2, ..Default::default() },
                ChatRoomChannel { id: 3, ..Default::default() },
                ChatRoomChannel { id: 5, voice_allowed: true, ..Default::default() }], ..Default::default() }
    }
    fn install(active: &ActiveGroups, groups: &[ChatGroup]) {
        assert!(replace_active(active, active.snapshot_revision(), groups));
    }

    #[test]
    fn m55b_same_id_room_after_recreate_keeps_own_history_and_posting() {
        let active = ActiveGroups::default();
        let a = group(4);
        let b = group(9);
        install(&active, &[a.clone(), b]);
        let stale = active.channel_delete_scope(4, 2).unwrap();
        let other = active.channel_delete_scope(9, 2).unwrap();
        let old_floor = active.state.lock().unwrap().history_generation(4, 2).unwrap();
        active.update_voice_rooms(4, &a.rooms[1..]);
        active.update_voice_rooms(4, &a.rooms);
        let new_floor = active.state.lock().unwrap().history_generation(4, 2).unwrap();
        assert_ne!(old_floor, new_floor);
        assert!(active.confirm_channel_delete(stale).is_none());
        {
            let r = active.state.lock().unwrap();
            assert_eq!(r.history_generation(4, 2), Some(new_floor));
            assert!(r.post_generation(4, 2).is_some());
            assert!(r.history_generation(4, 3).is_some());
            assert!(r.history_generation(9, 2).is_some());
        }
        let (revision, ids) = active.confirm_channel_delete(other).unwrap();
        assert!(ids.contains(&9) && ids.contains(&4));
        assert!(active.publish_snapshot(revision, || {}));
        assert!(active.confirm_channel_delete(other).is_none());
        let r = active.state.lock().unwrap();
        assert_eq!(r.history_generation(4, 2), Some(new_floor));
        assert_eq!(r.history_generation(9, 2), None);
        assert_eq!(r.post_generation(9, 2), None);
        assert!(r.history_generation(9, 3).is_some());
    }

    #[test]
    fn m55b_rejoin_and_new_transport_cannot_consume_prior_completion() {
        let active = ActiveGroups::default();
        let a = group(4);
        let b = group(9);
        install(&active, &[a.clone(), b.clone()]);
        let stale = active.channel_delete_scope(4, 2).unwrap();
        remove_active(&active, 4);
        install(&active, &[a.clone(), b.clone()]);
        assert!(active.confirm_channel_delete(stale).is_none());
        let fresh = active.channel_delete_scope(4, 2).unwrap();
        let (revision, _) = active.confirm_channel_delete(fresh).unwrap();
        active.disconnect_rooms(&[4]);
        install(&active, &[a.clone(), b.clone()]);
        assert!(!active.publish_snapshot(revision, || panic!("old refresh projected")));
        let successor = ActiveGroups::default();
        active.retire();
        install(&successor, &[a, b]);
        assert!(active.confirm_channel_delete(fresh).is_none());
        assert!(successor.confirm_channel_delete(fresh).is_none());
        assert!(successor.state.lock().unwrap().history_generation(4, 2).is_some());
    }

    #[test]
    fn m55b_admin_only_downgrade_cancels_queued_and_inflight_poll() {
        let active = ActiveGroups::default();
        let a = group(4);
        let b = group(9);
        install(&active, &[a.clone(), b.clone()]);
        let stale = active.channel_delete_scope(4, 2).unwrap();
        let polls = std::cell::Cell::new(0);
        let pending = std::future::poll_fn(|_| {
            polls.set(polls.get() + 1);
            if polls.get() == 1 { Poll::Pending } else { Poll::Ready(()) }
        });
        let mut job = std::pin::pin!(active.channel_delete_call(stale, || true, pending));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(job.as_mut().poll(&mut cx).is_pending());
        let mut deny = a.clone();
        deny.role_actions[0].can_create_rename_delete_channel = false;
        install(&active, &[deny, b.clone()]);
        assert!(active.channel_delete_scope(4, 2).is_none());
        assert_eq!(job.as_mut().poll(&mut cx), Poll::Ready(None));
        assert_eq!(polls.get(), 1);
        assert!(active.state.lock().unwrap().post_generation(4, 2).is_some());
        install(&active, &[a, b]);
        let mut old_queued = std::pin::pin!(active.channel_delete_call(stale, || true,
            std::future::poll_fn(|_| -> Poll<()> { panic!("queued old operation polled") })));
        assert_eq!(old_queued.as_mut().poll(&mut cx), Poll::Ready(None));
        let new = active.channel_delete_scope(4, 2).unwrap();
        let mut closed = std::pin::pin!(active.channel_delete_call(new, || false,
            std::future::poll_fn(|_| -> Poll<()> { panic!("retired transport polled") })));
        assert_eq!(closed.as_mut().poll(&mut cx), Poll::Ready(None));
        let mut allowed = std::pin::pin!(active.channel_delete_call(new, || true, std::future::ready(7)));
        assert_eq!(allowed.as_mut().poll(&mut cx), Poll::Ready(Some(7)));
        assert!(active.confirm_channel_delete(new).is_some());
    }

    #[test]
    fn m55b_unconfirmed_and_ambiguous_rows_are_not_channel_control() {
        let active = ActiveGroups::default();
        let mut a = group(4);
        let only_preview = active.snapshot_revision();
        assert!(install_roster(&active, only_preview, std::slice::from_ref(&a), &BTreeSet::new()));
        assert!(active.channel_delete_scope(4, 2).is_none());
        assert!(active.channel_delete_scope(4, 5).is_none());
        a.rooms.push(a.rooms[0].clone());
        install(&active, std::slice::from_ref(&a));
        assert!(active.channel_delete_scope(4, 2).is_none());
        assert!(active.channel_delete_scope(4, 0).is_none());
        assert!(active.channel_delete_scope(4, 3).is_some());
        assert!(active.channel_delete_scope(4, 5).is_some());
    }
}

#[cfg(test)]
mod m55j_management_queue_tests {
    use super::*;
    use crate::{Command, session::Queued};
    use std::future::Future;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll, Waker};

    const OWNER: u64 = 41;
    const EPOCH: u64 = 301;
    const GROUP: u64 = 7;
    const OTHER: u64 = 9;
    const ROOM: u64 = 8;

    fn group(id: u64) -> ChatGroup {
        ChatGroup { id, owner_id: 44, name: "synthetic".into(), time_joined: 5, my_rank: 20, default_role_id: 3,
            role_actions: vec![ChatRoleActions { role_id: 3, can_chat: true, can_view_history: true, can_invite: true,
                can_ban: true, can_kick: true, can_create_rename_delete_channel: true,
                can_change_tagline_avatar_name: true, ..Default::default() }],
            rooms: vec![ChatRoomChannel { id: ROOM, ..Default::default() },
                ChatRoomChannel { id: 12, voice_allowed: true, ..Default::default() }], ..Default::default() }
    }

    fn install(registry: &ActiveGroups, groups: &[ChatGroup]) {
        assert!(replace_active(registry, registry.snapshot_revision(), groups));
    }

    fn fixture() -> (ActiveGroups, TextOutbox, Arc<TextSession>, Arc<AtomicBool>) {
        let registry = ActiveGroups::default();
        let outbox = TextOutbox::default();
        let live = Arc::new(AtomicBool::new(true));
        let origin = outbox.install_management_fixture(&registry, OWNER, EPOCH, live.clone());
        install(&registry, &[group(GROUP), group(OTHER)]);
        (registry, outbox, origin, live)
    }

    fn queue(outbox: &TextOutbox, command: Command) -> Option<GroupManagementTicket> {
        Queued::fixture_management_queue(command, outbox.clone())
    }

    fn acknowledged_none(ticket: &GroupManagementTicket) {
        let mut cx = Context::from_waker(Waker::noop());
        let mut rpc = std::pin::pin!(ticket.call(std::future::poll_fn(|_| -> Poll<()> {
            panic!("a retired grant crossed the first-poll boundary")
        })));
        assert_eq!(rpc.as_mut().poll(&mut cx), Poll::Ready(None));
    }

    #[test]
    fn reused_room_does_not_reauthorize_queued_delete_and_other_group_still_works() {
        let (active, outbox, origin, _) = fixture();
        let delete = |group_id| Command::DeleteChatChannel { group_id, chat_id: ROOM };
        let stale = queue(&outbox, delete(GROUP)).unwrap();
        let unaffected = queue(&outbox, delete(OTHER)).unwrap();
        assert!(stale.admits(Some(&origin), OWNER, EPOCH));
        let a = group(GROUP);
        active.update_voice_rooms(GROUP, &a.rooms[1..]);
        active.update_voice_rooms(GROUP, &a.rooms);
        assert!(!stale.admits(Some(&origin), OWNER, EPOCH));
        assert!(stale.confirm_channel_delete().is_none());
        acknowledged_none(&stale);
        assert!(unaffected.admits(Some(&origin), OWNER, EPOCH));
        let fresh = queue(&outbox, delete(GROUP)).unwrap();
        let mut call = std::pin::pin!(fresh.call(std::future::ready(17)));
        assert_eq!(call.as_mut().poll(&mut Context::from_waker(Waker::noop())), Poll::Ready(Some(17)));
        let (after, rev, ids) = fresh.confirm_channel_delete().unwrap();
        assert!(ids.contains(&GROUP) && ids.contains(&OTHER));
        assert!(active.publish_snapshot(rev, || {}));
        assert!(fresh.confirm_channel_delete().is_none());
        assert!(after.with_current(|_, _| ()).is_some());
        assert!(queue(&outbox, delete(OTHER)).is_some());
        active.update_voice_rooms(GROUP, &a.rooms);
        assert!(after.with_current(|_, _| ()).is_none());
    }

    #[test]
    fn revoked_management_grant_stops_pending_rpc_and_restore_only_admits_a_new_command() {
        let (active, outbox, origin, _) = fixture();
        let invite = || Command::CreateGroupInviteLink { group_id: GROUP, chat_id: Some(ROOM), seconds_valid: 60 };
        let stale = queue(&outbox, invite()).unwrap();
        let ban = queue(&outbox, Command::LoadGroupBanList { group_id: OTHER }).unwrap();
        let mut cx = Context::from_waker(Waker::noop());
        let count = std::cell::Cell::new(0);
        let mut rpc = std::pin::pin!(stale.call(std::future::poll_fn(|_| {
            count.set(count.get() + 1);
            if count.get() == 1 { Poll::Pending } else { Poll::Ready(()) }
        })));
        assert!(rpc.as_mut().poll(&mut cx).is_pending());
        let mut denied = group(GROUP);
        denied.role_actions[0].can_invite = false;
        install(&active, &[denied.clone(), group(OTHER)]);
        assert!(queue(&outbox, invite()).is_none());
        assert_eq!(rpc.as_mut().poll(&mut cx), Poll::Ready(None));
        assert_eq!(count.get(), 1);
        assert!(ban.admits(Some(&origin), OWNER, EPOCH));
        install(&active, &[group(GROUP), group(OTHER)]);
        assert!(queue(&outbox, invite()).unwrap().admits(Some(&origin), OWNER, EPOCH));
        acknowledged_none(&stale);
    }

    #[test]
    fn emitted_receipt_is_rechecked_at_state_after_peer_cleanup_and_exact_id_rejoin() {
        let (active, outbox, _origin, _) = fixture();
        let live = queue(&outbox, Command::LoadGroupInviteLinks { group_id: GROUP }).unwrap();
        let other = queue(&outbox, Command::LoadGroupBanList { group_id: OTHER }).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let output: Sink = Arc::new(move |e| { tx.send(e).unwrap(); });
        let link = || Event::GroupInviteLinks { group_id: GROUP, result: Ok(Vec::new()) };
        let mut state = crate::State::default();
        state.steam_id = OWNER;
        state.launch_epoch = EPOCH;
        state.phase = crate::state::Phase::LoggedIn;
        state.link = crate::Link::Online;
        state.apply(&Event::ChatGroups(vec![group(GROUP), group(OTHER)]));
        live.publish(&output, link());
        let delayed = rx.try_recv().unwrap();
        state.launch_epoch += 1;
        state.apply(&delayed);
        assert!(!state.group_invite_links.contains_key(&GROUP));
        state.launch_epoch = EPOCH;
        state.apply(&delayed);
        assert!(state.group_invite_links.contains_key(&GROUP));

        publish_peer_removal(&active, GROUP, &output);
        state.apply(&rx.try_recv().unwrap());
        assert!(!state.group_invite_links.contains_key(&GROUP));
        install(&active, &[group(GROUP), group(OTHER)]);
        state.apply(&Event::ChatGroups(vec![group(GROUP), group(OTHER)]));
        state.apply(&delayed);
        assert!(!state.group_invite_links.contains_key(&GROUP));
        other.publish(&output, Event::GroupBanList { group_id: OTHER, result: Ok(Vec::new()) });
        state.apply(&rx.try_recv().unwrap());
        assert!(state.group_bans.contains_key(&OTHER));
        let fresh = queue(&outbox, Command::LoadGroupInviteLinks { group_id: GROUP }).unwrap();
        fresh.publish(&output, link());
        state.apply(&rx.try_recv().unwrap());
        assert!(state.group_invite_links.contains_key(&GROUP));

        let mut denied = group(GROUP);
        denied.role_actions[0].can_invite = false;
        install(&active, &[denied.clone(), group(OTHER)]);
        state.apply(&Event::ChatGroups(vec![denied, group(OTHER)]));
        assert!(!state.group_invite_links.contains_key(&GROUP));
        assert!(state.group_bans.contains_key(&OTHER));
    }

    #[test]
    fn queued_leave_retires_other_commands_and_delayed_confirmation_cannot_remove_successor() {
        let (active, outbox, _origin, _) = fixture();
        let leave = || Command::LeaveChatGroup { group_id: GROUP };
        let a = queue(&outbox, leave()).unwrap();
        let stale_ban = queue(&outbox, Command::LoadGroupBanList { group_id: GROUP }).unwrap();
        let leaving = a.begin_leave().unwrap();
        assert!(a.begin_leave().is_none());
        assert!(leaving.with_current(|_, _| ()).is_some());
        acknowledged_none(&stale_ban);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let sink: Sink = Arc::new(move |e| { tx.send(e).unwrap(); });
        publish_peer_removal(&active, GROUP, &sink);
        assert!(matches!(rx.try_recv(), Ok(Event::ChatGroupRemoved(GROUP))));
        install(&active, &[group(GROUP), group(OTHER)]);
        leaving.confirm_leave(&sink);
        assert!(rx.try_recv().is_err());
        let fresh = queue(&outbox, leave()).unwrap().begin_leave().unwrap();
        fresh.confirm_leave(&sink);
        assert!(matches!(rx.try_recv(), Ok(Event::ChatGroupRemoved(GROUP))));
        assert!(queue(&outbox, leave()).is_none());
        assert!(queue(&outbox, Command::LeaveChatGroup { group_id: OTHER }).is_some());
    }

    #[test]
    fn owner_epoch_and_transport_identity_cannot_be_rebound_or_manufactured() {
        let (active, outbox, origin, net_live) = fixture();
        let command = || Command::LoadGroupBanList { group_id: GROUP };
        let ticket = queue(&outbox, command()).unwrap();
        assert!(ticket.admits(Some(&origin), OWNER, EPOCH));
        assert!(!ticket.admits(Some(&origin), OWNER + 1, EPOCH));
        assert!(!ticket.admits(Some(&origin), OWNER, EPOCH + 1));
        let successor = outbox.install_management_fixture(&active, OWNER, EPOCH, net_live.clone());
        assert!(!ticket.admits(Some(&successor), OWNER, EPOCH));
        drop(origin);
        acknowledged_none(&ticket);
        let new = queue(&outbox, command()).unwrap();
        assert!(new.admits(Some(&successor), OWNER, EPOCH));
        net_live.store(false, Ordering::Release);
        assert!(queue(&outbox, command()).is_none());
        acknowledged_none(&new);
        let conn = Connection::closed();
        conn.set_session(OWNER, 1);
        assert!(outbox.bind(&active, &conn, OWNER, EPOCH, true).is_none());
        assert!(queue(&outbox, command()).is_none());
    }

    #[test]
    fn preview_and_ambiguous_room_do_not_grant_authority_but_member_delete_keeps_wire_author_check() {
        let (active, outbox, _origin, _) = fixture();
        let rename = |chat_id| Command::RenameChatChannel { group_id: GROUP, chat_id, name: "synthetic".into() };
        let delete_own = || Command::DeleteGroupMessages { group_id: GROUP, chat_id: ROOM, messages: vec![(1, 2)] };
        let mut member = group(GROUP);
        member.role_actions = Vec::new();
        install(&active, &[member.clone(), group(OTHER)]);
        assert!(queue(&outbox, delete_own()).is_some()); // author remains checked by the service
        assert!(queue(&outbox, rename(ROOM)).is_none());
        let revision = active.snapshot_revision();
        assert!(install_roster(&active, revision, &[group(GROUP)], &BTreeSet::new()));
        assert!(queue(&outbox, delete_own()).is_none());
        let mut disputed = group(GROUP);
        disputed.rooms.push(disputed.rooms[0].clone());
        install(&active, &[disputed]);
        assert!(queue(&outbox, rename(ROOM)).is_none());
        assert!(queue(&outbox, rename(12)).is_some());
        assert!(queue(&outbox, rename(0)).is_none());
    }
    #[test]
    fn scoped_voice_success_survives_its_own_new_channel_but_not_later_group_retirement() {
        use crate::{GroupAction, GroupReceipt, GroupRequest};
        let (active, outbox, _origin, _) = fixture();
        let action = || GroupAction::CreateVoiceChannel { group_id: GROUP, name: "synthetic".into() };
        let (request, mut pending) = GroupRequest::new(OWNER, EPOCH, 1, action(), || {});
        let stamp = queue(&outbox, Command::GroupScoped(request.clone())).unwrap();
        assert!(request.control.begin());
        request.control.bind_management(stamp.clone());
        assert!(request.control.mark_write());
        request.control.finish(GroupReceipt::VoiceChannelCreated { group_id: GROUP, chat_id: 16 });
        let mut a = group(GROUP);
        a.rooms.push(ChatRoomChannel { id: 16, voice_allowed: true, ..Default::default() });
        install(&active, &[a, group(OTHER)]);
        assert!(matches!(pending.try_recv().unwrap().receipt,
            GroupReceipt::VoiceChannelCreated { group_id: GROUP, chat_id: 16 }));
        assert!(pending.try_recv().is_none());

        let (request, mut pending) = GroupRequest::new(OWNER, EPOCH, 2, action(), || {});
        let old = queue(&outbox, Command::GroupScoped(request.clone())).unwrap();
        assert!(request.control.begin() && request.control.mark_write());
        request.control.bind_management(old);
        request.control.finish(GroupReceipt::VoiceChannelCreated { group_id: GROUP, chat_id: 17 });
        remove_active(&active, GROUP);
        install(&active, &[group(GROUP), group(OTHER)]);
        assert!(matches!(pending.try_recv().unwrap().receipt, GroupReceipt::Unknown(_)));

        let (request, mut pending) = GroupRequest::new(OWNER, EPOCH, 3, action(), || {});
        let sink: Sink = Arc::new(|_| panic!("a missing queued grant cannot emit"));
        GroupWindow::default().submit(request, Connection::closed(), OWNER, EPOCH, true, active, None, sink);
        assert!(matches!(pending.try_recv().unwrap().receipt, GroupReceipt::Rejected(_)));
    }

    #[test]
    fn scoped_invitation_checks_peer_and_marks_write_only_on_the_admitted_first_poll() {
        use crate::{GroupAction, GroupRequest};
        let (active, outbox, _origin, _) = fixture();
        let friend = 100;
        let (request, _pending) = GroupRequest::new(OWNER, EPOCH, 1,
            GroupAction::InviteFriend { group_id: GROUP, chat_id: Some(ROOM), friend }, || {});
        let stamp = queue(&outbox, Command::GroupScoped(request.clone())).unwrap();
        assert!(request.control.begin());
        let rev = active.current_generation();
        let allowed_peer = |state: &GroupSubscriptions| state.group_friends.as_ref().is_some_and(|f| f.contains(&friend));
        let mut cx = Context::from_waker(Waker::noop());
        let mut refused = std::pin::pin!(stamp.call_guarded(std::future::poll_fn(|_| -> Poll<()> {
            panic!("an unavailable peer crossed the first-poll boundary")
        }), allowed_peer, |state| state.revision == rev && request.control.mark_write()));
        assert_eq!(refused.as_mut().poll(&mut cx), Poll::Ready(None));
        request.control.revoke();
        assert!(!request.control.uncertain_write());

        let (request, _pending) = GroupRequest::new(OWNER, EPOCH, 2,
            GroupAction::InviteFriend { group_id: GROUP, chat_id: Some(ROOM), friend }, || {});
        let stamp = queue(&outbox, Command::GroupScoped(request.clone())).unwrap();
        assert!(request.control.begin());
        active.state.lock().unwrap().group_friends = Some(BTreeSet::from([friend]));
        let count = std::cell::Cell::new(0);
        let mut sent = std::pin::pin!(stamp.call_guarded(std::future::poll_fn(|_| {
            count.set(count.get()+1);
            if count.get() == 1 { Poll::Pending } else { Poll::Ready(1) }
        }), allowed_peer, |state| state.revision == rev && request.control.mark_write()));
        assert!(sent.as_mut().poll(&mut cx).is_pending());
        active.state.lock().unwrap().group_friends = Some(BTreeSet::new());
        assert_eq!(sent.as_mut().poll(&mut cx), Poll::Ready(None));
        assert_eq!(count.get(), 1);
        request.control.revoke();
        assert!(request.control.uncertain_write());
    }

}
