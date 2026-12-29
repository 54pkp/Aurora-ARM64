//! Receive-only CMsgClientFriendsGroupsList. The existing CM actor invokes
//! this on its current connection; no outgoing command or network API.
use crate::friend_groups::{FriendGroup, FriendGroupsReceipt, Scope};
use model::{Relationship, SteamId};
use net::{Packet, emsg};
use proto::CMsgClientFriendsGroupsList;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const MAX_WIRE:usize=2*1024*1024;
const MAX_GROUPS:usize=2048;
const MAX_MEMBERS:usize=65536;
const MAX_NAME:usize=512;

#[derive(Default)]
pub(super) struct Book {
    scope:Option<Scope>,
    turn:u64,
    // Only a complete valid current 767 authorizes the initial intersection.
    roster:Option<HashSet<SteamId>>,
    pending:Option<Vec<FriendGroup>>,
    // Explicit removals received before the first complete relation roster
    // must not be forgotten if a group table arrives in the meantime.
    pre_roster_revoked:HashSet<SteamId>,
    pre_roster_uncertain:bool,
}
impl Book {
    pub(super) fn retire(&mut self) {*self=Self::default();}
    pub(super) fn bind(&mut self, scope:Option<Scope>)->Option<FriendGroupsReceipt> {
        self.retire();
        self.scope=scope;
        scope.map(FriendGroupsReceipt::bound)
    }
    fn receipt(&mut self)->Option<FriendGroupsReceipt> {
        let scope=self.scope?;
        self.turn=self.turn.checked_add(1)?;
        let groups=self.roster.as_ref().and(self.pending.as_ref()).cloned();
        Some(FriendGroupsReceipt::observed(scope,self.turn,groups))
    }
    fn prune(&mut self) {
        let (Some(roster),Some(groups))=(&self.roster,&mut self.pending) else {return;};
        for group in groups {group.members.retain(|id|roster.contains(id));}
    }
    pub(super) fn observe_roster(&mut self,scope:Option<Scope>,complete:bool,valid:bool,
        touched:&HashSet<SteamId>,friends:&HashMap<SteamId,Relationship>)->Option<FriendGroupsReceipt>
    {
        if scope.is_none() || scope!=self.scope {return None;}
        let scope=scope?;
        if !valid {
            // A malformed relation update cannot supply negative membership
            // evidence. Discard both proofs until fresh complete observations.
            self.roster=None;self.pending=None;
            self.pre_roster_revoked.clear();self.pre_roster_uncertain=true;
        } else if complete || self.roster.is_some() {
            if complete {
                self.pre_roster_revoked.clear();
                self.pre_roster_uncertain=false;
            }
            self.roster=Some(friends.iter().filter_map(|(id,rel)|
                (*id!=scope.owner && *rel==Relationship::Friend).then_some(*id)).collect());
            self.prune();
        } else if !self.pre_roster_uncertain {
            // Group table can precede the full relation roster. Already
            // explicit removals meanwhile are still not allowed to resurrect.
            for id in touched.iter().filter(|id| friends.get(*id)!=Some(&Relationship::Friend)) {
                if self.pre_roster_revoked.len()>=MAX_MEMBERS && !self.pre_roster_revoked.contains(id) {
                    self.pre_roster_revoked.clear();self.pre_roster_uncertain=true;self.pending=None;
                    break;
                }
                self.pre_roster_revoked.insert(*id);
            }
            self.prune_pre_roster();
        }
        self.receipt()
    }
    fn prune_pre_roster(&mut self) {
        if self.roster.is_some() {return;}
        if let Some(groups)=self.pending.as_mut() {
            for group in groups {group.members.retain(|id|!self.pre_roster_revoked.contains(id));}
        }
    }
    pub(super) fn receive(&mut self,scope:Option<Scope>,packet:&Packet)->Option<FriendGroupsReceipt> {
        if scope.is_none() || scope!=self.scope || packet.emsg!=emsg::CLIENT_FRIENDS_GROUPS_LIST {return None;}
        let scope=scope?;
        // Header owner is an additional check when present. Authentication and
        // connection generation are already provided by the actual actor.
        if packet.header.steamid.is_some_and(|id|id!=0 && id!=scope.owner) {return None;}
        self.pending=if !self.pre_roster_uncertain && packet.header.eresult.is_none_or(|r|r==1) && packet.body.len()<=MAX_WIRE {
            packet.body::<CMsgClientFriendsGroupsList>().ok().and_then(|list|full(list,scope.owner))
        } else {None};
        self.prune_pre_roster();
        self.prune();
        self.receipt()
    }
}

// Proto2 optional bools default false, as the existing 767 receiver does.
// Only an actual successfully decoded non-incremental, non-removal packet
// establishes a full table, including explicit zero rows. No inferred order
// or replay of membership deltas is possible without a protocol revision.
fn full(list:CMsgClientFriendsGroupsList,owner:SteamId)->Option<Vec<FriendGroup>> {
    if list.bincremental() || list.bremoval()
        || list.friend_groups.len()>MAX_GROUPS || list.memberships.len()>MAX_MEMBERS {return None;}
    let mut groups:BTreeMap<i32,(String,BTreeSet<SteamId>)>=BTreeMap::new();
    for group in list.friend_groups {
        let id=group.n_group_id?;
        let name=group.str_group_name?;
        if name.trim().is_empty() || name.len()>MAX_NAME || name.chars().any(char::is_control) {return None;}
        if let Some((old,_))=groups.get(&id) {
            if old!=&name {return None;}
        } else {groups.insert(id,(name,BTreeSet::new()));}
    }
    for member in list.memberships {
        let id=member.ul_steam_id?;
        let group=member.n_group_id?;
        // Existing session's individual account-type rule; never reduce a
        // full 64-bit identity to a 32-bit value/name or infer a missing group.
        if id==0 || id==owner || (id>>52)&0xf!=1 || id as u32==0 {return None;}
        groups.get_mut(&group)?.1.insert(id);
    }
    Some(groups.into_iter().map(|(id,(name,members))|FriendGroup{id,name,members:members.into_iter().collect()}).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Event,Link,State};
    use proto::{CMsgProtoBufHeader,Message};

    fn id(n:u32)->SteamId {model::account_to_steam_id(n)}
    fn scope(epoch:u64,connection:u64)->Scope {Scope::current(id(1),epoch,connection,true).unwrap()}
    fn start(s:&mut State, book:&mut Book, scope:Scope) {
        s.apply(&Event::LoggedIn{steam_id:scope.owner,account:"fixture".into()});
        s.apply(&Event::LaunchEpoch{owner:scope.owner,epoch:scope.login});
        s.apply(&Event::Link(Link::Online));
        deliver(s,book.bind(Some(scope)));
    }
    fn deliver(s:&mut State,r:Option<FriendGroupsReceipt>) {
        if let Some(receipt)=r {s.apply(&Event::FriendGroupsRead(receipt));}
    }
    fn roster(s:&mut State,b:&mut Book,scope:Scope,complete:bool,valid:bool,
        friends:&[(SteamId,Relationship)],touched:&[SteamId])
    {
        let map=friends.iter().copied().collect::<HashMap<_,_>>();
        s.apply(&Event::Friends(friends.to_vec()));
        deliver(s,b.observe_roster(Some(scope),complete,valid,&touched.iter().copied().collect(),&map));
    }
    fn wire(groups:&[(i32,&str)],members:&[(i32,SteamId)],incremental:bool,removal:bool)->CMsgClientFriendsGroupsList {
        let mut list=CMsgClientFriendsGroupsList{bincremental:Some(incremental),bremoval:Some(removal),..Default::default()};
        for (group,name) in groups {
            list.friend_groups.push(Default::default());
            let row=list.friend_groups.last_mut().unwrap();
            row.n_group_id=Some(*group);row.str_group_name=Some((*name).into());
        }
        for (group,member) in members {
            list.memberships.push(Default::default());
            let row=list.memberships.last_mut().unwrap();
            row.n_group_id=Some(*group);row.ul_steam_id=Some(*member);
        }
        list
    }
    fn packet(scope:Scope,list:CMsgClientFriendsGroupsList)->Packet {
        Packet {emsg:emsg::CLIENT_FRIENDS_GROUPS_LIST, header:CMsgProtoBufHeader{
            steamid:Some(scope.owner),..Default::default()},body:list.encode_to_vec()}
    }
    fn table(s:&mut State,b:&mut Book,scope:Scope,list:CMsgClientFriendsGroupsList) {
        deliver(s,b.receive(Some(scope),&packet(scope,list)));
    }

    #[test]
    fn w52_friend_groups_full_and_roster_arrive_in_either_order() {
        for group_first in [true,false] {
            let(mut s,mut b)=(State::default(),Book::default());let scope=scope(11,0);
            start(&mut s,&mut b,scope);
            let friends=[(id(2),Relationship::Friend),(id(3),Relationship::Blocked),(id(4),Relationship::Friend)];
            let list=wire(&[(1,"fixture A"),(2,"fixture B"),(1,"fixture A")],
                &[(1,id(2)),(1,id(2)),(1,id(3)),(1,id(9)),(2,id(2)),(2,id(4))],false,false);
            if group_first {
                table(&mut s,&mut b,scope,list);
                assert!(s.friend_groups_snapshot().is_none());
                roster(&mut s,&mut b,scope,true,true,&friends,&[]);
            } else {
                roster(&mut s,&mut b,scope,true,true,&friends,&[]);
                assert!(s.friend_groups_snapshot().is_none());
                table(&mut s,&mut b,scope,list);
            }
            let snapshot=s.friend_groups_snapshot().unwrap();
            assert_eq!(snapshot.groups().len(),2);
            assert_eq!(snapshot.groups()[0].members(),&[id(2)]);
            assert_eq!(snapshot.groups()[1].members(),&[id(2),id(4)]);
            assert_eq!(snapshot.classified_members(),&[id(2),id(4)]);
            assert_eq!(snapshot.groups()[0].name(),"fixture A");
            assert!(!format!("{snapshot:?}").contains("fixture A"));
            let revision=snapshot.revision_key();
            table(&mut s,&mut b,scope,wire(&[(1,"fixture A"),(2,"fixture B")],&[(1,id(4)),(2,id(2))],false,false));
            let next=s.friend_groups_snapshot().unwrap();
            assert_ne!(revision,next.revision_key());
            assert_eq!(next.groups()[0].members(),&[id(4)]);
        }
    }

    #[test]
    fn w52_friend_groups_unknown_empty_invalid_and_incremental_are_distinct() {
        let(mut s,mut b)=(State::default(),Book::default());let scope=scope(21,2);
        start(&mut s,&mut b,scope);
        roster(&mut s,&mut b,scope,true,true,&[(id(2),Relationship::Friend)],&[]);
        table(&mut s,&mut b,scope,wire(&[(1,"fixture")],&[(1,id(2))],true,false));
        assert!(s.friend_groups_snapshot().is_none());
        table(&mut s,&mut b,scope,CMsgClientFriendsGroupsList::default());
        assert!(s.friend_groups_snapshot().unwrap().groups().is_empty());
        table(&mut s,&mut b,scope,wire(&[(1,"A"),(1,"B")],&[],false,false));
        assert!(s.friend_groups_snapshot().is_none());
        table(&mut s,&mut b,scope,wire(&[(1,"A")],&[(9,id(2))],false,false));
        assert!(s.friend_groups_snapshot().is_none());
        let mut invalid=wire(&[(1,"A")],&[(1,id(2))],false,false);
        invalid.memberships[0].ul_steam_id=None;
        table(&mut s,&mut b,scope,invalid);
        assert!(s.friend_groups_snapshot().is_none());
        table(&mut s,&mut b,scope,wire(&[(1,"A")],&[(1,id(2))],false,false));
        assert!(s.friend_groups_snapshot().is_some());
        table(&mut s,&mut b,scope,wire(&[(1,"A")],&[],false,true));
        assert!(s.friend_groups_snapshot().is_none());
        assert_eq!(s.friends.get(&id(2)),Some(&Relationship::Friend));
    }

    #[test]
    fn w52_friend_groups_readd_never_revives_old_relation_including_pre_roster() {
        for pre_roster in [true,false] {
            let(mut s,mut b)=(State::default(),Book::default());let scope=scope(31,1);
            start(&mut s,&mut b,scope);
            if !pre_roster {
                roster(&mut s,&mut b,scope,true,true,&[(id(2),Relationship::Friend)],&[]);
                table(&mut s,&mut b,scope,wire(&[(1,"A")],&[(1,id(2))],false,false));
                assert_eq!(s.friend_groups_snapshot().unwrap().classified_members(),&[id(2)]);
            }
            roster(&mut s,&mut b,scope,false,true,&[],&[id(2)]);
            if pre_roster {
                table(&mut s,&mut b,scope,wire(&[(1,"A")],&[(1,id(2))],false,false));
                assert!(s.friend_groups_snapshot().is_none());
            }
            roster(&mut s,&mut b,scope,true,true,&[(id(2),Relationship::Friend)],&[id(2)]);
            assert!(s.friend_groups_snapshot().unwrap().classified_members().is_empty());
            // A genuinely new, full table while the relation is current can
            // establish membership again; not an old incremental/roster.
            table(&mut s,&mut b,scope,wire(&[(1,"A")],&[(1,id(2))],false,false));
            assert_eq!(s.friend_groups_snapshot().unwrap().classified_members(),&[id(2)]);
        }
    }

    #[test]
    fn w52_friend_groups_old_scope_and_old_turn_cannot_restore_after_retirement() {
        let(mut s,mut b)=(State::default(),Book::default());let first=scope(41,0);
        start(&mut s,&mut b,first);
        roster(&mut s,&mut b,first,true,true,&[(id(2),Relationship::Friend)],&[]);
        let old=b.receive(Some(first),&packet(first,wire(&[(1,"A")],&[(1,id(2))],false,false))).unwrap();
        deliver(&mut s,Some(old.clone()));
        assert!(s.friend_groups_snapshot().is_some());
        let wrong=Scope{connection:1,..first};
        assert!(b.receive(Some(wrong),&packet(wrong,wire(&[],&[],false,false))).is_none());
        deliver(&mut s,Some(FriendGroupsReceipt::bound(wrong)));
        deliver(&mut s,Some(FriendGroupsReceipt::observed(wrong,999,Some(Vec::new()))));
        assert_eq!(s.friend_groups_snapshot().unwrap().classified_members(),&[id(2)]);
        let mut foreign=packet(first,wire(&[],&[],false,false));foreign.header.steamid=Some(id(8));
        assert!(b.receive(Some(first),&foreign).is_none());
        let mut malformed=packet(first,wire(&[],&[],false,false));malformed.body=vec![0xff];
        deliver(&mut s,b.receive(Some(first),&malformed));
        assert!(s.friend_groups_snapshot().is_none());
        deliver(&mut s,Some(old.clone()));
        assert!(s.friend_groups_snapshot().is_none());
        s.apply(&Event::Link(Link::Offline));b.retire();
        s.apply(&Event::Link(Link::Online));
        deliver(&mut s,Some(FriendGroupsReceipt::bound(first)));
        deliver(&mut s,Some(old.clone()));
        assert!(s.friend_groups_snapshot().is_none());
        let second=scope(42,2);
        start(&mut s,&mut b,second);
        deliver(&mut s,Some(old));
        assert!(s.friend_groups_snapshot().is_none());
        roster(&mut s,&mut b,second,true,true,&[(id(2),Relationship::Friend)],&[]);
        table(&mut s,&mut b,second,wire(&[(1,"B")],&[(1,id(2))],false,false));
        assert_eq!(s.friend_groups_snapshot().unwrap().revision_key().2,2);
        roster(&mut s,&mut b,second,false,false,&[],&[]);
        assert!(s.friend_groups_snapshot().is_none());
        s.apply(&Event::LoggedIn{steam_id:id(9),account:"other fixture".into()});
        assert!(s.friend_groups_snapshot().is_none());
    }
}
