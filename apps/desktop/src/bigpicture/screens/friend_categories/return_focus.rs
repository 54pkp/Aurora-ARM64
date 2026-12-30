//! Logical category return address. It stores no display name, ordinal or
//! rectangle; only the current roster may give the address a live geometry.
use super::{Partition, Revision, header_id, row_id, same_session};
use egui::Id;

#[derive(Clone, Copy)]
pub(in super::super) struct Origin {
    revision: Revision,
    pub(in super::super) partition: Partition,
    pub(in super::super) member: u64,
}

impl Origin {
    #[cfg(test)]
    pub(in super::super) fn new(revision: Revision, category: i32, member: u64) -> Self {
        Self::for_partition(revision,Partition::Category(category),member)
    }

    pub(in super::super) fn for_partition(revision: Revision, partition: Partition, member: u64) -> Self {
        Self { revision, partition, member }
    }

    pub(in super::super) fn opener(self) -> Id {
        row_id(self.revision,self.partition,self.member)
    }

    /// The original visible row wins. If filtering or online status moved
    /// that friend to the ordinary list, use only its unique live row (or its
    /// collapsed status header), not a similarly named category/member.
    pub(in super::super) fn destination_projected(self,current:Option<Revision>,
        exact:Option<Id>,header:Option<Id>,collapsed:bool,ordinary:Option<Id>,neutral:Id)->Id {
        if !current.is_some_and(|r|same_session(self.revision,r)) {return neutral;}
        if let Some(row)=exact.filter(|_| !collapsed) {return row;}
        if collapsed && let Some(header)=header {return header;}
        ordinary.or(header).unwrap_or(neutral)
    }

    /// A missing category or changed account/login/connection goes to the
    /// neutral Friends tab, never to another member or same-named category.
    #[cfg(test)]
    pub(in super::super) fn destination(
        self, current: Option<Revision>, header_live: bool, member_live: bool, collapsed: bool,
        neutral: Id,
    ) -> Id {
        let Some(revision)=current else{return neutral;};
        let Partition::Category(category)=self.partition else{return neutral;};
        let header=header_live.then(||header_id(revision,category));
        let row=(header_live&&member_live).then(||row_id(revision,self.partition,self.member));
        self.destination_projected(current,row,header,collapsed,None,neutral)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_m25l_return_exact_friend_can_move_to_ordinary_but_not_foreign_session() {
        let old=(7,8,9,10);
        let live=(7,8,9,11);
        let category=Origin::new(old,258,17);
        let ordinary=Origin::for_partition(old,Partition::Ordinary(Some(1)),17);
        let group=header_id(live,258);
        let exact=row_id(live,Partition::Category(258),17);
        let moved=row_id(live,Partition::Ordinary(Some(3)),17);
        let neutral=Id::new("synthetic-neutral");
        assert_eq!(category.destination_projected(Some(live),Some(exact),Some(group),false,Some(moved),neutral),exact);
        assert_eq!(category.destination_projected(Some(live),None,Some(group),false,Some(moved),neutral),moved);
        assert_eq!(category.destination_projected(Some(live),None,None,false,Some(moved),neutral),moved);
        assert_eq!(category.destination_projected(Some(live),None,Some(group),true,Some(moved),neutral),group);
        assert_eq!(ordinary.destination_projected(Some(live),None,None,false,Some(moved),neutral),moved);
        for invalid in [None,Some((7,8,10,11)),Some((99,8,9,11))] {
            assert_eq!(ordinary.destination_projected(invalid,Some(exact),Some(group),false,Some(moved),neutral),neutral);
        }
    }

    #[test]
    fn w52_friend_category_return_uses_live_membership_not_old_order() {
        let start = (1, 2, 3, 10);
        let now = (1, 2, 3, 11);
        let neutral = Id::new("synthetic-friends-tab");
        // Adjacent opens, same display name, and one member in both groups.
        let a = Origin::new(start, 258, 17);
        let b = Origin::new(start, 2, 17);
        let c = Origin::new(start, 258, 29);
        for origin in [a, b, c] {
            for revision in [start, now] {
                let exact = row_id(revision, origin.partition, origin.member);
                assert_eq!(origin.destination(Some(revision), true, true, false, neutral), exact);
                assert_eq!(origin.destination(Some(revision), true, false, false, neutral), header_id(revision, match origin.partition { Partition::Category(id)=>id,_=>unreachable!() }));
                assert_eq!(origin.destination(Some(revision), true, true, true, neutral), header_id(revision, match origin.partition { Partition::Category(id)=>id,_=>unreachable!() }));
                assert_eq!(origin.destination(Some(revision), false, true, false, neutral), neutral);
            }
            for invalid in [None, Some((8, 2, 3, 10)), Some((1, 8, 3, 10)), Some((1, 2, 8, 10))] {
                assert_eq!(origin.destination(invalid, true, true, false, neutral), neutral);
            }
        }
    }
}
