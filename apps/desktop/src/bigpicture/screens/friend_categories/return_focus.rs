//! Logical category return address. It stores no display name, ordinal or
//! rectangle; only the current roster may give the address a live geometry.
use super::{Partition, Revision, header_id, row_id, same_session, valid_revision};
use egui::{Id, Ui};
use std::sync::Arc;

use super::Collapse;
use super::super::{BigPicture, FriendRoster, FriendSectionOrder};

/// Use the nearest surviving header in the previously presented order. A
/// successor wins ties; names and new ordinals never stand in for old IDs.
fn nearest_live_header(
    prior: &[FriendSectionOrder], live: &[FriendSectionOrder], removed: usize,
) -> Option<Id> {
    let live_headers: std::collections::HashMap<_, _> = live.iter()
        .filter_map(|section| section.header_id().map(|id| (section.partition(), id)))
        .collect();
    let (before, selected_and_after) = prior.split_at(removed);
    let mut next = selected_and_after.iter().skip(1);
    let mut prev = before.iter().rev();
    for _ in 1..prior.len() {
        if let Some(id) = next.next().into_iter().chain(prev.next())
            .find_map(|section| live_headers.get(&section.partition()).copied())
        {
            return Some(id);
        }
    }
    None
}

pub(in super::super) fn repair_presented_projection(
    bp: &mut BigPicture, ui: &Ui, state: &client::State,
    roster: &Arc<FriendRoster>, custom: &Collapse, returned: bool,
) -> bool {
    repair_presented_projection_with(bp, ui, roster, custom, returned,
        |section, member| section.still_live(state, member))
}

fn repair_presented_projection_with(
    bp: &mut BigPicture, ui: &Ui, roster: &Arc<FriendRoster>, custom: &Collapse,
    returned: bool, member_live: impl Fn(&super::super::FriendSectionOrder, u64) -> bool,
) -> bool {
    // The order cache is rebuilt even behind a menu or OSK. It is not
    // evidence that the old category focus or contact has already retired.
    if !ui.is_enabled() || !super::super::super::handoff::focused(ui.ctx())
        || ui.ctx().will_discard() || ui.ctx().current_pass_index() != 0
    {
        return false;
    }
    let key = Id::unique(("bp-friends-presented-projection", bp.in_game(), ui.ctx().viewport_id()));
    let frame = ui.ctx().cumulative_frame_nr();
    let previous = ui.data_mut(|d| {
        let previous = d.get_temp::<(u64, Arc<FriendRoster>)>(key);
        d.insert_temp(key, (frame, roster.clone()));
        previous
    });
    let Some((frame, old)) = previous else { return false; };
    let same = old.owner_login == roster.owner_login && old.revision.zip(roster.revision)
        .is_some_and(|(a, b)| valid_revision(a) && valid_revision(b) && same_session(a, b));
    if returned {
        // The one-shot Back path has already tried the original member and
        // group. Improve only its neutral fallback, in the same session.
        // A live neighbor header is a focus location, not a member action.
        if !same { return false; }
        let neutral = Id::unique("bp-friends-tab-friends");
        let Some(opener) = super::admitted_row_at(ui, frame) else { return false; };
        let Some((index, member)) = old.sections.iter().enumerate().find_map(|(index, section)| {
            section.category.as_ref()?;
            let &row = section.row_by_focus.get(&opener)?;
            let &member = section.members.get(row)?;
            (member != 0 && section.row_id(member) == opener).then_some((index, member))
        }) else { return false; };
        let original = old.sections[index].partition();
        let source = roster.sections.iter().find(|section| section.partition() == original);
        let source_header = source.and_then(|section| section.header_id());
        // The parent already restored its exact source or unique ordinary
        // destination when possible. Only its neutral/original-header
        // fallback may be refined. Respect an explicitly collapsed source.
        if bp.focus.current != Some(neutral) && !source_header.is_some_and(|id| bp.focus.current == Some(id)) {
            return false;
        }
        if let Some(section) = source {
            if section.collapsed(&bp.friends_collapsed, custom)
                || section.members.contains(&member) {
                return false;
            }
        }
        // A membership change can hide this friend from both the original
        // category and the ordinary list. Follow only one *verified* live
        // custom destination for the original SteamID, never a similar
        // name, an ordinal, another account or an ambiguous duplicate.
        let mut moved = roster.sections.iter().filter(|section| {
            matches!(section.partition(), Partition::Category(_))
                && section.partition() != original
                && section.revision == roster.revision
                && section.members.iter().filter(|&&sid| sid == member).count() == 1
                && member_live(section, member)
                && section.row_by_focus.get(&section.row_id(member))
                    .is_some_and(|&row| section.members.get(row) == Some(&member))
        });
        let destination = moved.next().filter(|_| moved.next().is_none())
            .filter(|section| !section.collapsed(&bp.friends_collapsed, custom))
            .map(|section| section.row_id(member))
            .or_else(|| {
                // A deleted source with no unique live member target keeps
                // the established nearest prior header fallback.
                (source.is_none() && bp.focus.current == Some(neutral))
                    .then(|| nearest_live_header(&old.sections, &roster.sections, index)).flatten()
            });
        let Some(destination) = destination else { return false; };
        bp.focus.current = Some(destination);
        bp.focus.by_pointer = false;
        bp.focus.moved = true;
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        return true;
    }
    let selected = bp.focus.current.and_then(|key| {
        old.sections.iter().enumerate().find_map(|(index, section)| {
            if section.header_id() == Some(key) {
                Some((index, None))
            } else {
                section.row_by_focus.get(&key).and_then(|&i| section.members.get(i))
                    .map(|&sid| (index, Some(sid)))
            }
        })
    });
    let live_section = selected.and_then(|(index, _)| {
        let partition = old.sections[index].partition();
        roster.sections.iter().find(|section| section.partition() == partition)
    });
    let category_hidden = old.stamp != roster.stamp && selected.is_some_and(|(index, member)| {
        old.sections[index].category.is_some() && !live_section.is_some_and(|section| {
            if let Some(sid) = member {
                section.members.contains(&sid) && member_live(section, sid)
                    && !section.collapsed(&bp.friends_collapsed, custom)
            } else {
                section.header_id().is_some()
            }
        })
    });
    let projection_changed = (old.revision != roster.revision || old.category_prefs != roster.category_prefs
        || old.owner_login != roster.owner_login) && (old.revision.is_some() || roster.revision.is_some());
    if !(projection_changed || category_hidden) {
        return false;
    }
    if let Some((index, member)) = selected {
        let category = old.sections[index].category.is_some();
        bp.focus.current = same.then(|| {
            live_section.and_then(|section| {
                if let Some(sid) = member.filter(|sid| section.members.contains(sid)
                    && member_live(section, *sid)
                    && !section.collapsed(&bp.friends_collapsed, custom))
                {
                    return Some(section.row_id(sid));
                }
                section.header_id()
            }).or_else(|| {
                // If the section itself vanished, focus (never activate) a
                // current proven neighbor, not a reused rectangle or name.
                (category && live_section.is_none())
                    .then(|| nearest_live_header(&old.sections, &roster.sections, index)).flatten()
            })
        }).flatten().or_else(|| category.then(|| Id::unique("bp-friends-tab-friends")));
        bp.focus.by_pointer = false;
        bp.focus.moved = category;
    }
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    true
}


/// Custom sections precede the ordinary list. Even when the selected friend
/// has the same section and ordinal, preceding headers or expanded row
/// counts can change its painted position. Names and hidden member counts
/// do not participate. The new painted rectangle still decides the reveal.
fn preceding_category_placement(
    roster: &FriendRoster,
    custom: &Collapse,
    partition: Partition,
) -> Vec<(i32, Option<usize>)> {
    roster.sections.iter().take_while(|section| section.partition() != partition)
        .filter_map(|section| match section.partition() {
            Partition::Category(id) if section.revision == roster.revision => {
                let collapsed = custom.scope == roster.revision && custom.ids.contains(&id);
                Some((id, (!collapsed).then_some(section.members.len())))
            }
            _ => None,
        }).collect()
}

#[derive(Clone)]
struct PresentedCategoryRow {
    scope: Id,
    owner_login: (u64, u64),
    revision: Revision,
    stamp: u64,
    frame: u64,
    partition: Partition,
    member: u64,
    index: usize,
    preceding_placement: Vec<(i32, Option<usize>)>,
    rect: egui::Rect,
    clip: egui::Rect,
    scroll: (f32, f32),
    manual: bool,
}

impl PresentedCategoryRow {
    fn id(&self) -> Id { row_id(self.revision, self.partition, self.member) }
}

pub(in super::super) fn manual_reorder_scroll(ui:&Ui,stick:f32,other:bool) -> bool {
    stick!=0.0 || other || ui.input(|i| i.smooth_scroll_delta!=egui::Vec2::ZERO
        || i.pointer.primary_down() || i.pointer.primary_pressed() || i.pointer.primary_released()
        || i.raw.events.iter().any(|event|matches!(event,
            egui::Event::Touch{..}|egui::Event::MouseWheel{..})))
}

fn settled(scroll: (f32, f32)) -> bool {
    scroll.0.is_finite() && scroll.1.is_finite() && (scroll.0 - scroll.1).abs() < 0.5
}

fn positive_finite_rect(rect: egui::Rect) -> bool {
    rect.is_positive() && [rect.min.x,rect.min.y,rect.max.x,rect.max.y].into_iter().all(f32::is_finite)
}

/// The prior rectangle proves actual visibility, never action authority.
/// The actual new virtualized row supplies geometry; generic moved-follow
/// is unchanged and cannot add a margin to this minimal reveal.
pub(in super::super) struct ReorderFrame {
    key: Id,
    frame: u64,
    scope: Id,
    owner_login: (u64, u64),
    revision: Option<Revision>,
    stamp: u64,
    scroll: (f32, f32),
    presentable: bool,
    manual: bool,
    retired: bool,
    reveal: Option<PresentedCategoryRow>,
    observed: Option<PresentedCategoryRow>,
}

impl ReorderFrame {
    pub(in super::super) fn begin(
        bp: &mut BigPicture, ui: &Ui, state: &client::State, roster: &FriendRoster,
        custom: &Collapse, scope: Id, presentable: bool, manual: bool,
    ) -> Self {
        Self::begin_with(bp,ui,roster,custom,scope,presentable,manual,
            |section,member|section.still_live(state, member))
    }

    fn begin_with(
        bp: &mut BigPicture, ui: &Ui, roster: &FriendRoster, custom: &Collapse,
        scope: Id, presentable: bool, manual: bool,
        member_live: impl Fn(&super::super::FriendSectionOrder,u64) -> bool,
    ) -> Self {
        let frame = ui.ctx().cumulative_frame_nr();
        let key = Id::unique(("bp-friend-reorder-row",bp.in_game(),ui.ctx().viewport_id()));
        let presentable = presentable && ui.is_enabled() && super::super::super::handoff::focused(ui.ctx())
            && !ui.ctx().will_discard() && ui.ctx().current_pass_index()==0;
        let manual = manual || bp.focus.by_pointer || bp.focus.moved || bp.focus.last_dir.is_some();
        let sc = bp.scroller("page");
        let scroll=(sc.pos,sc.target);
        let revision=roster.revision.filter(|r|valid_revision(*r));
        let previous = if presentable { ui.data_mut(|d| {
            let old=d.get_temp::<PresentedCategoryRow>(key);
            d.remove::<PresentedCategoryRow>(key);
            old
        }) } else {None};
        let changed = previous.filter(|old| {
            old.frame.checked_add(1)==Some(frame) && old.scope==scope && old.owner_login==roster.owner_login
                && Some(old.revision)==revision && old.stamp!=roster.stamp
                && bp.focus.current==Some(old.id())
                && matches!(old.partition,Partition::Category(_))
        }).filter(|old| roster.sections.iter().any(|section|
            section.partition()==old.partition && section.revision==revision
                && !section.collapsed(&bp.friends_collapsed,custom)
                && member_live(section,old.member)
                && section.row_by_focus.get(&old.id()).is_some_and(|&index|
                    section.members.get(index)==Some(&old.member)
                        && (index!=old.index || preceding_category_placement(roster,custom,old.partition)!=old.preceding_placement))
                && section.members.iter().filter(|&&sid|sid==old.member).count()==1));
        let retired=changed.is_some();
        if retired {
            // Drain old A/contact before any changed category row registers.
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
        }
        let reveal=changed.filter(|old| !manual && !old.manual && settled(old.scroll) && settled(scroll)
            && (old.scroll.0-scroll.0).abs()<0.5
            && positive_finite_rect(old.rect) && positive_finite_rect(old.clip)
            && old.clip.contains_rect(old.rect));
        Self{key,frame,scope,owner_login:roster.owner_login,revision,stamp:roster.stamp,
            scroll,presentable,manual,retired,reveal,observed:None}
    }

    pub(in super::super) fn retired(&self) -> bool { self.retired }

    pub(in super::super) fn reveal_row(
        &mut self,bp:&mut BigPicture,ui:&Ui,id:Id,rect:egui::Rect,clip:egui::Rect,
    ) {
        if !self.reveal.as_ref().is_some_and(|old|old.id()==id) { return; }
        let Some(old)=self.reveal.take() else { return; };
        // Only vertical reveal can solve the actual paint geometry. Reject
        // resize/reflow, a still visible row, or an impossible full clip.
        if bp.focus.current!=Some(id) || bp.focus.moved || bp.focus.last_dir.is_some()
            || clip!=old.clip || !positive_finite_rect(rect) || !positive_finite_rect(clip)
            || (rect.width()-old.rect.width()).abs()>=0.5
            || (rect.height()-old.rect.height()).abs()>=0.5
            || (rect.left()-old.rect.left()).abs()>=0.5 || clip.contains_rect(rect)
            || rect.left()<clip.left() || rect.right()>clip.right() || rect.height()>clip.height() {
            return;
        }
        let sc=bp.scroller("page");
        if !settled((sc.pos,sc.target)) || (sc.pos-self.scroll.0).abs()>=0.5 { return; }
        let start=rect.top()-clip.top()+sc.pos;
        // Invert the paint transform with a few ulps of headroom. A row
        // snapped exactly to the edge can round outside it on the next paint.
        // Scroller limits this inset to half the actual spare height.
        let inset=(4. * f32::EPSILON * start.abs().max(clip.height())).min(0.01);
        sc.reveal(start,start+rect.height(),clip.height(),inset);
        // Do not set Focus::moved: ROOT would add its general margin/snap.
        ui.ctx().request_repaint();
    }

    pub(in super::super) fn observe_row(
        &mut self,bp:&BigPicture,roster:&FriendRoster,custom:&Collapse,
        section:&super::super::FriendSectionOrder,member:u64,index:usize,
        rect:egui::Rect,clip:egui::Rect,live:bool,
    ) {
        if !self.presentable || !live || !matches!(section.partition(),Partition::Category(_))
            || bp.focus.current!=Some(section.row_id(member)) || section.revision!=self.revision
            || section.members.get(index)!=Some(&member)
            || !positive_finite_rect(rect) || !positive_finite_rect(clip) {return;}
        let Some(revision)=self.revision else{return;};
        self.observed=Some(PresentedCategoryRow{scope:self.scope,owner_login:self.owner_login,revision,
            stamp:self.stamp,frame:self.frame,partition:section.partition(),member,index,
            preceding_placement:preceding_category_placement(roster,custom,section.partition()),rect,clip,
            scroll:self.scroll,manual:self.manual||bp.focus.by_pointer||bp.focus.moved});
    }

    pub(in super::super) fn finish(self,bp:&BigPicture,ui:&Ui) {
        if !self.presentable {return;}
        if let Some(row)=self.observed.filter(|row|bp.focus.current==Some(row.id())
            && bp.page()==super::super::Page::Tab(super::super::Tab::Friends)) {
            ui.data_mut(|d|d.insert_temp(self.key,row));
        }
    }
}

#[cfg(test)]
#[test]
fn w53_friend_category_reorder_live_rect_once_and_manual_scroll_wins() {
    use super::super::{native_friend_category_sort, NativeFriendOrder, Page, Tab};
    use crate::bigpicture::focus::Place;
    use egui::{pos2,vec2,Rect,RawInput,Event,PointerButton,Modifiers};
    use model::{Persona,PersonaState,Relationship};

    let revision=(1,2,3,10);
    let member=17;
    let other:Vec<u64>=(30..40).collect();
    let all:Vec<u64>=std::iter::once(member).chain(other.iter().copied()).collect();
    let mut state=client::State::default();
    for &sid in &all {state.friends.insert(sid,Relationship::Friend);}
    let people:Vec<_>=all.iter().map(|&sid|Persona{steam_id:sid,
        name:if sid==member {"Alpha".into()}else{format!("Middle {sid}")},
        state:PersonaState::Online,..Default::default()}).collect();
    let options=NativeFriendOrder{sort_status:true,ignore_away_sort:false,group_by_game:false,nickname_parens:false};
    let build=|stamp,revision,people:&[Persona],len:usize| {
        let by_id:std::collections::BTreeMap<_,_>=people.iter().map(|p|(p.steam_id,p)).collect();
        let mut members=all[..len].to_vec();
        native_friend_category_sort(&mut members,&by_id,options);
        let mut section=FriendSectionOrder::from_members(None,members,Vec::new(),Vec::new());
        section.category=Some((258,"Fixture".into()));
        section.bind_revision(revision);
        FriendRoster{stamp,owner_login:(revision.0,revision.1),revision:Some(revision),
            category_prefs:Default::default(),sections:vec![section],online:len,total:len,first:None}
    };
    let mut renamed=people.clone();
    renamed[0].nickname=Some("Zulu".into());
    let mut offline=people.clone();
    offline[0].state=PersonaState::Offline;

    let ctx=egui::Context::default();
    ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
    let mut textures=crate::test_textures::FrameTextures::default();
    let screen=Rect::from_min_size(pos2(0.,0.),vec2(680.,300.));
    let mut now=1.0;
    // Same real category sort, window geometry, Focus and InputGate. The
    // receipt constructor is actor-private; synthetic member admissibility
    // is injected only into begin_with, never a forged client receipt.
    for (case,after_people,len,manual_stick,old_touch,foreign,live,prior_offscreen,expected_reorder,expected_reveal) in [
        (0,&renamed,all.len(),0.,false,false,true,false,true,true),
        (1,&offline,all.len(),0.,false,false,true,false,true,true),
        (2,&renamed,2,0.,false,false,true,false,true,false),
        (3,&renamed,all.len(),45.,false,false,true,false,true,false),
        (4,&renamed,all.len(),0.,true,false,true,false,true,false),
        (5,&people,all.len(),0.,false,false,true,false,false,false),
        (6,&renamed,all.len(),0.,false,true,true,false,false,false),
        (7,&renamed,all.len(),0.,false,false,false,false,false,false),
        (8,&renamed,all.len(),0.,false,false,true,true,true,false),
    ] {
        for scale in [1.0_f32,1.42,1.5] {
            let old=build(10,revision,&people,len);
            let live_revision=if foreign{(1,2,4,10)}else{revision};
            let next=build(11,live_revision,after_people,len);
            assert_eq!(old.sections[0].members[0],member);
            if case!=5 {assert_eq!(next.sections[0].members.last(),Some(&member));}
            let source=old.sections[0].row_id(member);
            let destination=next.sections[0].row_id(member);
            let mut bp=BigPicture::game_drawer(); bp.switch_tab(Tab::Friends,0.1,true);
            bp.focus.current=Some(source);
            if prior_offscreen {let sc=bp.scroller("page");sc.pos=200.;sc.target=200.;}
            let scope=Id::new(("reorder-fixture",case,scale.to_bits(),revision));
            let new_scope=if foreign{Id::new(("reorder-fixture",case,scale.to_bits(),live_revision))}else{scope};
            let row_h=super::super::super::steam_skin_views::native_friend_row_height(scale,false);
            let pitch=row_h+2.*scale;
            let collapse=Collapse::default();
            let mut draw=|bp:&mut BigPicture,roster:&FriendRoster,scope:Id,stick:f32,confirm:bool,
                live:bool,events:Vec<Event>| {
                now+=0.1;
                let mut result=None;
                let mut out=ctx.run_ui(RawInput{screen_rect:Some(screen),time:Some(now),focused:true,events,..Default::default()},|ui| {
                    bp.focus.begin(ui,None,confirm);
                    let clip=screen.intersect(ui.clip_rect());
                    let manual=manual_reorder_scroll(ui,stick,false);
                    let mut recovery=ReorderFrame::begin_with(bp,ui,roster,&collapse,scope,true,manual,
                        |_,sid|live&&state.friends.get(&sid)==Some(&Relationship::Friend));
                    let retired=recovery.retired();
                    let mut gate=super::InputGate::begin(ui,scope,true,!retired);
                    let pos=bp.scroller("page").pos;
                    let section=&roster.sections[0];
                    let start=clip.top()+8.-pos;
                    let idx=bp.focus.current.and_then(|id|section.row_by_focus.get(&id).copied());
                    let mut permitted=None;
                    for k in section.window(start,row_h,pitch,30.*scale,clip,true,idx) {
                        let sid=section.members[k];
                        let rect=Rect::from_min_size(pos2(clip.left()+10.,section.row_y(k,start,pitch,30.*scale)),vec2(220.,row_h));
                        let id=section.row_id(sid);
                        recovery.reveal_row(bp,ui,id,rect,clip);
                        let hit=bp.focus.item(ui,id,rect,clip,Place::Page);
                        if gate.allow(id,rect,clip,&hit){permitted=Some(id);}
                        if hit.focused {recovery.observe_row(bp,roster,&collapse,section,sid,k,rect,clip,live);}
                    }
                    gate.finish(ui);
                    recovery.finish(bp,ui);
                    bp.focus.end(&[],Id::NULL);
                    let expected_index=section.members.iter().position(|&sid|sid==member).unwrap();
                    let expected_y=section.row_y(expected_index,start,pitch,30.*scale);
                    let target=bp.scroller("page").target;
                    result=Some((retired,permitted,target,expected_y+row_h-clip.bottom()+pos,clip));
                });
                textures.finish(&mut out);
                result.unwrap()
            };
            // Warm the actual focus/drawer gate before the silent snapshot.
            for _ in 0..3 {let _=draw(&mut bp,&old,scope,0.,false,true,vec![]);}
            let old_clip=screen;
            if old_touch {
                let p=pos2(old_clip.left()+80.,old_clip.top()+8.+row_h/2.);
                let _=draw(&mut bp,&old,scope,0.,false,true,vec![Event::PointerMoved(p),
                    Event::PointerButton{pos:p,button:PointerButton::Primary,pressed:true,modifiers:Modifiers::NONE}]);
            }
            let before=bp.scroller("page").target;
            let events=if old_touch {
                let p=pos2(old_clip.left()+80.,old_clip.top()+8.+row_h/2.);
                vec![Event::PointerButton{pos:p,button:PointerButton::Primary,pressed:false,modifiers:Modifiers::NONE}]
            }else{vec![]};
            // No A in the primary case; additionally test an old A during a
            // status reorder, and old release aimed at the now-replaced visible row.
            let (retired,action,target,needed,_)=draw(&mut bp,&next,new_scope,manual_stick,case==1,live,events);
            assert_eq!(retired,expected_reorder,"case={case} scale={scale}");
            assert!(action.is_none(),"old input must never dispatch");
            if expected_reveal {
                assert_eq!(bp.focus.current,Some(destination));
                assert!((target-needed).abs()<0.5 && target>before,"minimum model target {target} vs {needed}");
                assert!(!bp.focus.moved,"no generic second margin");
                // Emulate the ROOT reaching its target before fresh readback.
                bp.scroller("page").pos=target;
                let (again,old_action,second,_,_)=draw(&mut bp,&next,new_scope,0.,true,live,vec![]);
                assert!(!again&&old_action.is_none());
                assert!((second-target).abs()<0.5);
                let _=draw(&mut bp,&next,new_scope,0.,false,live,vec![]);
                let (_,accepted,_,_,_)=draw(&mut bp,&next,new_scope,0.,true,live,vec![]);
                assert_eq!(accepted,Some(destination),"fresh complete row only");
            } else {assert_eq!(target,before,"manual/visible/unchanged/foreign must not steal scroll");}
            assert_eq!(bp.page(),Page::Tab(Tab::Friends));
        }
    }
}

#[cfg(test)]
#[test]
fn m35g_friend_preceding_collapsed_visibility_reveals_same_index_once() {
    use super::{Group, Member, project, InputGate};
    use super::super::{FriendSectionOrder, Page, Tab};
    use crate::{app::FriendCategoryPrefs, bigpicture::focus::Place};
    use egui::{pos2, vec2, Rect, RawInput, Event, PointerButton, Modifiers};
    let revision=(1,2,3,10);
    let target=23;
    let groups=[Group{id:2,name:"Same".into(),members:vec![11,13]},
        Group{id:514,name:"Same".into(),members:vec![12]},
        Group{id:258,name:"Same".into(),members:(17..35).collect()}];
    let prefs=FriendCategoryPrefs{hide_offline_in_categories:true,hide_categorized_in_main:true};
    let build=|stamp,revision,a:bool,c:bool,extra:bool| {
        let members:Vec<_>=std::iter::once(Member{sid:11,offline:Some(!a),game_block:false})
            .chain(std::iter::once(Member{sid:12,offline:Some(!c),game_block:false}))
            .chain(std::iter::once(Member{sid:13,offline:Some(!extra),game_block:false}))
            .chain((17..35).map(|sid|Member{sid,offline:Some(false),game_block:false})).collect();
        let projection=project(Some(revision),&groups,&members,prefs,true,false);
        let sections=projection.groups.into_iter().map(|group| {
            let mut s=FriendSectionOrder::from_members(None,group.members,Vec::new(),Vec::new());
            s.category=Some((group.id,group.name));s.bind_revision(revision);s
        }).collect();
        FriendRoster{stamp,owner_login:(revision.0,revision.1),revision:Some(revision),category_prefs:prefs,
            sections,online:18+usize::from(a)+usize::from(c)+usize::from(extra),total:21,first:None}
    };
    let screen=Rect::from_min_size(pos2(0.,0.),vec2(680.,300.));
    let ctx=egui::Context::default();ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
    let mut textures=crate::test_textures::FrameTextures::default();let mut now=1.0;
    // Case 0 shows a previously absent header; 1 hides one; 2 still fully
    // visible; 3 changes which same-name header occupies identical space;
    // 4 manual; 5 old pointer; 6 scope revision; 7 occluded; 8 changed clip;
    // 9 unchanged projection; 10 prior row was not fully visible.
    // 11/12 grow/shrink an expanded previous section without changing the
    // selected row's ordinal, 13 changes only a collapsed member count, and
    // 14/15 verify manual scroll and old release during expanded growth.
    for case in 0..16 {
        for scale in [1.0_f32,1.42,1.5] {
            let expanded = matches!(case, 11 | 12 | 14 | 15);
            let mut collapse=Collapse::default();collapse.observe(Some(revision),&groups);
            if !expanded {assert!(collapse.toggle(2));}
            assert!(collapse.toggle(514));
            let old=build(10,revision,case==1||case==3||case>=11,false,case==12);
            let live_revision=if case==6{(1,3,4,10)}else{revision};
            let next=build(11,live_revision,!(case==1||case==3||case==9),case==3,
                matches!(case, 11 | 13 | 14 | 15));
            let selected=old.sections.last().unwrap().row_id(target);
            let destination=next.sections.last().unwrap().row_id(target);
            let idx=*old.sections.last().unwrap().row_by_focus.get(&selected).unwrap();
            assert_eq!(next.sections.last().unwrap().members[idx],target);
            assert_eq!(idx,6);
            let row_h=super::super::super::steam_skin_views::native_friend_row_height(scale,false);
            let pitch=row_h+2.*scale;
            let header_h=(44.*scale).max(super::super::super::paint::MIN_HIT_TARGET_PX);
            let prefix_extent: f32 = old.sections[..old.sections.len()-1].iter().map(|section|
                header_h+4.*scale+if section.collapsed(&Default::default(),&collapse) {
                    6.*scale
                } else {
                    section.members.len() as f32*pitch+12.*scale
                }).sum();
            let unscrolled=8.+header_h+4.*scale+idx as f32*pitch+prefix_extent;
            let desired_top=if case==1||case==12{2.}else if case==2||case==3{80.}
                else if case==10{screen.bottom()-row_h/2.}else{screen.bottom()-row_h-2.};
            let before=unscrolled-desired_top;
            assert!(before>0.);
            let mut bp=BigPicture::game_drawer();bp.switch_tab(Tab::Friends,0.1,true);
            bp.focus.current=Some(selected);bp.scroller("page").pos=before;bp.scroller("page").target=before;
            let scope=Id::new(("preceding-visibility",case,scale.to_bits(),revision));
            let live_scope=if case==6{Id::new(("preceding-visibility",case,scale.to_bits(),live_revision))}else{scope};
            let mut draw=|bp:&mut BigPicture,roster:&FriendRoster,scope:Id,presentable:bool,
                stick:f32,confirm:bool,clip_change:bool,events:Vec<Event>| {
                now+=0.1;let mut result=None;
                let mut out=ctx.run_ui(RawInput{screen_rect:Some(screen),time:Some(now),focused:true,events,..Default::default()},|ui| {
                    bp.focus.begin(ui,None,confirm);
                    let clip=screen.intersect(ui.clip_rect());let clip=if clip_change{clip.shrink(4.)}else{clip};
                    let manual=manual_reorder_scroll(ui,stick,false);
                    let mut recovery=ReorderFrame::begin_with(bp,ui,roster,&collapse,scope,presentable,manual,|_,_|true);
                    let retired=recovery.retired();
                    let mut gate=InputGate::begin(ui,scope,presentable,!retired);
                    let pos=bp.scroller("page").pos;let mut sy=clip.top()+8.-pos;
                    let mut permitted=None;let mut needed=pos;let mut fully_visible=false;
                    for section in &roster.sections {
                        let header=Rect::from_min_size(pos2(clip.left()+10.,sy),vec2(220.,header_h));
                        if let Some(id)=section.header_id(){
                            let hit=bp.focus.item(ui,id,header,clip,Place::Page);
                            if gate.allow(id,header,clip,&hit){permitted=Some(id);}
                            sy+=header_h+4.*scale;
                        }
                        if section.collapsed(&bp.friends_collapsed,&collapse){sy+=6.*scale;continue;}
                        let focus_idx=bp.focus.current.and_then(|id|section.row_by_focus.get(&id).copied());
                        for k in section.window(sy,row_h,pitch,30.*scale,clip,true,focus_idx){
                            let sid=section.members[k];let id=section.row_id(sid);
                            let rect=Rect::from_min_size(pos2(clip.left()+10.,section.row_y(k,sy,pitch,30.*scale)),vec2(220.,row_h));
                            recovery.reveal_row(bp,ui,id,rect,clip);
                            let hit=bp.focus.item(ui,id,rect,clip,Place::Page);
                            if gate.allow(id,rect,clip,&hit){permitted=Some(id);}
                            if hit.focused {recovery.observe_row(bp,roster,&collapse,section,sid,k,rect,clip,true);}
                            if sid==target {
                                fully_visible=clip.contains_rect(rect);
                                needed=if rect.top()<clip.top(){rect.top()-clip.top()+pos}
                                    else if rect.bottom()>clip.bottom(){rect.bottom()-clip.bottom()+pos}else{pos};
                            }
                        }
                        sy+=section.members.len() as f32*pitch+12.*scale;
                    }
                    gate.finish(ui);recovery.finish(bp,ui);bp.focus.end(&[],Id::NULL);
                    result=Some((retired,permitted,bp.scroller("page").target,needed,fully_visible));
                });
                textures.finish(&mut out);result.unwrap()
            };
            for _ in 0..3{let _=draw(&mut bp,&old,scope,true,0.,false,false,vec![]);}
            let point=pos2(90.,desired_top+row_h/2.);
            if matches!(case, 5 | 15){let _=draw(&mut bp,&old,scope,true,0.,false,false,vec![Event::PointerMoved(point),
                Event::PointerButton{pos:point,button:PointerButton::Primary,pressed:true,modifiers:Modifiers::NONE}]);}
            let events=if matches!(case, 5 | 15){vec![Event::PointerButton{pos:point,button:PointerButton::Primary,pressed:false,modifiers:Modifiers::NONE}]}else{vec![]};
            let (retired,action,scroll,needed,visible)=draw(&mut bp,&next,live_scope,case!=7,
                if matches!(case, 4 | 14){45.}else{0.},!matches!(case, 9 | 13),case==8,events);
            assert_eq!(retired,!matches!(case, 6 | 7 | 9 | 13),"case={case} scale={scale}");
            assert!(action.is_none(),"old A/release never opens");
            if matches!(case, 0 | 1 | 11 | 12) {
                assert!(!visible);assert!((scroll-needed).abs()<0.5);
                assert!((scroll-before).abs()>0.5);
                assert_eq!(bp.focus.current,Some(destination));assert!(!bp.focus.moved);
                bp.scroller("page").pos=scroll;
                let (again,old_action,second,_,shown)=draw(&mut bp,&next,live_scope,true,0.,true,false,vec![]);
                assert!(!again&&old_action.is_none()&&shown,
                    "case={case} scale={scale} shown={shown} again={again} action={old_action:?} scroll={scroll} needed={needed}");
                assert!((second-scroll).abs()<0.5);
                let _=draw(&mut bp,&next,live_scope,true,0.,false,false,vec![]);
                let (_,fresh,_,_,_)=draw(&mut bp,&next,live_scope,true,0.,true,false,vec![]);
                assert_eq!(fresh,Some(destination));
            } else {assert!((scroll-before).abs()<0.5,"no scroll steal case={case} scale={scale}");}
            assert_eq!(bp.page(),Page::Tab(Tab::Friends));
        }
    }
}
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

    // Headless frames share the common test texture store across frames,
    // covering first-frame font atlas upload, mesh bindings, and drop cleanup.
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut frames = 0usize;
    let mut consume_frame = |mut out: egui::FullOutput| {
        let uploaded = out.textures_delta.set.len();
        textures.with_frame(&mut out, |frame, output| {
            assert!(frame.image(egui::TextureId::default()).is_some());
            for primitive in ctx.tessellate(output.shapes.clone(), output.pixels_per_point) {
                if let egui::epaint::Primitive::Mesh(mesh) = primitive.primitive {
                    assert!(frame.image(mesh.texture_id).is_some(), "mesh used an unbound texture");
                }
            }
        });
        frames += 1;
        if frames == 1 {
            assert!(uploaded > 0);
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

#[cfg(test)]
#[test]
fn m28z_friend_projection_keeps_the_live_neighbor_after_a_covered_delete() {
    use super::super::{Page, Tab};
    use crate::bigpicture::focus::Place;
    let frame = egui::RawInput { focused: true, ..Default::default() };
    let ctx = egui::Context::default();
    let mut bp = BigPicture::game_drawer();
    bp.switch_tab(Tab::Friends, 0.1, true);
    let state = client::State::default(); // no authenticated data or RPC
    let prefs = Default::default();
    let collapse = Collapse::default();
    let build = |revision: Revision, ids: &[i32]| {
        let sections = ids.iter().map(|&id| {
            let mut section = FriendSectionOrder::from_members(None, vec![17], Vec::new(), Vec::new());
            section.category = Some((id, "Same display name".into()));
            section.bind_revision(revision);
            section
        }).collect();
        Arc::new(FriendRoster { stamp: revision.3, owner_login: (revision.0, revision.1),
            revision: Some(revision), category_prefs: prefs, sections, online: 1, total: 1, first: None })
    };
    let initial = (1, 2, 0, 10);
    let renamed = (1, 2, 0, 11);
    let deleted = (1, 2, 0, 12);
    let filtered = (1, 2, 0, 13);
    let foreign = (1, 2, 1, 14);
    let old = build(initial, &[2, 258, 514, 770]);
    let mut now = build(renamed, &[2, 258, 514, 770]);
    Arc::get_mut(&mut now).unwrap().sections[1].category.as_mut().unwrap().1 = "Renamed".into();
    let updated = build(deleted, &[770, 2, 1026, 514]);
    let filtered = build(filtered, &[2, 770]);
    let reconnected = build(foreign, &[2, 770]);
    bp.focus.current = Some(header_id(initial, 258));

    for (roster, enabled, expected, retired) in [
        (&old, true, header_id(initial, 258), false),
        (&now, true, header_id(renamed, 258), true),
        (&updated, false, header_id(renamed, 258), false),
        (&updated, true, header_id(deleted, 514), true),
        (&updated, true, header_id(deleted, 514), false),
        (&filtered, true, header_id((1, 2, 0, 13), 2), true),
        (&reconnected, true, Id::unique("bp-friends-tab-friends"), true),
    ] {
        let mut ran = false;
        let mut out = ctx.run_ui(frame.clone(), |ui| {
            if ui.ctx().current_pass_index() != 0 { return; }
            ui.add_enabled_ui(enabled, |ui| {
                bp.focus.begin(ui, None, true);
                assert_eq!(bp.page(), Page::Tab(Tab::Friends));
                assert_eq!(repair_presented_projection(&mut bp, ui, &state, roster, &collapse, false), retired);
                assert_eq!(bp.focus.current, Some(expected));
                if retired {
                    assert!(bp.focus.moved);
                    assert!(!bp.focus.take_press(), "old A must not fire on the recovered header");
                }
                if enabled {
                    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(200.0, 40.0));
                    let hit = bp.focus.item(ui, expected, rect, rect, Place::Page);
                    if retired {
                        assert!(!hit.activated);
                    }
                    bp.focus.end(&[expected], Id::NULL);
                }
                ran = true;
            });
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(ran);
    }
}

#[cfg(test)]
#[test]
fn m46n_deleted_group_back_uses_live_prior_neighbor_without_replaying_input() {
    use super::super::{
        Page, Tab, open_friend_category, restore_friend_category_return,
        retire_friend_category_return_elsewhere,
    };
    use crate::bigpicture::focus::Place;
    use egui::{RawInput, Rect, pos2, vec2};
    use model::Relationship;

    let old_rev = (7, 8, 9, 10);
    let new_rev = (7, 8, 9, 11);
    let foreign_rev = (7, 8, 10, 11);
    let member = 17;
    let neutral = Id::unique("bp-friends-tab-friends");
    let viewport = Rect::from_min_size(pos2(0., 0.), vec2(640., 420.));
    let row = Rect::from_min_size(pos2(20., 100.), vec2(320., 50.));
    let make = |rev: Revision, ids: &[i32], ordinary_member: bool| {
        let mut sections: Vec<_> = ids.iter().map(|&id| {
            let mut sec = FriendSectionOrder::from_members(None, vec![member], vec![], vec![]);
            sec.category = Some((id, "Duplicate display name".into()));
            sec.bind_revision(rev);
            sec
        }).collect();
        if ordinary_member {
            sections.push(FriendSectionOrder::from_members(None, vec![member], vec![], vec![]));
        }
        Arc::new(FriendRoster {
            stamp: rev.3, owner_login: (rev.0, rev.1), revision: Some(rev),
            category_prefs: Default::default(), sections,
            online: 1, total: usize::from(!ids.is_empty() || ordinary_member), first: None,
        })
    };
    let old = make(old_rev, &[2, 258, 514, 770], false);
    let source = &old.sections[1];
    let opener = source.row_id(member);
    let current = make(new_rev, &[770, 2, 1026, 514], false);
    let previous = make(new_rev, &[1026, 2], false);
    let missing = make(new_rev, &[1026], false);
    let foreign = make(foreign_rev, &[2, 514], false);
    let same_header = make(new_rev, &[770, 258, 514], false);
    let same_friend = make(new_rev, &[2, 514], true);
    let ordinary = same_friend.sections.last().unwrap().row_id(member);
    for (name, live, witness, stays_friend, expected) in [
        ("successor wins despite reorder", &current, true, false, header_id(new_rev, 514)),
        ("left only", &previous, true, false, header_id(new_rev, 2)),
        ("new names are not witnesses", &missing, true, false, neutral),
        ("different connection", &foreign, true, false, neutral),
        ("unproved opener", &current, false, false, neutral),
        ("original collapsed header", &same_header, true, false, header_id(new_rev, 258)),
        ("same person moved to ordinary", &same_friend, true, true, ordinary),
    ] {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::game_drawer();
        bp.switch_tab(Tab::Friends, 0.1, true);
        let mut state = client::State::default();
        state.friends.insert(member, Relationship::Friend);
        let mut collapsed = Collapse::default();
        if name == "original collapsed header" {
            collapsed.ids.insert(258);
        }
        bp.focus.current = Some(opener);
        let scope = Id::new("old-friend-view");
        let mut frame = |time: f64, f: &mut dyn FnMut(&mut Ui)| {
            let mut out = ctx.run_ui(RawInput {
                time: Some(time), screen_rect: Some(viewport), focused: true, ..Default::default()
            }, |ui| f(ui));
            textures.finish(&mut out);
        };
        for press in [false, true] {
            frame(if press { 0.8 } else { 0.6 }, &mut |ui| {
                bp.focus.begin(ui, None, press && witness);
                assert!(!repair_presented_projection(&mut bp, ui, &state, &old, &collapsed, false));
                let mut gate = super::InputGate::begin(ui, scope, true, true);
                let hit = bp.focus.item(ui, opener, row, viewport, Place::Page);
                assert_eq!(gate.allow(opener, row, viewport, &hit), press && witness);
                if press {
                    open_friend_category(&mut bp, ui.ctx(), 0.8, source, member);
                }
                gate.finish(ui);
                bp.focus.end(&[opener], Id::NULL);
            });
        }
        assert_eq!(bp.page(), Page::Friend(member), "{name}");
        retire_friend_category_return_elsewhere(&bp, &ctx);
        bp.back(1.0);
        assert_eq!(bp.focus.current, Some(opener), "{name}");
        if !stays_friend {
            state.friends.remove(&member);
        }
        frame(1.2, &mut |ui| {
            bp.focus.begin(ui, None, true);
            let returned = restore_friend_category_return(&mut bp, ui, &state, live, &collapsed, 0);
            assert!(returned, "{name}");
            let repaired = repair_presented_projection(&mut bp, ui, &state, live, &collapsed, returned);
            assert_eq!(bp.focus.current, Some(expected), "{name}");
            assert_eq!(repaired, expected != neutral
                && expected != ordinary && expected != header_id(new_rev, 258), "{name}");
            assert!(bp.focus.moved && !bp.focus.by_pointer);
            assert!(!bp.focus.take_press(), "old A must remain retired: {name}");
            assert!(!restore_friend_category_return(&mut bp, ui, &state, live, &collapsed, 0));
        });
    }
}

#[cfg(test)]
#[test]
fn m53p_category_back_follows_only_unique_live_moved_member_not_same_name() {
    use super::super::{Page, Tab, open_friend_category, restore_friend_category_return,
        retire_friend_category_return_elsewhere};
    use crate::bigpicture::focus::Place;
    use egui::{RawInput, Rect, pos2, vec2};
    use model::Relationship;
    let (old_rev, new_rev, foreign_rev) = ((7,8,9,10), (7,8,9,11), (7,8,10,11));
    let (member, other) = (17u64, 29u64);
    let neutral = Id::unique("bp-friends-tab-friends");
    let clip = Rect::from_min_size(pos2(0.,0.),vec2(620.,320.));
    let opener_rect = Rect::from_min_size(pos2(15.,80.),vec2(400.,44.));
    let make = |rev: Revision, groups: &[(i32,Vec<u64>)], ordinary: bool| {
        let mut sections: Vec<_> = groups.iter().map(|(id,members)| {
            let mut sec = super::super::FriendSectionOrder::from_members(
                None,members.clone(),Vec::new(),Vec::new());
            sec.category = Some((*id,"Same displayed name".into()));
            sec.bind_revision(rev);
            sec
        }).collect();
        if ordinary {
            sections.push(super::super::FriendSectionOrder::from_members(
                None,vec![member],Vec::new(),Vec::new()));
        }
        Arc::new(FriendRoster {stamp:rev.3,owner_login:(rev.0,rev.1),
            revision:Some(rev),category_prefs:Default::default(),sections,online:2,total:2,first:None})
    };
    let fillers: Vec<u64> = (100..120).chain([member]).collect();
    let old = make(old_rev,&[(2,vec![other]),(258,vec![member,other]),(514,vec![other])],false);
    let origin = &old.sections[1];
    let opener = origin.row_id(member);
    // Explicitly current, synthetic membership truth is injected into the
    // same narrow proof hook as ReorderFrame; no wire/actor receipt is forged.
    for (case, groups, rev, ordinary, collapsed, proof, expected) in [
        ("moved with source",vec![(514,vec![other]),(258,vec![other]),(2,fillers.clone())],new_rev,false,None,true,
            row_id(new_rev,Partition::Category(2),member)),
        ("source deleted",vec![(514,vec![other]),(2,fillers.clone())],new_rev,false,None,true,
            row_id(new_rev,Partition::Category(2),member)),
        ("ambiguous member",vec![(514,vec![member]),(258,vec![other]),(2,fillers.clone())],new_rev,false,None,true,
            header_id(new_rev,258)),
        ("unproved membership",vec![(514,vec![other]),(258,vec![other]),(2,fillers.clone())],new_rev,false,None,false,
            header_id(new_rev,258)),
        ("same-name different friend",vec![(514,vec![other]),(2,vec![other])],new_rev,false,None,true,
            header_id(new_rev,514)),
        ("collapsed source",vec![(514,vec![other]),(258,vec![other]),(2,fillers.clone())],new_rev,false,Some(258),true,
            header_id(new_rev,258)),
        ("collapsed destination",vec![(514,vec![other]),(258,vec![other]),(2,fillers.clone())],new_rev,false,Some(2),true,
            header_id(new_rev,258)),
        ("ordinary exact priority",vec![(514,vec![other]),(2,fillers.clone())],new_rev,true,None,true,
            Id::unique(("bp-friend",member))),
        ("different connection",vec![(514,vec![other]),(2,fillers.clone())],foreign_rev,false,None,true,neutral),
    ] {
        let ctx=egui::Context::default();
        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        let mut textures=crate::test_textures::FrameTextures::default();
        let mut state=client::State::default();
        state.friends.extend([(member,Relationship::Friend),(other,Relationship::Friend)]);
        let next=make(rev,&groups,ordinary);
        let mut custom=Collapse::default(); custom.scope=Some(rev);
        if let Some(group)=collapsed {custom.ids.insert(group);}
        let mut bp=BigPicture::game_drawer(); bp.switch_tab(Tab::Friends,0.1,true);
        bp.focus.current=Some(opener);
        let scope=Id::unique(("m53p-fixture",case,old_rev));
        for (tick, press) in [(1.,false),(2.,true)] {
            let mut out=ctx.run_ui(RawInput{screen_rect:Some(clip),focused:true,time:Some(tick),..Default::default()},|ui|{
                bp.focus.begin(ui,None,press);
                assert!(!repair_presented_projection_with(&mut bp,ui,&old,&Collapse::default(),false,|_,_|true));
                let mut gate=super::InputGate::begin(ui,scope,true,true);
                let hit=bp.focus.item(ui,opener,opener_rect,clip,Place::Page);
                let admitted=gate.allow(opener,opener_rect,clip,&hit);
                assert_eq!(admitted,press, "{case}");
                if admitted {open_friend_category(&mut bp,ui.ctx(),tick,origin,member);}
                gate.finish(ui);
                bp.focus.end(&[opener],Id::NULL);
            });
            textures.finish(&mut out);
        }
        assert_eq!(bp.page(),Page::Friend(member),"{case}");
        retire_friend_category_return_elsewhere(&bp,&ctx);
        bp.back(2.5);
        assert_eq!(bp.page(),Page::Tab(Tab::Friends),"{case}");
        let mut out=ctx.run_ui(RawInput{screen_rect:Some(clip),focused:true,time:Some(3.),..Default::default()},|ui|{
            bp.focus.begin(ui,None,true);
            let returned=restore_friend_category_return(&mut bp,ui,&state,&next,&custom,0);
            assert!(returned,"{case}");
            repair_presented_projection_with(&mut bp,ui,&next,&custom,returned,
                |section,sid| proof&&sid==member&&section.revision==Some(rev)
                    &&section.members.contains(&sid));
            assert_eq!(bp.focus.current,Some(expected),"{case}");
            assert!(bp.focus.moved&&!bp.focus.by_pointer);
            assert!(!bp.focus.take_press(),"stale confirm on {case}");
            // Use the actual virtualized row query. A far-away target must
            // remain registered while the old scroll pose is still present.
            if let Some(section)=next.sections.iter().find(|s|s.row_by_focus.contains_key(&expected)) {
                let index=section.row_by_focus[&expected];
                let windows=section.window(clip.top()+30.,44.,48.,25.,clip,true,Some(index));
                assert!(windows.contains(&index));
                let rect=Rect::from_min_size(pos2(15.,section.row_y(index,clip.top()+30.,48.,25.)),vec2(400.,44.));
                let hit=bp.focus.item(ui,expected,rect,clip,Place::Page);
                assert!(hit.focused&&!hit.activated);
                // The actual Focus uses this live rectangle, not the old
                // group's slot. The scroll reveal stays bounded by content.
                if !clip.contains_rect(rect) {
                    let sc=bp.scroller("page");
                    sc.reveal(rect.top()-clip.top(),rect.bottom()-clip.top(),clip.height(),0.);
                    assert!(sc.target>0. && sc.target <= rect.bottom()-clip.top());
                }
            } else {
                let hit=bp.focus.item(ui,expected,opener_rect,clip,Place::Page);
                assert!(hit.focused&&!hit.activated);
            }
            assert!(!restore_friend_category_return(&mut bp,ui,&state,&next,&custom,0));
        });
        textures.finish(&mut out);
        assert_eq!(bp.page(),Page::Tab(Tab::Friends));
    }
}
