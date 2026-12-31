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
    visit: Visit, owner: SteamId, epoch: u64, connection: u64, revision: u64,
    app: AppId, lobby: u64, launch: client::StopReviewTicket,
}
impl Scope {
    pub(super) fn from_state(state: &State, app: AppId, visit: Visit) -> Option<Self> {
        let scope = Self { visit, owner: state.steam_id, epoch: state.launch_epoch,
            connection: state.connection_attempt_floor, revision: state.playing_revision, app, lobby: state.game_lobby.filter(|&id| id != 0)?,
            launch: state.stop_review_ticket(app)? };
        scope.current(state).then_some(scope)
    }
    fn current(self, state: &State) -> bool {
        self.app != 0 && self.owner != 0 && self.epoch != 0 && self.revision != 0
            && self.visit.login != 0 && self.visit.game_instance != 0
            && state.online() && state.phase == client::state::Phase::LoggedIn
            && state.account != "demo" && state.launching.is_none()
            && state.steam_id == self.owner && state.launch_epoch == self.epoch
            && state.connection_attempt_floor == self.connection
            && state.playing_revision == self.revision && state.playing == Some(self.app)
            && state.game_lobby == Some(self.lobby)
            && state.stop_review_ticket(self.app) == Some(self.launch)
    }

    // A stale scope is never authority. Only a still-visible identical local
    // visit may describe the loss of its previous confirmed room, without
    // exposing any old friend, app title or lobby identifier.
    fn room_readback(self) -> RoomReadback {
        RoomReadback {visit:self.visit,owner:self.owner,epoch:self.epoch,connection:self.connection,
            app:self.app,revision:self.revision,lobby:self.lobby}
    }
}

// Display-only projection with no actor ticket; cannot authorize an action.
#[derive(Clone, Copy)]
struct RoomReadback {visit:Visit,owner:SteamId,epoch:u64,connection:u64,app:AppId,revision:u64,lobby:u64}
impl RoomReadback {
    fn lost(self,state:&State,visit:Visit)->bool {
        self.visit==visit && self.owner==state.steam_id && self.epoch==state.launch_epoch
            && self.connection==state.connection_attempt_floor
            && (!state.online() || (state.playing==Some(self.app)
                && state.playing_revision==self.revision && state.game_lobby!=Some(self.lobby)))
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
    visible: Vec<(Action, Rect)>, frame: Option<u64>, focus: Option<Action>, ready: bool,
}
impl Presented {
    // Neutral, stable complete rows precede a new gesture. Contact can
    // remain down across frames, never across geometry/visit/target changes.
    fn observe(&mut self, frame: u64, visible: Vec<(Action, Rect)>,
        hit: Option<Action>, focus: Option<Action>, pointer: bool, neutral: bool, admit: bool) -> Option<Action> {
        if self.frame == Some(frame) {
            if !admit { self.ready = false; }
            return None;
        }
        let same = self.frame.and_then(|n| n.checked_add(1)) == Some(frame)
            && self.visible == visible;
        // Pointer clicks already carry the painter's exact row/serial/rect
        // contact. A controller hit must have the same actual focused row
        // as the preceding frame. A rejected/nonadmitted hit consumes proof.
        let stable_focus = focus == self.focus;
        let action = (same && self.ready && admit && !neutral)
            .then_some(hit).flatten().filter(|action|
                visible.iter().any(|(a, _)| a == action)
                && (pointer || (stable_focus && focus == Some(*action))));
        self.ready = admit && hit.is_none() && !visible.is_empty()
            && (neutral || (same && self.ready && (pointer || stable_focus)));
        self.visible = visible;
        self.frame = Some(frame);
        self.focus = focus;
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
enum ReturnedSubmission {
    Awaiting(LobbyInvitePending),
    Finished(LobbyInviteStatus),
}
#[derive(Clone, Copy)]
pub(super) struct Navigation { pub focus: Id, pub scroll: f32 }
#[derive(Clone, Copy)]
struct ChoiceFocus { candidate: SteamId, scroll: f32, visible: bool }

fn retain_choice_scroll(rect: Rect, clip: Rect, scroll: f32) -> Option<f32> {
    if !rect.is_finite() || !clip.is_finite() || !rect.is_positive()
        || !clip.is_positive() || rect.height() > clip.height()
        || rect.left() < clip.left() || rect.right() > clip.right() {
        return None;
    }
    let delta = if rect.top() < clip.top() { rect.top() - clip.top() }
        else if rect.bottom() > clip.bottom() { rect.bottom() - clip.bottom() }
        else { return None; };
    let next = safe_scroll(scroll + delta);
    (next != scroll).then_some(next)
}

#[derive(Default)]
pub(super) struct Picker {
    scope: Option<Scope>, stage: Stage, filter: Filter, presented: Presented,
    serial: u64, root_scroll: f32, list_scroll: f32,
    pending_nav: Option<Navigation>,
    lost_room: Option<RoomReadback>, // display-only, never a review or authority
    choice_focus: Option<ChoiceFocus>,
    returned_submission: Option<(SteamId, ReturnedSubmission)>,
}
impl Picker {
    pub(super) fn is_open(&self) -> bool { !matches!(self.stage, Stage::Closed) }
    fn change(&mut self) {
        self.presented = Presented::default();
        self.pending_nav = None;
        self.choice_focus = None;
        self.serial = self.serial.wrapping_add(1).max(1);
    }
    pub(super) fn retire(&mut self) -> bool {
        let was = self.is_open();
        self.stage = Stage::Closed; // drop the actual pending/offer
        self.scope = None;
        self.lost_room = None;
        self.returned_submission = None;
        self.filter = Filter::Online;
        self.change();
        was
    }
    pub(super) fn back(&mut self) -> Option<Navigation> {
        if !self.is_open() { return None; }
        let nav=if let Some(id)=self.stage.recipient() {
            match std::mem::replace(&mut self.stage, Stage::Choose) {
                Stage::Submitting(_, mut pending) => {
                    let returned = if pending.cancel_before_submission() {
                        ReturnedSubmission::Finished(LobbyInviteStatus::Expired)
                    } else {
                        ReturnedSubmission::Awaiting(pending)
                    };
                    self.returned_submission = Some((id, returned));
                }
                Stage::Result(_, status) => {
                    self.returned_submission = Some((id, ReturnedSubmission::Finished(status)));
                }
                _ => {}
            }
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
        (rows.iter().filter(|r|self.filter.includes(r)&&allowed_friend(state,r.id)
            &&r.name==first.name&&r.presence==first.presence)
            .take(2).count()==1).then_some(first)
    }
    fn valid_offer(&self,state:&State,id:SteamId,offer:&LobbyInviteOffer)->bool {
        self.scope.is_some_and(|s|s.current(state) && offer.recipient()==id
            && offer.app_id()==s.app && offer.lobby_id()==s.lobby && offer.is_live())
    }
    fn update_returned_submission(&mut self, state: &State, ctx: &egui::Context) -> bool {
        let Some((id, prior)) = self.returned_submission.take() else { return false };
        let was_waiting = matches!(&prior, ReturnedSubmission::Awaiting(_));
        // Display only, bound to the identical still-current visit and friend.
        // A lost friend or scope permanently retires the old result.
        if !allowed_friend(state, id) || !self.scope.is_some_and(|s| s.current(state)) {
            return true;
        }
        let next = match prior {
            ReturnedSubmission::Awaiting(mut pending) => match pending.poll_current(state) {
                Some(LobbyInviteResult::Finished(status)) => ReturnedSubmission::Finished(status),
                None if !pending.is_finished() => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(125));
                    ReturnedSubmission::Awaiting(pending)
                }
                _ => ReturnedSubmission::Finished(LobbyInviteStatus::Unknown),
            },
            other => other,
        };
        let became_available = was_waiting && matches!(&next, ReturnedSubmission::Finished(_));
        self.returned_submission = Some((id, next));
        became_available
    }
    fn returned_notice(&self, state: &State, candidates: &[Candidate]) -> Option<LobbyRow> {
        let (id, result) = self.returned_submission.as_ref()?;
        let status = match result {
            ReturnedSubmission::Awaiting(_) => t!("Submitting invitation"),
            ReturnedSubmission::Finished(status) => status_label(*status),
        };
        let label = self.recipient(state, candidates, *id)
            .map_or_else(|| status.to_owned(), |friend| format!("{}: {status}", friend.name));
        Some(LobbyRow::note(label))
    }
    fn update(&mut self,state:&State,ctx:&egui::Context,rows:&[Candidate])->Option<Navigation> {
        if let Some(id)=self.stage.recipient() && self.recipient(state,rows,id).is_none()
            && !matches!(self.stage, Stage::Result(..))
        {
            // Eligibility changed while a read, offer or submission was in
            // flight. Discard the ticket and identity text, keep a truthful
            // readable result rather than silently jumping to the list top.
            // A submitted request may already have crossed the actor boundary.
            let status=if matches!(self.stage,Stage::Submitting(..)){LobbyInviteStatus::Unknown}
                else{LobbyInviteStatus::Expired};
            self.stage=Stage::Result(id,status);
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
                self.root_scroll=safe_scroll(scroll);self.filter=Filter::Online;self.stage=Stage::Choose;
                Navigation{focus:activity::lobby_action_id(Action::Online),scroll:0.0}
            }
            Action::Online|Action::Favorites if matches!(self.stage,Stage::Choose)=>{
                self.filter=if action==Action::Online{Filter::Online}else{Filter::Favorites};
                Navigation{focus:activity::lobby_action_id(action),scroll:0.0}
            }
            Action::Choose(id) if matches!(self.stage,Stage::Choose)
                && !matches!(self.returned_submission.as_ref(), Some((_, ReturnedSubmission::Awaiting(_))))
                && self.recipient(state,candidates,id).is_some()=>{
                self.returned_submission = None;
                self.list_scroll=safe_scroll(scroll);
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
        if matches!(self.stage,Stage::Closed) {
            let mut rows = vec![LobbyRow::action(Action::Open,t!("Invite friends to lobby"))];
            rows.extend(self.returned_notice(state, candidates));
            return rows;
        }
        let mut rows=vec![LobbyRow::action(Action::Back,t!("Back")),
            LobbyRow::note(format!("{}: {}",t!("Invite friends to lobby"),game))];
        match &self.stage {
            Stage::Choose=>{
                if let Some(notice) = self.returned_notice(state, candidates) {
                    rows.push(notice);
                }
                for (action,filter,label) in [(Action::Online,Filter::Online,t!("Online friends")),
                    (Action::Favorites,Filter::Favorites,t!("Favorites"))] {
                    let text=if self.filter==filter{format!("{}  ✓",label)}else{label.to_owned()};
                    rows.push(LobbyRow::action(action,text));
                }
                let mut names=std::collections::HashMap::new();
                let mut ids=std::collections::HashMap::new();
                for r in candidates.iter().filter(|r|self.filter.includes(r)&&allowed_friend(state,r.id)){
                    *names.entry((&r.name,&r.presence)).or_insert(0usize)+=1;
                    *ids.entry(r.id).or_insert(0usize)+=1;
                }
                let mut count=0;let mut ambiguous=false;
                for r in candidates.iter().filter(|r|self.filter.includes(r)&&allowed_friend(state,r.id)){
                    if names.get(&(&r.name,&r.presence))!=Some(&1) || ids.get(&r.id)!=Some(&1){
                        ambiguous=true;continue;
                    }
                    count+=1;rows.push(LobbyRow::action(Action::Choose(r.id),format!("{}\n{}",r.name,r.presence)));
                }
                if ambiguous{rows.push(LobbyRow::note(t!("Identical friend names: use Friends to identify the recipient.")));}
                if count==0&&!ambiguous{rows.push(LobbyRow::note(t!("No eligible friends")));}
            }
            Stage::Result(id,status)=>{
                if let Some(r)=self.recipient(state,candidates,*id) {
                    rows.push(LobbyRow::note(format!("{}: {}",t!("Friend"),r.name)));
                }
                rows.push(LobbyRow::note(status_label(*status)));
            }
            stage=>{
                if let Some(r)=stage.recipient().and_then(|id|self.recipient(state,candidates,id)){
                    rows.push(LobbyRow::note(format!("{}: {}",t!("Friend"),r.name)));
                    match stage {
                        Stage::Preparing(..)=>rows.push(LobbyRow::note(t!("Checking lobby invitation"))),
                        Stage::Review(..)=>rows.push(LobbyRow::action(Action::Confirm(r.id),
                            format!("{}\n{} — {}",t!("Confirm invitation"),r.name,game))),
                        Stage::Submitting(..)=>rows.push(LobbyRow::note(t!("Submitting invitation"))),
                        _=>{}
                    }
                }
            }
        }
        rows
    }
    fn rebind_scope(
        &mut self, rows: &mut super::DrawerRows<'_>, state: &State, visit: Visit,
        scope: Option<Scope>, prior: Option<RoomReadback>, pending_return: bool,
    ) -> Option<Navigation> {
        let had_returned = self.returned_submission.is_some();
        let focused_entry = rows.focus.current == Some(activity::lobby_action_id(Action::Open));
        let was = self.retire();
        self.scope = scope;
        activity::retire_lobby_contact(rows.ui);

        if scope.is_none() && (was || pending_return || had_returned) {
            self.lost_room = prior.filter(|old| old.lost(state, visit));
        }
        // The old Open stays invalid even if Back already closed the child
        // or focus was still on the closed entry before this paint.
        (was || pending_return || focused_entry)
            .then(|| Navigation { focus: super::qa_id("friends-page"), scroll: 0.0 })
    }

    fn paint_scope_loss(&mut self, rows: &mut super::DrawerRows<'_>, state: &State, visit: Visit, real: bool) {
        if real && self.lost_room.is_some_and(|old| !old.lost(state, visit)) {
            self.lost_room = None;
        }
        if self.lost_room.is_some() && rows.active && real && rows.ui.is_visible() {
            let notice = [LobbyRow::note(status_label(LobbyInviteStatus::Denied))];
            let painted = activity::draw_lobby_rows(rows.ui, rows.focus, rows.clip, rows.span, rows.y,
                rows.s, false, rows.place, self.serial, &notice);
            rows.y = painted.end;
        }
    }

    /// Draw the real child, or the entry before ordinary Friends. No actor
    /// call on discard/extra pass, stale scope, missing target, or unready hit.
    pub(super) fn show(&mut self,rows:&mut super::DrawerRows<'_>,state:&State,
        client:&client::Client,visit:Visit,scope:Option<Scope>,candidates:&[Candidate],game:&str,
        scroll:f32,admit:bool,neutral:bool)->(bool,Option<Navigation>) {
        let ctx=rows.ui.ctx();
        let frame=ctx.cumulative_frame_nr();
        let real=ctx.current_pass_index()==0&&!ctx.will_discard();
        let mut nav=if real{self.pending_nav.take()}else{None};
        let scope=scope.filter(|s|s.current(state));
        if real && scope != self.scope {
            let prior = self.scope.map(Scope::room_readback);
            nav = self.rebind_scope(rows, state, visit, scope, prior, nav.is_some());
        }
        if scope.is_none() || scope != self.scope {
            self.paint_scope_loss(rows, state, visit, real);
            return (self.is_open(), nav);
        }
        if real && self.update_returned_submission(state, ctx) {
            // A gesture begun while the previous receipt was in flight may
            // not be replayed when a new review becomes available.
            self.presented = Presented::default();
            activity::retire_lobby_contact(rows.ui);
        }
        if real&&let Some(changed)=self.update(state,ctx,candidates){
            activity::retire_lobby_contact(rows.ui);nav=Some(changed);
        }
        // The default focus reconciler may choose an adjacent row. An exact
        // invite candidate that disappeared must instead return to its filter.
        // Do this before painting, so an old A/touch cannot act on the fallback.
        let old_choice = self.choice_focus.filter(|prior| rows.focus.current
            == Some(activity::lobby_action_id(Action::Choose(prior.candidate))));
        if real && rows.active && nav.is_none() && matches!(self.stage, Stage::Choose)
            && let Some(old) = old_choice
            && self.recipient(state, candidates, old.candidate).is_none()
        {
            self.change();
            activity::retire_lobby_contact(rows.ui);
            nav = Some(Navigation { focus: activity::lobby_action_id(
                if self.filter == Filter::Online { Action::Online } else { Action::Favorites }),
                scroll: 0.0 });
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
                // Same exact recipient if it still exists; a vanished
                // recipient falls back to its filter, not a different friend.
                let fallback=if matches!(self.stage,Stage::Choose) {
                    if self.filter==Filter::Online {Action::Online}else{Action::Favorites}
                }else{Action::Back};
                target.focus=activity::lobby_action_id(fallback);target.scroll=0.0;
            }
        }
        if real && rows.active && matches!(self.stage, Stage::Choose) {
            let remembered = old_choice.filter(|prior| rows.focus.exists(
                activity::lobby_action_id(Action::Choose(prior.candidate))));
            if nav.is_none() && admit
                && let Some(prior) = remembered.filter(|p| p.visible && p.scroll == scroll)
                && let Some((rect, _)) = rows.focus.focused()
                && let Some(scroll) = retain_choice_scroll(rect, rows.clip.intersect(rows.ui.clip_rect()), scroll)
            {
                self.presented = Presented::default();
                activity::retire_lobby_contact(rows.ui);
                nav = Some(Navigation { focus: activity::lobby_action_id(
                    Action::Choose(prior.candidate)), scroll });
            }
            self.choice_focus = if nav.is_none() {
                painted.visible.iter().find_map(|(action, _)| {
                    let Action::Choose(candidate) = *action else { return None; };
                    (rows.focus.current == Some(activity::lobby_action_id(*action)))
                        .then_some(ChoiceFocus { candidate, scroll, visible: true })
                }).or_else(|| remembered.map(|p| ChoiceFocus {
                    visible: false, scroll, ..p
                }))
            } else { None };
        }
        if real&&nav.is_none(){
            let focus=painted.visible.iter().find(|(action,_)|
                rows.focus.current==Some(activity::lobby_action_id(*action))).map(|(action,_)|*action);
            let (pointer,released)=rows.ui.input(|i| (
                i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released(),
                i.pointer.any_released(),
            ));
            let allowed=rows.active&&admit&&!(released&&painted.hit.is_none());
            let action=self.presented.observe(frame,painted.visible,painted.hit,focus,pointer,
                neutral&&allowed,allowed);
            if let Some(action)=action{
                nav=self.apply(state,client,ctx,candidates,action,scroll);
                if nav.is_some(){activity::retire_lobby_contact(rows.ui);}
            }
        }
        if nav.is_some(){ctx.request_repaint();}
        (before||self.is_open(),nav)
    }
}
fn safe_scroll(value:f32)->f32{if value.is_finite(){value.max(0.0)}else{0.0}}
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
        assert_eq!(gate.observe(1,one.clone(),Some(a),Some(a),false,false,true),None);
        assert_eq!(gate.observe(1,one.clone(),Some(a),Some(a),false,true,true),None);
        assert_eq!(gate.observe(2,one.clone(),None,Some(a),false,true,true),None);
        assert_eq!(gate.observe(3,one.clone(),Some(b),Some(a),false,false,true),None);
        assert_eq!(gate.observe(4,vec![(a,rect.translate(vec2(0.0,1.0)))],Some(a),Some(a),false,false,true),None);
        assert_eq!(gate.observe(5,one.clone(),Some(a),Some(a),false,false,true),None);
        assert_eq!(gate.observe(6,one.clone(),None,Some(a),false,true,true),None);
        assert_eq!(gate.observe(7,one.clone(),None,Some(a),false,false,true),None);
        assert_eq!(gate.observe(8,one.clone(),Some(a),Some(a),false,false,true),Some(a));
        assert_eq!(gate.observe(8,one.clone(),Some(a),Some(a),false,false,true),None);
        assert_eq!(gate.observe(11,one,Some(a),Some(a),false,false,true),None);
    }
    #[test]
    fn w52_native_lobby_nonadmitted_cross_focus_and_wrong_hit_require_new_neutral() {
        let mut gate=Presented::default();
        let a=Action::Choose(20);let b=Action::Choose(21);
        let rect=Rect::from_min_size(pos2(0.0,0.0),vec2(320.0,80.0));
        let both=vec![(a,rect),(b,rect.translate(vec2(0.,80.)))];
        let mut frame=0;
        let mut next=|hit,focus,pointer,neutral,admit| {
            frame+=1;gate.observe(frame,both.clone(),hit,focus,pointer,neutral,admit)
        };
        assert_eq!(next(None,Some(a),false,true,true),None);
        assert_eq!(next(None,Some(a),false,false,false),None);
        assert_eq!(next(Some(a),Some(a),false,false,true),None);
        assert_eq!(next(None,Some(a),false,true,true),None);
        assert_eq!(next(Some(b),Some(b),false,false,true),None);
        assert_eq!(next(Some(b),Some(b),false,false,true),None);
        assert_eq!(next(None,Some(b),false,true,true),None);
        assert_eq!(next(Some(b),Some(b),false,false,true),Some(b));
        assert_eq!(next(Some(b),Some(b),false,false,true),None);
        // Genuine pointer on a different fully present exact contact remains
        // possible, but the painter is still the contact authority.
        assert_eq!(next(None,Some(a),false,true,true),None);
        assert_eq!(next(Some(b),Some(b),true,false,true),Some(b));
        assert_eq!(next(Some(a),Some(a),true,false,true),None);
    }
    #[test]
    fn m24k_visible_invite_anchor_reveals_only_same_row_and_never_chases_oversize() {
        let clip = Rect::from_min_size(pos2(5.0, 10.0), vec2(300.0, 200.0));
        let row = Rect::from_min_size(pos2(5.0, 65.0), vec2(300.0, 50.0));
        assert_eq!(retain_choice_scroll(row, clip, 350.0), None);
        assert_eq!(retain_choice_scroll(row.translate(vec2(0.0, 120.0)), clip, 350.0), Some(375.0));
        assert_eq!(retain_choice_scroll(row.translate(vec2(0.0, -80.0)), clip, 350.0), Some(325.0));
        let reflow = Rect::from_min_size(row.min, vec2(300.0, 220.0));
        assert_eq!(retain_choice_scroll(reflow, clip, 350.0), None);
    }

    #[test]
    fn w52_native_lobby_retired_room_reason_is_current_display_only() {
        let visit=Visit{drawer:1,visit:2,page:3,login:4,game_instance:5,wake:6,viewport:ViewportId::ROOT};
        let mut state=State::default();
        state.steam_id=7;state.launch_epoch=9;state.connection_attempt_floor=11;
        state.playing=Some(42);state.playing_revision=3;state.game_lobby=Some(55);
        state.phase=client::state::Phase::LoggedIn;state.account="synthetic".into();
        state.link=client::Link::Online;
        let old=RoomReadback{visit,owner:7,epoch:9,connection:11,app:42,revision:3,lobby:55};
        assert!(!old.lost(&state,visit));
        assert!(Scope::from_state(&state,42,visit).is_none(),"display receipt is not a stop-review ticket");
        state.game_lobby=None;
        assert!(old.lost(&state,visit));
        state.game_lobby=Some(55);
        state.link=client::Link::Offline;state.playing=None;
        assert!(old.lost(&state,visit),"known offline can explain lost room without retaining old title");
        assert!(!old.lost(&state,Visit{game_instance:6,..visit}));
        state.connection_attempt_floor=12;
        assert!(!old.lost(&state,visit),"new transport must not inherit old room");
        state.connection_attempt_floor=11;state.steam_id=8;
        assert!(!old.lost(&state,visit),"different owner must not inherit old room");
    }

    #[test]
    fn w53_closed_lobby_scope_loss_retires_returned_status_and_focused_entry() {
        use crate::test_textures::FrameTextures;
        use super::super::{DrawerRows, Focus, Place, Theme};

        let visit = Visit { drawer: 1, visit: 2, page: 3, login: 4,
            game_instance: 5, wake: 6, viewport: ViewportId::ROOT };
        let prior = RoomReadback { visit, owner: 7, epoch: 9, connection: 11,
            app: 42, revision: 3, lobby: 55 };
        let mut state = State::default();
        state.steam_id = prior.owner;
        state.launch_epoch = prior.epoch;
        state.connection_attempt_floor = prior.connection;
        state.playing = Some(prior.app);
        state.playing_revision = prior.revision;
        state.phase = client::state::Phase::LoggedIn;
        state.account = "synthetic".into();
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let theme = Theme::daylight();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();

        // A synthetic display receipt has no actor ticket. Exercise the same
        // transition and actual note painter that Picker::show uses.
        for (returned, focused, offline, same_visit) in [
            (true, false, true, true), (false, true, false, true),
            (true, true, false, true), (true, true, true, false),
        ] {
            state.link = if offline { client::Link::Offline } else { client::Link::Online };
            state.game_lobby = offline.then_some(prior.lobby);
            let current_visit = if same_visit { visit } else { Visit { visit: 77, ..visit } };
            let mut picker = Picker::default();
            if returned {
                picker.returned_submission = Some((20, ReturnedSubmission::Finished(LobbyInviteStatus::TransportSubmitted)));
            }
            let mut focus = Focus::default();
            focus.current = focused.then(|| activity::lobby_action_id(Action::Open));
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: rect,
                    span: rect.x_range(), y: 30.0, s: 1.0, active: true, place: Place::Page, open_style: true };
                let nav = picker.rebind_scope(&mut rows, &state, current_visit, None, Some(prior), false);
                picker.paint_scope_loss(&mut rows, &state, current_visit, true);
                result = Some((nav.map(|nav| (nav.focus, nav.scroll)), rows.y));
            });
            textures.finish(&mut out);
            let (nav, end) = result.unwrap();
            assert_eq!(nav, focused.then(|| (super::super::qa_id("friends-page"), 0.0)));
            assert_eq!(picker.lost_room.is_some(), returned && same_visit);
            assert!(picker.returned_submission.is_none() && picker.scope.is_none() && !picker.is_open());
            assert_eq!(end > 30.0, returned && same_visit);
            let unavailable = status_label(LobbyInviteStatus::Denied);
            let submitted = status_label(LobbyInviteStatus::TransportSubmitted);
            let note = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(note.iter().any(|text| *text == unavailable), returned && same_visit);
            assert!(!note.iter().any(|text| text.contains(submitted)));
        }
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
        picker.stage=Stage::Result(20,LobbyInviteStatus::Expired);
        picker.list_scroll=127.;
        let ret=picker.back().unwrap();
        assert_eq!(ret.focus,activity::lobby_action_id(Action::Choose(20)));
        assert_eq!(ret.scroll,127.);
        assert!(matches!(picker.stage,Stage::Choose));
        assert!(matches!(picker.returned_submission,
            Some((20, ReturnedSubmission::Finished(LobbyInviteStatus::Expired)))));
        picker.retire();
        assert!(picker.returned_submission.is_none());
        assert_eq!(safe_scroll(f32::NAN),0.0);
    }
}
