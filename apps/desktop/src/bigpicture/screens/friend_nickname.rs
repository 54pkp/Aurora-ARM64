use super::*;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Scope {
    friend: FriendInviteScope,
    connection_floor: u64,
}

// Both the live friend actions and the editor's admission use this rule.
pub(super) fn entry_allowed(bp: &BigPicture) -> bool {
    !bp.in_game()
}

fn scope(bp: &BigPicture, app: &SteamApp, friend: model::SteamId) -> Option<Scope> {
    if !entry_allowed(bp) || bp.pin_modal_open() || bp.is_lock_screen_active()
        || bp.menu.is_some() || bp.quick_access.is_some() || bp.cloud_conflict.is_open()
        || bp.launch_dialog || bp.launch_modal_owns_input() || app.state.connection_attempt.is_some()
        || bp.activate_product.is_open() || bp.game_gear_menu.is_some() || bp.library_filter_drawer.is_some()
        || bp.guide_chord_sheet || bp.shortcut_picker.is_some()
        || app.state.launch_epoch == 0 { return None; }
    Some(Scope { friend: friend_page_scope(bp,app,friend)?,
        connection_floor:app.state.connection_attempt_floor })
}

const NICKNAME_MAX_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DraftProblem {
    Blank,
    TooLong,
    Control,
}

impl DraftProblem {
    fn notice(self) -> String {
        match self {
            Self::TooLong => format!("{} (UTF-8 ≤ {NICKNAME_MAX_BYTES})", t!("Text too long")),
            Self::Blank | Self::Control => t!("Invalid value").to_owned(),
        }
    }
}

enum PendingReceipt {
    Live(client::NicknameEditPending),
    #[cfg(test)]
    Synthetic(std::sync::mpsc::Receiver<client::NicknameOutcome>),
}

impl PendingReceipt {
    fn poll(&mut self) -> Option<client::NicknameOutcome> {
        match self {
            Self::Live(receipt) => receipt.poll(),
            #[cfg(test)]
            Self::Synthetic(receipt) => match receipt.try_recv() {
                Ok(outcome) => Some(outcome),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(client::NicknameOutcome::Unknown),
            },
        }
    }
}

enum Stage {
    Edit,
    Conflict { current: String, entered: u64 },
    Clear,
    Pending(PendingReceipt, Instant),
    Result(client::NicknameOutcome),
}

/// Never store private draft text in egui's shared temp/cache, accessibility
/// IDs, preferences, logs or a public Debug representation.
pub(in crate::bigpicture) struct Editor {
    scope: Scope,
    instance: u64,
    revision: u64,
    original: Option<String>,
    // These are private editor state, never embedded in a widget ID, debug,
    // egui memory or logs. Only the generation leaves the editor.
    final_text: Option<String>,
    final_revision: u64,
    native_preedit: bool,
    native_retired: bool,
    native_observed_frame: Option<u64>,
    // Private pre-batch draft only until Back/next frame. If controller B
    // and OS commit coincide, cancellation owns that composition layer.
    native_batch_draft: Option<String>,
    ime_frame: Option<u64>,
    pub(in crate::bigpicture) text: String,
    keyboard: bool,
    stage: Stage,
    opener: Id,
}

impl Editor {
    fn new(scope: Scope, frame: u64, original: Option<String>, opener: Id) -> Self {
        Self { scope, instance:frame, revision:0, text:original.clone().unwrap_or_default(),
            original, final_text:None, final_revision:0, native_preedit:false,native_retired:true,
            native_observed_frame:None,native_batch_draft:None,ime_frame:None,
            keyboard:true,stage:Stage::Edit,opener }
    }

    fn id(&self, key: &'static str) -> Id {
        private_ui_id(("bp-friend-nickname",self.scope,self.instance,self.revision,key))
    }

    pub(in crate::bigpicture) fn on_page(&self,bp:&BigPicture) -> bool {
        bp.page()==Page::Friend(self.scope.friend.recipient) && bp.page_focus_epoch==self.scope.friend.visit
    }

    pub(in crate::bigpicture) fn keyboard(&self,bp:&BigPicture) -> bool {
        self.on_page(bp) && self.keyboard && matches!(self.stage,Stage::Edit)
    }

    pub(in crate::bigpicture) fn target(&self,bp:&BigPicture) -> Option<Id> {
        self.keyboard(bp).then(||self.id("field"))
    }

    fn advance(&mut self,stage:Stage) {
        self.stage=stage;
        self.revision=self.revision.wrapping_add(1);
    }

    fn draft_value(&self) -> Result<&str, DraftProblem> {
        let value = self.text.trim();
        if value.is_empty() {
            Err(DraftProblem::Blank)
        } else if value.len() > NICKNAME_MAX_BYTES {
            Err(DraftProblem::TooLong)
        } else if value.chars().any(char::is_control) {
            Err(DraftProblem::Control)
        } else {
            Ok(value)
        }
    }

    fn desired(&self) -> Option<String> {
        self.draft_value().ok().map(str::to_owned)
    }

    fn observe_ime(&mut self, ui: &Ui) { self.route_native_ime(ui.ctx()); }

    /// Before the existing physical editor consumes Text, normalize only the
    /// current nickname's native IME stream. No preedit text is stored.
    #[allow(deprecated)]
    fn route_native_ime(&mut self,ctx:&egui::Context) {
        use egui::{Event,ImeEvent,Key};
        let frame=ctx.cumulative_frame_nr();
        let replay=self.native_observed_frame==Some(frame)||ctx.current_pass_index()!=0||ctx.will_discard();
        if !replay {
            self.native_observed_frame=Some(frame);
            self.native_batch_draft=None;
        }
        let focused=super::super::handoff::focused(ctx);
        ctx.input_mut(|input| {
            if !focused || !input.raw.focused || !self.keyboard {
                self.native_preedit=false;
                self.native_retired=true;
            }
            let has_ime=input.events.iter().any(|event|matches!(event,Event::Ime(_)));
            if !has_ime && !self.native_preedit {return;}
            let events=std::mem::take(&mut input.events);
            let fresh=events.iter().any(|event|matches!(event,Event::Ime(ImeEvent::Preedit{text,..}) if !text.is_empty()));
            let terminal=events.iter().any(|event|matches!(event,
                Event::Ime(ImeEvent::Commit(_) | ImeEvent::DeleteSurrounding{..})));
            let replacement=events.iter().any(|event|matches!(event,Event::Ime(ImeEvent::DeleteSurrounding{..})));
            let editing=self.native_preedit||fresh||terminal;
            let cancel=editing&&events.iter().any(|event|matches!(event,
                Event::Key{key:Key::Escape,pressed:true,repeat:false,..}));
            let live=focused&&input.raw.focused&&self.keyboard&&!replay;
            let permitted=live&&!cancel&&!replacement&&(!self.native_retired || fresh&&!terminal);
            if live&&editing&&(!self.native_retired||fresh)&&self.native_batch_draft.is_none() {
                self.native_batch_draft=Some(self.text.clone());
            }
            if has_ime&&!replay {self.ime_frame=Some(frame);}
            // An admitted commit can be followed by the first preedit of
            // the next composition in the same input batch. Only a trailing
            // preedit after that known commit can reopen the stream. It
            // cannot authorize a second commit from this batch.
            let mut admitted_commit = false;
            let mut trailing_preedit = false;
            for event in events {
                match event {
                    Event::Ime(ImeEvent::Preedit{text,..}) if permitted
                        && (!self.native_retired||(!text.is_empty()&&!terminal))=>{
                        if !text.is_empty(){self.native_retired=false;}
                        self.native_preedit=!text.is_empty();
                    }
                    Event::Ime(ImeEvent::Preedit{text,..}) if admitted_commit=>{
                        trailing_preedit = !text.is_empty();
                    }
                    Event::Ime(ImeEvent::Commit(text))=>{
                        admitted_commit = permitted && !self.native_retired && !text.is_empty();
                        trailing_preedit = false;
                        if admitted_commit {input.events.push(Event::Text(text));}
                        if !replay {self.native_preedit=false;self.native_retired=true;}
                    }
                    Event::Ime(ImeEvent::Disabled|ImeEvent::DeleteSurrounding{..}) if !replay=>{
                        admitted_commit = false;
                        trailing_preedit = false;
                        self.native_preedit=false;self.native_retired=true;
                    }
                    Event::Ime(_)=>{}
                    // The native composition owns this entire batch. Only
                    // its admitted Commit above may become physical text;
                    // other literal events cannot be attributed to a new edit
                    // just because that Commit cleared the preedit flag.
                    Event::Text(_) if editing=>{}
                    Event::Key{key:Key::Enter|Key::Space|Key::Backspace|Key::Delete|
                        Key::ArrowLeft|Key::ArrowRight|Key::ArrowUp|Key::ArrowDown,..} if editing=>{}
                    // Keep Escape for the actual Back owner; it retires exactly
                    // one layer. Ordinary physical text remains unchanged.
                    other=>input.events.push(other),
                }
            }
            if trailing_preedit {
                self.native_retired=false;
                self.native_preedit=true;
            }
            if cancel&&!replay {self.native_retired=true;self.native_preedit=false;}
        });
    }

    fn sync_final_text(&mut self) {
        let desired = self.desired();
        if self.final_text != desired {
            self.final_text = desired;
            self.final_revision = self.final_revision.wrapping_add(1);
        }
    }

    fn amendable(&self) -> bool {
        matches!(&self.stage, Stage::Result(client::NicknameOutcome::Rejected | client::NicknameOutcome::Unknown))
    }

    fn visible_edit_actions(&self, original_current: bool, settled: bool) -> (Option<String>, bool) {
        if self.keyboard || !settled || !original_current {
            return (None, false);
        }
        let desired = self.desired().filter(|value| Some(value) != self.original.as_ref());
        (desired, self.original.is_some())
    }

    fn review_candidate<'a>(&self, observed: Option<&'a Option<String>>, settled: bool) -> Option<&'a str> {
        if self.keyboard || !settled || !matches!(self.stage, Stage::Edit)
            || observed == Some(&self.original)
        {
            return None;
        }
        // A persona's missing nickname alone does not prove an authoritative
        // empty nickname list. Only offer a new witness for a concrete value
        // that can actually be presented in the local review.
        observed?.as_deref().filter(|value| nickname_reviewable(value))
    }

    fn begin_conflict(&mut self, live: Option<Scope>, observed: Option<&Option<String>>,
        settled: bool, frame: u64) -> bool
    {
        if live != Some(self.scope) || self.native_preedit || self.ime_frame == Some(frame) {
            return false;
        }
        let Some(current) = self.review_candidate(observed, settled).map(str::to_owned) else {
            return false;
        };
        self.advance(Stage::Conflict { current, entered: frame });
        true
    }

    fn conflict_readback_current(&self, observed: Option<&Option<String>>) -> bool {
        matches!(&self.stage, Stage::Conflict { current, .. }
            if observed.and_then(Option::as_deref) == Some(current.as_str()))
    }

    fn confirm_conflict(&mut self, live: Option<Scope>, observed: Option<&Option<String>>,
        settled: bool, frame: u64) -> bool
    {
        let Stage::Conflict { current, entered } = &self.stage else { return false; };
        if live != Some(self.scope) || !settled || self.keyboard || self.native_preedit
            || self.ime_frame == Some(frame) || frame <= *entered
            || !self.conflict_readback_current(observed)
        {
            return false;
        }
        // This gesture only accepts a new comparison value. A further,
        // separately witnessed Save or Remove goes through the existing CAS.
        self.original = Some(current.clone());
        self.advance(Stage::Edit);
        true
    }

    fn request_ready(&self, live: Option<Scope>, observed: Option<&Option<String>>, frame: u64,
        desired: &Option<String>) -> bool {
        live == Some(self.scope) && !self.keyboard && !self.native_preedit && self.ime_frame != Some(frame)
            && observed == Some(&self.original) && desired != &self.original
            && match self.stage {
                Stage::Edit => desired.is_some() && self.final_text == *desired && self.desired() == *desired,
                Stage::Clear => desired.is_none() && self.original.is_some(),
                _ => false,
            }
    }

    fn submit_with(&mut self, live: Option<Scope>, observed: Option<&Option<String>>, frame: u64,
        desired: Option<String>, now: Instant,
        sink: impl FnOnce(FriendInviteScope, Option<String>, Option<String>) -> Option<client::NicknameEditPending>,
    ) {
        let result = self.request_ready(live, observed, frame, &desired)
            .then(|| sink(self.scope.friend, self.original.clone(), desired)).flatten();
        self.advance(match result {
            Some(p) => Stage::Pending(PendingReceipt::Live(p), now + Duration::from_secs(15)),
            None => Stage::Result(client::NicknameOutcome::Rejected),
        });
    }

    fn poll(&mut self,ctx:&egui::Context) {
        let Stage::Pending(pending,deadline)=&mut self.stage else {return;};
        let result=pending.poll().or_else(||(Instant::now()>=*deadline).then_some(client::NicknameOutcome::Unknown));
        if let Some(result)=result { self.advance(Stage::Result(result)); }
        else {ctx.request_repaint_after(Duration::from_millis(250));}
    }
}

fn redirect(bp:&mut BigPicture,id:Id) {
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.redirect_direction(id);
    bp.preferred=Some(id);
}

// A newer nickname readback can remove the focused Save/Clear row while
// keeping this exact friend's draft open. Restore to the stable editor field,
// not to another action, and do not reuse this frame's activation.
fn restore_live_edit_focus(bp: &mut BigPicture, edit: &Editor, save_visible: bool, clear_visible: bool) {
    let current = bp.focus.current;
    if (!save_visible && current == Some(edit.id("save")))
        || (!clear_visible && current == Some(edit.id("clear")))
    {
        redirect(bp, edit.id("field"));
    }
}

pub(in crate::bigpicture) fn close_keyboard(bp:&mut BigPicture) -> bool {
    let Some(edit)=bp.friend_nickname.as_mut().filter(|e|e.keyboard) else{return false;};
    // Hiding the keyboard while a candidate/preedit is active is not a
    // commit. Keep the editor open so another independent action is needed.
    if bp.osk.composing() || edit.native_preedit || edit.native_batch_draft.is_some() {
        bp.osk.retire_for_physical_text();
        if let Some(before)=edit.native_batch_draft.take(){edit.text=before;}
        edit.native_preedit=false;
        edit.native_retired=true;
        edit.revision=edit.revision.wrapping_add(1);
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        return false;
    }
    edit.native_retired=true;
    edit.keyboard=false;
    edit.sync_final_text();
    edit.revision=edit.revision.wrapping_add(1);
    let id=edit.id("field");
    bp.osk.reset_focus();
    bp.osk.field_rect=None;
    redirect(bp,id);
    true
}

/// Root's existing higher-priority overlays still win. B first retires the
/// keyboard, then the local editor/clear review. Never dispatch from Back.
pub(in crate::bigpicture) fn back(bp:&mut BigPicture) -> bool {
    if !bp.friend_nickname.as_ref().is_some_and(|e|e.on_page(bp)) {return false;}
    if bp.friend_nickname.as_ref().is_some_and(|edit| edit.keyboard) {
        // B owns exactly one layer: composition, then keyboard, then draft.
        let _ = close_keyboard(bp);
        return true;
    }
    let mut edit=bp.friend_nickname.take().expect("current nickname editor");
    if matches!(edit.stage,Stage::Clear) {
        edit.advance(Stage::Edit);
        redirect(bp,edit.id("clear"));
        bp.friend_nickname=Some(edit);
    } else if matches!(edit.stage, Stage::Conflict { .. }) || edit.amendable() {
        edit.advance(Stage::Edit);
        redirect(bp, edit.id("field"));
        bp.friend_nickname=Some(edit);
    } else {
        redirect(bp,edit.opener);
    }
    true
}

pub(in crate::bigpicture) fn prepare_native_ime(bp:&mut BigPicture,ctx:&egui::Context) {
    if bp.friend_nickname.as_ref().is_some_and(|edit|edit.keyboard(bp)) {
        if let Some(edit)=bp.friend_nickname.as_mut(){edit.route_native_ime(ctx);}
    }
}

pub(in crate::bigpicture) fn retire(bp:&mut BigPicture, app:&SteamApp, ctx:&egui::Context) {
    if bp.friend_nickname.as_ref().is_some_and(|e|
        scope(bp,app,e.scope.friend.recipient)!=Some(e.scope) || !super::super::handoff::focused(ctx)) {
        if bp.friend_nickname.take().is_some_and(|e|e.keyboard) {bp.osk.reset_focus();}
        bp.osk.field_rect=None;
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
    }
}

pub(super) fn open(bp:&mut BigPicture, ui:&Ui, f:&Frame, friend: model::SteamId, opener:Id) {
    let Some(scope)=scope(bp,f.app,friend) else{return;};
    if bp.friend_nickname.is_some() {return;}
    let original=f.app.state.personas.get(&friend).and_then(|p|p.nickname.clone());
    let edit=Editor::new(scope,ui.ctx().cumulative_frame_nr(),original,opener);
    bp.osk.reset_focus();
    bp.focus.take_press();
    bp.friend_nickname=Some(edit);
    ui.ctx().request_repaint();
}

fn row(bp:&mut BigPicture, ui:&mut Ui, f:&Frame, edit:&Editor, key:&'static str,
    lane:u8, y:&mut f32, label:&str, value:&str) -> bool {
    let rect=Rect::from_min_size(pos2(f.view.left()+f.pad,*y),
        vec2((f.view.width()-2.0*f.pad).max(1.0),(52.0*f.s).max(44.0)));
    *y=rect.bottom()+8.0*f.s;
    let id=edit.id(key);
    let before=bp.focus.controller_press_on(id);
    let hit=compact_row(bp,ui,f,id,rect,icons::USER_CIRCLE,label,value);
    friend_invite_accepts(bp,ui,f,FriendInvitePresentation {scope:edit.scope.friend,
        action:(edit.instance,edit.revision,edit.final_revision,key),rect,clip:friend_action_clip(ui,f)},lane,&hit,before)
        && scope(bp,f.app,edit.scope.friend.recipient)==Some(edit.scope)
        && ui.ctx().cumulative_frame_nr()>edit.instance
}

/// An already presented Pending Back can own this frame before the
/// asynchronous result changes its row key or geometry. This only defers
/// painting that result; the existing row admission still authorizes Back.
fn pending_back_owns_frame(bp: &BigPicture, ui: &Ui, edit: &Editor) -> bool {
    if !matches!(edit.stage, Stage::Pending(..)) || bp.focus.moved
        || ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard()
        || !super::super::handoff::focused(ui.ctx())
    {
        return false;
    }
    let ctx = ui.ctx();
    let cache = Id::unique(("bp-friend-invite-witness", ctx.viewport_id(), 14u8));
    let frame = ctx.cumulative_frame_nr();
    let prior = ctx.data(|d| d.get_temp::<FriendInviteWitness<(u64, u64, u64, &'static str)>>(cache));
    let Some(prior) = prior.filter(|w| w.frame.checked_add(1) == Some(frame)
        && w.shown.scope == edit.scope.friend
        && w.shown.action == (edit.instance, edit.revision, edit.final_revision, "cancel"))
    else { return false; };
    let controller = bp.focus.controller_press_on(edit.id("cancel"));
    ui.input(|input| {
        let pointer_busy = input.pointer.primary_down() || input.pointer.primary_pressed()
            || input.pointer.primary_released()
            || input.events.iter().any(|e| matches!(e, egui::Event::Touch { .. }));
        let (down, released) = super::super::recording_contact_edges(
            &input.events, prior.shown.rect, prior.down, !controller && !bp.recording_fresh_a,
        );
        (controller && bp.recording_fresh_a && prior.focused && !pointer_busy)
            || down.is_some() || released
    })
}

fn note(ui:&Ui,f:&Frame,y:&mut f32,msg:&str) {
    *y=paint::wrapped(ui.painter(),pos2(f.view.left()+f.pad,*y),msg,w::font(24.0*f.s),
        f.t.text,(f.view.width()-2.0*f.pad).max(1.0),usize::MAX).bottom()+12.0*f.s;
}

fn nickname_reviewable(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= NICKNAME_MAX_BYTES && !text.chars().any(char::is_control)
}

fn nickname_review_layout(p:&egui::Painter,text:&str,font:egui::FontId,color:Color32,width:f32)
    -> Option<std::sync::Arc<egui::Galley>> {
    if !nickname_reviewable(text) { return None; }
    let mut job=egui::text::LayoutJob::simple(text.to_owned(),font,color,width.max(1.0));
    job.wrap.break_anywhere=true;
    Some(p.layout_job(job))
}

fn paint_private_review(ui: &Ui, f: &Frame, y: &mut f32, value: &str) {
    let pos = pos2(f.view.left() + f.pad, *y);
    let width = (f.view.width() - 2.0 * f.pad).max(1.0);
    let painter = ui.painter().with_clip_rect(ui.clip_rect().intersect(f.view));
    if let Some(galley) = nickname_review_layout(&painter, value, w::font(18.0 * f.s), f.t.text, width) {
        let h = galley.size().y;
        painter.galley(pos, galley, f.t.text);
        *y += h + 8.0 * f.s;
    } else {
        note(ui, f, y, t!("Not confirmed"));
    }
}

fn submit(edit:&mut Editor, bp:&BigPicture, ui:&Ui, f:&Frame, desired: Option<String>) {
    // Revalidate both the social owner and the exact personal readback at
    // the single send boundary. Never rebase after a failed or unknown RPC.
    let friend=edit.scope.friend;
    let observed=f.app.state.personas.get(&friend.recipient).map(|p| &p.nickname);
    let live=scope(bp,f.app,friend.recipient);
    edit.submit_with(live, observed, ui.ctx().cumulative_frame_nr(), desired, Instant::now(),
        |friend, original, desired| f.app.client.try_set_nickname(friend.owner,friend.launch,
            friend.recipient,original,desired));
}

/// When open, this owns the friend body's controls: the other social actions
/// are not registered beneath a review or draft. The header remains live.
pub(super) fn draw(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame,mut y:f32,top:f32) -> Option<f32> {
    let mut edit=bp.friend_nickname.take()?;
    if scope(bp,f.app,edit.scope.friend.recipient)!=Some(edit.scope) {
        if edit.keyboard { bp.osk.reset_focus(); bp.osk.field_rect=None; }
        bp.focus.take_press();
        return None;
    }
    edit.observe_ime(ui);
    if !edit.keyboard { edit.sync_final_text(); }
    let revision=edit.revision;
    if pending_back_owns_frame(bp, ui, &edit) {
        // Keep the exact presented Back for its live press/release. If the
        // gesture fails admission, an idle frame can still show the result.
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    } else if ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard() {
        edit.poll(ui.ctx());
    }
    if edit.revision!=revision {redirect(bp,edit.id(if edit.amendable() {"edit"} else {"cancel"}));}
    let observed=f.app.state.personas.get(&edit.scope.friend.recipient).map(|p| &p.nickname);
    if matches!(edit.stage, Stage::Conflict { .. }) && !edit.conflict_readback_current(observed) {
        // Invalidate the entire review on another readback, including old
        // focus/pointer witnesses; do not silently replace the shown value.
        edit.advance(Stage::Edit);
        redirect(bp, edit.id("field"));
        ui.ctx().request_repaint();
    }
    let original_current=observed==Some(&edit.original);
    let settled=!edit.native_preedit && edit.ime_frame!=Some(ui.ctx().cumulative_frame_nr()) && !bp.osk.composing();
    let mut keep=true;
    match &edit.stage {
        Stage::Edit => {
            let field=edit.id("field");
            let (desired, clear_visible) = edit.visible_edit_actions(original_current, settled);
            restore_live_edit_focus(bp, &edit, desired.is_some(), clear_visible);
            let review_visible = edit.review_candidate(observed, settled).is_some();
            if !review_visible && bp.focus.current == Some(edit.id("review")) {
                redirect(bp, field);
            }
            if !edit.keyboard && bp.focus.current.is_none() {bp.preferred=Some(field);}
            // Never route a private nickname through compact_row's generic
            // value/QA label path. The local draft is painted separately.
            let open_field = row(bp,ui,f,&edit,"field",11,&mut y,t!("Nickname"),"");
            if !edit.keyboard {
                match edit.draft_value() {
                    Ok(value) => paint_private_review(ui, f, &mut y, value),
                    Err(problem) if !edit.text.is_empty() => {
                        // Leave the draft intact. The same field reopens editing;
                        // the notice never includes the private text or its length.
                        note(ui, f, &mut y, &problem.notice());
                    }
                    Err(_) => {}
                }
            }
            if open_field && !edit.keyboard {
                edit.keyboard=true;
                edit.revision=edit.revision.wrapping_add(1);
                bp.osk.reset_focus();
            }
            if !edit.keyboard && !original_current {
                note(ui,f,&mut y,t!("Not confirmed"));
                if review_visible
                    && row(bp, ui, f, &edit, "review", 17, &mut y, t!("Review conflict"), "")
                    && edit.begin_conflict(scope(bp, f.app, edit.scope.friend.recipient), observed,
                        settled, ui.ctx().cumulative_frame_nr())
                {
                    // Do not focus the accept action on entry.
                    redirect(bp, edit.id("cancel"));
                    ui.ctx().request_repaint();
                }
            }
            if !edit.keyboard && desired.is_some() && row(bp,ui,f,&edit,"save",12,&mut y,t!("Save"),"") {
                submit(&mut edit,bp,ui,f,desired);
                redirect(bp,edit.id("cancel"));
            }
            if !edit.keyboard && clear_visible && matches!(edit.stage,Stage::Edit) {
                if row(bp,ui,f,&edit,"clear",13,&mut y,t!("Remove nickname"),"") {
                    edit.advance(Stage::Clear);
                    redirect(bp,edit.id("cancel"));
                }
            }
            if matches!(edit.stage,Stage::Edit) && !edit.keyboard
                && row(bp,ui,f,&edit,"cancel",14,&mut y,t!("Cancel"),"") {
                keep=false;
            }
        }
        Stage::Conflict { current, .. } => {
            note(ui, f, &mut y, t!("Current"));
            paint_private_review(ui, f, &mut y, current);
            if row(bp, ui, f, &edit, "cancel", 14, &mut y, t!("Cancel"), "") {
                edit.advance(Stage::Edit);
                redirect(bp, edit.id("field"));
            } else if settled
                && row(bp, ui, f, &edit, "accept_readback", 18, &mut y, t!("Confirm"), "")
                && edit.confirm_conflict(scope(bp, f.app, edit.scope.friend.recipient), observed,
                    settled, ui.ctx().cumulative_frame_nr())
            {
                redirect(bp, edit.id("field"));
                ui.ctx().request_repaint();
            }
        }
        Stage::Clear => {
            note(ui,f,&mut y,t!("Remove nickname") );
            if !original_current {
                note(ui,f,&mut y,t!("Not confirmed"));
            }
            if row(bp,ui,f,&edit,"cancel",14,&mut y,t!("Cancel"),"") {
                edit.advance(Stage::Edit);
                redirect(bp,edit.id("clear"));
            } else if settled && original_current && row(bp,ui,f,&edit,"confirm",15,&mut y,t!("Remove nickname"),"") {
                submit(&mut edit,bp,ui,f,None);
                redirect(bp,edit.id("cancel"));
            }
        }
        Stage::Pending(..) => {
            note(ui,f,&mut y,t!("Waiting for confirmation"));
            if row(bp,ui,f,&edit,"cancel",14,&mut y,t!("Back"),"") {keep=false;}
        }
        Stage::Result(result) => {
            note(ui,f,&mut y,match result {
                client::NicknameOutcome::Observed=>t!("Saved"),
                client::NicknameOutcome::Rejected=>t!("Failed"),
                client::NicknameOutcome::Unknown=>t!("Not confirmed"),
            });
            if edit.amendable() {
                // The user may revise the original private draft, but no
                // retry is submitted without the exact current CAS witness.
                if row(bp,ui,f,&edit,"edit",16,&mut y,t!("Edit"),"") {
                    edit.advance(Stage::Edit);
                    redirect(bp,edit.id("field"));
                } else if row(bp,ui,f,&edit,"cancel",14,&mut y,t!("Cancel"),"") {keep=false;}
            } else if row(bp,ui,f,&edit,"cancel",14,&mut y,t!("Done"),"") {keep=false;}
        }
    }
    if keep {bp.friend_nickname=Some(edit);} else {redirect(bp,edit.opener);}
    Some(y-top)
}

fn nickname_field_rect(screen:Rect,height:f32,dock_top:bool,s:f32)->Option<Rect> {
    if !screen.is_finite() || !screen.is_positive() || !height.is_finite() || !s.is_finite() || s<=0.0 {
        return None;
    }
    let band=super::super::osk::activity_editor_band(screen,height,dock_top);
    if !band.is_positive() {return None;}
    let width=(820.0*s).min((band.width()-24.0*s).max(1.0)).min(band.width());
    let h=(56.0*s).min(band.height());
    let y=if dock_top {band.top()} else {band.bottom()-h};
    Some(Rect::from_min_size(pos2(band.center().x-width/2.0,y),vec2(width,h)))
}

/// The real keyboard paints a separate field beside its actual dock, even
/// after the header scrolls out. No other text owner is borrowed.
pub(in crate::bigpicture) fn paint_keyboard_field(bp:&mut BigPicture,ui:&Ui,screen:Rect,t:&ui::Theme,s:f32,now:f64) {
    let Some(edit)=bp.friend_nickname.as_ref().filter(|e|e.keyboard(bp)) else{return;};
    // This field paints before the root overlay. Use the same current
    // preference and geometry preparation as the keyboard, not its old dock.
    bp.osk.prepare_overlay_preferences(ui.ctx());
    let keyboard_height=super::super::osk::overlay_height_for_ctx(ui.ctx(),screen,s,&bp.osk);
    let dock_top=super::super::osk::overlay_dock_at_top_for_ctx(ui.ctx(),screen,s,&bp.osk);
    let Some(rect)=nickname_field_rect(screen,keyboard_height,dock_top,s) else{return;};
    let p=ui.painter().with_clip_rect(rect);
    p.rect_filled(rect,egui::CornerRadius::ZERO,Color32::from_rgb(27,31,40));
    let inset=(8.0*s).min(rect.height()*0.18).min(rect.width()*0.18);
    super::super::osk::paint_single_line_field(&p,rect.shrink(inset),&edit.text,t!("Nickname"),
        w::font(18.0*s),t,now,true,bp.osk.caret,bp.osk.selected_all);
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;
    fn open_fixture() -> (BigPicture,Id) {
        let mut bp=BigPicture::default();
        bp.open(Page::Friend(13),1.0);
        let opener=Id::new("nickname-opener-fixture");
        let scope=Scope {friend:FriendInviteScope{owner:7,login:8,launch:9,visit:bp.page_focus_epoch,recipient:13},connection_floor:2};
        bp.friend_nickname=Some(Editor::new(scope,12,Some("旧备注 fixture".to_owned()),opener));
        (bp,opener)
    }



    #[test]
    fn w53_alias_return_matches_scope_not_identical_bilingual_values() {
        let (mut bp, old_opener) = open_fixture();
        let original = Some("Same synthetic alias".to_owned());
        let cluster = "e\u{301} \u{1f469}\u{200d}\u{1f4bb}";
        let base = "Long English \u{4e2d}\u{6587} ".repeat(22);
        let draft = format!("{base}{}{cluster}", "x".repeat(
            NICKNAME_MAX_BYTES - base.len() - cluster.len(),
        ));
        assert_eq!(draft.len(), NICKNAME_MAX_BYTES);

        let origin = bp.friend_nickname.as_ref().unwrap().scope;
        bp.friend_nickname = Some(Editor::new(origin, 12, original.clone(), old_opener));
        bp.friend_nickname.as_mut().unwrap().text.clone_from(&draft);
        assert!(close_keyboard(&mut bp));
        let old_save = bp.friend_nickname.as_ref().unwrap().id("save");
        let ctx = egui::Context::default();
        let (late_reply, late_receipt) = std::sync::mpsc::channel();
        bp.friend_nickname.as_mut().unwrap().advance(Stage::Pending(
            PendingReceipt::Synthetic(late_receipt), Instant::now() + Duration::from_secs(15),
        ));

        assert!(back(&mut bp));
        assert_eq!(bp.focus.current, Some(old_opener));
        assert!(late_reply.send(client::NicknameOutcome::Rejected).is_err());

        for (recipient, time) in [(17, 2.0), (13, 3.0)] {
            bp.open(Page::Friend(recipient), time);
            let mut scope = origin;
            scope.friend.recipient = recipient;
            scope.friend.visit = bp.page_focus_epoch;
            assert!(origin != scope);
            let opener = Id::unique(("m53z-alias-opener", recipient, scope.friend.visit));
            // Even a colliding frame number and identical readbacks/drafts
            // cannot lend the abandoned Save to this friend or new visit.
            bp.friend_nickname = Some(Editor::new(scope, 12, original.clone(), opener));
            assert_eq!(bp.friend_nickname.as_ref().unwrap().text, original.as_deref().unwrap());
            bp.friend_nickname.as_mut().unwrap().text.clone_from(&draft);
            assert!(close_keyboard(&mut bp));
            let edit = bp.friend_nickname.as_mut().unwrap();
            assert_ne!(edit.id("save"), old_save);
            let desired = Some(draft.clone());
            assert!(edit.request_ready(Some(scope), Some(&original), 100, &desired));
            edit.submit_with(Some(origin), Some(&original), 100, desired.clone(), Instant::now(),
                |_, _, _| panic!("retired nickname scope reached the send sink"));
            assert!(edit.amendable());
            assert!(back(&mut bp));
            let edit = bp.friend_nickname.as_mut().unwrap();
            assert_eq!(bp.focus.current, Some(edit.id("field")));
            assert_eq!(edit.text, draft);

            let mut calls = 0;
            edit.submit_with(Some(scope), Some(&original), 101, desired.clone(), Instant::now(),
                |sent_scope, expected, sent| {
                    calls += 1;
                    assert!(sent_scope == scope.friend);
                    assert_eq!(expected, original);
                    assert_eq!(sent, desired);
                    None // Local rejection, never an RPC.
                });
            assert_eq!(calls, 1);
            assert!(edit.amendable());
            assert!(back(&mut bp));
            let edit = bp.friend_nickname.as_ref().unwrap();
            assert_eq!(edit.text, draft);
            assert_eq!(bp.focus.current, Some(edit.id("field")));

            let mut output = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                let layout = nickname_review_layout(ui.painter(), &edit.text, egui::FontId::proportional(18.0),
                    Color32::WHITE, 260.0).unwrap();
                assert_eq!(layout.text(), draft);
                assert!(!layout.elided && layout.rows.len() > 1);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            assert!(back(&mut bp));
            assert!(bp.friend_nickname.is_none());
            assert_eq!(bp.focus.current, Some(opener));
            assert_eq!(bp.page(), Page::Friend(recipient));
            assert_eq!(bp.preferred, Some(opener));
        }
    }

    #[test]
    fn m48h_nickname_retains_trailing_preedit_after_owned_enter_commit() {
        use egui::{Event, Key, Modifiers};
        // A new native composition can start before the app drains the
        // previous Enter/Commit batch. These are two separate candidates.
        for enter_first in [true, false] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut edit = m48h_nickname_ime_editor();
            let before = edit.original.clone();
            let mut first = vec![m48h_commit("\u{4e2d}"), m48h_preedit("wen")];
            first.insert(usize::from(!enter_first), Event::Key {
                key: Key::Enter, physical_key: Some(Key::Enter), pressed: true, repeat: false,
                modifiers: Modifiers::NONE,
            });
            m48h_nickname_raw(&ctx, &mut textures, &mut edit, vec![m48h_preedit("zhong")], &[]);
            m48h_nickname_raw(&ctx, &mut textures, &mut edit, first, &["\u{4e2d}"]);
            assert!(edit.native_preedit, "the distinct trailing preedit must survive");
            m48h_nickname_raw(&ctx, &mut textures, &mut edit,
                vec![m48h_commit("\u{6587}"), Event::Text("\u{6587}".into())], &["\u{6587}"]);
            m48h_nickname_raw(&ctx, &mut textures, &mut edit, vec![m48h_commit("\u{6587}")], &[]);
            assert_eq!(edit.original, before, "native candidate commits do not change the accepted nickname");
        }
    }

    #[test]
    #[allow(deprecated)]
    fn m48h_nickname_trailing_preedit_never_reopens_a_retired_or_cancelled_batch() {
        use egui::{Event, ImeEvent, Key, Modifiers};
        for (prime, batch, admitted) in [
            (false, vec![m48h_commit("old"), m48h_preedit("new")], None),
            (false, vec![m48h_preedit("new"), m48h_commit("old")], None),
            (true, vec![m48h_commit("one"), m48h_preedit("new"), m48h_commit("older")], Some("one")),
            (true, vec![m48h_commit("one"), m48h_preedit("new"),
                Event::Ime(ImeEvent::Disabled), m48h_preedit("old")], Some("one")),
            (true, vec![m48h_commit("one"), m48h_preedit("new"), m48h_preedit("")], Some("one")),
            (true, vec![m48h_commit("one"), m48h_preedit("new"), Event::Key {
                key: Key::Escape, physical_key: Some(Key::Escape), pressed: true, repeat: false,
                modifiers: Modifiers::NONE,
            }], None),
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut edit = m48h_nickname_ime_editor();
            if prime {
                m48h_nickname_raw(&ctx, &mut textures, &mut edit, vec![m48h_preedit("first")], &[]);
            }
            m48h_nickname_raw(&ctx, &mut textures, &mut edit, batch, admitted.as_slice());
            assert!(edit.native_retired && !edit.native_preedit);
            m48h_nickname_raw(&ctx, &mut textures, &mut edit, vec![m48h_commit("late")], &[]);
            m48h_nickname_raw(&ctx, &mut textures, &mut edit, vec![m48h_preedit("genuine")], &[]);
            m48h_nickname_raw(&ctx, &mut textures, &mut edit, vec![m48h_commit("fresh")], &["fresh"]);
        }
    }

    fn m48h_preedit(text: &str) -> egui::Event {
        egui::Event::Ime(egui::ImeEvent::Preedit { text: text.into(), active_range_chars: None })
    }

    fn m48h_commit(text: &str) -> egui::Event {
        egui::Event::Ime(egui::ImeEvent::Commit(text.into()))
    }

    fn m48h_nickname_ime_editor() -> Editor {
        Editor::new(Scope {
            friend: FriendInviteScope { owner: 7, login: 8, launch: 9, visit: 10, recipient: 13 },
            connection_floor: 2,
        }, 0, Some("original fixture".into()), Id::unique("m48h-opener"))
    }

    fn m48h_nickname_raw(ctx: &egui::Context, textures: &mut FrameTextures, edit: &mut Editor,
        events: Vec<egui::Event>, expected_literals: &[&str])
    {
        let mut out = ctx.run_ui(egui::RawInput { focused: true, events, ..Default::default() }, |ui| {
            edit.observe_ime(ui);
            let frame = ctx.cumulative_frame_nr();
            ui.input(|input| {
                let literals: Vec<_> = input.events.iter().filter_map(|event| match event {
                    egui::Event::Text(value) => Some(value.as_str()),
                    _ => None,
                }).collect();
                assert_eq!(literals, expected_literals);
                assert!(!input.events.iter().any(|event| matches!(event, egui::Event::Key {
                    key: egui::Key::Enter, ..
                })), "IME Enter cannot reach the launcher action owner");
            });
            assert!(edit.keyboard);
            assert!(!edit.request_ready(Some(edit.scope), Some(&edit.original), frame, &edit.desired()));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn m56d_blank_clear_never_borrows_previous_friend_receipt_or_ime() {
        use egui::Event;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut previous = m48h_nickname_ime_editor();
        let old_scope = previous.scope;
        let original = previous.original.clone();
        previous.text = "old unsaved fixture".into();
        previous.keyboard = false;
        previous.sync_final_text();
        let old_clear = previous.id("clear");
        let (late, receipt) = std::sync::mpsc::channel();
        previous.advance(Stage::Pending(
            PendingReceipt::Synthetic(receipt), Instant::now() + Duration::from_secs(15),
        ));
        // Even a colliding instance and identical comparison alias must not
        // authorize the old Clear gesture in another friend's editor.
        let mut scope = old_scope;
        scope.friend.recipient += 1;
        scope.friend.visit += 1;
        let mut edit = Editor::new(scope, previous.instance, original.clone(), Id::new("new opener"));
        assert_eq!(edit.text, original.as_deref().unwrap());
        assert_ne!(edit.id("clear"), old_clear);
        // Retiring the old owner drops its only receipt; a late failure
        // cannot put the new owner into a retry state.
        drop(previous);
        assert!(late.send(client::NicknameOutcome::Rejected).is_err());
        edit.poll(&ctx);
        assert!(matches!(edit.stage, Stage::Edit));
        m48h_nickname_raw(&ctx, &mut textures, &mut edit,
            vec![m48h_commit("\u{65e7}"), Event::Text("\u{65e7}".into())], &[]);
        assert_eq!(edit.text, original.as_deref().unwrap());
        m48h_nickname_raw(&ctx, &mut textures, &mut edit, vec![m48h_preedit("xin")], &[]);
        m48h_nickname_raw(&ctx, &mut textures, &mut edit,
            vec![m48h_commit("\u{65b0}"), Event::Text("\u{65b0}".into())], &["\u{65b0}"]);
        // Terminal frame cannot authorize even a confirmed removal.
        let terminal_frame = edit.ime_frame.expect("IME terminal observed");
        edit.keyboard = false;
        edit.text.clear();
        edit.sync_final_text();
        assert_eq!(edit.visible_edit_actions(true, true), (None, true));
        assert!(!edit.request_ready(Some(scope), Some(&original), terminal_frame + 1, &None),
            "blank text never saves or deletes from the Edit stage");
        edit.advance(Stage::Clear);
        assert!(!edit.request_ready(Some(scope), Some(&original), terminal_frame, &None));
        assert!(!edit.request_ready(Some(old_scope), Some(&original), terminal_frame + 1, &None));
        assert!(!edit.request_ready(Some(scope), Some(&None), terminal_frame + 1, &None));
        assert!(edit.request_ready(Some(scope), Some(&original), terminal_frame + 1, &None));

        let mut calls = 0;
        edit.submit_with(Some(scope), Some(&original), terminal_frame + 1, None, Instant::now(),
            |friend, expected, desired| {
                calls += 1;
                assert!(friend == scope.friend);
                assert_eq!(expected, original);
                assert_eq!(desired, None);
                None // synthetic rejection; never a real request.
            });
        assert_eq!(calls, 1);
        assert!(edit.amendable());
        assert!(edit.text.is_empty());
        assert_eq!(edit.original, original);
    }

    // Keep the real painter, focus registry and Back routes. Demo/no-local
    // startup installs a synthetic client in a separate, temporary profile;
    // only its in-memory state impersonates a live friend readback.
    fn with_nickname_demo(
        test: &str,
        child_key: &str,
        scenario: impl FnOnce(&egui::Context, &mut SteamApp),
    ) {
        if std::env::var_os(child_key).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &format!("{module}::{test}"), "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(child_key, "1").env("AURORA_WAYLAND_PROBE", "1")
                .env("RUST_MIN_STACK", "8388608");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"] {
                child.env(key, home.path());
            }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout)
                .contains("NICKNAME_DEMO_TEST_RAN"), "{out:?}");
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut app = SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
        assert!(app.demo && app.local.games.is_empty());
        app.demo = false; // Only the UI branch changes; the client is still the demo client.
        app.state = client::State::default();
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.link = client::Link::Online;
        app.state.steam_id = 7;
        app.state.account = "synthetic-fixture".into();
        app.state.launch_epoch = 9;
        for id in [13, 17] {
            app.state.friends.insert(id, model::Relationship::Friend);
            app.state.personas.insert(id, model::Persona {
                steam_id: id, name: "Same fixture name".into(), ..Default::default()
            });
        }
        scenario(&ctx, &mut app);
        println!("NICKNAME_DEMO_TEST_RAN");
    }

    fn nickname_frame(
        ctx: &egui::Context, textures: &mut FrameTextures, bp: &mut BigPicture,
        app: &mut SteamApp, scale: f32, a: bool, events: Vec<egui::Event>,
    ) -> (Vec<String>, Option<Rect>) {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1080.0, 900.0));
        let (out, focused, _) = nickname_frame_in(ctx, textures, bp, app, screen, scale, a, events);
        (nickname_labels(&out), focused)
    }

    fn nickname_labels(out: &egui::FullOutput) -> Vec<String> {
        out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
            _ => None,
        }).collect()
    }

    fn nickname_frame_in(
        ctx: &egui::Context, textures: &mut FrameTextures, bp: &mut BigPicture,
        app: &mut SteamApp, screen: Rect, scale: f32, a: bool, events: Vec<egui::Event>,
    ) -> (egui::FullOutput, Option<Rect>, Option<egui::Response>) {
        let Page::Friend(recipient) = bp.page() else { panic!("friend fixture page") };
        let now = 2.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
        let mut actions = Vec::new();
        let mut focused = None;
        let mut chat = None;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(now), focused: true, events, ..Default::default()
        }, |ui| {
            bp.recording_fresh_a = a;
            bp.focus.begin(ui, None, a);
            let mut f = Frame {
                app, actions: &mut actions, t: ui::Theme::default(), s: scale, view: screen,
                pad: 24.0, now, x: false, y: false, lb: false, rb: false, lt: false,
                rt: false, start: false, stick_scroll: 0.0,
            };
            super::super::friend_page(bp, ui, &mut f, 16.0, recipient);
            // Read after registration, while this pass still owns its geometry.
            chat = ui.ctx().read_response(super::super::friend_chat_id());
            paint_keyboard_field(bp, ui, screen, &f.t, scale, now);
            focused = bp.focus.focused().map(|(rect, _)| rect);
        });
        textures.finish(&mut out);
        assert!(actions.is_empty());
        (out, focused, chat)
    }

    #[test]
    fn m45e_nickname_friend_removed_under_osk_retires_before_reselect() {
        use egui::{Event, ImeEvent};
        with_nickname_demo("m45e_nickname_friend_removed_under_osk_retires_before_reselect",
            "AURORA_M45E_NICKNAME_REMOVED_CHILD", |ctx, app| {
            let mut textures = FrameTextures::default();
            let opener = Id::unique(("bp-friend-act", "nickname"));
            let mut bp = BigPicture::default();
            bp.open(Page::Friend(13), 1.0);
            nickname_frame(ctx, &mut textures, &mut bp, app, 1.0, false, vec![]);
            bp.focus.current = Some(opener);
            nickname_frame(ctx, &mut textures, &mut bp, app, 1.0, false, vec![]);
            nickname_frame(ctx, &mut textures, &mut bp, app, 1.0, true, vec![]);
            let edit = bp.friend_nickname.as_mut().expect("original real nickname opener");
            edit.text = "retired draft".into();
            let prior = edit.id("field");
            bp.osk.field_rect = Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(50.0, 30.0)));

            app.state.friends.remove(&13);
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                retire(&mut bp, app, ui.ctx());
            });
            textures.finish(&mut out);
            assert!(bp.friend_nickname.is_none() && bp.osk.field_rect.is_none());
            assert!(!bp.osk_open());
            bp.back(2.0);
            bp.open(Page::Friend(17), 3.0);

            nickname_frame(ctx, &mut textures, &mut bp, app, 1.0, false, vec![]);
            bp.focus.current = Some(opener);
            nickname_frame(ctx, &mut textures, &mut bp, app, 1.0, false, vec![]);
            nickname_frame(ctx, &mut textures, &mut bp, app, 1.0, true, vec![]);
            let edit = bp.friend_nickname.as_ref().expect("same display name, different friend");
            assert_ne!(edit.id("field"), prior);
            assert_eq!(edit.scope.friend.recipient, 17);
            let mut leaked_text = false;
            let mut out = ctx.run_ui(egui::RawInput { focused: true,
                events: vec![Event::Ime(ImeEvent::Commit("old material".into())), Event::Text("old material".into())],
                ..Default::default() }, |ui| {
                prepare_native_ime(&mut bp, ui.ctx());
                leaked_text = ui.input(|i| i.events.iter().any(|e| matches!(e, Event::Text(s) if s == "old material")));
            });
            textures.finish(&mut out);
            assert!(!leaked_text && bp.friend_nickname.as_ref().unwrap().text.is_empty());
            bp.back(3.1);
            bp.back(3.2);
            assert!(bp.friend_nickname.is_none());
            assert_eq!(bp.focus.current, Some(opener));
        });
    }

    #[test]
    fn m45e_nickname_pending_back_owns_late_receipt_and_reopen() {
        with_nickname_demo("m45e_nickname_pending_back_owns_late_receipt_and_reopen",
            "AURORA_M45E_NICKNAME_BACK_CHILD", |ctx, app| {
            let mut textures = FrameTextures::default();
            let opener = Id::unique(("bp-friend-act", "nickname"));
            for old_outcome in [client::NicknameOutcome::Observed, client::NicknameOutcome::Rejected] {
                let mut bp = BigPicture::default();
                bp.open(Page::Friend(13), 1.0);
                // Go through the real, witnessed friend action before seeding
                // the demo-only receipt. An unpainted page return can reveal
                // focus but cannot witness a Back, even if it paints the text.
                nickname_frame(ctx, &mut textures, &mut bp, app, 1.0, false, vec![]);
                bp.focus.current = Some(opener);
                nickname_frame(ctx, &mut textures, &mut bp, app, 1.0, false, vec![]);
                nickname_frame(ctx, &mut textures, &mut bp, app, 1.0, true, vec![]);
                assert!(close_keyboard(&mut bp));
                let (reply, receipt) = std::sync::mpsc::channel();
                let edit = bp.friend_nickname.as_mut().expect("witnessed nickname opener");
                assert_eq!(edit.scope.friend.recipient, 13);
                edit.text = "first private draft".to_owned();
                edit.advance(Stage::Pending(PendingReceipt::Synthetic(receipt), Instant::now() + Duration::from_secs(15)));
                let cancel = edit.id("cancel");
                redirect(&mut bp, cancel);
                let (labels, _) = nickname_frame(ctx, &mut textures, &mut bp, app, 1.0, false, vec![]);
                assert!(labels.iter().any(|label| label == t!("Waiting for confirmation")));
                let edit = bp.friend_nickname.as_ref().expect("Pending before receipt");
                let cache = Id::unique(("bp-friend-invite-witness", ctx.viewport_id(), 14u8));
                let witness = ctx.data(|d| {
                    d.get_temp::<FriendInviteWitness<(u64, u64, u64, &'static str)>>(cache)
                }).expect("Pending Back was fully presented");
                assert!(witness.focused);
                assert_eq!(witness.frame.checked_add(1), Some(ctx.cumulative_frame_nr()));
                assert!(witness.shown.scope == edit.scope.friend);
                assert_eq!(witness.shown.action, (edit.instance, edit.revision, edit.final_revision, "cancel"));
                reply.send(old_outcome).unwrap();
                nickname_frame(ctx, &mut textures, &mut bp, app, 1.0, true, vec![]);
                assert!(bp.friend_nickname.is_none(), "presented Back must beat a result in that frame");
                assert_eq!(bp.focus.current, Some(opener));

                // Reopen through the real friend action; no retired receipt
                // can overwrite the new private draft or its focus.
                nickname_frame(ctx, &mut textures, &mut bp, app, 1.0, false, vec![]);
                nickname_frame(ctx, &mut textures, &mut bp, app, 1.0, false, vec![]);
                nickname_frame(ctx, &mut textures, &mut bp, app, 1.0, true, vec![]);
                let edit = bp.friend_nickname.as_mut().expect("new nickname visit");
                assert!(edit.text.is_empty());
                edit.text = "fresh private draft".into();
                let (reply, receipt) = std::sync::mpsc::channel();
                edit.keyboard = false;
                edit.advance(Stage::Pending(PendingReceipt::Synthetic(receipt), Instant::now() + Duration::from_secs(15)));
                reply.send(client::NicknameOutcome::Rejected).unwrap();
                let (labels, _) = nickname_frame(ctx, &mut textures, &mut bp, app, 1.0, false, vec![]);
                assert!(labels.iter().any(|label| label == t!("Failed")));
                let edit = bp.friend_nickname.as_ref().unwrap();
                assert_eq!(edit.text, "fresh private draft");
                assert!(edit.amendable());
                assert_eq!(bp.focus.current, Some(edit.id("edit")));
                bp.back(3.0);
                assert!(matches!(bp.friend_nickname.as_ref().unwrap().stage, Stage::Edit));
                assert_eq!(bp.friend_nickname.as_ref().unwrap().text, "fresh private draft");
            }
        });
    }

    #[test]
    fn m46j_nickname_direct_handoff_and_reconnect_require_new_save() {
        with_nickname_demo(
            "m46j_nickname_direct_handoff_and_reconnect_require_new_save",
            "AURORA_M46J_NICKNAME_HANDOFF_CHILD",
            |ctx, app| {
                let mut textures = FrameTextures::default();
                let opener = Id::unique(("bp-friend-act", "nickname"));
                let draw = |textures: &mut FrameTextures, bp: &mut BigPicture,
                            app: &mut SteamApp, a| {
                    nickname_frame(ctx, textures, bp, app, 1.0, a, vec![]).0
                };
                let retire_tick = |textures: &mut FrameTextures, bp: &mut BigPicture,
                                   app: &SteamApp| {
                    let mut out = ctx.run_ui(
                        egui::RawInput { focused: true, ..Default::default() },
                        |ui| retire(bp, app, ui.ctx()),
                    );
                    textures.finish(&mut out);
                };
                let open_editor = |textures: &mut FrameTextures, bp: &mut BigPicture,
                                   app: &mut SteamApp| {
                    draw(textures, bp, app, false);
                    bp.focus.current = Some(opener);
                    draw(textures, bp, app, false);
                    draw(textures, bp, app, true);
                    assert!(bp.friend_nickname.is_some(), "witnessed friend action");
                };

                for outcome in [client::NicknameOutcome::Observed, client::NicknameOutcome::Rejected] {
                    let mut bp = BigPicture::default();
                    bp.open(Page::Friend(13), 1.0);
                    app.state.link = client::Link::Online;
                    app.state.personas.get_mut(&13).unwrap().nickname = Some("first alias".into());
                    app.state.personas.get_mut(&17).unwrap().nickname = Some("second alias".into());
                    open_editor(&mut textures, &mut bp, app);
                    assert!(close_keyboard(&mut bp));
                    let old = bp.friend_nickname.as_mut().unwrap();
                    old.text = "submitted first alias".into();
                    let (sender, receipt) = std::sync::mpsc::channel();
                    old.advance(Stage::Pending(
                        PendingReceipt::Synthetic(receipt), Instant::now() + Duration::from_secs(15),
                    ));
                    let old_cancel = old.id("cancel");
                    let labels = draw(&mut textures, &mut bp, app, false);
                    assert!(labels.iter().any(|label| label == t!("Waiting for confirmation")));

                    // A new friend page can arrive before the pending nickname
                    // gets a chance to draw again. No Back on the old result.
                    bp.open(Page::Friend(17), 2.0);
                    if outcome == client::NicknameOutcome::Observed {
                        app.state.personas.get_mut(&13).unwrap().nickname =
                            Some("submitted first alias".into());
                    }
                    sender.send(outcome).unwrap();
                    retire_tick(&mut textures, &mut bp, app);
                    assert!(bp.friend_nickname.is_none(), "retire before observing the old result");
                    open_editor(&mut textures, &mut bp, app);
                    let new = bp.friend_nickname.as_mut().unwrap();
                    assert_eq!(new.scope.friend.recipient, 17);
                    assert_ne!(new.id("cancel"), old_cancel);
                    assert_eq!(new.text, "second alias");

                    let draft = "\u{4e2d}".repeat(171);
                    new.text = draft.clone();
                    assert!(close_keyboard(&mut bp));
                    let labels = draw(&mut textures, &mut bp, app, false);
                    assert!(labels.iter().any(|label| label == &DraftProblem::TooLong.notice()));
                    assert!(!labels.iter().any(|label| label == t!("Save")
                        || label == t!("Saved") || label == t!("Failed")));
                    assert_eq!(bp.friend_nickname.as_ref().unwrap().text, draft);

                    // An offline/reconnecting page cannot keep an editable
                    // witness; re-entry after a reconnection starts afresh.
                    app.state.link = client::Link::Reconnecting { attempt: 1, retry_in: 0 };
                    retire_tick(&mut textures, &mut bp, app);
                    assert!(bp.friend_nickname.is_none() && !bp.osk_open());
                    bp.focus.current = Some(opener);
                    let labels = draw(&mut textures, &mut bp, app, true);
                    assert!(bp.friend_nickname.is_none());
                    assert!(!labels.iter().any(|label| label == t!("Saved") || label == t!("Failed")));
                    app.state.link = client::Link::Online;
                    app.state.personas.get_mut(&17).unwrap().nickname = Some("refreshed second".into());

                    open_editor(&mut textures, &mut bp, app);
                    assert_eq!(bp.friend_nickname.as_ref().unwrap().text, "refreshed second");
                    bp.friend_nickname.as_mut().unwrap().text = "explicit second retry".into();
                    assert!(close_keyboard(&mut bp));
                    let field = bp.friend_nickname.as_ref().unwrap().id("field");
                    let save = bp.friend_nickname.as_ref().unwrap().id("save");
                    bp.focus.current = Some(old_cancel);
                    let labels = draw(&mut textures, &mut bp, app, true);
                    assert!(labels.iter().any(|label| label == t!("Save")));
                    assert!(matches!(bp.friend_nickname.as_ref().unwrap().stage, Stage::Edit));
                    bp.focus.current = Some(save);
                    draw(&mut textures, &mut bp, app, false);
                    draw(&mut textures, &mut bp, app, true); // actual Save; demo sender rejects locally
                    let edit = bp.friend_nickname.as_ref().unwrap();
                    assert_eq!(edit.text, "explicit second retry");
                    assert!(edit.amendable());
                    assert!(back(&mut bp)); // cancel failure review only
                    let edit = bp.friend_nickname.as_ref().unwrap();
                    assert!(matches!(edit.stage, Stage::Edit));
                    assert_ne!(edit.id("field"), field);
                    assert_eq!(bp.focus.current, Some(edit.id("field")));
                    assert!(back(&mut bp)); // cancel original draft, without a second write
                    assert!(bp.friend_nickname.is_none());
                    assert_eq!(bp.focus.current, Some(opener));
                    assert_eq!(bp.page(), Page::Friend(17));
                }
            },
        );
    }

    #[test]
    fn w53_nickname_invalid_draft_has_private_actionable_feedback() {
        with_nickname_demo("w53_nickname_invalid_draft_has_private_actionable_feedback",
            "AURORA_W53_NICKNAME_LIMIT_CHILD", |ctx, app| {
            let mut textures = FrameTextures::default();
            let opener = Id::unique(("bp-friend-act", "nickname"));
            for (recipient, language, scale, dock_top) in [
                (13, i18n::Lang::English, 1.0, false),
                (17, i18n::Lang::SimplifiedChinese, 1.5, true),
            ] {
                i18n::set_language(language);
                let mut bp = BigPicture::default();
                bp.open(Page::Friend(recipient), 1.0);
                bp.focus.current = Some(opener);
                nickname_frame(ctx, &mut textures, &mut bp, app, scale, false, vec![]);
                nickname_frame(ctx, &mut textures, &mut bp, app, scale, true, vec![]);
                // The arrival restores logical focus before it has a live row
                // witness. That first A cannot authorize opening the editor.
                assert!(bp.friend_nickname.is_none(), "unwitnessed entry A");
                let (labels, focused) = nickname_frame(ctx, &mut textures, &mut bp, app, scale, false, vec![]);
                assert!(labels.iter().any(|label| label == t!("Add nickname…")));
                assert!(focused.is_some_and(|rect| rect.is_positive()) && bp.focus.current == Some(opener));
                nickname_frame(ctx, &mut textures, &mut bp, app, scale, true, vec![]);
                let edit = bp.friend_nickname.as_mut().expect("real launcher Add nickname");
                assert_eq!(edit.scope.friend.recipient, recipient);
                assert!(edit.original.is_none() && edit.text.is_empty());

                let too_long = "\u{4e2d}".repeat(171);
                assert_eq!(too_long.len(), 513);
                edit.text = too_long.clone();
                bp.osk.avoid_rect = Some(Rect::from_center_size(
                    pos2(500.0, if dock_top { 750.0 } else { 150.0 }), vec2(40.0, 40.0)));
                nickname_frame(ctx, &mut textures, &mut bp, app, scale, false, vec![]);
                assert!(close_keyboard(&mut bp));
                let edit = bp.friend_nickname.as_ref().unwrap();
                let field = edit.id("field");
                bp.focus.current = Some(edit.id("save"));
                let (labels, _) = nickname_frame(ctx, &mut textures, &mut bp, app, scale, true, vec![]);
                assert!(labels.iter().any(|label| label == &DraftProblem::TooLong.notice()));
                assert!(!labels.iter().any(|label| label == t!("Save")
                    || label == t!("Remove nickname") || label == &too_long));
                assert_eq!(bp.focus.current, Some(field));
                assert_eq!(bp.friend_nickname.as_ref().unwrap().text, too_long);

                for invalid in ["  \t ", "a\u{0007}b"] {
                    bp.friend_nickname.as_mut().unwrap().text = invalid.into();
                    let (labels, _) = nickname_frame(ctx, &mut textures, &mut bp, app, scale, false, vec![]);
                    assert!(labels.iter().any(|label| label == t!("Invalid value")));
                    assert!(!labels.iter().any(|label| label == t!("Save") || label == t!("Remove nickname")));
                }

                let limit = format!("{}ab", "\u{4e2d}".repeat(170));
                assert_eq!(limit.len(), 512);
                bp.friend_nickname.as_mut().unwrap().text = limit.clone();
                let (labels, _) = nickname_frame(ctx, &mut textures, &mut bp, app, scale, false, vec![]);
                assert!(labels.iter().any(|label| label == t!("Save")));
                assert!(!labels.iter().any(|label| label == &DraftProblem::TooLong.notice()));
                let edit = bp.friend_nickname.as_ref().unwrap();
                let desired = Some(limit);
                let mut stale = edit.scope;
                stale.friend.recipient = if recipient == 13 { 17 } else { 13 };
                assert!(!edit.request_ready(Some(stale), Some(&None), u64::MAX, &desired));
                assert!(edit.request_ready(Some(edit.scope), Some(&None), u64::MAX, &desired));
                assert!(back(&mut bp));
                assert_eq!(bp.focus.current, Some(opener));
            }
        });
    }

    #[test]
    fn w53_friend_nickname_drawer_never_admits_a_dead_button() {
        with_nickname_demo("w53_friend_nickname_drawer_never_admits_a_dead_button",
            "AURORA_W53_NICKNAME_DRAWER_CHILD", |ctx, app| {
            let mut textures = FrameTextures::default();
            use crate::bigpicture::steam_skin_switch::{ActiveSkin, publish_active_skin};
            let opener = Id::unique(("bp-friend-act", "nickname"));
            let chat = super::super::friend_chat_id();
            // Both skins expose the exact same localized action. Only Steam's
            // primary CTA capitalizes its painted caption, after localization.
            for lang in i18n::Lang::ALL {
                i18n::set_language(lang);
                for skin in ActiveSkin::ALL {
                    publish_active_skin(ctx, skin);
                    for (width, scale) in [(1080.0, 1.0), (640.0, 1.5)] {
                        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 900.0));
                        let mut launcher = BigPicture::default();
                        launcher.open(Page::Friend(13), 1.0);
                        launcher.focus.current = Some(opener);
                        let (out, rect, _) = nickname_frame_in(ctx, &mut textures, &mut launcher, app, screen, scale, false, vec![]);
                        assert!(nickname_labels(&out).iter().any(|label| label == t!("Add nickname…")));
                        let old_hit = rect.expect("launcher nickname focus registration").center();
                        assert!(screen.contains(old_hit));

                        for (pages, recipient) in [(false, 13), (true, 17)] {
                            let mut bp = BigPicture::game_drawer();
                            bp.switch_tab(Tab::Friends, 0.1, true);
                            if pages { bp.select_page(); }
                            bp.open(Page::Friend(recipient), 1.0);
                            bp.focus.current = Some(opener); // stale launcher focus, never a live drawer item
                            for phase in [egui::TouchPhase::Start, egui::TouchPhase::End] {
                                let touch = egui::Event::Touch { device_id: egui::TouchDeviceId(7),
                                    id: egui::TouchId(1), phase, pos: old_hit, force: None };
                                let (out, rect, response) = nickname_frame_in(ctx, &mut textures, &mut bp, app, screen, scale,
                                    false, vec![touch]);
                                assert!(rect.is_none() && !bp.focus.exists(opener));
                                assert!(!nickname_labels(&out).iter().any(|label| label == t!("Add nickname…")));
                                assert!(bp.focus.exists(chat));
                                let message = t!("Send a message");
                                assert_eq!(super::super::qa_social_page_action_label(&bp.page(), chat)
                                    .as_deref(), Some(message));
                                let action = response.expect("registered chat action");
                                assert!(action.enabled() && action.sense.senses_click()
                                    && action.rect.is_positive() && screen.contains_rect(action.rect)
                                    && action.interact_rect == action.rect);
                                let visible = if skin.is_steam_game_mode() { message.to_uppercase() }
                                    else { message.to_owned() };
                                assert!(out.shapes.iter().any(|s| {
                                    let egui::Shape::Text(text) = &s.shape else { return false };
                                    let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                                    text.galley.text() == visible && !text.galley.elided && ink.is_positive()
                                        && action.rect.intersect(s.clip_rect).contains_rect(ink)
                                }), "missing fully visible chat caption: {lang:?} {skin:?} {width} {scale}");
                            }
                            let (_, rect, _) = nickname_frame_in(ctx, &mut textures, &mut bp, app, screen, scale, true, vec![]);
                            assert!(rect.is_none() && bp.friend_nickname.is_none());
                            bp.back(3.0);
                            assert_eq!(bp.page(), Page::Tab(Tab::Friends));
                        }
                    }
                }
            }
        });
    }

    #[test]
    fn w53_friend_nickname_first_paint_after_dock_preference_publish_avoids_actual_keyboard() {
        use crate::bigpicture::{
            osk, osk_prefs::{OskPositionMode, OskPreferences}, steam_skin_switch::ActiveSkin,
        };
        for scale in [1.0, 1.42, 1.5] {
            for first_top in [false, true] {
                let (mut bp, opener) = open_fixture();
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                let mut textures = FrameTextures::default();
                bp.skin.set_skin(ActiveSkin::SteamGameMode);
                bp.sync_skin_with_ctx(&ctx);
                super::super::super::paint::set_reduced_motion_ctx(&ctx, true);
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1120.0, 800.0));
                let theme = ui::Theme::default();
                let draft = bp.friend_nickname.as_ref().unwrap().text.clone();
                let target = bp.friend_nickname.as_ref().unwrap().id("field");

                // This real foreground Area has one invisible measurement pass
                // on a fresh Context. Publish each changed preference only
                // after that, and require its *first* paint to use the new dock.
                for (step, preference) in [None, Some((first_top, 85)), Some((!first_top, 125))]
                    .into_iter().enumerate()
                {
                    if let Some((top, scale_pct)) = preference {
                        osk::publish_overlay_preferences_for_test(&ctx, OskPreferences {
                            position: if top { OskPositionMode::DockTop } else { OskPositionMode::DockBottom },
                            scale_pct,
                            ..Default::default()
                        });
                    }
                    let now = 1.0 + step as f64;
                    let mut input = egui::RawInput {
                        screen_rect: Some(screen), focused: true, time: Some(now), ..Default::default()
                    };
                    input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
                    let mut dock = None;
                    let mut ops = Vec::new();
                    let mut out = ctx.run_ui(input, |ui| {
                        ui.set_clip_rect(screen);
                        bp.osk.sync_target(target, &draft);
                        paint_keyboard_field(&mut bp, ui, screen, &theme, scale, now);
                        ops = osk::draw_overlay(
                            &mut bp.osk, ui, &theme, scale, screen, now, "Done", osk::OskInput::default(),
                        );
                        dock = osk::painted_keyboard_rect(&ctx);
                    });
                    textures.finish(&mut out);

                    assert!(ops.is_empty());
                    let Some((top, _)) = preference else {
                        assert!(dock.is_none(), "sizing-only Area must not reserve keyboard space");
                        continue;
                    };
                    let dock = dock.expect("actual same-frame nickname keyboard");
                    let field = out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Rect(rect) if rect.fill == Color32::from_rgb(27, 31, 40) => Some(rect.rect),
                        _ => None,
                    }).expect("actual same-frame nickname field");
                    assert!(screen.contains_rect(field) && field.is_positive());
                    assert_eq!(dock.center().y < screen.center().y, top);
                    assert!(if top { dock.bottom() <= field.top() } else { field.bottom() <= dock.top() },
                        "step={step} scale={scale} top={top} field={field:?} dock={dock:?}");
                }

                bp.back(3.0);
                assert!(!bp.osk_open());
                let edit = bp.friend_nickname.as_ref().unwrap();
                assert_eq!(edit.text, draft);
                assert_eq!(bp.focus.current, Some(edit.id("field")));
                bp.back(4.0);
                assert!(bp.friend_nickname.is_none());
                assert_eq!(bp.focus.current, Some(opener));
            }
        }
    }

    #[test]
    fn w52_friend_nickname_b_closes_keyboard_then_editor_without_saving_and_returns_focus() {
        let (mut bp,opener)=open_fixture();
        assert!(bp.osk_open());
        bp.friend_nickname.as_mut().unwrap().text="new synthetic note".into();
        bp.back(2.0);
        assert!(!bp.osk_open());
        assert_eq!(bp.friend_nickname.as_ref().unwrap().text,"new synthetic note");
        bp.back(2.0);
        assert!(bp.friend_nickname.is_none());
        assert_eq!(bp.page(),Page::Friend(13));
        assert_eq!(bp.focus.current,Some(opener));
    }

    #[test]
    fn m24j_nickname_ime_latest_text_only_and_amendable_failure() {
        let (mut bp,_) = open_fixture();
        let draft = "中文 e\u{301} 👩‍👩‍👧‍👦".repeat(8);
        bp.friend_nickname.as_mut().unwrap().text=draft.clone();
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput { focused:true, events:vec![egui::Event::Ime(
            egui::ImeEvent::Preedit {text:"ni".into(),active_range_chars:None})], ..Default::default() }, |ui| {
            bp.friend_nickname.as_mut().unwrap().observe_ime(ui);
        });
        textures.finish(&mut out);
        assert!(bp.friend_nickname.as_ref().unwrap().native_preedit);
        bp.back(2.0);
        assert!(bp.osk_open(), "first B retires composition only");
        assert_eq!(bp.friend_nickname.as_ref().unwrap().text,draft);
        bp.back(2.0);
        assert!(!bp.osk_open());
        let edit=bp.friend_nickname.as_mut().unwrap();
        let scope=edit.scope;
        let observed=edit.original.clone();
        let old_revision=edit.final_revision;
        let prior=edit.desired();
        edit.text.push('中');
        assert!(!edit.request_ready(Some(scope),Some(&observed),100,&prior));
        edit.sync_final_text();
        assert_ne!(old_revision,edit.final_revision);
        let final_text=edit.desired();
        assert_eq!(final_text.as_ref(),Some(&edit.text));
        assert!(!edit.request_ready(None,Some(&observed),100,&final_text));
        assert!(!edit.request_ready(Some(scope),None,100,&final_text));
        let other_scope=Scope{friend:FriendInviteScope{recipient:99,..scope.friend},..scope};
        assert!(!edit.request_ready(Some(other_scope),Some(&observed),100,&final_text));
        let relogin=Scope{friend:FriendInviteScope{launch:scope.friend.launch+1,..scope.friend},..scope};
        assert!(!edit.request_ready(Some(relogin),Some(&observed),100,&final_text));
        let contrary=Some("changed by synthetic external fixture".to_owned());
        assert!(!edit.request_ready(Some(scope),Some(&contrary),100,&final_text));
        let mut ime_frame=0;
        let mut out = ctx.run_ui(egui::RawInput { focused:true, events:vec![egui::Event::Ime(
            egui::ImeEvent::Commit("中".into()))], ..Default::default() }, |ui| {
            edit.observe_ime(ui);
            ime_frame=ui.ctx().cumulative_frame_nr();
            assert!(!edit.request_ready(Some(scope),Some(&observed),ime_frame,&final_text));
        });
        textures.finish(&mut out);
        // Stale/offline requests do not reach the synthetic sink.
        edit.submit_with(None,Some(&observed),ime_frame+1,final_text.clone(),Instant::now(),
            |_,_,_|panic!("invalid scope must never send"));
        assert!(edit.amendable());
        edit.advance(Stage::Edit);
        let mut calls=0;
        edit.submit_with(Some(scope),Some(&observed),ime_frame+1,final_text.clone(),Instant::now(),
            |friend,old,desired| {
                calls+=1;
                assert!(friend==scope.friend);
                assert_eq!(old,observed);
                assert_eq!(desired,final_text);
                None // synthetic rejection, not a real RPC
            });
        assert_eq!(calls,1);
        assert!(edit.amendable());
        assert_eq!(edit.text,final_text.clone().unwrap());
        edit.advance(Stage::Result(client::NicknameOutcome::Unknown));
        bp.back(3.0);
        let edit=bp.friend_nickname.as_mut().unwrap();
        assert!(matches!(edit.stage,Stage::Edit));
        assert_eq!(edit.text,final_text.unwrap());
        edit.text=draft.repeat(5);
        assert!(edit.desired().is_none(), "oversize composed text is rejected, not split");
    }

    #[test]
    fn w52_m25l_nickname_native_b_fences_late_commit_and_only_fresh_composition() {
        use egui::{Event,ImeEvent};
        let (mut bp,opener)=open_fixture();
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let pre=|text:&str|Event::Ime(ImeEvent::Preedit{text:text.into(),active_range_chars:None});
        let commit=|text:&str|Event::Ime(ImeEvent::Commit(text.into()));
        let text=|s:&str|Event::Text(s.into());
        let mut frame = |bp:&mut BigPicture,events:Vec<Event>| {
            let mut result=ctx.run_ui(egui::RawInput{focused:true,events,..Default::default()},|ui| {
                prepare_native_ime(bp,ui.ctx());
                let edit=bp.friend_nickname.as_mut().unwrap();
                let target=edit.id("field");
                bp.osk.sync_target(target,&edit.text);
                super::super::super::osk::edit_launcher_physical_segment(&mut bp.osk,&mut edit.text,ui.ctx(),
                    true,true,false,None);
            });
            textures.finish(&mut result);
        };
        let original=bp.friend_nickname.as_ref().unwrap().text.clone();
        frame(&mut bp,vec![pre("ni")]);
        assert!(bp.friend_nickname.as_ref().unwrap().native_preedit);
        bp.back(2.0); // composition only
        assert!(bp.osk_open());
        frame(&mut bp,vec![commit("迟到"),text("迟到")]);
        assert_eq!(bp.friend_nickname.as_ref().unwrap().text,original);
        frame(&mut bp,vec![pre("xin"),commit("同批旧"),text("同批旧")]);
        assert_eq!(bp.friend_nickname.as_ref().unwrap().text,original);
        frame(&mut bp,vec![pre("xin")]);
        frame(&mut bp,vec![commit("新"),text("新")]);
        let after=bp.friend_nickname.as_ref().unwrap().text.clone();
        assert!(after.contains('新') && after.matches('新').count()==1);
        // Back in this terminal event batch cancels, not saves or exits.
        bp.back(2.1);
        assert!(bp.osk_open());
        assert_eq!(bp.friend_nickname.as_ref().unwrap().text,original);
        frame(&mut bp,vec![pre("fresh")]);
        frame(&mut bp,vec![commit("更"),text("更")]);
        frame(&mut bp,vec![commit("更"),text("更")]); // duplicate has no new preedit
        assert_eq!(bp.friend_nickname.as_ref().unwrap().text.matches('更').count(),1);
        bp.back(2.2);
        assert!(!bp.osk_open());
        bp.back(2.3);
        assert!(bp.friend_nickname.is_none());
        assert_eq!(bp.focus.current,Some(opener));
        assert_eq!(bp.page(),Page::Friend(13));
    }


    #[test]
    fn w53_nickname_terminal_batch_cannot_apply_a_second_literal_edit_at_byte_limit() {
        use egui::{Event, ImeEvent, Key, Modifiers};
        let (mut bp, opener) = open_fixture();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let pre = || Event::Ime(ImeEvent::Preedit { text: "zhong".into(), active_range_chars: None });
        let commit = || Event::Ime(ImeEvent::Commit("\u{4e2d}".into()));
        let key = |key, modifiers| Event::Key {
            key, physical_key: Some(key), pressed: true, repeat: false, modifiers,
        };
        let mut frame = |bp: &mut BigPicture, events: Vec<Event>| {
            let mut out = ctx.run_ui(egui::RawInput { focused: true, events, ..Default::default() }, |ui| {
                prepare_native_ime(bp, ui.ctx());
                let edit = bp.friend_nickname.as_mut().unwrap();
                bp.osk.sync_target(edit.id("field"), &edit.text);
                super::super::super::osk::edit_launcher_physical_segment(
                    &mut bp.osk, &mut edit.text, ui.ctx(), true, true, false, None,
                );
            });
            textures.finish(&mut out);
        };
        let prefix = format!("{}ab", "\u{7248}".repeat(169));
        assert_eq!(prefix.len(), 509);
        bp.friend_nickname.as_mut().unwrap().text.clone_from(&prefix);
        frame(&mut bp, vec![pre()]);
        frame(&mut bp, vec![commit(), Event::Text("\u{4e2d}".into()),
            Event::Text("unattributed".into()), commit(), key(Key::Enter, Modifiers::NONE)]);
        let edit = bp.friend_nickname.as_ref().unwrap();
        assert_eq!(edit.text.len(), 512);
        assert_eq!(edit.text, format!("{prefix}\u{4e2d}"));
        assert!(edit.desired().is_some(), "exact byte limit stays valid");
        assert!(!edit.request_ready(Some(edit.scope), Some(&edit.original), u64::MAX, &edit.desired()));
        assert!(back(&mut bp)); // terminal-batch Back rolls back the accepted commit.
        assert!(bp.osk_open());
        assert_eq!(bp.friend_nickname.as_ref().unwrap().text, prefix);
        frame(&mut bp, vec![commit(), Event::Text("stale".into())]);
        assert_eq!(bp.friend_nickname.as_ref().unwrap().text, prefix);

        frame(&mut bp, vec![pre()]);
        frame(&mut bp, vec![commit()]);
        frame(&mut bp, vec![Event::Text("x".into())]); // new physical frame still owns its text.
        assert_eq!(bp.friend_nickname.as_ref().unwrap().draft_value(), Err(DraftProblem::TooLong));
        frame(&mut bp, vec![key(Key::A, Modifiers::COMMAND), key(Key::Delete, Modifiers::NONE)]);
        assert!(bp.friend_nickname.as_ref().unwrap().text.is_empty());
        assert!(close_keyboard(&mut bp));
        let edit = bp.friend_nickname.as_ref().unwrap();
        assert_eq!(bp.focus.current, Some(edit.id("field")));
        assert_eq!(edit.visible_edit_actions(true, true), (None, true));
        assert!(!edit.request_ready(Some(edit.scope), Some(&edit.original), u64::MAX, &None));
        assert!(back(&mut bp));
        assert!(bp.friend_nickname.is_none());
        assert_eq!(bp.focus.current, Some(opener));
    }

    #[test]
    fn w52_m25l_nickname_private_review_wraps_full_long_value_at_scale() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let value="很长中文 e\u{301} 🧪".repeat(16);
        assert!(value.len()<=512);
        let mut out=ctx.run_ui(egui::RawInput{focused:true,..Default::default()},|ui| {
            for scale in [1.0,1.5] {
                let layout=nickname_review_layout(ui.painter(),&value,w::font(18.0*scale),
                    Color32::WHITE,260.0).unwrap();
                assert_eq!(layout.text(),value.as_str());
                assert!(!layout.elided&&layout.size().x<=261.0);
                assert!(layout.rows.len()>1);
            }
            assert!(nickname_review_layout(ui.painter(),&"a".repeat(513),w::font(18.),Color32::WHITE,260.).is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn m24j_nickname_real_caret_respects_both_dock_positions_and_long_graphemes() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(720.0,480.0));
        let theme=ui::Theme::default();
        let draft="中文 e\u{301} 👩‍👩‍👧‍👧".repeat(14);
        for scale in [1.0,1.5] {
            for dock_top in [false,true] {
                let rect=nickname_field_rect(screen,300.0,dock_top,scale).unwrap();
                assert!(screen.contains_rect(rect));
                if dock_top {assert!(rect.top()>=screen.top()+300.0);}
                else {assert!(rect.bottom()<=screen.bottom()-300.0);}
                let inset=(8.0*scale).min(rect.height()*0.18).min(rect.width()*0.18);
                let inner=rect.shrink(inset);
                let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,..Default::default()},|ui|{
                    let p=ui.painter().with_clip_rect(rect);
                    super::super::super::osk::paint_single_line_field(&p,inner,&draft,"Nickname",
                        w::font(18.0*scale),&theme,0.0,true,draft.chars().count(),false);
                });
                textures.finish(&mut output);
                let caret=output.shapes.iter().find(|shape| matches!(&shape.shape,
                    egui::Shape::LineSegment{stroke,..} if stroke.width==2.5 && stroke.color==theme.accent))
                    .expect("visible real caret");
                assert_eq!(caret.clip_rect,inner);
                if let egui::Shape::LineSegment{points,stroke}=&caret.shape {
                    assert!(points.iter().all(|p|inner.shrink(stroke.width*0.5).expand(0.001).contains(*p)));
                }
            }
        }
    }

    #[test]
    fn w52_m28g_nickname_refresh_returns_to_visible_field_without_reusing_press() {
        let (mut bp, opener) = open_fixture();
        assert!(close_keyboard(&mut bp));
        let mut edit = bp.friend_nickname.take().unwrap();
        edit.text = "synthetic draft".into();
        edit.sync_final_text();
        let original = edit.original.clone();
        let scope = edit.scope;
        edit.advance(Stage::Clear);
        bp.friend_nickname = Some(edit);

        // The actual Back path restores Clear. If the next frame's live
        // readback disagrees, that action no longer exists in the editor.
        bp.back(2.0);
        let edit = bp.friend_nickname.take().unwrap();
        assert!(matches!(edit.stage, Stage::Edit));
        assert_eq!(bp.focus.current, Some(edit.id("clear")));

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let stale = Some("externally refreshed fixture".into());
        for key in ["clear", "save"] {
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                bp.focus = Default::default();
                bp.focus.current = Some(edit.id(key));
                bp.focus.begin(ui, None, true);
                assert!(bp.focus.controller_press_on(edit.id(key)));
                let (desired, clear) = edit.visible_edit_actions(stale == edit.original, true);
                assert_eq!((desired, clear), (None, false));
                restore_live_edit_focus(&mut bp, &edit, false, false);
                assert_eq!(bp.focus.current, Some(edit.id("field")));
                assert_eq!(bp.preferred, Some(edit.id("field")));
                assert!(!bp.focus.take_press(), "stale activation is consumed, not redirected");
            });
            textures.finish(&mut out);
        }
        assert_eq!(edit.text, "synthetic draft");
        assert_eq!(edit.original, original);
        assert!(!edit.request_ready(Some(scope), Some(&stale), 100, &edit.desired()));

        // A live observed value keeps the old semantic return on Clear.
        let (desired, clear) = edit.visible_edit_actions(true, true);
        assert_eq!(desired.as_deref(), Some("synthetic draft"));
        assert!(clear);
        bp.focus.current = Some(edit.id("clear"));
        restore_live_edit_focus(&mut bp, &edit, desired.is_some(), clear);
        assert_eq!(bp.focus.current, Some(edit.id("clear")));
        bp.friend_nickname = Some(edit);
        bp.back(2.1);
        assert!(bp.friend_nickname.is_none());
        assert_eq!(bp.focus.current, Some(opener));
    }

    #[test]
    fn w53_nickname_conflict_preserves_draft_until_explicit_new_review() {
        let (mut bp, opener) = open_fixture();
        assert!(close_keyboard(&mut bp));
        let mut edit = bp.friend_nickname.take().unwrap();
        let original = edit.original.clone();
        let scope = edit.scope;
        let draft = "new bilingual \u{5907}\u{6ce8} e\u{301}".repeat(10);
        edit.text = draft.clone();
        edit.sync_final_text();
        let desired = edit.desired();
        let current = Some("different \u{4e2d}\u{6587} review value".to_owned());
        let newer = Some("another scoped readback".to_owned());
        let invalid = Some("   ".to_owned());
        let old_save = edit.id("save");
        assert!(!edit.begin_conflict(Some(scope), None, true, 90));
        assert!(!edit.begin_conflict(Some(scope), Some(&None), true, 90));
        assert!(!edit.begin_conflict(Some(scope), Some(&invalid), true, 90));
        assert!(!edit.begin_conflict(Some(scope), Some(&current), false, 90));
        assert!(edit.begin_conflict(Some(scope), Some(&current), true, 90));
        assert_ne!(edit.id("save"), old_save);
        assert!(!edit.confirm_conflict(Some(scope), Some(&current), true, 90));
        assert!(!edit.confirm_conflict(Some(scope), Some(&newer), true, 91));
        assert!(!edit.confirm_conflict(None, Some(&current), true, 91));
        edit.ime_frame = Some(91);
        assert!(!edit.confirm_conflict(Some(scope), Some(&current), true, 91));
        assert!(!edit.request_ready(Some(scope), Some(&current), 92, &desired));
        assert_eq!(edit.original, original);
        assert_eq!(edit.text, draft);

        // The actual Back route cancels only the review and keeps the draft.
        bp.friend_nickname = Some(edit);
        assert!(back(&mut bp));
        let mut edit = bp.friend_nickname.take().unwrap();
        assert_eq!(edit.text, draft);
        assert_eq!(edit.original, original);
        assert_eq!(bp.focus.current, Some(edit.id("field")));

        // Only a fresh explicit review can accept a changed live value; the
        // existing Save path still needs its own action before any CAS.
        assert!(edit.begin_conflict(Some(scope), Some(&newer), true, 92));
        assert!(edit.confirm_conflict(Some(scope), Some(&newer), true, 93));
        assert_eq!(edit.text, draft);
        assert_eq!(edit.original, newer);
        assert!(matches!(edit.stage, Stage::Edit));
        assert!(!edit.request_ready(Some(scope), Some(&current), 94, &desired));
        let mut calls = 0;
        edit.submit_with(Some(scope), Some(&newer), 94, desired.clone(), Instant::now(),
            |friend, expected, sent| {
                calls += 1;
                assert!(friend == scope.friend);
                assert_eq!(expected, newer);
                assert_eq!(sent, desired);
                None // synthetic rejection, no actual account or RPC
            });
        assert_eq!(calls, 1);
        assert!(edit.amendable());
        bp.friend_nickname = Some(edit);
        assert!(back(&mut bp));
        assert!(back(&mut bp));
        assert!(bp.friend_nickname.is_none());
        assert_eq!(bp.focus.current, Some(opener));
    }

    #[test]
    fn w52_friend_nickname_clear_cancel_is_independent_and_old_visit_cannot_retarget() {
        let (mut bp,_)=open_fixture();
        assert!(close_keyboard(&mut bp));
        let edit=bp.friend_nickname.as_mut().unwrap();
        edit.text.clear();
        assert!(edit.desired().is_none()); // blank never saves via edit
        let previous=edit.id("clear");
        edit.advance(Stage::Clear);
        assert_ne!(previous,edit.id("clear"));
        bp.back(2.0);
        assert!(matches!(bp.friend_nickname.as_ref().unwrap().stage,Stage::Edit));
        assert_eq!(bp.friend_nickname.as_ref().unwrap().original.as_deref(),Some("旧备注 fixture"));
        bp.page_focus_epoch=bp.page_focus_epoch.wrapping_add(1);
        assert!(!back(&mut bp));
        assert!(!bp.osk_open());
    }
}

#[cfg(test)]
#[test]
fn m26o_nickname_back_then_adjacent_friend_does_not_adopt_draft_or_ime() {
    use egui::{Event, ImeEvent};

    let mut bp = BigPicture::game_drawer();
    bp.switch_tab(Tab::Friends, 0.1, true);
    let context = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let open_fixture = |bp: &mut BigPicture, recipient, visit_time, original: &str| {
        bp.open(Page::Friend(recipient), visit_time);
        let scope = Scope {
            friend: FriendInviteScope {
                owner: 7, login: 8, launch: 9, visit: bp.page_focus_epoch, recipient,
            },
            connection_floor: 2,
        };
        let opener = Id::unique(("nickname-opener-fixture", recipient));
        bp.friend_nickname = Some(Editor::new(scope, 12, Some(original.into()), opener));
        (scope, opener)
    };

    let (old_scope, old_opener) = open_fixture(&mut bp, 17, 1.0, "old alias");
    let old_target = bp.friend_nickname.as_ref().unwrap().target(&bp).unwrap();
    bp.friend_nickname.as_mut().unwrap().text = "unsaved synthetic draft".into();
    bp.back(1.1); // OSK
    assert_eq!(bp.friend_nickname.as_ref().unwrap().text, "unsaved synthetic draft");
    bp.back(1.2); // editor
    assert!(bp.friend_nickname.is_none());
    assert_eq!(bp.focus.current, Some(old_opener));
    bp.back(1.3); // actual Friends root
    assert_eq!(bp.page(), Page::Tab(Tab::Friends));

    for (recipient, time, alias) in [(29, 2.0, "another alias"), (17, 3.0, "renamed alias")] {
        let (scope, opener) = open_fixture(&mut bp, recipient, time, alias);
        assert!(scope != old_scope);
        let edit = bp.friend_nickname.as_ref().unwrap();
        assert_ne!(edit.target(&bp), Some(old_target));
        assert_eq!(edit.text, alias);

        // A terminal IME commit (and its same-batch Text echo) from the old
        // editor cannot enter the new editor without a fresh preedit.
        let mut output = context.run_ui(egui::RawInput {
            focused: true,
            events: vec![Event::Ime(ImeEvent::Commit("late fixture".into())), Event::Text("late fixture".into())],
            ..Default::default()
        }, |ui| {
            prepare_native_ime(&mut bp, ui.ctx());
            assert!(!ui.input(|i| i.events.iter().any(|e| matches!(e,
                Event::Text(s) if s == "late fixture"))));
            assert_eq!(bp.friend_nickname.as_ref().unwrap().text, alias);
        });
        textures.finish(&mut output);

        bp.back(time + 0.1);
        let edit = bp.friend_nickname.as_mut().unwrap();
        edit.text = "fresh synthetic draft".into();
        edit.sync_final_text();
        let desired = edit.desired();
        assert!(!edit.request_ready(Some(old_scope), Some(&edit.original), u64::MAX, &desired));
        assert!(edit.request_ready(Some(scope), Some(&edit.original), u64::MAX, &desired));
        bp.back(time + 0.2);
        assert!(bp.friend_nickname.is_none());
        assert_eq!(bp.focus.current, Some(opener));
        bp.back(time + 0.3);
        assert_eq!(bp.page(), Page::Tab(Tab::Friends));
    }
}
