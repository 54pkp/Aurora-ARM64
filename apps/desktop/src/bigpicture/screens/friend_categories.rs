//! Read-only friend category projection. The wire snapshot is validated by the
//! client State; this module cannot create a snapshot, issue RPCs or infer a
//! group from names or favorites.
use std::collections::{BTreeSet,HashMap};
use egui::{Id,Rect,Ui};
#[path = "friend_categories/return_focus.rs"]
pub(super) mod return_focus;

pub(super) use crate::shell::friend_category_projection::{Group, Member, Revision, project, valid_revision};
#[cfg(test)]
use crate::app::FriendCategoryPrefs;

#[derive(Clone,Copy,Debug,Hash,PartialEq,Eq)]
pub(super) enum Partition { Ordinary(Option<u8>), Category(i32) }

pub(super) fn row_id(revision:Revision,partition:Partition,sid:u64)->Id {
    Id::unique(("native-friend-categorized-row",revision,partition,sid))
}
pub(super) fn header_id(revision:Revision,id:i32)->Id {
    Id::unique(("native-friend-category-header",revision,id))
}
pub(super) fn same_session(a:Revision,b:Revision)->bool {
    (a.0,a.1,a.2)==(b.0,b.1,b.2)
}

#[derive(Clone,Default)]
pub(super) struct Collapse {
    pub scope:Option<Revision>,
    pub ids:BTreeSet<i32>,
}
impl Collapse {
    pub(super) fn observe(&mut self,revision:Option<Revision>,groups:&[Group]) {
        if !self.scope.zip(revision).is_some_and(|(a,b)|same_session(a,b)) {
            self.ids.clear();
        }
        if revision!=self.scope {
            let ids:BTreeSet<_>=groups.iter().map(|g|g.id).collect();
            self.ids.retain(|id|ids.contains(id));
        }
        self.scope=revision;
    }
    pub(super) fn toggle(&mut self,id:i32)->bool {
        if self.ids.remove(&id){false}else{self.ids.insert(id);true}
    }
}

// Two real presented frames and exact identity/geometry for a controller A,
// or a primary press/release on the same real rectangle for touch. A scope
// or revision change, incomplete clip or moving row cannot reuse old input.
#[derive(Clone,Default)]
pub(super) struct Presented {
    scope:Option<Id>,
    frame:u64,
    rows:HashMap<Id,Rect>,
    focused:Option<Id>,
    actionable:bool,
    tap:super::chat_emoticons::VisibleTap,
    consumed:Option<(u64,Id)>,
}
pub(super) struct InputGate {
    key:Id,
    previous:Presented,
    current:Presented,
    released:Option<Id>,
    busy:bool,
    presentable:bool,
    active:bool,
}
impl InputGate {
    pub(super) fn begin(ui:&Ui,scope:Id,presentable:bool,allow_actions:bool)->Self {
        let key=Id::unique(("native-friend-category-presented",ui.ctx().viewport_id()));
        let frame=ui.ctx().cumulative_frame_nr();
        let mut previous=ui.data(|d|d.get_temp::<Presented>(key)).unwrap_or_default();
        // A cancellation/edit can occur in the same raw batch as a contact
        // or controller activation. It cannot lend that input to this row.
        let cancelled = ui.input(|i| i.raw.events.iter().any(|event| matches!(event,
            egui::Event::Key { key:egui::Key::Escape, pressed:true, .. }
            | egui::Event::WindowFocused(false))));
        let allow_actions = allow_actions && !cancelled;
        let presentable = presentable && !ui.ctx().will_discard();
        let active=presentable&&allow_actions&&ui.ctx().current_pass_index()==0
            && !(previous.scope==Some(scope)&&previous.frame==frame);
        if previous.scope!=Some(scope)||(previous.frame.checked_add(1)!=Some(frame)&&previous.frame!=frame)||!presentable{
            previous=Presented::default();
        }
        // Use the preceding paint to bind the gesture once per frame, not
        // separately for each row. The actual release must still match the
        // current live ID and complete rectangle in allow().
        let busy = ui.input(|i| i.pointer.primary_down() || i.pointer.primary_pressed()
            || i.pointer.primary_released() || i.raw.events.iter().any(|event| matches!(event,
                egui::Event::Touch { .. } | egui::Event::PointerButton { button:egui::PointerButton::Primary, .. })));
        let armed = active && previous.actionable;
        let mut tap = if armed { previous.tap } else { Default::default() };
        let released = if armed {
            let targets: Vec<_> = previous.rows.iter().map(|(&id, &rect)| (id, rect)).collect();
            tap.release(ui, &targets)
        } else { None };
        let current=Presented{scope:Some(scope),frame,rows:HashMap::new(),focused:None,
            actionable:presentable&&allow_actions,tap,consumed:None};
        Self{key,previous,current,released,busy,presentable,active}
    }

    pub(super) fn allow(&mut self,id:Id,rect:Rect,clip:Rect,hit:&super::Hit)->bool {
        let presented=self.presentable&&rect.is_positive()&&clip.contains_rect(rect);
        if presented {
            self.current.rows.insert(id,rect);
            if hit.focused {self.current.focused=Some(id);}
        }
        let ready=self.active&&self.previous.actionable&&presented&&self.previous.rows.get(&id)==Some(&rect);
        // The host can retire this pass after begin(), e.g. when filtering
        // invalidates the projection. Revalidate at the actual action edge.
        let enabled=hit.response.as_ref().is_some_and(|r|r.enabled()&&!r.ctx.will_discard());
        if !ready||!enabled||!hit.activated||self.current.consumed.is_some_and(|(frame,_)|frame==self.current.frame){return false;}
        let clicked=hit.response.as_ref().is_some_and(|r|r.clicked());
        let touch=self.released==Some(id)
            &&hit.response.as_ref().is_some_and(|r|r.clicked_by(egui::PointerButton::Primary));
        let controller=!clicked&&!self.busy&&hit.focused&&self.previous.focused==Some(id);
        if touch||controller{
            self.current.consumed=Some((self.current.frame,id));true
        }else{false}
    }
    pub(super) fn finish(mut self,ui:&Ui){
        // No admission witness comes from a known discarded paint. The
        // retained paint might leave this list entirely, so never carry
        // its obsolete focused ID or contact into the next frame.
        if ui.ctx().will_discard() {
            self.current.actionable=false;
            self.current.rows.clear();
            self.current.focused=None;
            self.current.tap=Default::default();
            self.current.consumed=None;
        }
        // A replay has no fresh input, but its rows may be the only geometry
        // actually displayed. Keep the first pass's gesture progress while
        // replacing the admission witness with the retained pass's paint.
        if self.current.actionable && self.previous.actionable
            && self.previous.scope == self.current.scope && self.previous.frame == self.current.frame
        {
            self.current.tap = self.previous.tap;
            self.current.consumed = self.previous.consumed;
        }
        ui.data_mut(|d|d.insert_temp(self.key,self.current));
    }
}

// The accepted ID is used only as a return-position hint, never as an
// activation witness on another frame. The originating projection supplies
// its own presentation frame, so Players or a later visit cannot lend an ID.
fn admitted_row_at(ui: &Ui, frame: u64) -> Option<Id> {
    let key = Id::unique(("native-friend-category-presented", ui.ctx().viewport_id()));
    ui.data(|d| d.get_temp::<Presented>(key))
        .and_then(|old| old.consumed.filter(|&(accepted_at, _)| accepted_at == frame))
        .map(|(_, id)| id)
}

/// Count is separately reserved, so a long group name cannot obscure it.
pub(super) fn header_text_rects(rect:Rect,scale:f32,count_width:f32)->(Rect,Rect) {
    let inset=(10.0*scale).min(rect.width()*0.1);
    let start=(rect.left()+30.0*scale).min(rect.right()-inset);
    let end=(rect.right()-inset).max(start);
    let count_left=(end-count_width.max(1.0)).max(start);
    let label_end=(count_left-6.0*scale).max(start);
    (Rect::from_min_max(egui::pos2(start,rect.top()),egui::pos2(label_end,rect.bottom())),
     Rect::from_min_max(egui::pos2(count_left,rect.top()),egui::pos2(end,rect.bottom())))
}

#[cfg(test)]
mod tests{
    use super::*;


    #[test]
    fn m56c_same_revision_offline_return_retires_old_confirm_before_rearming() {
        use super::return_focus::Origin;
        use egui::{RawInput, Sense, pos2, vec2};
        let rev = (7, 8, 9, 10);
        let member = 17;
        let neighbor = 29;
        let groups = [
            Group { id: 258, name: "Duplicate".into(), members: vec![member, neighbor] },
            Group { id: 2, name: "Duplicate".into(), members: vec![neighbor] },
        ];
        let prefs = FriendCategoryPrefs {
            hide_offline_in_categories: true, hide_categorized_in_main: true,
        };
        let person = |sid, offline| Member { sid, offline: Some(offline), game_block: false };
        let original = project(Some(rev), &groups,
            &[person(member, false), person(neighbor, false)], prefs, true, false);
        assert_eq!(original.groups[0].members, [member, neighbor]);
        assert!(!original.ordinary.contains(&member));
        let opener = row_id(rev, Partition::Category(258), member);
        let wrong = row_id(rev, Partition::Category(2), neighbor);
        let neutral = Id::unique("bp-friends-tab-friends");
        let origin = Origin::for_partition(rev, Partition::Category(258), member);
        assert_eq!(origin.opener(), opener);

        // Persona presence changes the projection without a group revision.
        // The same displayed category label and the reused rectangle are
        // not return identities. The source header still exists.
        let after = project(Some(rev), &groups,
            &[person(member, true), person(neighbor, false)], prefs, true, false);
        assert_eq!(after.groups[0].members, [neighbor]);
        assert_eq!(after.groups[1].members, [neighbor]);
        assert_eq!(after.ordinary.into_iter().collect::<Vec<_>>(), [member]);
        let header = header_id(rev, 258);
        let ordinary = row_id(rev, Partition::Ordinary(Some(2)), member);

        for collapsed in [false, true] {
            let destination = origin.destination_projected(Some(rev), None, Some(header),
                collapsed, Some(ordinary), neutral);
            assert_eq!(destination, if collapsed { header } else { ordinary });
            assert_ne!(destination, wrong);
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let screen = Rect::from_min_size(pos2(0.,0.), vec2(620.,300.));
            let rect = Rect::from_min_size(pos2(20.,50.), vec2(350.,42.));
            let adjacent = rect.translate(vec2(0.,48.));
            let scope = Id::unique("category-same-revision");
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut frame = |id: Id, enabled: bool, press: bool, expected: bool, present: bool| {
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), focused: true,
                    ..Default::default() }, |ui| {
                    if !present { return; } // profile is drawn, not the roster
                    let mut gate = InputGate::begin(ui, scope, true, enabled);
                    for (key, focused, bounds) in [(id, true, rect), (wrong, false, adjacent)] {
                        let response = ui.interact(bounds, key, Sense::click());
                        // Exercise the real admission boundary independently
                        // of outer Focus/Back: even a stale activation arriving
                        // here must not be accepted during restore.
                        let hit = super::super::Hit { focused,
                            activated: press && focused, glow: 0., response: Some(response) };
                        assert_eq!(gate.allow(key, bounds, screen, &hit), expected && focused);
                    }
                    gate.finish(ui);
                    assert_eq!(admitted_row_at(ui, ui.ctx().cumulative_frame_nr()),
                        expected.then_some(id));
                });
                textures.finish(&mut out);
            };
            frame(opener, true, false, false, true);
            frame(opener, true, true, true, true);
            frame(opener, false, false, false, false);
            frame(opener, false, false, false, false);
            // Parent restore makes the return frame nonactionable. A held
            // confirm on the new live destination cannot reuse that paint.
            frame(destination, false, true, false, true);
            frame(destination, true, true, false, true);
            frame(destination, true, false, false, true);
            frame(destination, true, true, true, true);
        }
    }


    #[test]
    fn m56c_same_scope_collapse_replaces_exact_row_without_lending_contact() {
        use egui::{Event, Modifiers, PointerButton, RawInput, Sense, pos2, vec2};
        let rev = (7, 8, 9, 10);
        let row = row_id(rev, Partition::Category(258), 17);
        let header = header_id(rev, 258);
        let neighbor = row_id(rev, Partition::Category(2), 29);
        let groups = [
            Group { id: 258, name: "Duplicate".into(), members: vec![17] },
            Group { id: 2, name: "Duplicate".into(), members: vec![29] },
        ];
        let mut collapse = Collapse::default();
        collapse.observe(Some(rev), &groups);
        assert!(collapse.toggle(258));
        assert!(collapse.ids.contains(&258) && !collapse.ids.contains(&2));
        // The same local projection scope is used even when the row
        // disappears and either the header or another row takes its box.
        for replacement in [header, neighbor] {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let scope = Id::unique("same-visit-and-revision");
            let screen = Rect::from_min_size(pos2(0.,0.), vec2(620.,300.));
            let rect = Rect::from_min_size(pos2(20.,50.), vec2(350.,42.));
            let at = rect.center();
            let mut textures = crate::test_textures::FrameTextures::default();
            let edge = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary,
                pressed, modifiers: Modifiers::NONE };
            let mut frame = |id: Id, events: Vec<Event>, expect: bool| {
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), focused: true,
                    events, ..Default::default() }, |ui| {
                    let mut gate = InputGate::begin(ui, scope, true, true);
                    let response = ui.interact(rect, id, Sense::click());
                    let hit = super::super::Hit { focused: true, activated: response.clicked(),
                        glow: 0., response: Some(response) };
                    assert_eq!(gate.allow(id, rect, screen, &hit), expect);
                    gate.finish(ui);
                    assert_eq!(admitted_row_at(ui, ui.ctx().cumulative_frame_nr()), expect.then_some(id));
                });
                textures.finish(&mut out);
            };
            frame(row, vec![], false);
            frame(row, vec![Event::PointerMoved(at), edge(true)], false);
            frame(replacement, vec![edge(false)], false);
            frame(replacement, vec![], false);
            frame(replacement, vec![Event::PointerMoved(at), edge(true)], false);
            frame(replacement, vec![edge(false)], true);
        }
    }

    #[test]
    fn w52_friend_categories_four_truth_combinations_and_unique_members(){
        let members=[Member{sid:1,offline:Some(false),game_block:false},Member{sid:2,offline:Some(true),game_block:false},
            Member{sid:3,offline:None,game_block:false},Member{sid:4,offline:Some(false),game_block:true},
            Member{sid:5,offline:Some(true),game_block:false}];
        let groups=[Group{id:258,name:"Same".into(),members:vec![1,1,2,3,4,99]},
            Group{id:2,name:"Same".into(),members:vec![1,2]}];
        for (a,b,main) in [(false,false,vec![1,2,3,4,5]),(false,true,vec![3,4,5]),
            (true,false,vec![1,2,3,4,5]),(true,true,vec![2,3,4,5])] {
            let prefs=FriendCategoryPrefs{hide_offline_in_categories:a,hide_categorized_in_main:b};
            let p=project(Some((7,8,9,10)),&groups,&members,prefs,true,false);
            assert_eq!(p.ordinary.into_iter().collect::<Vec<_>>(),main);
            assert_eq!(p.groups.len(),2);
            assert_eq!(p.groups[0].members,if a{vec![1,3,4]}else{vec![1,2,3,4]});
            assert_eq!(p.groups[1].members,if a{vec![1]}else{vec![1,2]});
            for snapshot in [None,Some((7,8,9,0))] {
                let unknown=project(snapshot,&groups,&members,prefs,true,false);
                assert!(unknown.groups.is_empty());assert_eq!(unknown.ordinary.len(),5);
            }
            let search=project(Some((7,8,9,10)),&groups,&members,prefs,true,true);
            assert!(search.groups.is_empty());assert_eq!(search.ordinary.len(),5);
            let flat=project(Some((7,8,9,10)),&groups,&members,prefs,false,false);
            assert_eq!(flat.ordinary.len(),5);
            // The shared projection deliberately drops a corrupt duplicate
            // full category ID rather than hiding any ordinary friend.
            let mut repeated = groups.clone();
            repeated[1].id = repeated[0].id;
            let fallback = project(Some((7,8,9,10)), &repeated, &members, prefs, true, false);
            assert!(fallback.groups.is_empty());
            assert_eq!(fallback.ordinary.into_iter().collect::<Vec<_>>(), [1,2,3,4,5]);
        }
    }
    #[test]
    fn w52_friend_category_real_frames_retire_stale_a_and_touch_geometry(){
        use crate::bigpicture::focus::{Focus,Place};
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(960.0,720.0));
        let rect=Rect::from_min_size(egui::pos2(40.0,100.0),egui::vec2(320.0,70.0));
        let mut focus=Focus::default();
        let id=row_id((7,8,9,10),Partition::Category(258),17);
        let new_id=row_id((7,8,9,11),Partition::Category(258),17);
        let first_scope=Id::new("scope-10");
        let new_scope=Id::new("scope-11");
        let mut step=|scope,id,pos,a,events:Vec<egui::Event>,expected|{
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),events,..Default::default()},|ui|{
                focus.current=Some(id);
                focus.begin(ui,None,a);
                let mut gate=InputGate::begin(ui,scope,true,true);
                let hit=focus.item(ui,id,pos,screen,Place::Page);
                assert_eq!(gate.allow(id,pos,screen,&hit),expected);
                gate.finish(ui);
                focus.end(&[id],Id::NULL);
            });
            textures.finish(&mut out);
        };
        step(first_scope,id,rect,false,vec![],false);
        step(first_scope,id,rect,true,vec![],true);
        let pointer=rect.center();
        let event=|pressed|egui::Event::PointerButton{
            pos:pointer,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE
        };
        step(first_scope,id,rect,false,vec![egui::Event::PointerMoved(pointer),event(true)],false);
        // Old release must not activate replacement category revision.
        step(new_scope,new_id,rect,false,vec![event(false)],false);
        step(new_scope,new_id,rect,true,vec![],true);
        let moved=rect.translate(egui::vec2(0.0,85.0));
        step(new_scope,new_id,moved,true,vec![],false);
        step(new_scope,new_id,moved,true,vec![],true);
        let pointer=moved.center();
        let fresh=|pressed|egui::Event::PointerButton {
            pos:pointer,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE
        };
        step(new_scope,new_id,moved,false,vec![egui::Event::PointerMoved(pointer),fresh(true)],false);
        step(new_scope,new_id,moved,false,vec![fresh(false)],true);
        let touch=|device,contact,phase| egui::Event::Touch {
            device_id:egui::TouchDeviceId(device),id:egui::TouchId(contact),phase,pos:pointer,force:None
        };
        // A second device/contact or a cancelled contact cannot borrow the
        // same projected primary release, even at the unchanged row centre.
        step(new_scope,new_id,moved,false,vec![touch(1,4,egui::TouchPhase::Start),fresh(true)],false);
        step(new_scope,new_id,moved,false,vec![touch(8,4,egui::TouchPhase::End),fresh(false)],false);
        step(new_scope,new_id,moved,false,vec![touch(1,4,egui::TouchPhase::Start),fresh(true)],false);
        step(new_scope,new_id,moved,false,vec![touch(1,4,egui::TouchPhase::Cancel),fresh(false)],false);
        step(new_scope,new_id,moved,false,vec![touch(1,9,egui::TouchPhase::Start),fresh(true)],false);
        step(new_scope,new_id,moved,false,vec![touch(1,9,egui::TouchPhase::End),fresh(false)],true);
        for scale in [1.0,1.25,1.42,1.5]{
            let (label,count)=header_text_rects(rect,scale,60.0*scale);
            assert!(rect.contains_rect(label)&&rect.contains_rect(count));
            assert!(label.right()<count.left()&&count.width()>0.0);
        }
    }

    #[test]
    fn m24j_category_popup_muted_frames_cannot_arm_a_reenabled_row() {
        use crate::bigpicture::focus::{Focus,Place};
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(960.0,720.0));
        let rect=Rect::from_min_size(egui::pos2(40.0,100.0),egui::vec2(320.0,70.0));
        let id=row_id((7,8,9,10),Partition::Category(258),17);
        let scope=Id::new("m24j-category-synthetic");
        let mut focus=Focus::default();
        for (enabled,press,expected) in [(true,false,false),(false,false,false),(true,true,false),(true,true,true)] {
            let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,..Default::default()},|ui|{
                focus.current=Some(id);
                focus.begin(ui,None,press);
                let mut gate=InputGate::begin(ui,scope,true,enabled);
                let hit=focus.item(ui,id,rect,screen,Place::Page);
                assert_eq!(gate.allow(id,rect,screen,&hit),expected);
                gate.finish(ui);
                focus.end(&[id],Id::NULL);
            });
            textures.finish(&mut output);
        }
    }

    #[test]
    fn w52_friend_categories_same_name_full_id_revision_and_collapse_are_distinct(){
        let scope=(7,8,9,10);
        let group=Group{id:258,name:"Same".into(),members:vec![7]};
        let other=Group{id:2,name:"Same".into(),members:vec![7]};
        assert_ne!(row_id(scope,Partition::Category(258),7),row_id(scope,Partition::Category(2),7));
        assert_ne!(row_id(scope,Partition::Category(258),7),row_id(scope,Partition::Ordinary(Some(1)),7));
        assert_ne!(row_id(scope,Partition::Category(258),7),row_id((7,8,9,11),Partition::Category(258),7));
        assert_ne!(header_id(scope,258),header_id(scope,2));
        let mut collapse=Collapse::default();
        collapse.observe(Some(scope),&[group.clone(),other.clone()]);assert!(collapse.toggle(258));
        collapse.observe(Some((7,8,9,11)),&[group.clone(),other.clone()]);
        assert!(collapse.ids.contains(&258));
        collapse.observe(Some((7,8,9,12)),&[other.clone()]);assert!(!collapse.ids.contains(&258));
        collapse.toggle(2);collapse.observe(Some((7,8,10,1)),&[other]);assert!(collapse.ids.is_empty());
        collapse.toggle(258);collapse.observe(None,&[]);assert!(collapse.ids.is_empty());
    }



    #[test]
    fn m52n_category_discarded_registration_absent_on_retained_pass_is_not_witness() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(600.,420.));
        let row=Rect::from_min_size(egui::pos2(32.,85.),egui::vec2(300.,52.));
        let rev=(7,8,9,10);
        let id=row_id(rev,Partition::Category(258),17);
        let sibling=row_id(rev,Partition::Category(2),29);
        let scope=Id::unique(("m52n-category-return",rev));
        let mut accepted=Vec::new();
        for (discard,press,expected) in [(false,false,false),(true,false,false),(false,true,false),(false,true,true)] {
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,..Default::default()},|ui|{
                if discard && ui.ctx().current_pass_index()!=0 {
                    // The retained filtering panel entirely skips category gate.
                    ui.interact(row,sibling,egui::Sense::click());
                    return;
                }
                let mut gate=InputGate::begin(ui,scope,true,true);
                let response=ui.interact(row,id,egui::Sense::click());
                let hit=super::super::Hit{focused:true,activated:press,glow:0.0,response:Some(response)};
                let admitted=gate.allow(id,row,screen,&hit);
                assert_eq!(admitted,expected);
                if admitted{accepted.push(id);}
                if discard{
                    // Retirement occurs after registration, not admission.
                    ui.ctx().request_discard("synthetic late category retirement");
                    assert!(ui.ctx().will_discard());
                }
                gate.finish(ui);
            });
            textures.finish(&mut out);
        }
        assert_eq!(accepted,[id]);
    }

    #[test]
    fn m52n_category_known_discard_and_retained_search_do_not_lend_old_contact() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(600.,420.));
        let row=Rect::from_min_size(egui::pos2(32.,85.),egui::vec2(300.,52.));
        let rev=(7,8,9,10);
        let old=row_id(rev,Partition::Category(258),17);
        let same_name=row_id(rev,Partition::Category(2),29);
        let moved_rev=(7,8,9,11);
        let moved=row_id(moved_rev,Partition::Category(2),17);
        let scope=Id::new(("m52n-category",rev));
        let new_scope=Id::new(("m52n-category",moved_rev));
        assert_ne!(old,same_name);
        assert_ne!(old,moved);
        // First live frame: exact original row is visible. Second paint
        // starts while original click is still possible, then an edit/search
        // invalidates that pass. Retained pass can leave the category path.
        let mut admissions=Vec::new();
        for (which_scope,id,press,discard,expected) in [
            (scope,old,false,false,vec![false]),
            (scope,old,true,true,vec![false]),
            // Search's retained pass has no category gate; stale discarded
            // registration must not lend the previous row on return.
            (scope,old,true,false,vec![false]),
            (scope,old,true,false,vec![true]),
            (new_scope,moved,true,false,vec![false]),
            (new_scope,moved,true,false,vec![true]),
        ] {
            let mut observed=Vec::new();
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,..Default::default()},|ui|{
                if discard && ui.ctx().current_pass_index()!=0 {
                    // A search/filtered result replaces this list; its
                    // same-name contact at the old box has another ID.
                    let _=ui.interact(row,same_name,egui::Sense::click());
                    return;
                }
                let mut gate=InputGate::begin(ui,which_scope,true,true);
                if discard {
                    ui.ctx().request_discard("synthetic search invalidates first paint");
                    assert!(ui.ctx().will_discard());
                }
                let response=ui.interact(row,id,egui::Sense::click());
                let hit=super::super::Hit{focused:true,activated:press,glow:0.0,response:Some(response)};
                let allowed=gate.allow(id,row,screen,&hit);
                if allowed{admissions.push(id);}
                observed.push(allowed);
                gate.finish(ui);
            });
            textures.finish(&mut out);
            assert_eq!(observed,expected);
        }
        assert_eq!(admissions,[old,moved]);
    }

    #[test]
    fn m52n_category_cancel_during_filter_retires_a_and_touch_then_fresh_works() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(600.,420.));
        let row=Rect::from_min_size(egui::pos2(32.,85.),egui::vec2(300.,52.));
        let rev=(7,8,9,10);
        let id=header_id(rev,258);
        let other=header_id(rev,2);
        let scope=Id::new(("m52n-category-cancel",rev));
        let group=Group{id:258,name:"Same".into(),members:vec![17]};
        let neighbor=Group{id:2,name:"Same".into(),members:vec![29]};
        let mut collapse=Collapse::default();
        collapse.observe(Some(rev),&[group,neighbor]);
        let pos=row.center();
        let button=|pressed|egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE};
        let escape=||egui::Event::Key{key:egui::Key::Escape,physical_key:Some(egui::Key::Escape),pressed:true,repeat:false,modifiers:egui::Modifiers::NONE};
        let step = &mut |a:bool,events:Vec<egui::Event>,expected:bool| {
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,events,..Default::default()},|ui|{
                let mut gate=InputGate::begin(ui,scope,true,true);
                let response=ui.interact(row,id,egui::Sense::click());
                let hit=super::super::Hit{focused:true,activated:a||response.clicked(),glow:0.0,response:Some(response)};
                let actual=gate.allow(id,row,screen,&hit);
                assert_eq!(actual,expected);
                if actual{collapse.toggle(258);}
                let b=row.translate(egui::vec2(0.,60.));
                let response=ui.interact(b,other,egui::Sense::click());
                let hit=super::super::Hit{focused:false,activated:false,glow:0.0,response:Some(response)};
                assert!(!gate.allow(other,b,screen,&hit));
                gate.finish(ui);
            });
            textures.finish(&mut out);
        };
        step(false,vec![],false);
        step(true,vec![escape()],false); // cancel wins over old A
        step(true,vec![],false); // no prior actionable presentation
        step(false,vec![],false);
        step(false,vec![egui::Event::PointerMoved(pos),button(true)],false);
        step(false,vec![escape(),button(false)],false); // cancel wins over old physical click
        step(false,vec![],false);
        step(false,vec![egui::Event::PointerMoved(pos),button(true)],false);
        step(false,vec![button(false)],true); // real fresh physical click
        assert_eq!(collapse.ids,BTreeSet::from([258]));
    }

    #[test]
    fn m45e_category_gate_uses_retained_pass_not_discarded_same_name_header() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(560.0, 410.0));
        let near = Rect::from_min_size(egui::pos2(40.0, 70.0), egui::vec2(340.0, 55.0));
        let far = near.translate(egui::vec2(0.0, 60.0));
        let revision = (7, 8, 9, 10);
        let scope = Id::unique(("m45e-friends", revision));
        let groups = [
            Group { id: 258, name: "Same".repeat(14), members: vec![17] },
            Group { id: 2, name: "Same".repeat(14), members: vec![17] },
            Group { id: 514, name: "Empty".into(), members: vec![] },
        ];
        let selected = header_id(revision, groups[0].id);
        let neighbor = header_id(revision, groups[1].id);
        let mut collapsed = Collapse::default();
        collapsed.observe(Some(revision), &groups);

        for (discard, press, expected) in [(true, false, vec![false, false]),
                                            (false, true, vec![false]),
                                            (false, true, vec![true])] {
            let mut accepted = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, ..Default::default()
            }, |ui| {
                let first = ui.ctx().current_pass_index() == 0;
                let mut gate = InputGate::begin(ui, scope, true, true);
                let (a, b) = if discard && !first { (far, near) } else { (near, far) };
                for (id, rect, focused) in [(selected, a, true), (neighbor, b, false)] {
                    // Real egui widgets/geometry; only the controller A
                    // intent is supplied by the offline fixture.
                    let response = ui.interact(rect, id, egui::Sense::click());
                    let hit = super::super::Hit {
                        focused, activated: first && press && focused, glow: 0.0, response: Some(response),
                    };
                    if gate.allow(id, rect, screen, &hit) {
                        collapsed.toggle(if id == selected { groups[0].id } else { groups[1].id });
                        accepted.push(true);
                    } else if id == selected {
                        accepted.push(false);
                    }
                }
                gate.finish(ui);
                // The first pass had the old ordering; only the swapped
                // boxes in the retained pass ever reach the display.
                if discard && first { ui.ctx().request_discard("synthetic category reorder"); }
            });
            textures.finish(&mut out);
            assert_eq!(accepted, expected);
        }
        assert_eq!(collapsed.ids, BTreeSet::from([groups[0].id]));
    }
    #[test]
    fn m45e_category_retained_pass_preserves_only_live_primary_contact() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(560.0, 410.0));
        let first = Rect::from_min_size(egui::pos2(40.0, 70.0), egui::vec2(340.0, 55.0));
        let lower = first.translate(egui::vec2(0.0, 60.0));
        let pos = first.center();
        let pointer = |pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        let down = || vec![egui::Event::PointerMoved(pos), pointer(true)];
        let up = || vec![pointer(false)];
        let mut step = |revision, events, replay_at: Option<Rect>, expected| {
            let scope = Id::unique(("m45e-friends-primary", revision));
            let header = header_id(revision, 258);
            let mut actual = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, events, ..Default::default()
            }, |ui| {
                let lead = ui.ctx().current_pass_index() == 0;
                let rect = if lead { first } else { replay_at.unwrap_or(first) };
                let mut gate = InputGate::begin(ui, scope, true, true);
                let response = ui.interact(rect, header, egui::Sense::click());
                let hit = super::super::Hit {
                    focused: true, activated: response.clicked(), glow: 0.0, response: Some(response),
                };
                actual.push(gate.allow(header, rect, screen, &hit));
                gate.finish(ui);
                if lead && replay_at.is_some() { ui.ctx().request_discard("synthetic category contact repaint"); }
            });
            textures.finish(&mut out);
            assert_eq!(actual, expected);
        };
        let visit = (7, 8, 9, 10);
        let reopened = (7, 8, 10, 1);
        step(visit, vec![], None, vec![false]);
        step(visit, down(), Some(first), vec![false, false]); // no replay in the same frame
        step(visit, up(), None, vec![true]); // identical retained box preserves the valid down
        step(visit, down(), Some(lower), vec![false, false]);
        step(visit, up(), None, vec![false]); // discarded, not actually painted at up's location
        step(visit, down(), None, vec![false]);
        step(reopened, up(), None, vec![false]); // same name and box, different visit
        step(reopened, down(), None, vec![false]);
        step(reopened, up(), None, vec![true]); // fresh visit can operate normally
    }}
