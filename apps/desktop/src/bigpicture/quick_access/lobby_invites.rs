//! Native QAM Friends child, owning only a volatile typed actor review.
use client::{LobbyInviteOffer, LobbyInvitePending, LobbyInviteResult, LobbyInviteStatus, State};
use egui::{Id, Rect, ViewportId};
use i18n::t;
use model::{AppId, SteamId};
use std::hash::{BuildHasher, RandomState};
use super::super::steam_ui::qam::activity::{self, LobbyAction as Action, LobbyRow};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Visit {
    pub drawer: u64, pub visit: u64, pub page: u64, pub login: u64,
    pub game_instance: u64, pub wake: u64, pub viewport: ViewportId,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum LaunchTicket {
    Live(client::StopReviewTicket),
    #[cfg(test)]
    Test(u64),
}
impl LaunchTicket {
    fn current(self, state: &State, app: AppId) -> bool {
        match self {
            Self::Live(ticket) => state.stop_review_ticket(app) == Some(ticket),
            #[cfg(test)]
            Self::Test(id) => id != 0 && state.playing == Some(app),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Scope {
    visit: Visit, owner: SteamId, epoch: u64, connection: u64, revision: u64,
    app: AppId, lobby: u64, launch: LaunchTicket,
}
impl Scope {
    pub(super) fn from_state(state: &State, app: AppId, visit: Visit) -> Option<Self> {
        let scope = Self { visit, owner: state.steam_id, epoch: state.launch_epoch,
            connection: state.connection_attempt_floor, revision: state.playing_revision, app, lobby: state.game_lobby.filter(|&id| id != 0)?,
            launch: LaunchTicket::Live(state.stop_review_ticket(app)?) };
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
            && self.launch.current(state, self.app)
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
    label_hasher: RandomState,
    labels: Vec<(Action, u64, bool)>,
}
impl Presented {
    fn label_stamp(&self, candidate: &Candidate, game: Option<&str>) -> u64 {
        // Keep only a private, salted presentation stamp, never the displayed
        // friend text. SteamId and the actor's opaque offer still own authority.
        self.label_hasher.hash_one((&candidate.name, &candidate.presence, game))
    }

    fn observe_labels(
        &mut self, frame: u64, mut labels: Vec<(Action, u64, bool)>,
        hit: Option<Action>, neutral: bool, admit: bool,
    ) -> bool {
        if self.frame == Some(frame) {
            if !admit { self.labels.clear(); }
            return false;
        }
        let adjacent = self.frame.and_then(|n| n.checked_add(1)) == Some(frame);
        let mut hit_current = true;
        for (action, stamp, ready) in &mut labels {
            let continued = adjacent && self.labels.contains(&(*action, *stamp, true));
            if hit == Some(*action) { hit_current = continued; }
            // Changing back to the original text while contact is still held
            // must not make the original gesture usable again.
            *ready = admit && hit.is_none() && (neutral || continued);
        }
        self.labels = labels;
        hit_current
    }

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
enum PendingInvite {
    Live(LobbyInvitePending),
    #[cfg(test)]
    Test(test_support::TestPending),
}
impl PendingInvite {
    fn cancel_before_submission(&mut self) -> bool {
        match self {
            Self::Live(pending) => pending.cancel_before_submission(),
            #[cfg(test)]
            Self::Test(pending) => pending.cancel_before_submission(),
        }
    }
    fn poll_current(&mut self, state: &State) -> Option<LobbyInviteResult> {
        match self {
            Self::Live(pending) => pending.poll_current(state),
            #[cfg(test)]
            Self::Test(pending) => pending.poll_current(state),
        }
    }
    fn is_finished(&self) -> bool {
        match self {
            Self::Live(pending) => pending.is_finished(),
            #[cfg(test)]
            Self::Test(pending) => pending.is_finished(),
        }
    }
}
#[derive(Default)]
enum Stage {
    #[default] Closed, Choose,
    Preparing(SteamId, PendingInvite), Review(SteamId, LobbyInviteOffer),
    Submitting(SteamId, PendingInvite), Result(SteamId, LobbyInviteStatus),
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
    Awaiting(PendingInvite),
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
    #[cfg(test)]
    prepare_rejection: Option<test_support::PrepareRejection>,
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
    fn filter_action(&self) -> Action {
        if self.filter == Filter::Online { Action::Online } else { Action::Favorites }
    }
    fn awaiting_returned_submission(&self) -> bool {
        matches!(self.returned_submission, Some((_, ReturnedSubmission::Awaiting(_))))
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
            if self.awaiting_returned_submission() {
                Navigation { focus: activity::lobby_action_id(self.filter_action()), scroll: 0.0 }
            } else {
                Navigation { focus: activity::lobby_action_id(Action::Choose(id)), scroll:self.list_scroll }
            }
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
            let status = match std::mem::take(&mut self.stage) {
                Stage::Submitting(_, mut pending) => {
                    if pending.cancel_before_submission() {
                        LobbyInviteStatus::Expired
                    } else if let Some(LobbyInviteResult::Finished(status)) = pending.poll_current(state) {
                        status
                    } else {
                        LobbyInviteStatus::Unknown
                    }
                }
                _ => LobbyInviteStatus::Expired,
            };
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
                && !self.awaiting_returned_submission()
                && self.recipient(state,candidates,id).is_some()=>{
                self.returned_submission = None;
                self.list_scroll=safe_scroll(scroll);
                let wake=ctx.clone();
                // Read-only actor proof, never send.
                let prepare = || client.try_prepare_lobby_invite(state, id, move || wake.request_repaint());
                #[cfg(not(test))]
                let prepared = prepare();
                #[cfg(test)]
                let prepared = match &mut self.prepare_rejection {
                    Some(rejection) => Err(rejection.reject(id)),
                    None => prepare(),
                };
                self.stage=match prepared{
                    Ok(pending)=>Stage::Preparing(id,PendingInvite::Live(pending)),Err(result)=>Stage::Result(id,prepare_failure(result)),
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
                    Ok(pending)=>Stage::Submitting(id,PendingInvite::Live(pending)),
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
                let awaiting = self.awaiting_returned_submission();
                let mut count=0;let mut ambiguous=false;
                for r in candidates.iter().filter(|r|self.filter.includes(r)&&allowed_friend(state,r.id)){
                    if names.get(&(&r.name,&r.presence))!=Some(&1) || ids.get(&r.id)!=Some(&1){
                        ambiguous=true;continue;
                    }
                    count+=1;
                    let text=format!("{}\n{}",r.name,r.presence);
                    rows.push(if awaiting {
                        LobbyRow::note(text)
                    } else {
                        LobbyRow::action(Action::Choose(r.id), text)
                    });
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
            && (self.awaiting_returned_submission() || self.recipient(state, candidates, old.candidate).is_none())
        {
            self.change();
            activity::retire_lobby_contact(rows.ui);
            nav = Some(Navigation { focus: activity::lobby_action_id(self.filter_action()),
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
                    self.filter_action()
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
            let stamps = painted.visible.iter().filter_map(|(action, _)| {
                let (id, game) = match *action {
                    Action::Choose(id) => (id, None),
                    Action::Confirm(id) => (id, Some(game)),
                    _ => return None,
                };
                // This row was built from a unique eligible candidate by model().
                let candidate = candidates.iter().find(|candidate| candidate.id == id
                    && self.filter.includes(candidate))?;
                Some((*action, self.presented.label_stamp(candidate, game), false))
            }).collect();
            let label_current = self.presented.observe_labels(
                frame, stamps, painted.hit, neutral && allowed, allowed,
            );
            let action=self.presented.observe(frame,painted.visible,painted.hit,focus,pointer,
                neutral&&allowed,allowed);
            if let Some(action)=action.filter(|_| label_current){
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

    fn invite_picker_fixture() -> (Visit, State, Scope, Vec<Candidate>) {
        let visit = Visit {
            drawer: 1, visit: 2, page: 3, login: 4,
            game_instance: 5, wake: 6, viewport: ViewportId::ROOT,
        };
        let mut state = State::default();
        state.steam_id = 7;
        state.launch_epoch = 9;
        state.connection_attempt_floor = 11;
        state.playing = Some(42);
        state.playing_revision = 3;
        state.game_lobby = Some(55);
        state.phase = client::state::Phase::LoggedIn;
        state.account = "synthetic".into();
        state.link = client::Link::Online;
        for id in [20, 21] {
            state.friends.insert(id, model::Relationship::Friend);
            state.personas.insert(id, model::Persona { steam_id: id, ..Default::default() });
        }
        let scope = Scope {
            visit, owner: 7, epoch: 9, connection: 11, revision: 3,
            app: 42, lobby: 55, launch: LaunchTicket::Test(1),
        };
        assert!(scope.current(&state));

        let candidates = vec![
            Candidate { id: 20, name: "Alice".into(), presence: "Online".into(), online: true, favorite: true },
            Candidate { id: 21, name: "Bob".into(), presence: "Online".into(), online: true, favorite: false },
        ];
        (visit, state, scope, candidates)
    }


    #[test]
    fn m42m_lobby_same_name_replacement_and_room_switch_reject_old_return() {
        use crate::test_textures::FrameTextures;
        use super::super::{DrawerRows, Focus, Place, Theme};

        let (visit, mut state, original, candidates) = invite_picker_fixture();
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(cmd_tx);
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let theme = Theme::daylight();
        let open = activity::lobby_action_id(Action::Open);
        let online = activity::lobby_action_id(Action::Online);
        let old = activity::lobby_action_id(Action::Choose(20));
        let new = activity::lobby_action_id(Action::Choose(21));
        let back = activity::lobby_action_id(Action::Back);
        let friends = super::super::qa_id("friends-page");
        let submitted = status_label(LobbyInviteStatus::TransportSubmitted);
        let mut focus = Focus::default();
        let mut time = 1.0;
        let mut step = |picker: &mut Picker, focus: &mut Focus, state: &State,
                        scope: Scope, choices: &[Candidate], pressed: bool, admit: bool| {
            time += 0.02;
            let mut observed = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(time), focused: true,
                    ..Default::default() },
                |ui| {
                    focus.begin(ui, None, pressed);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus, clip: screen, span: screen.x_range(),
                        y: 30.0, s: 1.0, active: true, place: Place::Page, open_style: true,
                    };
                    let (owns, nav) = picker.show(&mut rows, state, &client, visit, Some(scope),
                        choices, "FixtureGame", 0.0, admit, admit && !pressed);
                    observed = Some((owns, nav.map(|n| n.focus),
                        rows.focus.exists(old), rows.focus.exists(new)));
                });
            textures.finish(&mut out);
            let texts = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            }).collect::<Vec<_>>();
            (observed.unwrap(), texts)
        };

        // The old result can return to its exact candidate only while that
        // candidate exists. An identical label on id 21 is not the old row.
        let replacement = vec![Candidate {
            id: 21, name: candidates[0].name.clone(), presence: candidates[0].presence.clone(),
            online: true, favorite: true,
        }];
        let mut picker = Picker {
            scope: Some(original), stage: Stage::Result(20, LobbyInviteStatus::Expired),
            list_scroll: 90.0, ..Default::default()
        };
        let original_back = picker.back().unwrap();
        assert_eq!((original_back.focus, original_back.scroll), (old, 90.0));
        focus.current = Some(old);
        let ((owns, nav, has_old, has_new), _) =
            step(&mut picker, &mut focus, &state, original, &replacement, true, false);
        assert!(owns && !has_old && has_new);
        assert_eq!(nav, Some(online), "Back falls to the real filter, never to a same-name replacement");
        assert!(matches!(picker.stage, Stage::Choose));

        // A genuine already-handed-off test receipt remains attached to the
        // old room even when Back leaves its progress view before delivery.
        let (pending, actor) = test_support::TestPending::pair(original, 20);
        assert!(actor.handoff());
        picker.stage = Stage::Submitting(20, PendingInvite::Test(pending));
        assert_eq!(picker.back().unwrap().focus, online);
        focus.current = Some(online);
        state.game_lobby = Some(56);
        let switched = Scope { lobby: 56, ..original };
        actor.finish(LobbyInviteResult::Finished(LobbyInviteStatus::TransportSubmitted));
        let ((_, nav, _, _), texts) =
            step(&mut picker, &mut focus, &state, switched, &replacement, true, false);
        assert_eq!(nav, Some(friends));
        assert!(!picker.is_open() && picker.returned_submission.is_none());
        assert!(!texts.iter().any(|s| s.contains(submitted)));

        // Neither the held/blocked input nor the late old receipt can reopen
        // the picker. A new neutral frame and distinct input work normally.
        focus.current = Some(open);
        let ((owns, nav, _, _), texts) =
            step(&mut picker, &mut focus, &state, switched, &replacement, true, false);
        assert!(!owns && nav.is_none());
        assert!(!texts.iter().any(|s| s.contains(submitted)));
        let _ = step(&mut picker, &mut focus, &state, switched, &replacement, false, true);
        let ((owns, nav, _, _), _) =
            step(&mut picker, &mut focus, &state, switched, &replacement, true, true);
        assert!(owns && matches!(picker.stage, Stage::Choose));
        assert_eq!(nav, Some(online));

        picker.prepare_rejection = Some(test_support::PrepareRejection::new(21));
        focus.current = Some(online);
        let _ = step(&mut picker, &mut focus, &state, switched, &replacement, false, true);
        focus.current = Some(new);
        let _ = step(&mut picker, &mut focus, &state, switched, &replacement, false, true);
        let ((_, nav, has_old, has_new), texts) =
            step(&mut picker, &mut focus, &state, switched, &replacement, true, true);
        assert!(!has_old && has_new);
        assert_eq!(nav, Some(back));
        assert!(matches!(picker.stage, Stage::Result(21, LobbyInviteStatus::QueueRejected)));
        assert!(!texts.iter().any(|s| s.contains(submitted)));
        assert_eq!(picker.prepare_rejection.as_ref().unwrap().calls(), 1);
        assert!(cmd_rx.try_recv().is_err(), "the fixture sent no actor command");
    }

    #[test]
    fn w53_m46q_same_friend_rapid_room_revisit_does_not_restore_old_result_or_intent() {
        use crate::test_textures::FrameTextures;
        use super::super::{DrawerRows, Focus, Place, Theme};

        let (visit, mut state, first, choices) = invite_picker_fixture();
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(cmd_tx);
        let ctx = egui::Context::default();
        ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let theme = Theme::daylight();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let open = activity::lobby_action_id(Action::Open);
        let online = activity::lobby_action_id(Action::Online);
        let alice = activity::lobby_action_id(Action::Choose(20));
        let friends = super::super::qa_id("friends-page");
        let mut focus = Focus::default();
        let mut time = 1.0;
        let (old_pending, old_reply) = test_support::TestPending::pair(first, 20);
        assert!(old_reply.handoff());
        let mut picker = Picker {
            scope: Some(first),
            stage: Stage::Submitting(20, PendingInvite::Test(old_pending)),
            ..Default::default()
        };
        assert_eq!(picker.back().unwrap().focus, online);
        let mut step = |picker: &mut Picker, focus: &mut Focus, state: &State,
                        scope: Scope, pressed: bool, admit: bool| {
            time += 0.02;
            let mut nav = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(time), focused: true,
                    ..Default::default() },
                |ui| {
                    focus.begin(ui, None, pressed);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus, clip: screen, span: screen.x_range(),
                        y: 30.0, s: 1.0, active: true, place: Place::Page, open_style: true,
                    };
                    nav = picker.show(&mut rows, state, &client, visit, Some(scope),
                        &choices, "FixtureGame", 0.0, admit, admit && !pressed).1.map(|n| n.focus);
                },
            );
            textures.finish(&mut out);
            let texts: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            }).collect();
            (nav, texts)
        };

        focus.current = Some(online);
        let (_, old_texts) = step(&mut picker, &mut focus, &state, first, false, true);
        assert!(old_texts.iter().any(|text| text.contains(t!("Submitting invitation"))));
        assert!(!focus.exists(alice), "the in-flight result still owns the old row");

        state.game_lobby = Some(56);
        let second = Scope { lobby: 56, ..first };
        let (nav, switched) = step(&mut picker, &mut focus, &state, second, true, false);
        assert_eq!(nav, Some(friends));
        assert!(!switched.iter().any(|text| text.contains(t!("Submitting invitation"))));
        assert!(picker.returned_submission.is_none() && !picker.is_open());

        old_reply.finish(LobbyInviteResult::Finished(LobbyInviteStatus::TransportSubmitted));
        state.game_lobby = Some(first.lobby);
        focus.current = Some(open);
        let (nav, revisited) = step(&mut picker, &mut focus, &state, first, true, true);
        assert_eq!(nav, Some(friends));
        assert!(!picker.is_open() && picker.returned_submission.is_none());
        assert!(!revisited.iter().any(|text|
            text.contains(status_label(LobbyInviteStatus::TransportSubmitted))));

        let (nav, _) = step(&mut picker, &mut focus, &state, first, true, true);
        assert!(nav.is_none() && !picker.is_open(), "held input must not reopen the picker");
        let _ = step(&mut picker, &mut focus, &state, first, false, true);
        let (nav, _) = step(&mut picker, &mut focus, &state, first, true, true);
        assert_eq!(nav, Some(online));
        assert!(matches!(picker.stage, Stage::Choose));

        picker.prepare_rejection = Some(test_support::PrepareRejection::new(20));
        // The host applies the fresh branch's queued focus after its first paint.
        focus.current = Some(online);
        let (nav, _) = step(&mut picker, &mut focus, &state, first, false, true);
        assert_eq!(nav, Some(online));
        assert_eq!(picker.prepare_rejection.as_ref().unwrap().calls(), 0);
        focus.current = Some(alice);
        let (_, ready) = step(&mut picker, &mut focus, &state, first, false, true);
        assert!(focus.exists(alice));
        assert!(!ready.iter().any(|text|
            text.contains(status_label(LobbyInviteStatus::TransportSubmitted))));
        let (nav, _) = step(&mut picker, &mut focus, &state, first, true, true);
        assert_eq!(nav, Some(activity::lobby_action_id(Action::Back)));
        assert!(matches!(picker.stage, Stage::Result(20, LobbyInviteStatus::QueueRejected)));
        assert_eq!(picker.prepare_rejection.as_ref().unwrap().calls(), 1);
        assert!(cmd_rx.try_recv().is_err(), "the fake fixture must emit zero actor commands");
    }

    #[test]
    fn m43r_lobby_label_continuity_needs_neutral_after_a_held_swap() {
        let a = Action::Choose(20);
        let b = Action::Choose(21);
        let mut gate = Presented::default();
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 80.0));
        let visible = vec![(a, rect), (b, rect.translate(vec2(0.0, 80.0)))];
        let restored = Candidate { id: 20, name: "Twin".into(), presence: "Online".into(),
            online: true, favorite: true };
        let swapped = Candidate { name: restored.name.clone(), presence: "Away".into(), ..restored };
        let mut next = |frame, first: &Candidate, hit, pointer, neutral| {
            let other = Candidate { id: 21, name: "Twin".into(),
                presence: if first.presence == "Online" { "Away" } else { "Online" }.into(),
                online: true, favorite: true };
            let labels = vec![(a, gate.label_stamp(first, None), false),
                (b, gate.label_stamp(&other, None), false)];
            let label_current = gate.observe_labels(frame, labels, hit, neutral, true);
            gate.observe(frame, visible.clone(), hit, Some(a), pointer, neutral, true)
                .filter(|_| label_current)
        };
        assert_eq!(next(1, &restored, None, false, true), None);
        assert_eq!(next(2, &restored, None, true, false), None);
        assert_eq!(next(3, &swapped, None, true, false), None);
        assert_eq!(next(4, &restored, Some(a), true, false), None,
            "unchanged positions and restored text do not revive held contact");
        assert_eq!(next(5, &restored, None, false, true), None);
        assert_eq!(next(6, &swapped, Some(a), false, false), None,
            "the controller cannot select the old same-name discriminator");
        assert_eq!(next(7, &swapped, None, false, true), None);
        assert_eq!(next(8, &swapped, Some(a), false, false), Some(a));
    }

    #[test]
    fn m43r_lobby_same_name_status_swap_blocks_old_confirm_and_keeps_back_target() {
        use crate::test_textures::FrameTextures;
        use super::super::{DrawerRows, Focus, Place, Theme};

        let (visit, state, scope, mut candidates) = invite_picker_fixture();
        for candidate in &mut candidates { candidate.name = "Twin".into(); }
        candidates[1].presence = "Away".into();
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(cmd_tx);
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let theme = Theme::daylight();
        let selected = activity::lobby_action_id(Action::Choose(20));
        let mut focus = Focus::default();
        focus.current = Some(selected);
        let mut picker = Picker { scope: Some(scope), stage: Stage::Choose,
            prepare_rejection: Some(test_support::PrepareRejection::new(20)),
            ..Default::default() };
        let mut now = 1.0;
        let mut step = |picker: &mut Picker, focus: &mut Focus, choices: &[Candidate], pressed, admit| {
            now += 0.02;
            let mut seen = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, time: Some(now), ..Default::default()
            }, |ui| {
                focus.begin(ui, None, pressed);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus, clip: screen, span: screen.x_range(),
                    y: 30.0, s: 1.0, active: true, place: Place::Page, open_style: true,
                };
                let (_, nav) = picker.show(&mut rows, &state, &client, visit, Some(scope),
                    choices, "FixtureGame", 0.0, admit, admit && !pressed);
                seen = Some((nav.map(|n| n.focus), rows.focus.focused().map(|(rect, _)| rect)));
            });
            textures.finish(&mut out);
            seen.unwrap()
        };

        let before = step(&mut picker, &mut focus, &candidates, false, true);
        candidates[0].presence = "Away".into();
        candidates[1].presence = "Online".into();
        let stale = step(&mut picker, &mut focus, &candidates, true, true);
        assert!(before.1.is_some());
        assert_eq!(before.1, stale.1, "the actionable row did not move");
        assert!(stale.0.is_none() && matches!(picker.stage, Stage::Choose));
        assert_eq!(picker.prepare_rejection.as_ref().unwrap().calls(), 0);

        let _ = step(&mut picker, &mut focus, &candidates, false, true);
        let fresh = step(&mut picker, &mut focus, &candidates, true, true);
        assert_eq!(fresh.0, Some(activity::lobby_action_id(Action::Back)));
        assert!(matches!(picker.stage, Stage::Result(20, LobbyInviteStatus::QueueRejected)));
        let ret = picker.back().unwrap();
        assert_eq!(ret.focus, selected);
        focus.current = Some(ret.focus);
        let back = step(&mut picker, &mut focus, &candidates, true, false);
        assert_eq!(back.0, Some(selected));
        assert_eq!(picker.prepare_rejection.as_ref().unwrap().calls(), 1);
        assert!(cmd_rx.try_recv().is_err());
    }

    #[test]
    fn w53_lobby_invite_prepare_rejections_are_distinct_and_scope_bound() {
        let (_, mut state, scope, candidates) = invite_picker_fixture();
        let ctx = egui::Context::default();
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(cmd_tx);
        let mut picker = Picker {
            scope: Some(scope),
            stage: Stage::Choose,
            ..Default::default()
        };

        // The Picker fixture's synthetic presentation proof is not opaque
        // actor launch evidence. The actual client denies before enqueueing.
        assert!(state.stop_review_ticket(42).is_none());
        let denied = picker.apply(&state, &client, &ctx, &candidates, Action::Choose(20), 0.0);
        assert_eq!(
            denied.map(|nav| (nav.focus, nav.scroll)),
            Some((activity::lobby_action_id(Action::Back), 0.0))
        );
        assert!(matches!(picker.stage, Stage::Result(20, LobbyInviteStatus::Denied)));
        assert!(cmd_rx.try_recv().is_err());

        // Stale generation and absent recipient never reach the explicit
        // queue-refusal fixture. A new valid choice observes that result once.
        picker.stage = Stage::Choose;
        picker.prepare_rejection = Some(test_support::PrepareRejection::new(20));
        state.playing_revision += 1;
        assert!(picker.apply(&state, &client, &ctx, &candidates, Action::Choose(20), 0.0).is_none());
        state.playing_revision -= 1;
        assert!(picker.apply(&state, &client, &ctx, &candidates, Action::Choose(22), 0.0).is_none());
        assert_eq!(picker.prepare_rejection.as_ref().unwrap().calls(), 0);
        assert!(picker.apply(&state, &client, &ctx, &candidates, Action::Choose(20), 0.0).is_some());
        assert!(matches!(picker.stage, Stage::Result(20, LobbyInviteStatus::QueueRejected)));
        assert!(picker.apply(&state, &client, &ctx, &candidates, Action::Choose(20), 0.0).is_none());
        assert_eq!(picker.prepare_rejection.take().unwrap().calls(), 1);
        assert!(cmd_rx.try_recv().is_err());
    }

    #[test]
    fn m54g_double_back_reentry_preserves_inflight_lock_until_distinct_current_choice() {
        let (_, state, scope, candidates) = invite_picker_fixture();
        let ctx = egui::Context::default();
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(cmd_tx);
        let open = activity::lobby_action_id(Action::Open);
        let online = activity::lobby_action_id(Action::Online);
        let back = activity::lobby_action_id(Action::Back);
        let select = Action::Choose(20);
        let select_id = activity::lobby_action_id(select);

        // A previously handed-off request survives closing its progress
        // and then its list. Reopening the same room cannot make a second
        // request eligible while that result is still pending.
        let (pending, actor) = test_support::TestPending::pair(scope, 20);
        assert!(actor.handoff());
        let mut picker = Picker {
            scope: Some(scope), stage: Stage::Submitting(20, PendingInvite::Test(pending)),
            root_scroll: 38.0, list_scroll: 96.0,
            prepare_rejection: Some(test_support::PrepareRejection::new(20)),
            ..Default::default()
        };
        let nav = picker.back().unwrap();
        assert_eq!((nav.focus, nav.scroll), (online, 0.0));
        assert!(picker.awaiting_returned_submission());
        let nav = picker.back().unwrap();
        assert_eq!((nav.focus, nav.scroll), (open, 38.0));
        assert!(!picker.is_open());
        assert!(picker.awaiting_returned_submission(), "closing the list must not forget an in-flight result");
        assert!(!picker.update_returned_submission(&state, &ctx));
        assert!(picker.awaiting_returned_submission());
        // Reopening is explicit; the selected filter, not a different
        // friend's identically named row, owns the initial navigation.
        let nav = picker.apply(&state, &client, &ctx, &candidates, Action::Open, 38.0).unwrap();
        assert_eq!((nav.focus, nav.scroll), (online, 0.0));
        assert!(matches!(picker.stage, Stage::Choose));
        for action in [select, Action::Choose(21), Action::Confirm(20)] {
            assert!(picker.apply(&state, &client, &ctx, &candidates, action, 0.0).is_none());
        }
        assert_eq!(picker.prepare_rejection.as_ref().unwrap().calls(), 0);

        actor.finish(LobbyInviteResult::Finished(LobbyInviteStatus::TransportSubmitted));
        assert!(picker.update_returned_submission(&state, &ctx));
        assert!(!picker.awaiting_returned_submission());
        assert!(!picker.update_returned_submission(&state, &ctx), "the same reply settles only once");
        assert!(matches!(picker.returned_submission,
            Some((20, ReturnedSubmission::Finished(LobbyInviteStatus::TransportSubmitted)))));

        // A same-label eligible replacement is ambiguous; even a stable
        // visible input cannot manufacture a unique recipient in the model.
        let twins = [
            Candidate { id: 20, name: "Twin".into(), presence: "Online".into(), online: true, favorite: true },
            Candidate { id: 21, name: "Twin".into(), presence: "Online".into(), online: true, favorite: true },
        ];
        assert!(picker.recipient(&state, &twins, 20).is_none());
        assert!(picker.apply(&state, &client, &ctx, &twins, select, 0.0).is_none());
        assert_eq!(picker.prepare_rejection.as_ref().unwrap().calls(), 0);

        // The production show path retires presentation on the readback.
        // Exercise its genuine reducer, not a transport/actor submission.
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 80.0));
        picker.presented = Presented::default();
        let visible = vec![(select, rect)];
        let stamp = picker.presented.label_stamp(&candidates[0], None);
        for (frame, hit, neutral, expected) in [
            (1, Some(select), false, None),
            (2, None, true, None),
            (3, Some(select), false, Some(select)),
        ] {
            let current = picker.presented.observe_labels(frame, vec![(select, stamp, false)], hit, neutral, true);
            let admitted = picker.presented.observe(frame, visible.clone(), hit, Some(select), false, neutral, true)
                .filter(|_| current);
            assert_eq!(admitted, expected);
            if let Some(action) = admitted {
                let nav = picker.apply(&state, &client, &ctx, &candidates, action, 96.0).unwrap();
                assert_eq!((nav.focus, nav.scroll), (back, 0.0));
            }
        }
        assert!(matches!(picker.stage, Stage::Result(20, LobbyInviteStatus::QueueRejected)));
        assert!(!picker.awaiting_returned_submission());
        assert!(picker.apply(&state, &client, &ctx, &candidates, select, 96.0).is_none());
        assert_eq!(picker.prepare_rejection.as_ref().unwrap().calls(), 1);
        let nav = picker.back().unwrap();
        assert_eq!((nav.focus, nav.scroll), (select_id, 96.0));

        // A different attempt still preparing is withdrawn before any
        // handoff. Same-name ambiguity retires that local proof; its late
        // reply cannot change the result or act on the replacement.
        let (pending, withdrawn) = test_support::TestPending::pair(scope, 20);
        picker.stage = Stage::Preparing(20, PendingInvite::Test(pending));
        let nav = picker.update(&state, &ctx, &twins).unwrap();
        assert_eq!((nav.focus, nav.scroll), (back, 0.0));
        assert!(withdrawn.was_retired_before_handoff());
        assert!(!withdrawn.handoff());
        withdrawn.finish(LobbyInviteResult::Finished(LobbyInviteStatus::TransportSubmitted));
        assert!(picker.update(&state, &ctx, &twins).is_none());
        assert!(matches!(picker.stage, Stage::Result(20, LobbyInviteStatus::Expired)));
        assert!(picker.apply(&state, &client, &ctx, &twins, Action::Confirm(20), 0.0).is_none());
        assert!(cmd_rx.try_recv().is_err(), "no synthetic step may enqueue an actor command");
    }

    #[test]
    fn w53_lobby_invite_awaiting_disables_choose_and_submitting_cancel_is_truthful() {
        use crate::test_textures::FrameTextures;
        use super::super::{DrawerRows, Focus, Place, Theme};

        let (visit, mut state, scope, candidates) = invite_picker_fixture();
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(cmd_tx);
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let theme = Theme::daylight();
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let mut now = 1.0;

        let choose_20 = activity::lobby_action_id(Action::Choose(20));
        let choose_21 = activity::lobby_action_id(Action::Choose(21));
        let online_id = activity::lobby_action_id(Action::Online);
        let favorites_id = activity::lobby_action_id(Action::Favorites);
        let back_id = activity::lobby_action_id(Action::Back);

        let mut step = |picker: &mut Picker, focus: &mut Focus, state: &State,
                        rows_in: &[Candidate], pressed: bool, admit: bool, neutral: bool| {
            now += 0.02;
            let mut info = None;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(rect),
                    focused: true,
                    time: Some(now),
                    ..Default::default()
                },
                |ui| {
                    focus.begin(ui, None, pressed);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus, clip: rect,
                        span: rect.x_range(), y: 30.0, s: 1.0,
                        active: true, place: Place::Page, open_style: true,
                    };
                    let (owns, nav) = picker.show(
                        &mut rows, state, &client, visit, Some(scope),
                        rows_in, "FixtureGame", 0.0, admit, neutral,
                    );
                    info = Some((
                        owns,
                        nav.map(|n| (n.focus, n.scroll)),
                        rows.focus.exists(choose_20),
                        rows.focus.exists(choose_21),
                        rows.focus.exists(online_id),
                        rows.focus.exists(favorites_id),
                        rows.focus.exists(back_id),
                    ));
                },
            );
            textures.finish(&mut out);
            let texts = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            }).collect::<Vec<_>>();
            let (owns, nav, c20, c21, online, fav, back) = info.unwrap();
            (owns, nav, (c20, c21, online, fav, back), texts)
        };

        // Pre-handoff Back from Submitting cancels locally into Finished(Expired)
        // and keeps Action::Choose(id) focusable at list_scroll.
        let (pre_pending, pre_handle) = test_support::TestPending::pair(scope, 20);
        let mut picker = Picker::default();
        picker.scope = Some(scope);
        picker.filter = Filter::Online;
        picker.list_scroll = 96.0;
        // Exercise a synchronous queue refusal, without minting a transport
        // ticket or letting a synthetic fixture queue even a read request.
        picker.prepare_rejection = Some(test_support::PrepareRejection::new(20));
        picker.stage = Stage::Submitting(20, PendingInvite::Test(pre_pending));
        let pre_nav = picker.back().unwrap();
        assert!(pre_handle.was_retired_before_handoff());
        assert_eq!(pre_nav.focus, choose_20);
        assert_eq!(pre_nav.scroll, 96.0);
        assert!(matches!(
            picker.returned_submission,
            Some((20, ReturnedSubmission::Finished(LobbyInviteStatus::Expired)))
        ));

        // Post-handoff Back from Submitting enters Awaiting: safe focus lands on
        // the active filter at scroll 0, and friend rows render as non-actionable notes.
        let (online_await_pending, online_await_handle) = test_support::TestPending::pair(scope, 20);
        assert!(online_await_handle.handoff());
        picker.filter = Filter::Online;
        picker.list_scroll = 110.0;
        picker.returned_submission = None;
        picker.stage = Stage::Submitting(20, PendingInvite::Test(online_await_pending));
        let online_nav = picker.back().unwrap();
        assert_eq!(online_nav.focus, online_id);
        assert_eq!(online_nav.scroll, 0.0);
        assert!(matches!(picker.returned_submission, Some((20, ReturnedSubmission::Awaiting(_)))));

        let (await_pending, await_handle) = test_support::TestPending::pair(scope, 20);
        assert!(await_handle.handoff());
        picker.filter = Filter::Favorites;
        picker.list_scroll = 140.0;
        picker.returned_submission = None;
        picker.stage = Stage::Submitting(20, PendingInvite::Test(await_pending));
        let nav = picker.back().unwrap();
        assert_eq!(nav.focus, favorites_id);
        assert_eq!(nav.scroll, 0.0);
        assert!(matches!(picker.stage, Stage::Choose));
        assert!(matches!(picker.returned_submission, Some((20, ReturnedSubmission::Awaiting(_)))));

        let mut focus = Focus::default();
        focus.current = Some(nav.focus);
        let (owns, shown_nav, (c20, c21, online, fav, back), texts) =
            step(&mut picker, &mut focus, &state, &candidates, false, true, true);
        assert!(owns);
        assert_eq!(shown_nav, Some((favorites_id, 0.0)));
        assert!(!c20 && !c21, "friend rows must not register Choose buttons while Awaiting");
        assert!(online && fav && back);
        assert!(texts.iter().any(|text| text.contains(t!("Submitting invitation"))));
        assert!(texts.iter().any(|text| text.contains("Alice")));
        assert!(picker.apply(&state, &client, &ctx, &candidates, Action::Choose(20), 0.0).is_none());

        // Switching to Online filter while Awaiting keeps both friends non-actionable.
        focus.current = Some(online_id);
        let _ = step(&mut picker, &mut focus, &state, &candidates, false, true, true);
        let (_, switch_nav, (c20, c21, _, _, _), _) =
            step(&mut picker, &mut focus, &state, &candidates, true, true, false);
        assert_eq!(switch_nav, Some((online_id, 0.0)));
        assert!(picker.filter == Filter::Online, "switching filters must select Online");
        assert!(!c20 && !c21);
        let (_, _, (c20, c21, _, _, _), texts) =
            step(&mut picker, &mut focus, &state, &candidates, false, true, true);
        assert!(!c20 && !c21);
        assert!(texts.iter().any(|text| text.contains("Alice")));
        assert!(texts.iter().any(|text| text.contains("Bob")));

        // Once the actor delivers Finished(TransportSubmitted), Choose buttons
        // reappear, but an immediate or non-neutral press cannot replay without
        // a fresh neutral frame first.
        await_handle.finish(LobbyInviteResult::Finished(LobbyInviteStatus::TransportSubmitted));
        focus.current = Some(choose_20);
        let (_, nav_after_finish, (c20, c21, _, _, _), texts) =
            step(&mut picker, &mut focus, &state, &candidates, true, true, false);
        assert!(c20 && c21, "Choose buttons re-enable once Awaiting finishes");
        assert!(nav_after_finish.is_none());
        assert!(matches!(picker.stage, Stage::Choose));
        assert!(matches!(
            picker.returned_submission,
            Some((20, ReturnedSubmission::Finished(LobbyInviteStatus::TransportSubmitted)))
        ));
        assert!(texts.iter().any(|text| text.contains(status_label(LobbyInviteStatus::TransportSubmitted))));

        // Non-neutral frame cannot arm; subsequent press still rejected.
        let _ = step(&mut picker, &mut focus, &state, &candidates, false, true, false);
        let (_, nav_unarmed, _, _) =
            step(&mut picker, &mut focus, &state, &candidates, true, true, false);
        assert!(nav_unarmed.is_none());
        assert!(matches!(picker.stage, Stage::Choose));

        // Fresh neutral frame re-arms, then explicit confirm activates Action::Choose(20).
        let _ = step(&mut picker, &mut focus, &state, &candidates, false, true, true);
        let (_, nav_chosen, _, _) =
            step(&mut picker, &mut focus, &state, &candidates, true, true, false);
        assert_eq!(nav_chosen, Some((back_id, 0.0)));
        assert!(matches!(picker.stage, Stage::Result(20, LobbyInviteStatus::QueueRejected)));
        assert!(picker.returned_submission.is_none());
        assert_eq!(picker.prepare_rejection.take().unwrap().calls(), 1);
        assert!(cmd_rx.try_recv().is_err());

        // Stage::Submitting eligibility loss:
        // (a) Pre-handoff local cancel -> Expired.
        let (pending_a, handle_a) = test_support::TestPending::pair(scope, 20);
        picker.pending_nav = None;
        picker.filter = Filter::Online;
        picker.stage = Stage::Submitting(20, PendingInvite::Test(pending_a));
        let offline_alice = vec![
            Candidate { id: 20, name: "Alice".into(), presence: "Offline".into(), online: false, favorite: true },
            Candidate { id: 21, name: "Bob".into(), presence: "Online".into(), online: true, favorite: false },
        ];
        let (_, nav_a, _, texts_a) =
            step(&mut picker, &mut focus, &state, &offline_alice, false, true, true);
        assert!(handle_a.was_retired_before_handoff());
        assert_eq!(nav_a, Some((back_id, 0.0)));
        assert!(matches!(picker.stage, Stage::Result(20, LobbyInviteStatus::Expired)));
        assert!(texts_a.iter().any(|text| text.as_str() == status_label(LobbyInviteStatus::Expired)));
        assert!(!texts_a.iter().any(|text| text.contains("Alice")));

        // (b) Post-handoff with already-delivered receipt -> truthful Finished(status).
        let ambiguous = vec![
            Candidate { id: 20, name: "Twin".into(), presence: "Online".into(), online: true, favorite: true },
            Candidate { id: 21, name: "Twin".into(), presence: "Online".into(), online: true, favorite: false },
        ];
        for delivered in [LobbyInviteStatus::TransportSubmitted, LobbyInviteStatus::TransportFailed] {
            let (pending_b, handle_b) = test_support::TestPending::pair(scope, 20);
            assert!(handle_b.handoff());
            handle_b.finish(LobbyInviteResult::Finished(delivered));
            picker.pending_nav = None;
            picker.stage = Stage::Submitting(20, PendingInvite::Test(pending_b));
            let (_, nav_b, _, texts_b) =
                step(&mut picker, &mut focus, &state, &ambiguous, false, true, true);
            assert_eq!(nav_b, Some((back_id, 0.0)));
            assert!(matches!(picker.stage, Stage::Result(20, status) if status == delivered));
            assert!(texts_b.iter().any(|text| text.as_str() == status_label(delivered)));
            assert!(!texts_b.iter().any(|text| text.contains("Twin")));
        }

        // (c) Post-handoff with no delivered receipt -> Unknown.
        let (pending_c, handle_c) = test_support::TestPending::pair(scope, 20);
        assert!(handle_c.handoff());
        picker.pending_nav = None;
        picker.stage = Stage::Submitting(20, PendingInvite::Test(pending_c));
        let (_, nav_c, _, texts_c) =
            step(&mut picker, &mut focus, &state, &offline_alice, false, true, true);
        assert_eq!(nav_c, Some((back_id, 0.0)));
        assert!(matches!(picker.stage, Stage::Result(20, LobbyInviteStatus::Unknown)));
        assert!(texts_c.iter().any(|text| text.as_str() == status_label(LobbyInviteStatus::Unknown)));
        assert!(!texts_c.iter().any(|text| text.contains("Alice")));

        // (d) Post-handoff after friend relationship loss -> poll_current rejects -> Unknown.
        let (pending_d, handle_d) = test_support::TestPending::pair(scope, 20);
        assert!(handle_d.handoff());
        handle_d.finish(LobbyInviteResult::Finished(LobbyInviteStatus::TransportSubmitted));
        picker.pending_nav = None;
        picker.stage = Stage::Submitting(20, PendingInvite::Test(pending_d));
        state.friends.insert(20, model::Relationship::Blocked);
        let (_, nav_d, _, _) =
            step(&mut picker, &mut focus, &state, &candidates, false, true, true);
        assert_eq!(nav_d, Some((back_id, 0.0)));
        assert!(matches!(picker.stage, Stage::Result(20, LobbyInviteStatus::Unknown)));
        assert!(cmd_rx.try_recv().is_err());
    }

    #[test]
    fn m57g_pointer_release_over_replacement_and_reappearing_invite_requires_fresh_contact() {
        use crate::test_textures::FrameTextures;
        use super::super::{DrawerRows, Focus, Place, Theme};
        use egui::{Event, Modifiers, PointerButton};

        let (visit, mut state, scope, candidates) = invite_picker_fixture();
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(cmd_tx);
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let theme = Theme::daylight();
        let old_action = Action::Choose(20);
        let new_action = Action::Choose(21);
        let old_id = activity::lobby_action_id(old_action);
        let new_id = activity::lobby_action_id(new_action);
        let online = activity::lobby_action_id(Action::Online);
        let back = activity::lobby_action_id(Action::Back);
        let mut focus = Focus::default();
        focus.current = Some(old_id);
        let mut picker = Picker {
            scope: Some(scope), stage: Stage::Choose,
            prepare_rejection: Some(test_support::PrepareRejection::new(21)),
            ..Default::default()
        };
        let replacement = [Candidate {
            id: 21, name: candidates[0].name.clone(), presence: candidates[0].presence.clone(),
            online: true, favorite: true,
        }];
        let mut now = 1.0;
        let mut step = |picker: &mut Picker, focus: &mut Focus, state: &State,
                        rows_in: &[Candidate], events: Vec<Event>, pressed, neutral| {
            now += 1.0 / 120.0;
            let mut observed = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), focused: true, time: Some(now),
                    events, ..Default::default() },
                |ui| {
                    focus.begin(ui, None, pressed);
                    let mut rows = DrawerRows {ui, theme: &theme, focus, clip:screen, span:screen.x_range(),
                        y:30.0, s:1.0, active:true, place:Place::Page, open_style:true};
                    let (owns, nav) = picker.show(&mut rows,state,&client,visit,Some(scope),
                        rows_in,"SyntheticGame",0.0,true,neutral);
                    observed = Some((owns, nav.map(|n| (n.focus,n.scroll)),
                        rows.focus.exists(old_id), rows.focus.exists(new_id),
                        picker.presented.visible.clone()));
                });
            textures.finish(&mut out);
            let text = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()), _ => None,
            }).collect::<Vec<_>>();
            (observed.unwrap(),text)
        };
        let contact = |pos, pressed| vec![Event::PointerMoved(pos),
            Event::PointerButton { pos, button:PointerButton::Primary, pressed, modifiers:Modifiers::NONE }];
        let _ = step(&mut picker,&mut focus,&state,&candidates[..1],vec![],false,true);
        let ((owns, nav, has_old, has_new, rows),_) =
            step(&mut picker,&mut focus,&state,&candidates[..1],vec![],false,true);
        assert!(owns && nav.is_none() && has_old && !has_new);
        let old_rect = rows.iter().find(|(action,_)|*action==old_action).unwrap().1;
        let at = old_rect.center();

        // A pointer down starts on Alice's actual old rendered rectangle.
        let ((_, nav, _, _, _),_) =
            step(&mut picker,&mut focus,&state,&candidates[..1],contact(at,true),false,false);
        assert!(nav.is_none());
        assert!(matches!(picker.stage,Stage::Choose));
        // Withdraw Alice while contact remains down. Bob has identical text
        // and takes exactly the same row. The loss must focus the real filter.
        state.friends.remove(&20);
        let ((_,nav,has_old,has_new,_),_) =
            step(&mut picker,&mut focus,&state,&replacement,vec![],false,false);
        assert!(!has_old && has_new);
        assert_eq!(nav,Some((online,0.0)));
        focus.current=Some(new_id); // stress the adjacent-row reconciliation
        let ((_,nav,_,_,rows),_) =
            step(&mut picker,&mut focus,&state,&replacement,contact(at,false),false,false);
        assert!(nav.is_none());
        assert!(matches!(picker.stage,Stage::Choose));
        assert_eq!(rows.iter().find(|(a,_)|*a==new_action).unwrap().1,old_rect);
        assert_eq!(picker.prepare_rejection.as_ref().unwrap().calls(),0);

        // The empty list remains navigable and does not admit an old click.
        focus.current=Some(new_id);
        let ((_,nav,has_old,has_new,_),text)=
            step(&mut picker,&mut focus,&state,&[],vec![],false,true);
        assert!(!has_old&&!has_new);
        assert_eq!(nav,Some((online,0.0)));
        assert!(text.iter().any(|s|s.contains(t!("No eligible friends"))));
        focus.current=Some(online);
        let _=step(&mut picker,&mut focus,&state,&[],contact(at,true),false,false);
        let _=step(&mut picker,&mut focus,&state,&replacement,vec![],false,false);
        focus.current=Some(new_id);
        let ((_,nav,_,_,_),_)=
            step(&mut picker,&mut focus,&state,&replacement,contact(at,false),false,false);
        assert!(nav.is_none());
        assert!(matches!(picker.stage,Stage::Choose));
        assert_eq!(picker.prepare_rejection.as_ref().unwrap().calls(),0);

        // A new independent click after a neutral visible frame works.
        let _=step(&mut picker,&mut focus,&state,&replacement,vec![],false,true);
        let ((_,nav,_,_,_),_)=step(&mut picker,&mut focus,&state,&replacement,contact(at,true),false,false);
        assert!(nav.is_none());
        let ((_,nav,_,_,_),_)=step(&mut picker,&mut focus,&state,&replacement,contact(at,false),false,false);
        assert_eq!(nav,Some((back,0.0)));
        assert!(matches!(picker.stage,Stage::Result(21,LobbyInviteStatus::QueueRejected)));
        assert_eq!(picker.prepare_rejection.as_ref().unwrap().calls(),1);

        // Expiry and cancel/readmission use the original typed recipient;
        // a stale returned synthetic reply cannot publish another review.
        assert_eq!(picker.back().unwrap().focus,new_id);
        let (pending, expired)=test_support::TestPending::pair(scope,21);
        picker.stage=Stage::Preparing(21,PendingInvite::Test(pending));
        expired.finish(LobbyInviteResult::Finished(LobbyInviteStatus::Expired));
        focus.current=Some(back);
        let ((_,nav,_,_,_),text)=step(&mut picker,&mut focus,&state,&replacement,vec![],true,false);
        assert_eq!(nav,Some((back,0.0)));
        assert!(matches!(picker.stage,Stage::Result(21,LobbyInviteStatus::Expired)));
        assert!(text.iter().any(|s|s.contains(status_label(LobbyInviteStatus::Expired))));
        expired.finish(LobbyInviteResult::Finished(LobbyInviteStatus::TransportSubmitted));
        let _=step(&mut picker,&mut focus,&state,&replacement,vec![],false,true);
        assert!(matches!(picker.stage,Stage::Result(21,LobbyInviteStatus::Expired)));
        assert_eq!(picker.back().unwrap().focus,new_id);
        focus.current=Some(new_id);
        let _=step(&mut picker,&mut focus,&state,&replacement,vec![],false,true);
        let _=step(&mut picker,&mut focus,&state,&replacement,vec![],false,true);
        let ((_,nav,_,_,_),_)=step(&mut picker,&mut focus,&state,&replacement,vec![],true,false);
        assert_eq!(nav,Some((back,0.0)));
        assert!(matches!(picker.stage,Stage::Result(21,LobbyInviteStatus::QueueRejected)));
        assert_eq!(picker.prepare_rejection.as_ref().unwrap().calls(),2);
        assert!(cmd_rx.try_recv().is_err(),"no synthetic frame enqueues a real command");
    }

}

#[cfg(test)]
mod test_support {
    use super::*;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    };

    // Failure-only test seam. The production launch proof stays opaque and
    // this mechanism cannot create a pending request, offer or send.
    pub(super) struct PrepareRejection {
        recipient: SteamId,
        calls: usize,
    }

    impl PrepareRejection {
        pub(super) fn new(recipient: SteamId) -> Self {
            Self { recipient, calls: 0 }
        }

        pub(super) fn reject(&mut self, recipient: SteamId) -> LobbyInviteStatus {
            assert_eq!(recipient, self.recipient);
            self.calls += 1;
            LobbyInviteStatus::QueueRejected
        }

        pub(super) fn calls(&self) -> usize {
            self.calls
        }
    }

    const QUEUED: u8 = 0;
    const RETIRED: u8 = 1;
    const HANDED_OFF: u8 = 2;

    pub(super) struct TestPending {
        scope: Scope,
        recipient: SteamId,
        admission: Arc<AtomicU8>,
        reply: Arc<Mutex<Option<LobbyInviteResult>>>,
        finished: bool,
    }

    pub(super) struct TestPendingHandle {
        admission: Arc<AtomicU8>,
        reply: Arc<Mutex<Option<LobbyInviteResult>>>,
    }

    impl TestPending {
        pub(super) fn pair(scope: Scope, recipient: SteamId) -> (Self, TestPendingHandle) {
            let admission = Arc::new(AtomicU8::new(QUEUED));
            let reply = Arc::new(Mutex::new(None));
            (
                Self {
                    scope,
                    recipient,
                    admission: admission.clone(),
                    reply: reply.clone(),
                    finished: false,
                },
                TestPendingHandle { admission, reply },
            )
        }

        fn retire(&mut self) {
            let _ = self.admission.compare_exchange(QUEUED, RETIRED, Ordering::AcqRel, Ordering::Acquire);
            self.finished = true;
        }

        pub(super) fn cancel_before_submission(&mut self) -> bool {
            if matches!(
                self.admission.compare_exchange(QUEUED, RETIRED, Ordering::AcqRel, Ordering::Acquire),
                Err(HANDED_OFF),
            ) {
                return false;
            }
            self.retire();
            true
        }

        pub(super) fn is_finished(&self) -> bool {
            self.finished
        }

        pub(super) fn poll_current(&mut self, state: &State) -> Option<LobbyInviteResult> {
            if self.finished {
                return None;
            }
            if !self.scope.current(state) || !allowed_friend(state, self.recipient) {
                self.retire();
                return None;
            }
            let result = self.reply.lock().ok()?.take()?;
            self.retire();
            Some(result)
        }
    }

    impl Drop for TestPending {
        fn drop(&mut self) {
            self.retire();
        }
    }

    impl TestPendingHandle {
        pub(super) fn handoff(&self) -> bool {
            self.admission.compare_exchange(QUEUED, HANDED_OFF, Ordering::AcqRel, Ordering::Acquire).is_ok()
        }

        pub(super) fn was_retired_before_handoff(&self) -> bool {
            self.admission.load(Ordering::Acquire) == RETIRED
        }

        pub(super) fn finish(&self, result: LobbyInviteResult) {
            if let Ok(mut slot) = self.reply.lock() {
                *slot = Some(result);
            }
        }
    }
}
