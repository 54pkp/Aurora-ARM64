//! Read-only current-transport friend category projection. No request, storage,
//! guessed membership or offline fallback lives here.
use model::{Relationship, SteamId};
use std::{collections::{BTreeSet, HashMap}, fmt};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Scope {
    pub owner: SteamId,
    pub login: u64,
    pub connection: u64,
}
impl Scope {
    pub(crate) fn current(owner: SteamId, login: u64, connection: u64, live: bool) -> Option<Self> {
        (live && owner != 0 && login != 0).then_some(Self { owner, login, connection })
    }
}
impl fmt::Debug for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("FriendGroupsScope(<redacted>)") }
}

/// A complete, authenticated group's current accepted-friend members only.
/// Explicitly empty groups are retained. Members are unique within a group.
#[derive(Clone, PartialEq, Eq)]
pub struct FriendGroup {
    pub(crate) id: i32,
    pub(crate) name: String,
    pub(crate) members: Vec<SteamId>,
}
impl FriendGroup {
    pub fn id(&self) -> i32 { self.id }
    pub fn name(&self) -> &str { &self.name }
    pub fn members(&self) -> &[SteamId] { &self.members }
}
impl fmt::Debug for FriendGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FriendGroup").field("members_count",&self.members.len()).finish_non_exhaustive()
    }
}

/// A confirmed snapshot is distinct from unavailable. Always re-read it
/// through State::friend_groups_snapshot; do not retain it across a visit or
/// reuse a revision key under a different identity/transport.
#[derive(Clone, PartialEq, Eq)]
pub struct FriendGroupsSnapshot {
    scope: Scope,
    revision: u64,
    groups: Vec<FriendGroup>,
    classified: Vec<SteamId>,
}
impl FriendGroupsSnapshot {
    pub fn groups(&self) -> &[FriendGroup] { &self.groups }
    /// Union of all groups, independent of whether a future UI collapses them.
    pub fn classified_members(&self) -> &[SteamId] { &self.classified }
    pub fn revision_key(&self) -> (SteamId,u64,u64,u64) {
        (self.scope.owner,self.scope.login,self.scope.connection,self.revision)
    }
    fn rebuild_union(&mut self) {
        self.classified=self.groups.iter().flat_map(|g| g.members.iter().copied())
            .collect::<BTreeSet<_>>().into_iter().collect();
    }
}
impl fmt::Debug for FriendGroupsSnapshot {
    fn fmt(&self, f:&mut fmt::Formatter<'_>)->fmt::Result {
        f.debug_struct("FriendGroupsSnapshot").field("group_count",&self.groups.len())
            .field("classified_count",&self.classified.len()).finish_non_exhaustive()
    }
}

/// Actor-only constructors; Event's public value carries no mutator.
#[derive(Clone)]
pub struct FriendGroupsReceipt {
    scope: Scope,
    update: Update,
}
#[derive(Clone)]
enum Update {
    Bound,
    Observed { turn: u64, groups: Option<Vec<FriendGroup>> },
}
impl FriendGroupsReceipt {
    pub(crate) fn bound(scope:Scope)->Self {Self{scope,update:Update::Bound}}
    pub(crate) fn observed(scope:Scope,turn:u64,groups:Option<Vec<FriendGroup>>)->Self {
        Self{scope,update:Update::Observed{turn,groups}}
    }
}
impl fmt::Debug for FriendGroupsReceipt {
    fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result {
        let status=match &self.update {Update::Bound=>"bound",Update::Observed{groups:Some(_),..}=>"known",
            Update::Observed{groups:None,..}=>"unavailable"};
        f.debug_struct("FriendGroupsReceipt").field("status",&status).finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ReadState {
    floor: u64,
    scope: Option<Scope>,
    turn: u64,
    revision: u64,
    current: Option<FriendGroupsSnapshot>,
}
impl ReadState {
    pub(crate) fn epoch_floor(&self)->u64 {self.floor}
    pub(crate) fn preserve_floor(&mut self,floor:u64) {self.floor=self.floor.max(floor);}
    pub(crate) fn retire(&mut self) {
        self.scope=None;self.current=None;self.turn=0;self.revision=0;
    }
    pub(crate) fn receive(&mut self, receipt:&FriendGroupsReceipt, owner:SteamId, login:u64,
        live:bool, friends:&HashMap<SteamId,Relationship>)
    {
        let scope=receipt.scope;
        if !live || owner==0 || login==0 || scope.owner!=owner || scope.login!=login {return;}
        match &receipt.update {
            Update::Bound if scope.login>self.floor => {
                self.retire();
                self.floor=scope.login;
                self.scope=Some(scope);
            }
            Update::Bound=>{}
            Update::Observed{turn,groups} if self.scope==Some(scope) && *turn>self.turn => {
                self.turn=*turn;
                // The actor sends the already intersected current roster. If
                // this reducer has not yet seen the same current relation,
                // never turn a partial intersection into confirmed filters.
                let visible = groups.as_ref().filter(|groups| groups.iter().all(|g|
                    g.members.iter().all(|id| *id != owner && friends.get(id) == Some(&Relationship::Friend))
                ));
                // A newer receipt still advances the replay floor, but an
                // identical current projection must not retire rendered rows.
                if visible == self.current.as_ref().map(|snapshot| &snapshot.groups) {
                    return;
                }
                self.revision=self.revision.saturating_add(1);
                self.current=visible.map(|groups| {
                    let mut snapshot=FriendGroupsSnapshot{scope,revision:self.revision,
                        groups:groups.to_vec(),classified:Vec::new()};
                    snapshot.rebuild_union();snapshot
                });
            }
            _=>{}
        }
    }
    // Ordinary friend removal is visible immediately, even before the scoped
    // actor's next receipt. Re-adding a friend cannot restore a removed entry.
    pub(crate) fn prune(&mut self, friends:&HashMap<SteamId,Relationship>) {
        let Some(snapshot)=self.current.as_mut() else {return;};
        let mut changed=false;
        for group in &mut snapshot.groups {
            let old=group.members.len();
            group.members.retain(|id|friends.get(id)==Some(&Relationship::Friend));
            changed|=old!=group.members.len();
        }
        if changed {
            self.revision=self.revision.saturating_add(1);
            snapshot.revision=self.revision;
            snapshot.rebuild_union();
        }
    }
    pub(crate) fn current(&self,owner:SteamId,login:u64,live:bool)->Option<&FriendGroupsSnapshot> {
        let snapshot=self.current.as_ref()?;
        (live && owner!=0 && login!=0 && snapshot.scope.owner==owner && snapshot.scope.login==login
            && self.scope==Some(snapshot.scope)).then_some(snapshot)
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m46r_same_name_groups_rename_and_member_removal_are_independent() {
        let owner = model::account_to_steam_id(1);
        let removed = model::account_to_steam_id(2);
        let retained = model::account_to_steam_id(3);
        let scope = Scope::current(owner, 70, 2, true).unwrap();
        let both = HashMap::from([
            (removed, Relationship::Friend),
            (retained, Relationship::Friend),
        ]);
        let remaining = HashMap::from([(retained, Relationship::Friend)]);
        let observed = |turn, first_label: &str| {
            FriendGroupsReceipt::observed(
                scope,
                turn,
                Some(vec![
                    FriendGroup { id: 7, name: first_label.into(), members: vec![removed, retained] },
                    FriendGroup { id: 9, name: "同名".into(), members: vec![removed] },
                ]),
            )
        };
        let mut read = ReadState::default();
        let snapshot = |state: &ReadState| {
            let snap = state.current(owner, 70, true).unwrap();
            let groups = snap.groups().iter().map(|g|
                (g.id(), g.name().to_owned(), g.members().to_vec())).collect::<Vec<_>>();
            (snap.revision_key(), groups, snap.classified_members().to_vec())
        };
        read.receive(&FriendGroupsReceipt::bound(scope), owner, 70, true, &both);
        read.receive(&observed(1, "同名"), owner, 70, true, &both);
        let (initial, groups, union) = snapshot(&read);
        assert_eq!(groups, [
            (7, "同名".into(), vec![removed, retained]),
            (9, "同名".into(), vec![removed]),
        ]);
        assert_eq!(union, [removed, retained]);
        read.receive(&observed(3, "已改名"), owner, 70, true, &both);
        let (renamed, groups, union) = snapshot(&read);
        assert_ne!(renamed, initial);
        assert_eq!(groups, [
            (7, "已改名".into(), vec![removed, retained]),
            (9, "同名".into(), vec![removed]),
        ]);
        assert_eq!(union, [removed, retained]);

        read.prune(&remaining);
        let (pruned, groups, union) = snapshot(&read);
        assert_ne!(pruned, renamed);
        assert_eq!(groups, [
            (7, "已改名".into(), vec![retained]),
            (9, "同名".into(), vec![]),
        ]);
        assert_eq!(union, [retained]);
        // The friend is back in the relation roster, not in the groups.
        // Neither an older turn nor a repeat of the last accepted turn
        // may undo the rename or restore pruned membership.
        read.prune(&both);
        read.receive(&observed(2, "同名"), owner, 70, true, &both);
        read.receive(&observed(3, "已改名"), owner, 70, true, &both);
        assert_eq!(snapshot(&read), (pruned, groups, union));

        // A genuinely fresh complete group observation is independent of
        // the old snapshot and may establish the now-current membership.
        read.receive(&observed(4, "已改名"), owner, 70, true, &both);
        let (fresh, groups, union) = snapshot(&read);
        assert_ne!(fresh, pruned);
        assert_eq!(groups[1], (9, "同名".into(), vec![removed]));
        assert_eq!(union, [removed, retained]);
    }

    #[test]
    fn w53_m28v_successful_block_retires_category_before_transport_roster() {
        use crate::{Event, Link, State};

        let owner = model::account_to_steam_id(1);
        let blocked = model::account_to_steam_id(2);
        let remaining = model::account_to_steam_id(3);
        let epoch = 10;
        let scope = Scope::current(owner, epoch, 0, true).unwrap();
        let roster = || Event::Friends(vec![
            (blocked, Relationship::Friend),
            (remaining, Relationship::Friend),
        ]);
        let groups = |turn| Event::FriendGroupsRead(FriendGroupsReceipt::observed(
            scope, turn, Some(vec![
                FriendGroup { id: 1, name: "fixture A".into(), members: vec![blocked] },
                FriendGroup { id: 2, name: "fixture B".into(), members: vec![remaining] },
            ]),
        ));
        let result = |result| Event::Blocked { steam_id: blocked, result };
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner, epoch });
        state.apply(&Event::Link(Link::Online));
        state.apply(&roster());
        state.apply(&Event::FriendGroupsRead(FriendGroupsReceipt::bound(scope)));
        state.apply(&groups(1));
        let initial = state.friend_groups_snapshot().unwrap().revision_key();

        state.apply(&result(Err("fixture failure".into())));
        state.apply(&result(Ok(false)));
        assert_eq!(state.friend_groups_snapshot().unwrap().revision_key(), initial);

        state.apply(&result(Ok(true)));
        let now = state.friend_groups_snapshot().expect("unrelated category remains available");
        assert_ne!(now.revision_key(), initial);
        assert!(now.groups()[0].members().is_empty());
        assert_eq!(now.groups()[1].members(), &[remaining]);
        assert_eq!(now.classified_members(), &[remaining]);
        assert!(!state.friends.contains_key(&blocked));
        let after_block = now.revision_key();

        // A subsequent friend roster cannot restore the removed group slot,
        // and replaying the original group table cannot act as a new receipt.
        state.apply(&roster());
        state.apply(&groups(1));
        let now = state.friend_groups_snapshot().unwrap();
        assert_eq!(state.friends.get(&blocked), Some(&Relationship::Friend));
        assert_eq!(now.revision_key(), after_block);
        assert_eq!(now.classified_members(), &[remaining]);

        state.apply(&groups(2));
        assert_eq!(state.friend_groups_snapshot().unwrap().classified_members(),
            &[blocked, remaining]);
    }

    #[test]
    fn m26b_friend_group_revision_changes_only_for_visible_changes() {
        let first = Scope::current(1, 10, 0, true).unwrap();
        let next = Scope::current(1, 11, 2, true).unwrap();
        let other = Scope::current(9, 12, 0, true).unwrap();
        let members = HashMap::from([(2, Relationship::Friend)]);
        let groups = vec![FriendGroup { id: 3, name: "same".into(), members: vec![2] }];
        let mut state = ReadState::default();
        state.receive(&FriendGroupsReceipt::bound(first), 1, 10, true, &members);
        let known = |scope, turn| FriendGroupsReceipt::observed(scope, turn, Some(groups.clone()));
        state.receive(&known(first, 1), 1, 10, true, &members);
        let key = state.current(1, 10, true).unwrap().revision_key();
        assert_eq!(key.2, 0);
        state.receive(&known(first, 3), 1, 10, true, &members);
        assert_eq!(state.current(1, 10, true).unwrap().revision_key(), key);

        // Even unchanged content consumes its turn so a late older unknown
        // cannot hide the row or reset the focus after a reconnect.
        state.receive(&FriendGroupsReceipt::observed(first, 2, None), 1, 10, true, &members);
        assert_eq!(state.current(1, 10, true).unwrap().revision_key(), key);
        state.prune(&HashMap::new());
        let pruned = state.current(1, 10, true).unwrap().revision_key();
        assert_ne!(pruned, key);
        state.receive(&known(first, 3), 1, 10, true, &members);
        assert!(state.current(1, 10, true).unwrap().classified_members().is_empty());

        state.receive(&FriendGroupsReceipt::bound(next), 1, 11, true, &members);
        state.receive(&known(first, 50), 1, 11, true, &members);
        assert!(state.current(1, 11, true).is_none());
        state.receive(&known(next, 1), 1, 11, true, &members);
        assert_eq!(state.current(1, 11, true).unwrap().revision_key().2, 2);
        state.receive(&FriendGroupsReceipt::bound(other), 9, 12, true, &members);
        state.receive(&known(next, 99), 9, 12, true, &members);
        assert!(state.current(9, 12, true).is_none());
    }

    #[test]
    fn m49d_group_deletion_returns_only_friends_with_no_other_group() {
        let owner = model::account_to_steam_id(1);
        let returning = model::account_to_steam_id(2);
        let shared = model::account_to_steam_id(3);
        let retained = model::account_to_steam_id(4);
        let scope = Scope::current(owner, 73, 2, true).unwrap();
        let roster = HashMap::from([
            (returning, Relationship::Friend),
            (shared, Relationship::Friend),
            (retained, Relationship::Friend),
        ]);
        let group = |id, members| FriendGroup {
            id,
            name: "同名".into(),
            members,
        };
        let remaining = vec![group(7, vec![shared, retained]), group(11, vec![])];
        let mut original = remaining.clone();
        original.insert(0, group(3, vec![returning, shared]));
        let known = |turn, groups: &[FriendGroup]| {
            FriendGroupsReceipt::observed(scope, turn, Some(groups.to_vec()))
        };
        let mut read = ReadState::default();
        let project = |state: &ReadState| {
            let snapshot = state.current(owner, 73, true).unwrap();
            (
                snapshot.revision_key(),
                snapshot.groups().to_vec(),
                snapshot.classified_members().to_vec(),
            )
        };

        read.receive(&FriendGroupsReceipt::bound(scope), owner, 73, true, &roster);
        read.receive(&known(2, &original), owner, 73, true, &roster);
        let (before, groups, union) = project(&read);
        assert_eq!(groups, original);
        assert_eq!(union, [returning, shared, retained]);

        // A fresh complete table drops category 3, not any of its friends.
        // The common member is still categorized via category 7, while the
        // exclusive member remains in the relation roster outside the union.
        read.receive(&known(4, &remaining), owner, 73, true, &roster);
        let (deleted, groups, union) = project(&read);
        assert_ne!(deleted, before);
        assert_eq!(groups, remaining);
        assert_eq!(union, [shared, retained]);
        assert_eq!(roster.get(&returning), Some(&Relationship::Friend));

        read.receive(&known(6, &remaining), owner, 73, true, &roster);
        assert_eq!(project(&read), (deleted, remaining.clone(), vec![shared, retained]));
        read.receive(&known(3, &original), owner, 73, true, &roster);
        assert_eq!(project(&read), (deleted, remaining.clone(), vec![shared, retained]));
        read.receive(&FriendGroupsReceipt::observed(scope, 5, None), owner, 73, true, &roster);
        assert_eq!(project(&read), (deleted, remaining, vec![shared, retained]));

        read.receive(&FriendGroupsReceipt::observed(scope, 7, None), owner, 73, true, &roster);
        assert!(read.current(owner, 73, true).is_none());
        read.receive(&known(8, &[]), owner, 73, true, &roster);
        let (empty, groups, union) = project(&read);
        assert_ne!(empty, deleted);
        assert!(groups.is_empty());
        assert!(union.is_empty());
    }
}
