//! Logical category return address. It stores no display name, ordinal or
//! rectangle; only the current roster may give the address a live geometry.
use super::{Partition, Revision, header_id, row_id, same_session};
use egui::Id;

#[derive(Clone, Copy)]
pub(in super::super) struct Origin {
    revision: Revision,
    pub(in super::super) category: i32,
    pub(in super::super) member: u64,
}

impl Origin {
    pub(in super::super) fn new(revision: Revision, category: i32, member: u64) -> Self {
        Self { revision, category, member }
    }

    pub(in super::super) fn opener(self) -> Id {
        row_id(self.revision, Partition::Category(self.category), self.member)
    }

    /// A missing category or changed account/login/connection goes to the
    /// neutral Friends tab, never to another member or same-named category.
    pub(in super::super) fn destination(
        self, current: Option<Revision>, header_live: bool, member_live: bool, collapsed: bool,
        neutral: Id,
    ) -> Id {
        let Some(revision) = current.filter(|&r| same_session(self.revision, r)) else {
            return neutral;
        };
        if !header_live { return neutral; }
        if member_live && !collapsed {
            row_id(revision, Partition::Category(self.category), self.member)
        } else {
            header_id(revision, self.category)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m26b_friend_return_uses_visible_projection_after_reorder_and_offline_filter() {
        use super::super::{Group, Member, project};
        use crate::app::FriendCategoryPrefs;

        let cold = (1, 2, 0, 1);
        let updated = (1, 2, 0, 2);
        let group = Group { id: 258, name: "same".into(), members: vec![29, 17] };
        let other = Group { id: 2, name: "same".into(), members: vec![17] };
        let member = |sid, offline| Member { sid, offline: Some(offline), game_block: false };
        let prefs = FriendCategoryPrefs {
            hide_offline_in_categories: true,
            hide_categorized_in_main: true,
        };
        let origin = Origin::new(cold, 258, 17);
        let neutral = Id::new("synthetic-friends-tab");
        for (revision, offline, expected) in [
            (Some(cold), false, row_id(cold, Partition::Category(258), 17)),
            (Some(updated), true, header_id(updated, 258)),
            (Some((1, 3, 2, 1)), false, neutral),
            (Some((9, 4, 0, 1)), false, neutral),
            (Some((1, 2, 0, 0)), false, neutral),
            (None, false, neutral),
        ] {
            let plan = project(revision, &[other.clone(), group.clone()],
                &[member(29, false), member(17, offline)], prefs, true, false);
            let section = plan.groups.iter().find(|section| section.id == origin.category);
            let visible = section.is_some_and(|section| section.members.contains(&origin.member));
            assert_eq!(origin.destination(revision, section.is_some(), visible, false, neutral), expected);
            if revision == Some(updated) {
                assert!(plan.ordinary.contains(&17)); // Hidden from categories is not removed from Friends.
            }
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
                let exact = row_id(revision, Partition::Category(origin.category), origin.member);
                assert_eq!(origin.destination(Some(revision), true, true, false, neutral), exact);
                assert_eq!(origin.destination(Some(revision), true, false, false, neutral), header_id(revision, origin.category));
                assert_eq!(origin.destination(Some(revision), true, true, true, neutral), header_id(revision, origin.category));
                assert_eq!(origin.destination(Some(revision), false, true, false, neutral), neutral);
            }
            for invalid in [None, Some((8, 2, 3, 10)), Some((1, 8, 3, 10)), Some((1, 2, 8, 10))] {
                assert_eq!(origin.destination(invalid, true, true, false, neutral), neutral);
            }
        }
    }
}
