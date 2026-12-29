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
                self.revision=self.revision.saturating_add(1);
                // The actor sends the already intersected current roster. If
                // this reducer has not yet seen the same current relation,
                // never turn a partial intersection into confirmed filters.
                self.current=groups.as_ref().filter(|groups|groups.iter().all(|g|
                    g.members.iter().all(|id|*id!=owner && friends.get(id)==Some(&Relationship::Friend))
                )).map(|groups| {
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
