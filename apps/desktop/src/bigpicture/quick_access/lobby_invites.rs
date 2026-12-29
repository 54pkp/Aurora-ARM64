//! Native QAM Friends child, owning only a volatile typed actor review.
use client::{LobbyInviteOffer, LobbyInvitePending, LobbyInviteResult, LobbyInviteStatus, State};
use egui::{Id, Rect, ViewportId};
use i18n::t;
use model::{AppId, SteamId};
use super::super::steam_ui::qam::activity::{self, LobbyAction as Action, LobbyRow};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Visit {
    pub drawer: u64, pub visit: u64, pub page: u64, pub login: u64,
    pub game_instance: u64, pub wake: u64, pub viewport: ViewportId,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Scope {
    visit: Visit, owner: SteamId, epoch: u64, revision: u64,
    app: AppId, lobby: u64, launch: client::StopReviewTicket,
}
impl Scope {
    pub(super) fn from_state(state: &State, app: AppId, visit: Visit) -> Option<Self> {
        let scope = Self { visit, owner: state.steam_id, epoch: state.launch_epoch,
            revision: state.playing_revision, app, lobby: state.game_lobby.filter(|&id| id != 0)?,
            launch: state.stop_review_ticket(app)? };
        scope.current(state).then_some(scope)
    }
    fn current(self, state: &State) -> bool {
        self.app != 0 && self.owner != 0 && self.epoch != 0 && self.revision != 0
            && self.visit.login != 0 && self.visit.game_instance != 0
            && state.online() && state.phase == client::state::Phase::LoggedIn
            && state.account != "demo" && state.launching.is_none()
            && state.steam_id == self.owner && state.launch_epoch == self.epoch
            && state.playing_revision == self.revision && state.playing == Some(self.app)
            && state.game_lobby == Some(self.lobby)
            && state.stop_review_ticket(self.app) == Some(self.launch)
    }
}

pub(super) struct Candidate {
    pub id: SteamId, pub name: String, pub presence: String,
    pub online: bool, pub favorite: bool,
}
pub(super) fn allowed_friend(state: &State, id: SteamId) -> bool {
    state.steam_id != 0 && id != 0 && id != state.steam_id
        && state.friends.get(&id) == Some(&model::Relationship::Friend)
        && state.personas.get(&id).is_some_and(|p| p.steam_id == id)
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Filter { #[default] Online, Favorites }
impl Filter {
    fn includes(self, candidate: &Candidate) -> bool {
        match self { Self::Online => candidate.online, Self::Favorites => candidate.favorite }
    }
}
#[derive(Default)]
struct Presented {
    visible: Vec<(Action, Rect)>, frame: Option<u64>, ready: bool,
}
impl Presented {
    // Neutral, stable complete rows precede a new gesture. Contact can
    // remain down across frames, never across geometry/visit/target changes.
    fn observe(&mut self, frame: u64, visible: Vec<(Action, Rect)>,
        hit: Option<Action>, neutral: bool, admit: bool) -> Option<Action> {
        if self.frame == Some(frame) { return None; }
        let same = self.frame.and_then(|n| n.checked_add(1)) == Some(frame)
            && self.visible == visible;
        let action = (same && self.ready && admit).then_some(hit).flatten()
            .filter(|action| visible.iter().any(|(a, _)| a == action));
        self.ready = action.is_none() && !visible.is_empty() && ((same && self.ready) || neutral);
        self.visible = visible;
        self.frame = Some(frame);
        action
    }
}
#[derive(Default)]
enum Stage {
    #[default] Closed, Choose,
    Preparing(SteamId, LobbyInvitePending), Review(SteamId, LobbyInviteOffer),
    Submitting(SteamId, LobbyInvitePending), Result(SteamId, LobbyInviteStatus),
}
impl Stage {
    fn recipient(&self) -> Option<SteamId> {
        match self {
            Self::Preparing(id, _) | Self::Review(id, _) | Self::Submitting(id, _)
            | Self::Result(id, _) => Some(*id), _ => None,
        }
    }
}
#[derive(Clone, Copy)]
pub(super) struct Navigation { pub focus: Id, pub scroll: f32 }
#[derive(Default)]
pub(super) struct Picker {
    scope: Option<Scope>, stage: Stage, filter: Filter, presented: Presented,
    serial: u64, root_scroll: f32, list_scroll: f32,
    pending_nav: Option<Navigation>,
}
impl Picker {
    pub(super) fn is_open(&self) -> bool { !matches!(self.stage, Stage::Closed) }
    fn change(&mut self) {
        self.presented = Presented::default();
        self.pending_nav = None;
        self.serial = self.serial.wrapping_add(1).max(1);
    }
    pub(super) fn retire(&mut self) -> bool {
        let was = self.is_open();
        self.stage = Stage::Closed; // drop the actual pending/offer
        self.scope = None;
        self.filter = Filter::Online;
        self.change();
        was
    }
    pub(super) fn back(&mut self) -> Option<Navigation> {
        if !self.is_open() { return None; }
        let nav=if let Some(id)=self.stage.recipient() {
            self.stage=Stage::Choose;
            Navigation { focus: activity::lobby_action_id(Action::Choose(id)), scroll:self.list_scroll }
        } else {
            self.stage=Stage::Closed;
            Navigation { focus:activity::lobby_action_id(Action::Open), scroll:self.root_scroll }
        };
        self.change();
        self.pending_nav=Some(nav);
        Some(nav)
    }
    // Never keep a name/status in the authorization or presentation cache.
    fn recipient<'a>(&self,state:&State,rows:&'a [Candidate],id:SteamId)->Option<&'a Candidate> {
        if !allowed_friend(state,id) || !self.scope.is_some_and(|scope| scope.current(state)) {return None;}
        let mut matching=rows.iter().filter(|r| r.id==id && self.filter.includes(r));
        let first=matching.next()?;
        if matching.next().is_some(){return None;}
        // If two current recipients look identical in this picker, do not
        // guess which one a visible name referred to or expose backend IDs.
        (rows.iter().filter(|r|self.filter.includes(r)&&r.name==first.name&&r.presence==first.presence)
            .take(2).count()==1).then_some(first)
    }
    fn valid_offer(&self,state:&State,id:SteamId,offer:&LobbyInviteOffer)->bool {
        self.scope.is_some_and(|s|s.current(state) && offer.recipient()==id
            && offer.app_id()==s.app && offer.lobby_id()==s.lobby && offer.is_live())
    }
    fn update(&mut self,state:&State,ctx:&egui::Context,rows:&[Candidate])->Option<Navigation> {
        if let Some(id)=self.stage.recipient() && self.recipient(state,rows,id).is_none() {
            self.stage=Stage::Choose;
            self.change();
            return Some(Navigation{focus:activity::lobby_action_id(Action::Back),scroll:0.0});
        }
        let stage=std::mem::take(&mut self.stage);
        let (next,changed)=match stage {
            Stage::Preparing(id,mut pending)=>match pending.poll_current(state) {
                Some(LobbyInviteResult::Ready(offer)) if self.valid_offer(state,id,&offer)=>(Stage::Review(id,offer),true),
                Some(LobbyInviteResult::Finished(result))=>(Stage::Result(id,prepare_failure(result)),true),
                Some(_)=>(Stage::Result(id,LobbyInviteStatus::Expired),true),
                None if !pending.is_finished()=>(Stage::Preparing(id,pending),false),
                None=>(Stage::Result(id,LobbyInviteStatus::Expired),true),
            },
            Stage::Review(id,offer) if !self.valid_offer(state,id,&offer)=>(Stage::Result(id,LobbyInviteStatus::Expired),true),
            Stage::Submitting(id,mut pending)=>match pending.poll_current(state) {
                Some(LobbyInviteResult::Finished(result))=>(Stage::Result(id,result),true),
                Some(_)=>(Stage::Result(id,LobbyInviteStatus::Unknown),true),
                None if !pending.is_finished()=>(Stage::Submitting(id,pending),false),
                None=>(Stage::Result(id,LobbyInviteStatus::Unknown),true),
            },
            other=>(other,false),
        };
        self.stage=next;
        if matches!(self.stage,Stage::Preparing(..)|Stage::Review(..)|Stage::Submitting(..)) {
            ctx.request_repaint_after(std::time::Duration::from_millis(125));
        }
        if changed {
            self.change();
            // On actor readback focus Back, never automatically Confirm.
            return Some(Navigation{focus:activity::lobby_action_id(Action::Back),scroll:0.0});
        }
        None
    }
    fn apply(&mut self,state:&State,client:&client::Client,ctx:&egui::Context,
        candidates:&[Candidate],action:Action,scroll:f32)->Option<Navigation> {
        if !self.scope.is_some_and(|s|s.current(state)){return None;}
        let back=activity::lobby_action_id(Action::Back);
        let nav=match action {
            Action::Open if matches!(self.stage,Stage::Closed)=>{
                self.root_scroll=scroll;self.filter=Filter::Online;self.stage=Stage::Choose;
                Navigation{focus:activity::lobby_action_id(Action::Online),scroll:0.0}
            }
            Action::Online|Action::Favorites if matches!(self.stage,Stage::Choose)=>{
                self.filter=if action==Action::Online{Filter::Online}else{Filter::Favorites};
                Navigation{focus:activity::lobby_action_id(action),scroll:0.0}
            }
            Action::Choose(id) if matches!(self.stage,Stage::Choose) && self.recipient(state,candidates,id).is_some()=>{
                self.list_scroll=scroll;
                let wake=ctx.clone();
                // Read-only actor proof, never send.
                self.stage=match client.try_prepare_lobby_invite(state,id,move||wake.request_repaint()){
                    Ok(pending)=>Stage::Preparing(id,pending),Err(result)=>Stage::Result(id,prepare_failure(result)),
                };
                Navigation{focus:back,scroll:0.0}
            }
            Action::Confirm(id) if self.recipient(state,candidates,id).is_some()=>{
                if !matches!(&self.stage,Stage::Review(friend,offer) if *friend==id && self.valid_offer(state,id,offer)){return None;}
                let Stage::Review(_,offer)=std::mem::take(&mut self.stage) else {unreachable!()};
                let wake=ctx.clone();
                // The sole send-capable path consumes the original move-only
                // offer after the second explicit stable visible gesture.
                self.stage=match client.try_confirm_lobby_invite(state,offer,move||wake.request_repaint()){
                    Ok(pending)=>Stage::Submitting(id,pending),
                    Err(result)=>Stage::Result(id,prepare_failure(result)),
                };
                Navigation{focus:back,scroll:0.0}
            }
            Action::Back=>return self.back(),
            _=>return None,
        };
        self.change();
        // The old body's focus reconciliation may run once before the new
        // row exists. Restore the intended exact target after actual paint.
        self.pending_nav=Some(nav);
        Some(nav)
    }
    fn model(&self,state:&State,candidates:&[Candidate],game:&str)->Vec<LobbyRow> {
        if matches!(self.stage,Stage::Closed){return vec![LobbyRow::action(Action::Open,t!("Invite friends to lobby"))];}
        let mut rows=vec![LobbyRow::action(Action::Back,t!("Back")),
            LobbyRow::note(format!("{}: {}",t!("Invite friends to lobby"),game))];
        match &self.stage {
            Stage::Choose=>{
                for (action,filter,label) in [(Action::Online,Filter::Online,t!("Online friends")),
                    (Action::Favorites,Filter::Favorites,t!("Favorites"))] {
                    let text=if self.filter==filter{format!("{}  ✓",label)}else{label.to_owned()};
                    rows.push(LobbyRow::action(action,text));
                }
                let mut names=std::collections::HashMap::new();
                for r in candidates.iter().filter(|r|self.filter.includes(r)&&allowed_friend(state,r.id)){
                    *names.entry((&r.name,&r.presence)).or_insert(0usize)+=1;
                }
                let mut count=0;let mut ambiguous=false;
                for r in candidates.iter().filter(|r|self.filter.includes(r)&&allowed_friend(state,r.id)){
                    if names.get(&(&r.name,&r.presence))!=Some(&1){ambiguous=true;continue;}
                    count+=1;rows.push(LobbyRow::action(Action::Choose(r.id),format!("{}\n{}",r.name,r.presence)));
                }
                if ambiguous{rows.push(LobbyRow::note(t!("Identical friend names: use Friends to identify the recipient.")));}
                if count==0&&!ambiguous{rows.push(LobbyRow::note(t!("No eligible friends")));}
            }
            stage=>{
                if let Some(r)=stage.recipient().and_then(|id|self.recipient(state,candidates,id)){
                    rows.push(LobbyRow::note(format!("{}: {}",t!("Friend"),r.name)));
                    match stage {
                        Stage::Preparing(..)=>rows.push(LobbyRow::note(t!("Checking lobby invitation"))),
                        Stage::Review(..)=>rows.push(LobbyRow::action(Action::Confirm(r.id),
                            format!("{}\n{} — {}",t!("Confirm invitation"),r.name,game))),
                        Stage::Submitting(..)=>rows.push(LobbyRow::note(t!("Submitting invitation"))),
                        Stage::Result(_,status)=>rows.push(LobbyRow::note(status_label(*status))),
                        _=>{}
                    }
                }
            }
        }
        rows
    }
    /// Draw the real child, or the entry before ordinary Friends. No actor
    /// call on discard/extra pass, stale scope, missing target, or unready hit.
    pub(super) fn show(&mut self,rows:&mut super::DrawerRows<'_>,state:&State,
        client:&client::Client,scope:Option<Scope>,candidates:&[Candidate],game:&str,
        scroll:f32,admit:bool,neutral:bool)->(bool,Option<Navigation>) {
        let ctx=rows.ui.ctx();
        let frame=ctx.cumulative_frame_nr();
        let real=ctx.current_pass_index()==0&&!ctx.will_discard();
        let mut nav=if real{self.pending_nav.take()}else{None};
        let scope=scope.filter(|s|s.current(state));
        if real&&scope!=self.scope {
            let was=self.retire();self.scope=scope;nav=None;
            activity::retire_lobby_contact(rows.ui);
            if was{nav=Some(Navigation{focus:super::qa_id("friends-page"),scroll:0.0});}
        }
        if scope.is_none()||scope!=self.scope{return (self.is_open(),nav);}
        if real&&let Some(changed)=self.update(state,ctx,candidates){
            activity::retire_lobby_contact(rows.ui);nav=Some(changed);
        }
        let before=self.is_open();
        let model=self.model(state,candidates,game);
        let painted=activity::draw_lobby_rows(rows.ui,rows.focus,rows.clip,rows.span,rows.y,rows.s,
            rows.active&&real&&admit&&nav.is_none(),rows.place,self.serial,&model);
        rows.y=painted.end;
        if let Some(ref mut target)=nav {
            // A selected friend may disappear while Back returns to the list.
            // The actual Back row is the safe fallback, not another friend.
            if self.is_open() && !rows.focus.exists(target.focus) {
                target.focus=activity::lobby_action_id(Action::Back);target.scroll=0.0;
            }
        }
        if real&&nav.is_none(){
            let action=self.presented.observe(frame,painted.visible,painted.hit,
                neutral&&rows.active&&admit,rows.active&&admit);
            if let Some(action)=action{
                nav=self.apply(state,client,ctx,candidates,action,scroll);
                if nav.is_some(){activity::retire_lobby_contact(rows.ui);}
            }
        }
        if nav.is_some(){ctx.request_repaint();}
        (before||self.is_open(),nav)
    }
}
fn prepare_failure(status:LobbyInviteStatus)->LobbyInviteStatus{
    if status==LobbyInviteStatus::TransportSubmitted {LobbyInviteStatus::Unknown}else{status}
}
fn status_label(status:LobbyInviteStatus)->&'static str{
    match status{
        LobbyInviteStatus::QueueRejected=>t!("Invitation queue unavailable"),
        LobbyInviteStatus::Denied=>t!("Lobby invitation unavailable"),
        LobbyInviteStatus::Expired=>t!("Invitation review expired"),
        LobbyInviteStatus::TransportSubmitted=>t!("Invitation submitted. Delivery not confirmed."),
        LobbyInviteStatus::TransportFailed=>t!("Invitation submission failed"),
        LobbyInviteStatus::Unknown=>t!("Invitation result unknown"),
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    use egui::{pos2,vec2};
    #[test]
    fn w52_native_lobby_presented_requires_two_fresh_frames_and_exact_visible_target(){
        let mut gate=Presented::default();
        let a=Action::Confirm(20);let b=Action::Confirm(21);
        let rect=Rect::from_min_size(pos2(0.0,0.0),vec2(320.0,80.0));
        let one=vec![(a,rect)];
        assert_eq!(gate.observe(1,one.clone(),Some(a),false,true),None);
        assert_eq!(gate.observe(1,one.clone(),Some(a),true,true),None);
        assert_eq!(gate.observe(2,one.clone(),None,true,true),None);
        assert_eq!(gate.observe(3,one.clone(),Some(b),false,true),None);
        assert_eq!(gate.observe(4,vec![(a,rect.translate(vec2(0.0,1.0)))],Some(a),false,true),None);
        assert_eq!(gate.observe(5,one.clone(),Some(a),false,true),None);
        assert_eq!(gate.observe(6,one.clone(),None,true,true),None);
        assert_eq!(gate.observe(7,one.clone(),None,false,true),None);
        assert_eq!(gate.observe(8,one.clone(),Some(a),false,true),Some(a));
        assert_eq!(gate.observe(8,one.clone(),Some(a),false,true),None);
        assert_eq!(gate.observe(11,one,Some(a),false,true),None);
    }
    #[test]
    fn w52_native_lobby_candidates_and_statuses_are_current_conservative(){
        let mut state=State::default();state.steam_id=10;
        state.friends.insert(20,model::Relationship::Friend);
        state.personas.insert(20,model::Persona{steam_id:20,..Default::default()});
        assert!(allowed_friend(&state,20));
        for relation in [model::Relationship::Blocked,model::Relationship::Ignored,model::Relationship::RequestRecipient]{
            state.friends.insert(20,relation);assert!(!allowed_friend(&state,20));
        }
        assert!(!allowed_friend(&state,0));assert!(!allowed_friend(&state,10));
        let candidate=Candidate{id:20,name:"fixture".into(),presence:"fixture".into(),online:false,favorite:true};
        assert!(!Filter::Online.includes(&candidate));assert!(Filter::Favorites.includes(&candidate));
        assert_eq!(prepare_failure(LobbyInviteStatus::TransportSubmitted),LobbyInviteStatus::Unknown);
        let visit=Visit{drawer:1,visit:2,page:3,login:4,game_instance:5,wake:6,viewport:ViewportId::ROOT};
        state.playing=Some(42);state.game_lobby=Some(9);
        assert!(Scope::from_state(&state,42,visit).is_none());
        let mut picker=Picker::default();picker.stage=Stage::Choose;picker.root_scroll=12.0;
        let ret=picker.back().unwrap();
        assert_eq!(ret.focus,activity::lobby_action_id(Action::Open));assert_eq!(ret.scroll,12.0);
        assert!(!picker.is_open());assert!(picker.back().is_none());
    }
}
