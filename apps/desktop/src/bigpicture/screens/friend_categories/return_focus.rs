//! Logical category return address. It stores no display name, ordinal or
//! rectangle; only the current roster may give the address a live geometry.
use super::{Partition, Revision, header_id, row_id, same_session, valid_revision};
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
        if !valid_revision(self.revision)
            || !current.is_some_and(|r|valid_revision(r)&&same_session(self.revision,r)) {return neutral;}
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
        for invalid in [None,Some((7,8,10,11)),Some((99,8,9,11)),Some((7,8,9,0))] {
            assert_eq!(ordinary.destination_projected(invalid,Some(exact),Some(group),false,Some(moved),neutral),neutral);
        }
    }

    #[test]
    fn m26b_friend_return_uses_visible_projection_after_reorder_and_offline_filter() {
        use super::super::{Group, Member, project, valid_revision};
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
            (Some(updated), true, row_id(updated, Partition::Ordinary(Some(2)), 17)),
            (Some((1, 3, 2, 1)), false, neutral),
            (Some((9, 4, 0, 1)), false, neutral),
            (Some((1, 2, 0, 0)), false, neutral),
            (None, false, neutral),
        ] {
            let plan = project(revision, &[other.clone(), group.clone()],
                &[member(29, false), member(17, offline)], prefs, true, false);
            let Partition::Category(category) = origin.partition else { unreachable!() };
            let section = plan.groups.iter().find(|section| section.id == category);
            let visible = section.is_some_and(|section| section.members.contains(&origin.member));
            let exact = revision.filter(|_| visible).map(|r| row_id(r,origin.partition,origin.member));
            let header = revision.filter(|_| section.is_some()).map(|r| header_id(r,category));
            let ordinary = revision.filter(|r| valid_revision(*r) && plan.ordinary.contains(&origin.member))
                .map(|r| row_id(r,Partition::Ordinary(Some(if offline {2} else {1})),origin.member));
            assert_eq!(origin.destination_projected(revision,exact,header,false,ordinary,neutral), expected);
            if revision == Some(updated) {
                assert!(plan.ordinary.contains(&17)); // Hidden from categories is not removed from Friends.
                assert_eq!(origin.destination_projected(revision,exact,header,true,ordinary,neutral),
                    header_id(updated,258)); // A collapsed original category still owns its header.
                assert_eq!(origin.destination(revision,section.is_some(),visible,false,neutral),
                    header_id(updated,258)); // Same header fallback if ordinary row is unavailable.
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


// Real Back/restore entry points with an offline synthetic roster. No
// authenticated group receipt is fabricated: current ordinary rows use the
// standard unbound row and relationship check; group snapshots are covered
// separately by the projection tests above.
#[cfg(test)]
#[test]
fn m26o_favorite_return_follows_actual_sorted_row_or_original_header_once() {
    use super::super::{
        BigPicture, FriendRoster, FriendSectionOrder, NativeFriendOrder, Page, Tab,
        native_friend_sections, open_friend_category, restore_friend_category_return,
        retire_friend_category_return_elsewhere,
    };
    use super::{Collapse, Group};
    use model::{Persona, PersonaState, Relationship};

    let old = (1, 2, 3, 10);
    let live = (1, 2, 3, 11);
    let (member, neighbor) = (17, 29);
    let neutral = Id::unique("bp-friends-tab-friends");
    let ctx = egui::Context::default();
    let mut bp = BigPicture::game_drawer();
    bp.switch_tab(Tab::Friends, 0.1, true);
    let mut state = client::State::default();
    state.friends.extend([(member, Relationship::Friend), (neighbor, Relationship::Friend)]);
    let mut people = vec![
        Persona { steam_id: member, name: "Zulu".into(), state: PersonaState::Online,
            ..Default::default() },
        Persona { steam_id: neighbor, name: "Bravo".into(), state: PersonaState::Online,
            ..Default::default() },
    ];
    let options = NativeFriendOrder {
        sort_status: true, ignore_away_sort: false, group_by_game: false, nickname_parens: false,
    };
    let category = |id, revision, members| {
        let mut sec = FriendSectionOrder::from_members(None, members, Vec::new(), Vec::new());
        sec.category = Some((id, "Same name".to_owned()));
        sec.bind_revision(revision);
        sec
    };
    let initial = native_friend_sections(&state, &people, options);
    assert_eq!(initial[0].members, [neighbor, member]);
    let source = category(258, old, initial[0].members.clone());

    people[0].nickname = Some("Alpha".into());
    let renamed = native_friend_sections(&state, &people, options);
    assert_eq!(renamed[0].members, [member, neighbor]);
    people[0].state = PersonaState::Offline;
    let moved = native_friend_sections(&state, &people, options);
    assert_eq!(moved.len(), 2);
    assert_eq!(moved[0].members, [neighbor]);
    assert_eq!(moved[1].members, [member]);

    let groups = [Group { id: 258, name: "Same name".into(), members: vec![neighbor] },
                  Group { id: 2, name: "Same name".into(), members: vec![member] }];
    let mut collapse = Collapse::default();
    collapse.observe(Some(old), &groups);
    assert!(collapse.toggle(258));
    collapse.observe(Some(live), &groups);

    // Headless frames still own a renderer's texture lifetime across frames,
    // including the first-frame font atlas upload and drop-time delta check.
    let mut textures = std::collections::HashMap::<egui::TextureId, std::sync::Arc<egui::ColorImage>>::new();
    let mut frames = 0usize;
    let mut consume_frame = |mut out: egui::FullOutput| {
        let sets = std::mem::take(&mut out.textures_delta.set);
        let frees = std::mem::take(&mut out.textures_delta.free);
        let uploaded = sets.len();
        for (id, patches) in sets {
            for patch in patches {
                let egui::ImageData::Color(image) = patch.image;
                if let Some([x, y]) = patch.pos {
                    let target = std::sync::Arc::make_mut(textures.get_mut(&id).expect("patch before upload"));
                    let [w, h] = image.size;
                    assert!(w > 0 && x + w <= target.size[0] && y + h <= target.size[1]);
                    for (row, src) in image.pixels.chunks_exact(w).enumerate() {
                        let offset = (y + row) * target.size[0] + x;
                        target.pixels[offset..offset + w].copy_from_slice(src);
                    }
                } else {
                    textures.insert(id, image);
                }
            }
        }
        for primitive in ctx.tessellate(out.shapes, out.pixels_per_point) {
            if let egui::epaint::Primitive::Mesh(mesh) = primitive.primitive {
                assert!(textures.contains_key(&mesh.texture_id), "mesh used an unbound texture");
            }
        }
        for id in frees {
            assert!(textures.remove(&id).is_some(), "free before upload");
        }
        frames += 1;
        if frames == 1 {
            assert!(uploaded > 0 && textures.contains_key(&egui::TextureId::default()));
        } else {
            assert!(textures.contains_key(&egui::TextureId::default()));
        }
        assert!(out.textures_delta.is_empty());
        drop(out);
    };

    for (step, ordinary_member, source_present, collapsed, departed) in [
        (0, &renamed[..], true, false, false),
        (1, &moved[..], true, false, false),
        (2, &moved[..], true, true, false),
        (3, &moved[..], true, false, true),
        (4, &moved[..], false, false, true),
    ] {
        if departed {
            state.friends.remove(&member);
        }
        open_friend_category(&mut bp, &ctx, 1.0 + f64::from(step), &source, member);
        assert_eq!(bp.page(), Page::Friend(member));
        retire_friend_category_return_elsewhere(&bp, &ctx);
        bp.back(1.5 + f64::from(step));
        assert_eq!(bp.page(), Page::Tab(Tab::Friends));
        assert_eq!(bp.focus.current, Some(source.row_id(member)));

        let fallback = category(2, live, vec![member]); // same label is not a return address
        let mut sections = vec![fallback];
        if source_present {
            sections.push(category(258, live, vec![neighbor]));
        }
        let mut current_people = people.clone();
        if step == 0 {
            current_people[0].state = PersonaState::Online;
        }
        sections.extend(native_friend_sections(&state, &current_people, options));
        let roster = FriendRoster {
            stamp: 2, owner_login: (1, 2), revision: Some(live), category_prefs: Default::default(),
            sections, online: 1, total: if departed { 1 } else { 2 }, first: None,
        };
        let expected = if collapsed || departed && source_present {
            header_id(live, 258)
        } else if departed {
            neutral
        } else {
            ordinary_member.iter().find(|sec| sec.members.contains(&member)).unwrap().row_id(member)
        };
        let expanded = Collapse::default();
        let current_collapse = if collapsed { &collapse } else { &expanded };
        let mut restored = false;
        let out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            if ui.ctx().current_pass_index() != 0 {
                return;
            }
            assert!(restore_friend_category_return(&mut bp, ui, &state, &roster, current_collapse, 0));
            assert_eq!(bp.focus.current, Some(expected));
            assert!(bp.focus.moved);
            assert!(!restore_friend_category_return(&mut bp, ui, &state, &roster, current_collapse, 0));
            restored = true;
        });
        consume_frame(out);
        assert!(restored);
        // Next frame keeps the restored focus and never replays the one-shot return.
        let mut replayed = false;
        let next = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            if ui.ctx().current_pass_index() != 0 {
                return;
            }
            replayed = restore_friend_category_return(&mut bp, ui, &state, &roster, current_collapse, 0);
        });
        consume_frame(next);
        assert!(!replayed);
        assert_eq!(bp.focus.current, Some(expected));
    }
    assert_eq!(frames, 10);
}
