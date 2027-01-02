//! Native chat filtering review; read, stage one explicit edit, and confirm
//! on a distinct fresh gesture. No words, messages or optimistic settings.
use super::*;
use client::chat_policy::{ChatFilterSetting, ChatPolicyFailure, ChatPolicyField, ChatPolicyScope,
    ChatPolicyStatus, ChatPolicyVisit, ChatPolicyEdit, ChatPolicyReview, ChatPolicyValues};
use std::sync::atomic::{AtomicU64, Ordering};

pub(in crate::bigpicture::settings) const MANAGE: &str = "chat-filter-manage";
const BACK: &str = "chat-filter-back";
const READ: &str = "chat-filter-read";
const MODE: &str = "chat-filter-mode";
const FRIENDS: &str = "chat-filter-friends";
const CONFIRM: &str = "chat-filter-confirm";
const CANCEL: &str = "chat-filter-cancel";

fn own_choice(bp:&BigPicture)->bool {
    bp.settings.chat_filter.current.is_some() && bp.settings.listed_dropdown.opened.as_ref()
        .is_some_and(|(origin,_)|origin.section==FRIENDS_CHAT && origin.row==row_id(MODE))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Origin {
    owner: u64,
    login: u64,
    // UI-side session events can be reduced between two paints, leaving the
    // same transport/epoch tuple visible again. Do not restore that visit.
    account_generation: u64,
    connection: Option<u64>,
    online: bool,
    page: u64,
    since: u64,
    viewport: egui::ViewportId,
}

fn root_scope(bp: &BigPicture, state: &client::State, demo: bool, exiting: bool,
    ctx: &egui::Context) -> Option<Origin>
{
    let account_generation=super::super::security::personal_action_generation();
    if !bp.active || !bp.is_steam_skin() || bp.in_game() || bp.page()!=Page::Settings
        || bp.settings.section!=FRIENDS_CHAT || ctx.viewport_id()!=egui::ViewportId::ROOT
        || !listed_dropdown_root(bp) || (settings_dropdown_visible(bp) && !own_choice(bp))
        || bp.settings.steam_theme_nav.is_open() || bp.is_lock_screen_active()
        || bp.launch_modal_owns_input() || bp.guide_chord_sheet || bp.shortcut_picker.is_some()
        || bp.game_gear_menu.is_some() || bp.library_filter_drawer.is_some()
        || bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
        || !crate::bigpicture::handoff::focused(ctx)
        || demo || exiting || state.account=="demo"
        || state.phase!=client::state::Phase::LoggedIn || state.steam_id==0
        || state.launch_epoch==0 || bp.page_focus_epoch==0 || account_generation==u64::MAX
    { return None; }
    Some(Origin { owner:state.steam_id,login:state.launch_epoch,account_generation,
        connection:state.connection_attempt.filter(|c|*c!=0),online:state.online(),
        page:bp.page_focus_epoch,since:bp.page_since.to_bits(),viewport:ctx.viewport_id() })
}

impl Origin {
    fn ready(self) -> bool { self.online && self.connection.is_some() }
}

fn visible_scope(origin: Option<Origin>, authenticating: bool) -> Option<Origin> {
    origin.filter(|_| !authenticating)
}

fn frame_scope(bp:&BigPicture, f:&Frame, ctx:&egui::Context)->Option<Origin> {
    // Login can start or be cancelled before the State/Link reducer changes.
    visible_scope(root_scope(bp,&f.app.state,f.app.demo,f.app.exiting,ctx),
        super::account_authenticating(f))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Turn { origin: Origin, ui_generation: u64, visit: Option<u64> }

#[derive(Clone, Copy)]
struct Gesture {
    turn: Turn,
    frame: u64,
    neutral: bool,
    armed: bool,
}

fn observe(previous: Option<Gesture>, turn: Turn, frame: u64, neutral: bool) -> Gesture {
    let same=previous.filter(|p|p.turn==turn&&(p.frame==frame||p.frame.checked_add(1)==Some(frame)));
    let armed=same.is_some_and(|p|p.armed||(p.frame.checked_add(1)==Some(frame)&&p.neutral));
    let neutral=neutral&&same.is_none_or(|p|p.frame!=frame||p.neutral);
    Gesture{turn,frame,neutral,armed}
}

fn gesture_id(vp:egui::ViewportId)->Id { Id::unique(("w52-chat-filter-gesture",vp)) }
fn visit_id(vp:egui::ViewportId)->Id { Id::unique(("w52-chat-filter-visit",vp)) }
fn row_id(key:&str)->Id { Id::unique(("bp-set-row",FRIENDS_CHAT,key)) }

fn consume(ctx:&egui::Context, turn:Turn)->bool {
    let id=gesture_id(turn.origin.viewport);
    let frame=ctx.cumulative_frame_nr();
    if ctx.current_pass_index()!=0||ctx.will_discard(){return false;}
    ctx.data_mut(|d|{
        if d.get_temp::<Gesture>(id).is_some_and(|g|g.turn==turn&&g.frame==frame&&g.armed){
            d.remove::<Gesture>(id);true
        }else{false}
    })
}

#[derive(Default)]
pub(in crate::bigpicture::settings) struct UiState {
    current: Option<Review>,
    generation: u64,
}

struct Review {
    origin: Origin,
    visit: ChatPolicyVisit,
    parent_scroll: (f32,f32),
    draft: Option<Draft>,
    attempt: Option<Attempt>,
    read_generation: u64,
    read_return: Option<ReadReturn>,
}

// This is solely a navigation witness. ChatPolicyVisit owns the actual
// ticket and will only observe the single pending request for that visit.
#[derive(Clone, Copy)]
struct ReadReturn {
    turn: Turn,
    read_generation: u64,
    opened: f64,
}

impl ReadReturn {
    fn poll(
        slot: &mut Option<Self>,
        turn: Turn,
        read_generation: u64,
        now: f64,
        observed: ChatPolicyStatus,
        deliberate: bool,
        retained: bool,
    ) -> bool {
        let Some(saved) = *slot else { return false; };
        let elapsed = now - saved.opened;
        let limit = client::chat_policy::REQUEST_TTL.as_secs_f64() + 2.0;
        if saved.turn != turn || saved.read_generation != read_generation || deliberate
            || !(0.0..=limit).contains(&elapsed)
            || matches!(observed, ChatPolicyStatus::Expired | ChatPolicyStatus::SessionChanged
                | ChatPolicyStatus::NotRequested | ChatPolicyStatus::Offline | ChatPolicyStatus::Restricted)
        {
            *slot = None;
            return false;
        }
        if observed == ChatPolicyStatus::Pending || !retained {
            return false;
        }
        *slot = None;
        can_read(turn.origin, observed, observed)
    }
}

impl Review {
    // Back and the explicit Cancel row both dismiss only a local intent.
    // A confirmed write that is still Saving cannot be "undone" here.
    // The bool identifies a still-staged draft (its editor is the Back target).
    fn take_discardable_intent(&mut self) -> Option<(ChatPolicyEdit, bool)> {
        let result = if let Some(draft) = self.draft.take() {
            Some((draft.edit, true))
        } else if self.attempt.is_some_and(|a| a.phase != AttemptPhase::Saving) {
            self.attempt.take().map(|attempt| (attempt.edit, false))
        } else {
            None
        };
        if result.is_some() { self.read_return = None; }
        result
    }

    fn record_queued_read(&mut self, turn: Turn, opened: f64, from_read_row: bool) {
        self.read_return = None;
        let Some(read_generation) = self.read_generation.checked_add(1) else { return; };
        self.read_generation = read_generation;
        if from_read_row && self.draft.is_none() && self.attempt.is_none() {
            self.read_return = Some(ReadReturn { turn, read_generation, opened });
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Draft { review: ChatPolicyReview, edit: ChatPolicyEdit }
fn edit_key(edit: ChatPolicyEdit) -> &'static str {
    match edit {
        ChatPolicyEdit::Mode(_) => MODE,
        ChatPolicyEdit::ExcludeFriends(_) => FRIENDS,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AttemptPhase {
    Saving,
    RefreshRequired,
    Refreshing,
}

// Keep the intended edit, not the old review receipt. An expired local
// draft has never been confirmed by the user, unlike an explicit save
// attempt whose admission/result may be unconfirmed. Refresh preserves
// this distinction but cannot authorize replay against an old receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum IntentOrigin {
    Unsubmitted,
    SaveConfirmed,
}

#[derive(Clone, Copy)]
struct Attempt {
    edit: ChatPolicyEdit,
    phase: AttemptPhase,
    origin: IntentOrigin,
}

#[derive(Debug, Eq, PartialEq)]
enum AttemptOutcome {
    Unchanged,
    RefreshRequired,
    Restage,
    AlreadyApplied,
    Discard,
}

impl Attempt {
    fn expired_draft(edit: ChatPolicyEdit) -> Self {
        Self { edit, phase: AttemptPhase::RefreshRequired, origin: IntentOrigin::Unsubmitted }
    }

    fn confirmed_save(edit: ChatPolicyEdit, queued: bool) -> Self {
        Self { edit, phase: if queued { AttemptPhase::Saving } else { AttemptPhase::RefreshRequired },
            origin: IntentOrigin::SaveConfirmed }
    }

    fn label(self) -> &'static str {
        match (self.origin, self.phase) {
            (IntentOrigin::Unsubmitted, _) => t!("Unsaved changes"),
            (IntentOrigin::SaveConfirmed, AttemptPhase::Saving) => t!("Saving…"),
            (IntentOrigin::SaveConfirmed, _) => t!("Not confirmed"),
        }
    }

    fn outcome(self, status: ChatPolicyStatus, fresh: Option<ChatPolicyValues>) -> AttemptOutcome {
        use AttemptOutcome::*;
        if status == ChatPolicyStatus::SessionChanged {
            return Discard;
        }
        if status == ChatPolicyStatus::Pending || self.phase == AttemptPhase::RefreshRequired {
            return Unchanged;
        }
        let Some(values) = fresh else {
            return RefreshRequired;
        };
        if self.edit.desired(values).is_none() {
            return AlreadyApplied;
        }
        match self.phase {
            AttemptPhase::Refreshing => Restage,
            _ => RefreshRequired,
        }
    }
}

static NEXT_VISIT: AtomicU64=AtomicU64::new(1);
fn next_visit()->Option<u64>{
    NEXT_VISIT.fetch_update(Ordering::Relaxed,Ordering::Relaxed,|n|n.checked_add(1)).ok()
}

impl UiState {
    pub(in crate::bigpicture::settings) fn retire(&mut self)->bool {
        let had=self.current.take().map(|mut review|review.visit.revoke()).is_some();
        self.generation=self.generation.saturating_add(1);
        had
    }

    fn turn(&self,origin:Origin)->Turn{
        Turn{origin,ui_generation:self.generation,visit:self.current.as_ref().map(|r|r.visit.scope().visit)}
    }
}

fn context_matches(ui:&UiState,ctx:&egui::Context,origin:Option<Origin>)->bool{
    let Some(review)=ui.current.as_ref() else{return true};
    let id=visit_id(review.origin.viewport);
    origin==Some(review.origin)&&ctx.data(|d|d.get_temp::<u64>(id))==Some(review.visit.scope().visit)
}

/// Called by the actual root even when Settings no longer paints or a
/// different foreground owner has covered it. Never send from this path.
pub(in crate::bigpicture::settings) fn prepare(bp:&mut BigPicture,state:&client::State,
    demo:bool,exiting:bool,ctx:&egui::Context)
{
    let origin=root_scope(bp,state,demo,exiting,ctx);
    prepare_scope(bp,ctx,origin);
}

fn prepare_scope(bp:&mut BigPicture,ctx:&egui::Context,origin:Option<Origin>){
    let invalid=!context_matches(&bp.settings.chat_filter,ctx,origin);
    if invalid{
        // The native mode picker includes the displayed policy value. Close
        // this review's picker before dropping its ownership witness.
        if own_choice(bp){let _=bp.settings.listed_dropdown.close(ctx);}
        let Some(previous)=bp.settings.chat_filter.current.as_ref().map(|r|r.origin) else{return;};
        bp.settings.retire_chat_filter_visit();
        let id=visit_id(previous.viewport);
        ctx.data_mut(|d|d.remove::<u64>(id));
        if origin.is_some() {
            // Re-enter with just the public Manage row, not the old draft
            // or its scroll/pressed action. No read is sent automatically.
            set_body_focus(bp,row_id(MANAGE),(0.0,0.0));
        } else {
            let private_row=|id|[BACK,READ,MODE,FRIENDS,CONFIRM,CANCEL]
                .iter().any(|key|row_id(key)==id);
            if bp.focus.current.is_some_and(private_row) {bp.focus.current=None;}
            if bp.preferred.is_some_and(private_row) {bp.preferred=None;}
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
        }
    }
    if origin.is_none()||invalid{
        let id=gesture_id(ctx.viewport_id());
        ctx.data_mut(|d|d.remove::<Gesture>(id));
    }
}

/// Only a current visible native body projection may arm the next actual
/// W21 controller/touch gesture. A replacement/covered view requires neutral.
fn arm(bp:&BigPicture,ctx:&egui::Context,origin:Origin)->Turn{
    let turn=bp.settings.chat_filter.turn(origin);
    let id=gesture_id(origin.viewport);let frame=ctx.cumulative_frame_nr();
    let neutral=!ctx.input(|i|i.pointer.primary_pressed()||i.pointer.primary_down()||i.pointer.primary_released()
        ||i.key_down(egui::Key::Enter)||i.key_down(egui::Key::Space)
        ||i.key_pressed(egui::Key::Enter)||i.key_pressed(egui::Key::Space)
        ||i.key_released(egui::Key::Enter)||i.key_released(egui::Key::Space))
        && !bp.focus.current.is_some_and(|id|bp.focus.controller_press_on(id));
    if ctx.current_pass_index()==0&&!ctx.will_discard(){
        ctx.data_mut(|d|{let next=observe(d.get_temp(id),turn,frame,neutral);d.insert_temp(id,next);});
    }
    turn
}

fn current_turn(bp:&BigPicture,f:&Frame,ctx:&egui::Context,turn:Turn)->bool{
    frame_scope(bp,f,ctx)==Some(turn.origin)
        && bp.settings.chat_filter.turn(turn.origin)==turn
        && context_matches(&bp.settings.chat_filter,ctx,Some(turn.origin))
}

fn set_body_focus(bp:&mut BigPicture,row:Id,scroll:(f32,f32)){
    let sc=bp.scroller("rows");sc.pos=scroll.0;sc.target=scroll.1;
    bp.focus.current=Some(row);bp.settings.last_focus=Some(row);
    bp.settings.last_row_index=None;
    bp.settings.root_row_ids.clear();bp.settings.root_rendered=false;
    bp.settings.pending_step=None;bp.settings.rows_paused=None;
    bp.preferred=Some(row);
    bp.focus.take_press();bp.focus.retire_drawer_pointer_for_repaint();
}

fn status(visit:&mut ChatPolicyVisit, origin:Origin,state:&client::State)->ChatPolicyStatus{
    if !origin.online {ChatPolicyStatus::Offline}
    else if origin.connection.is_none(){ChatPolicyStatus::Failed(ChatPolicyFailure::Transport)}
    else {visit.status(state)}
}

fn can_read(origin:Origin, observed:ChatPolicyStatus,current:ChatPolicyStatus)->bool {
    origin.ready()&&observed==current&&!matches!(current,ChatPolicyStatus::Pending|ChatPolicyStatus::SessionChanged)
}

fn explicit_read(review:&mut Review,state:&client::State,observed:ChatPolicyStatus,
    request:impl FnOnce(&mut ChatPolicyVisit)->bool)->bool
{
    let current=status(&mut review.visit,review.origin,state);
    if !can_read(review.origin,observed,current){return false;}
    request(&mut review.visit)
}

fn submit(bp:&mut BigPicture,f:&mut Frame,ctx:&egui::Context,observed:ChatPolicyStatus,from_read_row:bool){
    let Some(origin)=bp.settings.chat_filter.current.as_ref().map(|r|r.origin)else{return;};
    let turn=bp.settings.chat_filter.turn(origin);
    let Some(review)=bp.settings.chat_filter.current.as_mut()else{return;};
    let wake=ctx.clone();
    // The return is only queue admission. Never infer policy/success from it.
    let queued=explicit_read(review,&f.app.state,observed,|visit|
        f.app.client.try_read_chat_policy(&f.app.state,visit,move||wake.request_repaint()));
    if queued {
        review.record_queued_read(turn,f.now,from_read_row);
        if let Some(attempt)=review.attempt.as_mut(){
            attempt.phase=AttemptPhase::Refreshing;
            refocus_body(bp,BACK);
        }
    }
    ctx.request_repaint();
}

fn open(bp:&mut BigPicture,f:&mut Frame,ctx:&egui::Context,turn:Turn){
    if turn.visit.is_some()||!current_turn(bp,f,ctx,turn)||!consume(ctx,turn){return;}
    let Some(sequence)=next_visit()else{return;};
    let Some(scope)=ChatPolicyScope::new(turn.origin.owner,turn.origin.login,sequence)else{return;};
    let Some(visit)=ChatPolicyVisit::new(scope)else{return;};
    let scroll=bp.scroller("rows");let parent_scroll=(scroll.pos,scroll.target);
    bp.settings.chat_filter.current=Some(Review{origin:turn.origin,visit,parent_scroll,draft:None,attempt:None,read_generation:0,read_return:None});
    let id=visit_id(turn.origin.viewport);
    ctx.data_mut(|d|d.insert_temp(id,sequence));
    set_body_focus(bp,row_id(BACK),(0.0,0.0));
    // Manage is the deliberate Read gesture. Offline/no transport can
    // show the genuine reason, but never send or automatically retry.
    submit(bp,f,ctx,ChatPolicyStatus::NotRequested,false);
}

pub(in crate::bigpicture::settings) fn back(bp:&mut BigPicture)->bool{
    if bp.page()!=Page::Settings||bp.settings.section!=FRIENDS_CHAT
        || !listed_dropdown_root(bp)||settings_dropdown_visible(bp){return false;}
    if let Some((edit, staged))=bp.settings.chat_filter.current.as_mut()
        .and_then(Review::take_discardable_intent)
    {
        // An expired draft or unconfirmed/refreshing attempt is still the
        // inner review. Do not retire the whole visit on the first Back.
        // Back lacks a live readback argument; BACK is always present even
        // if the expired report or pending refresh removed the edit/Read row.
        refocus_body(bp, if staged { edit_key(edit) } else { BACK });
        return true;
    }
    let Some(mut review)=bp.settings.chat_filter.current.take()else{return false;};
    review.visit.revoke();
    bp.settings.chat_filter.retire();
    set_body_focus(bp,row_id(MANAGE),review.parent_scroll);
    true
}

/// Measured compact official-style label/note + real Manage button. At
/// narrow widths stack the button instead of clipping either text lane.
pub(in crate::bigpicture::settings) struct ManageCard {
    pub height:f32,
    pad:f32,
    button_w:f32,
    button_h:f32,
    text_h:f32,
    stacked:bool,
    title:std::sync::Arc<egui::Galley>,
    note:std::sync::Arc<egui::Galley>,
    caption:std::sync::Arc<egui::Galley>,
}
impl ManageCard {
    pub(in crate::bigpicture::settings) fn measure(p:&egui::Painter,width:f32,u:f32,
        label:&str,note:&str,caption:&str,label_font:egui::FontId,note_font:egui::FontId)->Self
    {
        let width=width.max(1.0);
        let u=u.max(0.1);
        let pad=(12.0*u).min(width*0.08);
        let stacked=width<336.0*u;
        let button_w=if stacked{(160.0*u).min(width-2.0*pad)}else{(160.0*u).min(width*0.42)}.max(1.0);
        let text_w=if stacked{width-2.0*pad}else{width-button_w-3.0*pad}.max(1.0);
        let title=p.layout(label.to_owned(),label_font.clone(),Color32::from_rgb(220,222,223),text_w);
        let note=p.layout(note.to_owned(),note_font,Color32::from_rgb(184,188,191),text_w);
        let caption=p.layout(caption.to_owned(),label_font,Color32::from_rgb(220,222,223),
            (button_w-2.0*pad.min(button_w*0.12)).max(1.0));
        let text_h=title.size().y+note.size().y+4.0*u;
        let button_h=(40.0*u).max(caption.size().y+8.0*u).max(paint::MIN_HIT_TARGET_PX);
        let height=if stacked{text_h+button_h+3.0*pad}else{(text_h.max(button_h)+2.0*pad).max(64.0*u)};
        Self{height,pad,button_w,button_h,text_h,stacked,title,note,caption}
    }

    pub(in crate::bigpicture::settings) fn button(&self,row:Rect)->Rect{
        let y=if self.stacked{row.top()+2.0*self.pad+self.text_h}else{row.center().y-self.button_h/2.0};
        Rect::from_min_size(pos2(row.right()-self.pad-self.button_w,y),vec2(self.button_w,self.button_h))
    }

    fn text_bounds(&self,row:Rect)->Rect{
        let button=self.button(row);
        let right=if self.stacked{row.right()-self.pad}else{button.left()-self.pad};
        let top=if self.stacked{row.top()+self.pad}else{row.center().y-self.text_h/2.0};
        Rect::from_min_max(pos2(row.left()+self.pad,top),pos2(right,top+self.text_h))
    }

    pub(in crate::bigpicture::settings) fn paint(&self,p:&egui::Painter,row:Rect,focused:bool,u:f32)->Rect{
        let text=self.text_bounds(row);let button=self.button(row);
        let t=p.with_clip_rect(p.clip_rect().intersect(text));
        t.galley(text.min,self.title.clone(),Color32::from_rgb(220,222,223));
        t.galley(pos2(text.left(),text.bottom()-self.note.size().y),self.note.clone(),Color32::from_rgb(184,188,191));
        let b=p.with_clip_rect(p.clip_rect().intersect(button));
        let ink=crate::bigpicture::steam_ui::settings_paint::paint_action_button_face(&b,button,focused,u);
        b.add(egui::Shape::galley_with_override_text_color(button.center()-self.caption.size()/2.0,
            self.caption.clone(),ink));
        button
    }
}

pub(in crate::bigpicture::settings) fn title()->String{
    i18n::steam_loc_or("#Settings_InGame_ChatFiltering","Chat Filtering")
}

pub(in crate::bigpicture::settings) fn manage_caption()->String{
    i18n::steam_loc_or("#Button_Manage","Manage")
}

pub(in crate::bigpicture::settings) fn manage_note(bp:&BigPicture,f:&Frame,ctx:&egui::Context)->String{
    match frame_scope(bp,f,ctx){
        Some(origin) if !origin.online=>t!("Offline").into(),
        Some(origin) if origin.connection.is_none()=>t!("Readback unavailable").into(),
        Some(_)=>t!("Read current filtering preferences").into(),
        None=>t!("Unavailable").into(),
    }
}

fn status_text(status:ChatPolicyStatus)->&'static str{
    match status{
        ChatPolicyStatus::NotRequested=>t!("Not requested"),
        ChatPolicyStatus::Pending=>t!("Loading…"),
        ChatPolicyStatus::Reported(_)=>t!("Current readback"),
        ChatPolicyStatus::MissingPreferences=>t!("Preferences not reported"),
        ChatPolicyStatus::Restricted=>t!("Restricted"),
        ChatPolicyStatus::Offline=>t!("Offline"),
        ChatPolicyStatus::SessionChanged=>t!("Session changed"),
        ChatPolicyStatus::Expired=>t!("Readback expired"),
        ChatPolicyStatus::Busy=>t!("Busy"),
        ChatPolicyStatus::Failed(ChatPolicyFailure::Timeout)=>t!("Request timed out"),
        ChatPolicyStatus::Failed(ChatPolicyFailure::Transport)=>t!("Readback unavailable"),
        ChatPolicyStatus::Failed(ChatPolicyFailure::InvalidReply)=>t!("Invalid response"),
        ChatPolicyStatus::Failed(ChatPolicyFailure::ServerRejected)=>t!("Request rejected"),
        ChatPolicyStatus::Failed(ChatPolicyFailure::RateLimited)=>t!("Try again later"),
        ChatPolicyStatus::Failed(ChatPolicyFailure::Changed)=>t!("Readback expired"),
        ChatPolicyStatus::Failed(ChatPolicyFailure::Unconfirmed)=>t!("Not confirmed"),
    }
}

fn field<T>(value:ChatPolicyField<T>,known:impl FnOnce(T)->String)->String{
    match value{
        ChatPolicyField::Missing=>t!("Not reported").into(),
        ChatPolicyField::Unrecognized=>t!("Unknown").into(),
        ChatPolicyField::Value(value)=>known(value),
    }
}

fn localized(lang:i18n::Lang,[en,zh,ru,fr,es]:[&'static str;5])->&'static str{
    match lang{
        i18n::Lang::English=>en,
        i18n::Lang::SimplifiedChinese=>zh,
        i18n::Lang::Russian=>ru,
        i18n::Lang::French=>fr,
        i18n::Lang::Spanish=>es,
    }
}

fn mode_label_for_lang(lang:i18n::Lang,mode:ChatFilterSetting)->String{
    match mode{
        ChatFilterSetting::SteamLabOptedOut=>i18n::tr_for_language(lang,"Steam Labs opt-out").into(),
        ChatFilterSetting::Enabled=>i18n::steam_loc_for_lang(
            lang,"#ChatFilterType_Enabled","Filter strong profanity and slurs with \"♥♥♥\" or \"***\""),
        ChatFilterSetting::EnabledAllowProfanity=>i18n::steam_loc_for_lang(
            lang,"#ChatFilterType_AllowProfanity","Allow strong profanity, but filter slurs"),
        ChatFilterSetting::Disabled=>i18n::steam_loc_for_lang(
            lang,"#ChatFilterType_Disabled","Do not filter strong profanity or slurs"),
    }
}

fn mode_label(mode:ChatFilterSetting)->String{
    mode_label_for_lang(i18n::language(),mode)
}

fn mode_effect_note_for_lang(lang:i18n::Lang,mode:ChatFilterSetting)->&'static str{
    match mode{
        ChatFilterSetting::Enabled=>localized(lang,[
            "Filters both strong profanity and slurs",
            "同时过滤脏话与侮辱性文字",
            "Скрывает и ругательства, и оскорбления",
            "Filtre les obscénités et les insultes",
            "Oculta palabrotas e insultos",
        ]),
        ChatFilterSetting::EnabledAllowProfanity=>localized(lang,[
            "Allows profanity; still filters slurs",
            "允许脏话，仍会过滤侮辱性文字",
            "Показывает ругательства; оскорбления скрыты",
            "Autorise les obscénités ; filtre encore les insultes",
            "Permite palabrotas; sigue ocultando insultos",
        ]),
        ChatFilterSetting::Disabled=>localized(lang,[
            "Filters neither profanity nor slurs",
            "不过滤脏话，也不过滤侮辱性文字",
            "Не скрывает ни ругательства, ни оскорбления",
            "Ne filtre ni les obscénités ni les insultes",
            "No oculta ni palabrotas ni insultos",
        ]),
        ChatFilterSetting::SteamLabOptedOut=>localized(lang,[
            "Legacy opt-out; pick a mode to change",
            "旧版退出状态；选择模式以更改",
            "Прежний отказ; выберите режим для смены",
            "Ancien refus ; choisissez un mode pour changer",
            "Exclusión anterior; elige un modo para cambiar",
        ]),
    }
}

fn friends_exception_note_for_lang(lang:i18n::Lang,excluded:bool)->&'static str{
    if excluded{
        localized(lang,[
            "Friends' messages skip text filtering",
            "好友消息不经过文本过滤",
            "Сообщения друзей не фильтруются",
            "Les messages des contacts ne sont pas filtrés",
            "Los mensajes de amigos no se filtran",
        ])
    }else{
        localized(lang,[
            "Friends' messages are also filtered",
            "好友消息也会应用文本过滤",
            "Сообщения друзей также фильтруются",
            "Les messages des contacts sont aussi filtrés",
            "Los mensajes de amigos también se filtran",
        ])
    }
}

fn friends_exception_value_for_lang(lang:i18n::Lang,excluded:bool)->String{
    let yn=i18n::tr_for_language(lang,if excluded{"Yes"}else{"No"});
    format!("{yn} · {}",friends_exception_note_for_lang(lang,excluded))
}

fn review_scope_label_for_lang(lang:i18n::Lang)->&'static str{
    localized(lang,[
        "Account readback & separate draft",
        "已验证账户读回与独立草稿",
        "Чтение настроек аккаунта и черновик",
        "Lecture du compte et brouillon distinct",
        "Lectura de la cuenta y borrador aparte",
    ])
}

fn review_scope_note_for_lang(lang:i18n::Lang)->&'static str{
    localized(lang,[
        "Shows verified account readback and any unconfirmed draft, not live chat filtering output.",
        "展示当前已验证账户读回与未确认草稿，并非实时聊天文本过滤结果。",
        "Показаны подтверждённые настройки аккаунта и отдельный черновик, а не живая фильтрация чата.",
        "Affiche la lecture vérifiée du compte et le brouillon local, pas un filtrage de chat en direct.",
        "Muestra la lectura verificada de la cuenta y el borrador local, no el filtrado de chat en vivo.",
    ])
}

fn readout_rows(status:ChatPolicyStatus)->Vec<Row>{
    let lang=i18n::language();
    let mut rows=vec![Row::Info{label:title(),value:t!("Read-only").into()},
        Row::Info{label:t!("Status").into(),value:status_text(status).into()}];
    if let ChatPolicyStatus::Reported(values)=status{
        rows.push(Row::Info{label:t!("Text filter setting").into(),value:field(values.text_filter_setting,mode_label)});
        rows.push(Row::Info{label:t!("Exclude friends from filtering").into(),
            value:field(values.ignore_friends,|v|friends_exception_value_for_lang(lang,v))});
    }
    rows
}

// Mode 0 is a readback of a legacy opt-out, not an official menu choice.
const MODES:[ChatFilterSetting;3]=[ChatFilterSetting::Enabled,
    ChatFilterSetting::EnabledAllowProfanity,ChatFilterSetting::Disabled];

fn stage(bp:&mut BigPicture,f:&Frame,ctx:&egui::Context,turn:Turn,
    review:ChatPolicyReview,edit:ChatPolicyEdit,from_dropdown:bool)
{
    if !current_turn(bp,f,ctx,turn) || settings_dropdown_visible(bp) {return;}
    if from_dropdown {
        // The listed native picker consumes its own fresh selection, closes,
        // then dispatches Pick with same-current menu identity. Never accept
        // a synthetic step, opening A, other popup or a stale callback.
        if !bp.settings.listed_dropdown.closed_this_frame(ctx)
            || !matches!(edit,ChatPolicyEdit::Mode(_)) {return;}
    } else if !consume(ctx,turn) {return;}
    let Some(r)=bp.settings.chat_filter.current.as_mut() else{return;};
    if r.visit.review(&f.app.state)!=Some(review)||edit.desired(review.values()).is_none() {return;}
    if r.draft.is_some()||r.attempt.is_some(){return;}
    r.draft=Some(Draft{review,edit});
    // Confirmation begins on a new visit-generation and neutral frame.
    refocus_body(bp,CONFIRM);
    ctx.request_repaint();
}

fn confirm(bp:&mut BigPicture,f:&mut Frame,ctx:&egui::Context,turn:Turn,draft:Draft){
    if !current_turn(bp,f,ctx,turn)||settings_dropdown_visible(bp)||!consume(ctx,turn){return;}
    let Some(r)=bp.settings.chat_filter.current.as_mut()else{return;};
    if r.draft!=Some(draft){return;}
    r.draft=None;
    let wake=ctx.clone();
    // Queue admission cannot change the confirmed display; only the
    // actor's new truthful readback can. Never automatically retry.
    let queued=r.visit.review(&f.app.state)==Some(draft.review)
        && f.app.client.try_edit_chat_policy(&f.app.state,&mut r.visit,draft.review,draft.edit,
            move||wake.request_repaint());
    r.attempt=Some(Attempt::confirmed_save(draft.edit, queued));
    let current=status(&mut r.visit,r.origin,&f.app.state);
    // Pending has only Back; don't focus a Retry row that isn't rendered.
    let next=retry_focus(r.origin,current);
    refocus_body(bp,next);
    ctx.request_repaint();
}

fn discard_intent(bp:&mut BigPicture,f:&Frame,ctx:&egui::Context,turn:Turn){
    if !current_turn(bp,f,ctx,turn)||settings_dropdown_visible(bp)||!consume(ctx,turn){return;}
    let Some(r)=bp.settings.chat_filter.current.as_mut()else{return;};
    let Some((edit, _))=r.take_discardable_intent()else{return;};
    let (observed,readback)=if r.origin.ready(){
        r.visit.status_and_review(&f.app.state)
    }else{
        (status(&mut r.visit,r.origin,&f.app.state),None)
    };
    let next=if readback.is_some(){edit_key(edit)}else{retry_focus(r.origin,observed)};
    refocus_body(bp,next);
    ctx.request_repaint();
}

fn edit_rows(rows:&mut Vec<Row>,turn:Turn,review:ChatPolicyReview){
    // A review is constructed only from the exact complete readback.
    let lang=i18n::language();
    let values=review.values();
    let (ChatPolicyField::Value(mode),ChatPolicyField::Value(friends))=
        (values.text_filter_setting,values.ignore_friends) else{return;};
    rows[0]=Row::Info{label:title(),value:t!("Current readback").into()};
    rows[2]=choice(MODE,t!("Text filter setting"),mode_effect_note_for_lang(lang,mode),mode_label(mode),false,false,
        menu_step(MODES.into_iter().map(mode_label),MODES.iter().position(|v|*v==mode),
            move|bp,f,ctx,change| {
                let ChoiceChange::Pick(index)=change else{return;};
                if let Some(&mode)=MODES.get(index){
                    stage(bp,f,ctx,turn,review,ChatPolicyEdit::Mode(mode),true);
                }
            }));
    rows[3]=toggle(FRIENDS,t!("Exclude friends from filtering"),friends_exception_note_for_lang(lang,friends),friends,
        act(move|bp,f,ctx|stage(bp,f,ctx,turn,review,ChatPolicyEdit::ExcludeFriends(!friends),false)));
}

fn desired_row(edit: ChatPolicyEdit, title: &str) -> Row {
    // The intended value is deliberately separate from authoritative readback.
    let lang=i18n::language();
    let (field, value) = match edit {
        ChatPolicyEdit::Mode(next) => (t!("Text filter setting"), mode_label(next)),
        ChatPolicyEdit::ExcludeFriends(next) => (
            t!("Exclude friends from filtering"),
            friends_exception_value_for_lang(lang, next),
        ),
    };
    Row::Info { label: format!("{title} · {field}"), value }
}

fn retry_focus(origin: Origin, observed: ChatPolicyStatus) -> &'static str {
    if can_read(origin,observed,observed) { READ } else { BACK }
}

fn refocus_body(bp: &mut BigPicture, row: &str) {
    let scroll = bp.scroller("rows");
    let scroll = (scroll.pos, scroll.target);
    bp.settings.chat_filter.generation = bp.settings.chat_filter.generation.saturating_add(1);
    set_body_focus(bp, row_id(row), scroll);
}

fn build_review_rows(
    observed: ChatPolicyStatus,
    readback: Option<ChatPolicyReview>,
    draft: Option<Draft>,
    attempt: Option<Attempt>,
    origin: Origin,
    turn: Turn,
) -> Vec<Row> {
    let mut rows=readout_rows(observed);
    if let Some(draft)=draft{
        rows[0]=Row::Info{label:title(),value:t!("Current readback").into()};
        rows.push(desired_row(draft.edit,t!("Review changes")));
        rows.push(action_row(CONFIRM,icons::CHECK,t!("Confirm change"),act(move|bp,f,ctx|
            confirm(bp,f,ctx,turn,draft))));
        rows.push(action_row(CANCEL,icons::X,t!("Cancel"),act(move|bp,f,ctx|
            discard_intent(bp,f,ctx,turn))));
    }else if let Some(attempt)=attempt{
        rows.push(desired_row(attempt.edit,attempt.label()));
        if attempt.phase!=AttemptPhase::Saving{
            rows.push(action_row(CANCEL,icons::X,t!("Cancel"),act(move|bp,f,ctx|
                discard_intent(bp,f,ctx,turn))));
        }
    }else if let Some(readback)=readback{
        edit_rows(&mut rows,turn,readback);
    }
    let lang=i18n::language();
    rows.push(Row::Info{label:review_scope_label_for_lang(lang).into(),
        value:review_scope_note_for_lang(lang).into()});
    rows.push(Row::Info{label:t!("Text filtering only").into(),
        value:t!("Does not block or unblock anyone.").into()});
    rows.push(action_row(BACK,icons::CARET_LEFT,t!("Back"),act(move|bp,f,ctx|{
        if current_turn(bp,f,ctx,turn)&&consume(ctx,turn){back(bp);ctx.request_repaint();}
    })));
    if draft.is_none()&&can_read(origin,observed,observed){
        let caption=match observed{
            ChatPolicyStatus::NotRequested=>t!("Read"),
            ChatPolicyStatus::Reported(_)=>t!("Refresh"),
            _=>t!("Retry"),
        };
        rows.push(action_row(READ,icons::REFRESH,caption,act(move|bp,f,ctx|{
            if current_turn(bp,f,ctx,turn)&&consume(ctx,turn){submit(bp,f,ctx,observed,true);}
        })));
    }
    rows
}

/// Return Some only while the actual policy subpage owns this section.
/// Its data is never persisted or re-exposed on the parent.
pub(in crate::bigpicture::settings) fn rows(bp:&mut BigPicture,f:&mut Frame,ctx:&egui::Context)->Option<Vec<Row>>{
    let origin=frame_scope(bp,f,ctx);
    prepare_scope(bp,ctx,origin);
    let origin=origin?;
    let review=bp.settings.chat_filter.current.as_mut()?;
    let (observed, readback) = if origin.ready() {
        review.visit.status_and_review(&f.app.state)
    } else {
        (status(&mut review.visit, origin, &f.app.state), None)
    };
    let deliberate = read_return_navigation(bp,ctx) || f.stick_scroll != 0. || f.lt || f.rt || f.lb || f.rb;
    project_review_rows(bp,ctx,origin,observed,readback,f.now,deliberate)
}

fn read_return_navigation(bp: &BigPicture, ctx: &egui::Context) -> bool {
    bp.focus.last_dir.is_some() || bp.focus.direction_source_id().is_some()
        || ctx.input(|i| i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released()
            || i.raw.events.iter().any(|e| matches!(e,
                egui::Event::Touch { .. } | egui::Event::MouseWheel { .. })))
}

fn project_review_rows(
    bp: &mut BigPicture, ctx: &egui::Context, origin: Origin,
    observed: ChatPolicyStatus, readback: Option<ChatPolicyReview>, now: f64, deliberate: bool,
) -> Option<Vec<Row>> {
    let turn = bp.settings.chat_filter.turn(origin);
    let owns_fallback = bp.focus.current.is_some_and(|id| id == row_id(READ) || id == row_id(BACK));
    let retained = ctx.current_pass_index() == 0 && !ctx.will_discard();
    // A current visit is necessary but not sufficient to keep its mode picker.
    // Its source row disappears when the exact editable readback is lost.
    // Close it before the generic picker can return to yesterday's MODE row.
    let mut focus = None;
    let mut retired_picker = false;
    if readback.is_none() && own_choice(bp) {
        if retained {
            if bp.settings.listed_dropdown.close(ctx).is_some() {
                focus = Some(retry_focus(origin, observed));
                retired_picker = true;
            }
        } else {
            ctx.request_repaint();
        }
    }
    let review = bp.settings.chat_filter.current.as_mut()?;
    if let Some(draft) = review.draft.filter(|d| Some(d.review) != readback) {
        // Expiry/hint retires the proof, not the user's same-visit intent.
        review.draft = None;
        review.attempt = Some(Attempt::expired_draft(draft.edit));
        focus = Some(retry_focus(origin,observed));
    }
    if let Some(attempt) = review.attempt {
        match attempt.outcome(observed,readback.map(ChatPolicyReview::values)) {
            AttemptOutcome::Unchanged => {}
            AttemptOutcome::RefreshRequired => {
                review.attempt = Some(Attempt { phase: AttemptPhase::RefreshRequired, ..attempt });
                focus = Some(retry_focus(origin,observed));
            }
            AttemptOutcome::Restage => {
                // Only an explicit refresh with complete current readback
                // may re-offer the local edit. It still needs a new Confirm.
                review.draft = readback.map(|review| Draft { review, edit: attempt.edit });
                review.attempt = None;
                focus = Some(CONFIRM);
            }
            AttemptOutcome::AlreadyApplied => {
                review.attempt = None;
                focus = Some(edit_key(attempt.edit));
            }
            AttemptOutcome::Discard => {
                review.attempt = None;
                focus = Some(BACK);
            }
        }
    }
    let (draft,attempt) = (review.draft,review.attempt);
    let repaint_after=review.visit.repaint_after();
    let restore_read = ReadReturn::poll(&mut review.read_return,turn,review.read_generation,now,observed,
        deliberate || !owns_fallback || draft.is_some() || attempt.is_some() || focus.is_some(),retained);
    if restore_read {
        // This is the same predicate that produces the live READ button
        // below. Retire the previous edge before its geometry can receive it.
        refocus_body(bp,READ);
        bp.focus.redirect_direction(row_id(READ));
    } else if let Some(row)=focus {
        refocus_body(bp,row);
        if retired_picker {
            // Reveal the live destination in the current scroll viewport; do
            // not activate it with the key or touch owned by the closing sheet.
            bp.focus.redirect_direction(row_id(row));
        }
    }
    let turn=arm(bp,ctx,origin);
    if !retained && observed != ChatPolicyStatus::Pending && bp.settings.chat_filter.current.as_ref()
        .is_some_and(|review| review.read_return.is_some())
    {
        // A discarded pass cannot consume this navigation witness.
        ctx.request_repaint();
    }
    if let Some(after)=repaint_after{
        ctx.request_repaint_after(after.max(std::time::Duration::from_millis(10)));
    }
    Some(build_review_rows(observed,readback,draft,attempt,origin,turn))
}

pub(in crate::bigpicture::settings) fn manage_row(bp:&BigPicture,f:&Frame,ctx:&egui::Context)->Row{
    if let Some(origin)=frame_scope(bp,f,ctx){
        let turn=arm(bp,ctx,origin);
        action_row(MANAGE,icons::GEAR,&title(),act(move|bp,f,ctx|open(bp,f,ctx,turn)))
    }else{
        Row::Info{label:title(),value:manage_note(bp,f,ctx)}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use client::chat_policy::ChatPolicyValues;
    fn origin()->Origin{Origin{owner:7,login:9,account_generation:1,connection:Some(13),online:true,page:17,since:3,viewport:egui::ViewportId::ROOT}}
    fn fill_synthetic_state(s: &mut client::State, o: Origin) {
        s.steam_id=o.owner;s.launch_epoch=o.login;
        s.connection_attempt=o.connection;s.phase=client::state::Phase::LoggedIn;s.link=client::Link::Online;
        s.account="synthetic".into();
    }
    fn state(o:Origin)->client::State{
        let mut s=client::State::default();
        fill_synthetic_state(&mut s, o);
        s
    }
    fn review(o:Origin,id:u64)->Review{
        Review{origin:o,visit:ChatPolicyVisit::new(ChatPolicyScope::new(o.owner,o.login,id).unwrap()).unwrap(),parent_scroll:(23.0,24.0),draft:None,attempt:None,read_generation:0,read_return:None}
    }

    #[test]
    fn w53_chat_filter_explicit_refresh_restores_retry_focus_only_in_same_visit() {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Case { Success, Timeout, Back, Direction, Touch, Expired, Reentered }
        let fresh = ChatPolicyStatus::Reported(ChatPolicyValues {
            text_filter_setting: ChatPolicyField::Value(ChatFilterSetting::Enabled),
            ignore_friends: ChatPolicyField::Value(false),
        });
        let retry = ChatPolicyStatus::Failed(ChatPolicyFailure::Timeout);
        let read = row_id(READ);
        let back_row = row_id(BACK);
        // A synthetic policy observation only: production rows, row painter,
        // Focus::begin/item/end and the same-visit transition are not mocked.
        for (scale, width) in [(1.0,540.0),(1.42,380.0),(1.5,300.0)] {
            for case in [Case::Success, Case::Timeout, Case::Back, Case::Direction,
                         Case::Touch, Case::Expired, Case::Reentered] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.active=true;
                bp.skin.set_skin(ActiveSkin::SteamGameMode);
                bp.open(Page::Settings,1.0);
                bp.settings.section=FRIENDS_CHAT;
                let o=Origin{page:bp.page_focus_epoch,since:bp.page_since.to_bits(),..origin()};
                bp.settings.chat_filter.current=Some(review(o,31));
                ctx.data_mut(|d|d.insert_temp(visit_id(o.viewport),31_u64));
                bp.focus.current=Some(read);
                let view=Rect::from_min_size(egui::Pos2::ZERO,vec2(width,580.0));
                let mut draw = |bp: &mut BigPicture, scope, observed, now, press, dir, touch| {
                    let mut witnesses = (false, false, false);
                    let mut input=egui::RawInput {
                        focused:true, screen_rect:Some(view), time:Some(now), ..Default::default()
                    };
                    if touch {
                        input.events.push(egui::Event::Touch {
                            device_id:egui::TouchDeviceId(1), id:egui::TouchId(1),
                            phase:egui::TouchPhase::Start, pos:pos2(12.0,12.0), force:None,
                        });
                    }
                    let mut out=ctx.run_ui(input,|ui|{
                        bp.focus.begin(ui,dir,press);
                        let deliberate=read_return_navigation(bp,ui.ctx());
                        let rows=project_review_rows(bp,ui.ctx(),scope,observed,None,now,deliberate);
                        let painter=ui.painter().clone();
                        if let Some(rows)=rows {
                            for (index,row) in rows.iter().enumerate() {
                                let Row::Button{key,..}=row else {continue;};
                                let rect=Rect::from_min_size(pos2(10.0,10.0+index as f32*40.0*scale),
                                    vec2(width-20.0,36.0*scale));
                                let id=row_id(key);
                                let hit=super::super::steam_settings_row_item(
                                    &mut bp.focus,ui,&painter,id,rect,view,scale,false);
                                witnesses.0 |= id==read;
                                witnesses.1 |= id==read && hit.activated;
                                witnesses.2 |= id==back_row && hit.activated;
                            }
                        }
                        bp.focus.end(&[back_row],row_id(MANAGE));
                    });
                    textures.finish(&mut out);
                    witnesses
                };
                assert!(draw(&mut bp,o,fresh,1.0,false,None,false).0);
                let turn=bp.settings.chat_filter.turn(o);
                bp.settings.chat_filter.current.as_mut().unwrap().record_queued_read(turn,1.0,true);
                assert!(!draw(&mut bp,o,ChatPolicyStatus::Pending,2.0,false,None,false).0);
                assert_eq!(bp.focus.current,Some(back_row));
                assert!(!draw(&mut bp,o,ChatPolicyStatus::Pending,3.0,false,
                    (case==Case::Direction).then_some(Dir::Down),case==Case::Touch).0);
                if case==Case::Back {
                    assert!(back(&mut bp));
                    assert_eq!(bp.focus.current,Some(row_id(MANAGE)));
                    assert!(bp.settings.chat_filter.current.is_none());
                    continue;
                }
                let scope=if case==Case::Reentered {
                    let changed=Origin{owner:o.owner+1,..o};
                    prepare_scope(&mut bp,&ctx,Some(changed));
                    bp.settings.chat_filter.current=Some(review(changed,32));
                    ctx.data_mut(|d|d.insert_temp(visit_id(o.viewport),32_u64));
                    bp.focus.current=Some(back_row);
                    changed
                }else{o};
                let (status,when)=match case {
                    Case::Success => (fresh,4.0),
                    Case::Timeout => (retry,16.1),
                    Case::Expired => (ChatPolicyStatus::Expired,18.1),
                    _ => (retry,4.0),
                };
                let (rendered,read_hit,back_hit)=draw(&mut bp,scope,status,when,
                    matches!(case,Case::Success | Case::Timeout),None,false);
                assert!(rendered, "the actual READ/Retry row returned");
                assert!(!read_hit && !back_hit, "arrival must not consume old input as an action");
                let restored=matches!(case,Case::Success | Case::Timeout);
                assert_eq!(bp.focus.current,Some(if restored {read}else{back_row}));
                assert!(bp.settings.chat_filter.current.as_ref().unwrap().read_return.is_none());
                if restored {
                    let (_,read_hit,back_hit)=draw(&mut bp,scope,status,when+0.05,true,None,false);
                    assert!(read_hit && !back_hit, "a subsequent independent A stays on READ");
                }
                bp.focus.current=Some(back_row);
                draw(&mut bp,scope,status,when+0.1,false,None,false);
                assert_eq!(bp.focus.current,Some(back_row),"return is one-shot");
            }
        }
    }

    #[test]
    fn w53_chat_filter_read_return_is_bounded_to_request_and_retained_pass() {
        let o=origin();
        let turn=Turn{origin:o,ui_generation:2,visit:Some(31)};
        let saved=ReadReturn{turn,read_generation:8,opened:1.0};
        let timeout=ChatPolicyStatus::Failed(ChatPolicyFailure::Timeout);
        let mut slot=Some(saved);
        assert!(!ReadReturn::poll(&mut slot,turn,8,2.0,ChatPolicyStatus::Pending,false,true));
        assert!(!ReadReturn::poll(&mut slot,turn,8,2.1,timeout,false,false));
        assert!(slot.is_some(),"discarded and later passes cannot accept a return");
        assert!(ReadReturn::poll(&mut slot,turn,8,2.2,timeout,false,true));
        assert!(slot.is_none());
        for (scope,generation,now,cancelled,status) in [
            (Turn{visit:Some(32),..turn},8,2.0,false,timeout),
            (Turn{origin:Origin{owner:o.owner+1,..o},..turn},8,2.0,false,timeout),
            (Turn{ui_generation:3,..turn},8,2.0,false,timeout),
            (turn,9,2.0,false,timeout),
            (turn,8,19.0,false,timeout),
            (turn,8,2.0,true,timeout),
            (turn,8,2.0,false,ChatPolicyStatus::Expired),
        ] {
            let mut slot=Some(saved);
            assert!(!ReadReturn::poll(&mut slot,scope,generation,now,status,cancelled,true));
            assert!(slot.is_none());
        }

        let mut r=review(o,31);
        r.record_queued_read(turn,1.0,false); // Initial Manage read.
        assert!(r.read_return.is_none());
        r.attempt=Some(Attempt::confirmed_save(ChatPolicyEdit::ExcludeFriends(true),false));
        r.record_queued_read(turn,1.0,true); // Post-write refresh is still attempt-owned.
        assert!(r.read_return.is_none());
    }

    #[test]
    fn w52_chat_filter_explicit_gate_one_gesture_and_current_visit(){
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let o=origin();let turn=Turn{origin:o,ui_generation:1,visit:None};
        let first=observe(None,turn,1,true);assert!(!first.armed);
        let hold=observe(Some(first),turn,2,false);assert!(hold.armed);
        let other=Turn{origin:Origin{login:10,..o},..turn};
        let stale=observe(Some(hold),other,3,false);assert!(!stale.armed);
        let neutral=observe(Some(stale),other,4,true);assert!(!neutral.armed);
        let fresh=observe(Some(neutral),other,5,false);assert!(fresh.armed);
        assert!(!observe(Some(fresh),other,7,false).armed);
        let reopened=Turn{visit:Some(21),..other};
        assert!(!observe(Some(fresh),reopened,6,false).armed);
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
            let ctx=ui.ctx();let frame=ctx.cumulative_frame_nr();let id=gesture_id(o.viewport);
            ctx.data_mut(|d|d.insert_temp(id,Gesture{frame,..fresh}));
            assert!(!consume(ctx,turn));assert!(consume(ctx,other));assert!(!consume(ctx,other));
        });
        textures.finish(&mut out);
    }
    #[test]
    fn w52_chat_filter_read_only_projection_distinguishes_pending_missing_expiry_and_reported(){
        for status in [ChatPolicyStatus::NotRequested,ChatPolicyStatus::Pending,ChatPolicyStatus::MissingPreferences,
            ChatPolicyStatus::Restricted,ChatPolicyStatus::Offline,ChatPolicyStatus::SessionChanged,
            ChatPolicyStatus::Expired,ChatPolicyStatus::Busy,ChatPolicyStatus::Failed(ChatPolicyFailure::Timeout)]{
            let rows=readout_rows(status);assert_eq!(rows.len(),2);
            assert!(rows.iter().all(|r|matches!(r,Row::Info{..})));
        }
        let values=ChatPolicyValues{text_filter_setting:ChatPolicyField::Value(ChatFilterSetting::SteamLabOptedOut),
            ignore_friends:ChatPolicyField::Missing};
        let rows=readout_rows(ChatPolicyStatus::Reported(values));
        assert_eq!(rows.len(),4);
        assert!(matches!(&rows[2],Row::Info{value,..} if *value==mode_label(ChatFilterSetting::SteamLabOptedOut)));
        assert!(matches!(&rows[3],Row::Info{value,..} if value==t!("Not reported")));
        assert_ne!(field(ChatPolicyField::Unrecognized,mode_label),mode_label(ChatFilterSetting::Disabled));
        assert_ne!(field(ChatPolicyField::Missing,mode_label),mode_label(ChatFilterSetting::Disabled));
        assert_ne!(mode_label(ChatFilterSetting::SteamLabOptedOut),mode_label(ChatFilterSetting::Disabled));
    }
    #[test]
    fn w52_chat_filter_no_request_on_paint_stale_status_offline_or_retired_visit(){
        let o=origin();let mut r=review(o,21);let s=state(o);let mut calls=0;
        assert_eq!(status(&mut r.visit,o,&s),ChatPolicyStatus::NotRequested);
        assert_eq!(calls,0);
        assert!(!explicit_read(&mut r,&s,ChatPolicyStatus::Pending,|_|{calls+=1;true}));
        assert!(explicit_read(&mut r,&s,ChatPolicyStatus::NotRequested,|_|{calls+=1;true}));
        assert_eq!(calls,1,"mock queue admits, not a policy receipt");
        assert_eq!(status(&mut r.visit,o,&s),ChatPolicyStatus::NotRequested);
        assert!(!can_read(o,ChatPolicyStatus::Reported(ChatPolicyValues{text_filter_setting:ChatPolicyField::Missing,
            ignore_friends:ChatPolicyField::Missing}),ChatPolicyStatus::Expired));
        r.visit.revoke();
        assert!(!explicit_read(&mut r,&s,ChatPolicyStatus::NotRequested,|_|{calls+=1;true}));
        let offline=Origin{online:false,..o};let mut r=review(offline,22);
        assert!(!explicit_read(&mut r,&s,ChatPolicyStatus::Offline,|_|{calls+=1;true}));assert_eq!(calls,1);
    }
    #[test]
    fn w52_chat_filter_manage_card_real_geometry_scale_and_narrow_wrap(){
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
            for u in [1.0,1.25,1.42,1.5]{
                for width in [1429.9,370.0,180.0]{
                    let face=ManageCard::measure(ui.painter(),width,u,
                        "Long synthetic filtering preference heading with wrapping",
                        "Unknown current policy; explicit read only, repeated long description for wrapping",
                        "Manage current filtering preferences",
                        egui::FontId::proportional(16.0*u),egui::FontId::proportional(12.0*u));
                    let row=Rect::from_min_size(egui::Pos2::ZERO,vec2(width,face.height));
                    let button=face.button(row);let text=face.text_bounds(row);
                    assert!(row.contains_rect(button)&&row.contains_rect(text));
                    assert!(!button.intersects(text));
                    let painted=face.paint(ui.painter(),row,false,u);
                    assert_eq!(painted,button);
                }
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_chat_filter_back_retires_visit_and_restores_exact_manage_row(){
        let mut bp=BigPicture::default();
        bp.active=true;bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.open(Page::Settings,1.0);bp.settings.section=FRIENDS_CHAT;
        let mut o=origin();o.page=bp.page_focus_epoch;o.since=bp.page_since.to_bits();
        bp.settings.chat_filter.current=Some(review(o,24));
        // Exercise the same root Back chain as physical B, before body-to-rail.
        assert!(crate::bigpicture::settings::consume_active_settings_back(&mut bp));
        assert!(bp.settings.chat_filter.current.is_none());
        assert_eq!(bp.focus.current,Some(row_id(MANAGE)));
        let sc=bp.scroller("rows");assert_eq!((sc.pos,sc.target),(23.0,24.0));
        assert!(!back(&mut bp));
    }

    #[test]
    fn m56w_back_dismisses_deferred_intent_before_leaving_the_review() {
        for edit in [ChatPolicyEdit::Mode(ChatFilterSetting::Disabled), ChatPolicyEdit::ExcludeFriends(true)] {
            for intent in [Attempt::expired_draft(edit), Attempt::confirmed_save(edit,false)] {
                for phase in [AttemptPhase::RefreshRequired, AttemptPhase::Refreshing] {
                    with_filter_fixture(BigPicture::default, |bp| {
                        bp.active=true; bp.skin.set_skin(ActiveSkin::SteamGameMode);
                        bp.open(Page::Settings,1.0); bp.settings.section=FRIENDS_CHAT;
                        let mut o=origin(); o.page=bp.page_focus_epoch; o.since=bp.page_since.to_bits();
                        let ctx=egui::Context::default();
                        let mut r=review(o,61);
                        r.attempt=Some(Attempt { phase, ..intent });
                        let scope=r.visit.scope();
                        bp.settings.chat_filter.current=Some(r);
                        ctx.data_mut(|d|d.insert_temp(visit_id(o.viewport),61_u64));
                        let old=bp.settings.chat_filter.turn(o);
                        let sc=bp.scroller("rows"); sc.pos=41.0; sc.target=43.0;
                        // The real physical-B path cancels the local review
                        // intent, just like its explicit Cancel row. It must
                        // not accidentally jump all the way to Manage.
                        assert!(crate::bigpicture::settings::consume_active_settings_back(bp));
                        let current=bp.settings.chat_filter.current.as_ref().expect("inner Back retains the same policy visit");
                        assert_eq!(current.visit.scope(),scope);
                        assert!(current.attempt.is_none() && current.draft.is_none());
                        assert!(current.read_return.is_none());
                        assert!(context_matches(&bp.settings.chat_filter,&ctx,Some(o)));
                        assert_ne!(bp.settings.chat_filter.turn(o),old);
                        assert_eq!(bp.focus.current,Some(row_id(BACK)));
                        let sc=bp.scroller("rows"); assert_eq!((sc.pos,sc.target),(41.0,43.0));
                        // An actual fresh second Back leaves the visit; a new
                        // one must not inherit the former receipt or intent.
                        assert!(crate::bigpicture::settings::consume_active_settings_back(bp));
                        assert!(bp.settings.chat_filter.current.is_none());
                        assert_eq!(bp.focus.current,Some(row_id(MANAGE)));
                        let sc=bp.scroller("rows"); assert_eq!((sc.pos,sc.target),(23.0,24.0));
                        bp.settings.chat_filter.current=Some(review(o,62));
                        assert!(!context_matches(&bp.settings.chat_filter,&ctx,Some(o)));
                        assert!(bp.settings.chat_filter.current.as_ref().unwrap().attempt.is_none());
                    });
                }
            }
        }
    }

    #[test]
    fn m56w_deferred_cancel_never_fakes_undo_of_saving_and_does_not_restage() {
        let o=origin();
        let edit=ChatPolicyEdit::ExcludeFriends(true);
        let mut r=review(o,63);
        r.attempt=Some(Attempt::confirmed_save(edit,true));
        assert_eq!(r.take_discardable_intent(),None);
        assert!(r.attempt.is_some_and(|a|a.phase==AttemptPhase::Saving));
        r.attempt=Some(Attempt { phase:AttemptPhase::Refreshing, ..Attempt::expired_draft(edit) });
        assert_eq!(r.take_discardable_intent(),Some((edit,false)));
        assert_eq!(r.take_discardable_intent(),None);
        assert!(r.attempt.is_none()&&r.draft.is_none());
        // A later read receipt may update the account read-only observation,
        // but no intent remains to turn it into an implicit second Confirm.
        assert!(r.read_return.is_none());
    }

    #[test]
    fn w52_chat_filter_custom_transport_cannot_send_and_new_visit_is_not_old_reply(){
        let o=origin();let s=state(o);let mut r=review(o,31);
        // The public client rejects custom/demo sender admission without
        // emitting even a read command. No real actor or network is constructed.
        let (tx,mut rx)=tokio::sync::mpsc::unbounded_channel();
        let client=client::Client::from_sender(tx);
        assert!(!explicit_read(&mut r,&s,ChatPolicyStatus::NotRequested,
            |visit|client.try_read_chat_policy(&s,visit,||{})));
        assert_eq!(status(&mut r.visit,o,&s),ChatPolicyStatus::Restricted);
        assert!(rx.try_recv().is_err());
        r.visit.revoke();
        assert_eq!(status(&mut r.visit,o,&s),ChatPolicyStatus::SessionChanged);
        let mut replacement=review(o,32);
        assert_ne!(replacement.visit.scope(),r.visit.scope());
        assert_eq!(status(&mut replacement.visit,o,&s),ChatPolicyStatus::NotRequested);
        assert!(!can_read(o,ChatPolicyStatus::Pending,ChatPolicyStatus::Pending));
        assert!(can_read(o,ChatPolicyStatus::Expired,ChatPolicyStatus::Expired));
        // A delayed old-generation completion cannot be passed to this UI:
        // only status() on the new real visit is observed, which has no receipt.
        assert_eq!(readout_rows(status(&mut replacement.visit,o,&s)).len(),2);
    }

    #[test]
    fn w52_chat_filter_reentry_retires_same_tuple_and_private_picker(){
        let ctx=egui::Context::default();
        let mut bp=BigPicture::default();
        let first=origin();
        bp.settings.chat_filter.current=Some(review(first,24));
        ctx.data_mut(|d|d.insert_temp(visit_id(first.viewport),24_u64));
        let step=menu_step(MODES.into_iter().map(mode_label),Some(0),
            |_,_,_,_|panic!("reentry must not dispatch the picker"));
        let picker=ListedChoiceOrigin{section:FRIENDS_CHAT,row:row_id(MODE),
            title:"synthetic".into(),value:mode_label(MODES[0]),options:step.menu.clone().unwrap()};
        bp.settings.listed_dropdown.route_row(&ctx,picker,step,true);
        assert!(own_choice(&bp));
        assert!(context_matches(&bp.settings.chat_filter,&ctx,Some(first)));
        let returned=Origin{account_generation:first.account_generation+1,..first};
        assert!(!context_matches(&bp.settings.chat_filter,&ctx,Some(returned)));
        prepare_scope(&mut bp,&ctx,Some(returned));
        assert!(bp.settings.listed_dropdown.opened.is_none());
        assert!(bp.settings.chat_filter.current.is_none());
        assert_eq!(bp.focus.current,Some(row_id(MANAGE)));
        assert_eq!(bp.settings.chat_filter.turn(returned).visit,None);
        assert!(ctx.data(|d|d.get_temp::<u64>(visit_id(first.viewport))).is_none());

        // Authentication starts before the actor changes identity. Cover
        // the shown review and require a new explicit Manage after return.
        bp.settings.chat_filter.current=Some(review(returned,25));
        ctx.data_mut(|d|d.insert_temp(visit_id(returned.viewport),25_u64));
        bp.focus.current=Some(row_id(CONFIRM));
        prepare_scope(&mut bp,&ctx,visible_scope(Some(returned),true));
        assert!(bp.settings.chat_filter.current.is_none());
        assert_eq!(bp.focus.current,None);
        assert_eq!(visible_scope(Some(returned),false),Some(returned));
        assert_eq!(bp.settings.chat_filter.turn(returned).visit,None);
    }

    #[test]
    fn w53_m43m_chat_filter_expired_mode_picker_returns_to_current_read_only_action() {
        for (observed, target) in [
            (ChatPolicyStatus::Expired, READ),
            (ChatPolicyStatus::Failed(ChatPolicyFailure::Transport), READ),
            (ChatPolicyStatus::Pending, BACK),
            (ChatPolicyStatus::SessionChanged, BACK),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            let o = origin();
            bp.settings.chat_filter.current = Some(review(o, 71));
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let step = menu_step(MODES.into_iter().map(mode_label), Some(0),
                    |_, _, _, _| panic!("an obsolete picker callback must never run"));
                let picker = ListedChoiceOrigin {
                    section: FRIENDS_CHAT, row: row_id(MODE), title: "synthetic".into(),
                    value: mode_label(MODES[0]), options: step.menu.clone().unwrap(),
                };
                bp.settings.listed_dropdown.route_row(ui.ctx(), picker, step, true);
            });
            textures.finish(&mut output);
            assert!(own_choice(&bp));
            bp.focus.current = Some(row_id(MODE));
            let old_turn = bp.settings.chat_filter.turn(o);
            let mut projected = None;
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                projected = project_review_rows(&mut bp, ui.ctx(), o, observed, None, 2.0, false);
            });
            textures.finish(&mut output);
            let projected = projected.unwrap();
            assert!(!own_choice(&bp));
            assert_eq!(bp.focus.current, Some(row_id(target)));
            assert!(bp.focus.moved);
            assert_ne!(bp.settings.chat_filter.turn(o), old_turn);
            assert!(projected.iter().any(|r| matches!(r, Row::Button { key, .. } if *key == target)));
            assert!(!projected.iter().any(|r| matches!(r, Row::Button { key, .. } if *key == CONFIRM)));
            let current = bp.settings.chat_filter.current.as_ref().unwrap();
            assert!(current.draft.is_none() && current.attempt.is_none());
        }
    }

    #[test]
    fn w52_chat_filter_context_receipt_and_retire_scope(){
        let ctx=egui::Context::default();let o=origin();let mut ui=UiState{current:Some(review(o,24)),generation:0};
        assert!(!context_matches(&ui,&ctx,Some(o)));
        let id=visit_id(o.viewport);ctx.data_mut(|d|d.insert_temp(id,24_u64));
        assert!(context_matches(&ui,&ctx,Some(o)));
        assert!(!context_matches(&ui,&ctx,Some(Origin{connection:Some(14),..o})));
        assert!(!context_matches(&ui,&ctx,Some(Origin{owner:8,..o})));
        assert!(!context_matches(&ui,&ctx,None));
        assert!(ui.retire());assert!(ui.current.is_none());assert_eq!(ui.generation,1);
        assert_ne!(next_visit(),next_visit());
    }
    #[test]
    fn w52_chat_filter_rejected_intent_needs_fresh_explicit_refresh() {
        let o=origin();
        let edit=ChatPolicyEdit::ExcludeFriends(true);
        let old=ChatPolicyValues {
            text_filter_setting: ChatPolicyField::Value(ChatFilterSetting::Enabled),
            ignore_friends: ChatPolicyField::Value(false),
        };
        let saving=Attempt::confirmed_save(edit,true);
        let rejected=ChatPolicyStatus::Failed(ChatPolicyFailure::ServerRejected);
        assert_eq!(saving.outcome(ChatPolicyStatus::Pending,None),AttemptOutcome::Unchanged);
        assert_eq!(retry_focus(o,ChatPolicyStatus::Pending),BACK);
        assert_eq!(saving.outcome(rejected,None),AttemptOutcome::RefreshRequired);
        assert_eq!(retry_focus(o,rejected),READ);
        let needs_read=Attempt { phase: AttemptPhase::RefreshRequired, ..saving };
        assert_eq!(needs_read.outcome(ChatPolicyStatus::Reported(old),Some(old)),AttemptOutcome::Unchanged);
        let refreshing=Attempt { phase: AttemptPhase::Refreshing, ..saving };
        let fresh=ChatPolicyValues {
            text_filter_setting: ChatPolicyField::Value(ChatFilterSetting::Disabled),
            ..old
        };
        assert_eq!(refreshing.outcome(ChatPolicyStatus::Reported(fresh),Some(fresh)),AttemptOutcome::Restage);
        let desired=edit.desired(fresh).unwrap();
        assert_eq!(desired.text_filter_setting,fresh.text_filter_setting);
        assert_eq!(saving.outcome(ChatPolicyStatus::Reported(desired),Some(desired)),AttemptOutcome::AlreadyApplied);
        assert_eq!(refreshing.outcome(ChatPolicyStatus::Reported(desired),Some(desired)),AttemptOutcome::AlreadyApplied);
        assert_eq!(refreshing.outcome(ChatPolicyStatus::Reported(fresh),None),AttemptOutcome::RefreshRequired);
        assert_eq!(refreshing.outcome(ChatPolicyStatus::SessionChanged,None),AttemptOutcome::Discard);
        assert_eq!(retry_focus(o,ChatPolicyStatus::SessionChanged),BACK);
    }


    #[test]
    fn w53_m42h_chat_filter_both_fields_distinguish_unsubmitted_and_unconfirmed() {
        let o = origin();
        let turn = Turn { origin:o, ui_generation:1, visit:Some(17) };
        let current = ChatPolicyValues {
            text_filter_setting: ChatPolicyField::Value(ChatFilterSetting::Enabled),
            ignore_friends: ChatPolicyField::Value(false),
        };
        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                let unsaved=t!("Unsaved changes");
                let unconfirmed=t!("Not confirmed");
                assert_ne!(unsaved,unconfirmed);
                for edit in [ChatPolicyEdit::Mode(ChatFilterSetting::Disabled),ChatPolicyEdit::ExcludeFriends(true)] {
                    let expired = Attempt::expired_draft(edit);
                    let failed = Attempt::confirmed_save(edit,false);
                    let rejected = ChatPolicyStatus::Failed(ChatPolicyFailure::ServerRejected);
                    assert_eq!(expired.label(),unsaved);
                    assert_eq!(failed.label(),unconfirmed);
                    for (attempt,expected,other) in [(expired,unsaved,unconfirmed),(failed,unconfirmed,unsaved)] {
                        let rows=build_review_rows(rejected,None,None,Some(attempt),o,turn);
                        assert!(rows.iter().any(|row| matches!(row,Row::Info{label,..}
                            if label.starts_with(&format!("{expected} · ")))));
                        assert!(!rows.iter().any(|row| matches!(row,Row::Info{label,..}
                            if label.starts_with(&format!("{other} · ")))));
                        assert!(rows.iter().any(|row| matches!(row,Row::Button{key,..} if key==CANCEL)));
                        assert!(!rows.iter().any(|row| matches!(row,Row::Button{key,..} if key==CONFIRM)));
                        // An unsolicited observation is not a refreshing intent.
                        assert_eq!(attempt.outcome(ChatPolicyStatus::Reported(current),Some(current)),
                            AttemptOutcome::Unchanged);
                        let refreshing=Attempt { phase:AttemptPhase::Refreshing,..attempt };
                        assert_eq!(refreshing.label(),expected);
                        assert_eq!(refreshing.outcome(ChatPolicyStatus::Pending,None),AttemptOutcome::Unchanged);
                        assert_eq!(refreshing.outcome(ChatPolicyStatus::Reported(current),Some(current)),
                            AttemptOutcome::Restage);
                        let applied=edit.desired(current).unwrap();
                        assert_eq!(refreshing.outcome(ChatPolicyStatus::Reported(applied),Some(applied)),
                            AttemptOutcome::AlreadyApplied);
                        assert_eq!(refreshing.outcome(ChatPolicyStatus::SessionChanged,None),AttemptOutcome::Discard);
                    }
                }
            });
        }
    }

    #[test]
    fn w52_chat_filter_native_modes_and_exact_dropdown_origin_are_not_confirmation(){
        let ctx=egui::Context::default();
        let mut bp=BigPicture::default();
        bp.settings.chat_filter.current=Some(review(origin(),41));
        let mode=ChatFilterSetting::Enabled;
        assert_eq!(MODES.len(),3);
        assert!(!MODES.contains(&ChatFilterSetting::SteamLabOptedOut));
        assert!(ChatPolicyEdit::Mode(mode).desired(client::chat_policy::ChatPolicyValues{
            text_filter_setting:ChatPolicyField::Value(mode),ignore_friends:ChatPolicyField::Value(false)}).is_none());
        let row=|key:&str| {
            let step=menu_step(MODES.into_iter().map(mode_label),Some(0),|_,_,_,_|panic!("opening is not selection"));
            let root=ListedChoiceOrigin{section:FRIENDS_CHAT,row:row_id(key),
                title:"synthetic".into(),value:mode_label(mode),options:step.menu.clone().unwrap()};
            (root,step)
        };
        let (wrong,step)=row(FRIENDS);
        bp.settings.listed_dropdown.route_row(&ctx,wrong,step,true);
        assert!(!own_choice(&bp));
        bp.settings.listed_dropdown.close(&ctx);
        // Independent real picker context avoids pretending a close/open in
        // the same frame is a fresh physical input.
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp=BigPicture::default();
        bp.settings.chat_filter.current=Some(review(origin(),42));
        let mut output=ctx.run_ui(egui::RawInput::default(),|ui|{
            let (right,step)=row(MODE);
            bp.settings.listed_dropdown.route_row(ui.ctx(),right,step,true);
            assert!(own_choice(&bp));
            assert!(bp.settings.chat_filter.current.as_ref().unwrap().draft.is_none());
            assert_eq!(bp.settings.chat_filter.generation,0);
        });
        textures.finish(&mut output);
        bp.settings.listed_dropdown.close(&ctx);
        assert!(!own_choice(&bp));
    }

    // Allocate an unpolled stage separately, before calling a large constructor.
    // Holding the value across the ready await gives it a slot in the pinned
    // frame. The replay only borrows it. No executor or substitute test thread.
    #[inline(never)]
    fn filter_fixture_storage<T>(
        make: impl FnOnce() -> T,
        visit: impl FnOnce(&mut T),
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = ()>>> {
        Box::pin(async move {
            let mut value = make();
            std::future::ready(()).await;
            visit(&mut value);
        })
    }

    #[inline(never)]
    fn with_filter_fixture<T>(make: impl FnOnce() -> T, visit: impl FnOnce(&mut T)) {
        use std::future::Future;
        use std::task::{Context, Waker};
        let mut storage = filter_fixture_storage(make, visit);
        assert!(storage.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready());
    }

    #[test]
    fn w53_m39s_filter_fixture_borrows_storage_and_drops_nested_stages() {
        use std::{cell::Cell, future::Future, task::{Context, Waker}};

        struct Probe<'a, const N: usize>([u8; N], u8, &'a Cell<u16>);
        impl<const N: usize> Drop for Probe<'_, N> {
            fn drop(&mut self) {
                self.2.set(self.2.get() * 10 + u16::from(self.1));
            }
        }

        let thread = std::thread::current().id();
        let address = Cell::new(0usize);
        for fail in [false, true] {
            let drops = Cell::new(0);
            let make_host = || (Probe([0; 64 * 1024], 1, &drops), Probe([0; 16 * 1024], 3, &drops));
            let mut storage = filter_fixture_storage(make_host, |(host, host_state)| {
                assert_eq!(std::thread::current().id(), thread);
                address.set(host.0.as_ptr() as usize);
                with_filter_fixture(|| Probe([0; 32 * 1024], 2, &drops), |page| {
                    with_filter_fixture(|| Probe([0; 16 * 1024], 4, &drops), |seed| {
                        assert_eq!(std::thread::current().id(), thread);
                        seed.0[3] = 71;
                        std::mem::swap(host_state, seed);
                    });
                    assert_eq!(drops.get(), 3); // old host state retired before replay
                    page.0[2] = host_state.0[3];
                    host.0[1] = page.0[2];
                    if fail {
                        std::panic::panic_any(71_u8);
                    }
                });
                assert_eq!(host.0[1], 71);
                assert_eq!(drops.get(), 32);
            });
            let frame = storage.as_ref().get_ref();
            let start = std::ptr::from_ref(frame) as usize;
            let end = start + std::mem::size_of_val(frame);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                assert!(storage.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready());
            }));
            drop(storage);
            assert!(start <= address.get() && address.get() + 64 * 1024 <= end);
            assert_eq!(drops.get(), 3214); // old state, page, host, replacement state
            if fail {
                assert_eq!(result.unwrap_err().downcast_ref::<u8>(), Some(&71));
            } else {
                result.unwrap();
            }
        }
    }

    #[test]
    fn w53_chat_filter_review_mode_effect_and_discard_survive_readback_refresh() {
        // 1. Offline 5-language mode effect, friend exception, and review-scope copy
        // without any word list or installed localization bundle.
        for lang in i18n::Lang::ALL {
            let labels: Vec<String> = MODES.into_iter().map(|m| mode_label_for_lang(lang, m)).collect();
            assert_eq!(labels.len(), 3);
            assert_ne!(labels[0], labels[1], "{lang:?}: Enabled vs AllowProfanity must differ");
            assert_ne!(labels[1], labels[2], "{lang:?}: AllowProfanity vs Disabled must differ");
            assert_ne!(labels[0], labels[2], "{lang:?}: Enabled vs Disabled must differ");
            for (idx, label) in labels.iter().enumerate() {
                assert!(!label.trim().is_empty() && !label.starts_with('#'), "{lang:?} mode {idx}");
                if lang != i18n::Lang::English {
                    assert_ne!(label, &mode_label_for_lang(i18n::Lang::English, MODES[idx]),
                        "{lang:?} mode {idx} must not fall back to English");
                }
                let note = mode_effect_note_for_lang(lang, MODES[idx]);
                assert!(!note.trim().is_empty());
            }
            let exempt_yes = friends_exception_value_for_lang(lang, true);
            let exempt_no = friends_exception_value_for_lang(lang, false);
            assert_ne!(exempt_yes, exempt_no);
            assert_ne!(friends_exception_note_for_lang(lang, true), friends_exception_note_for_lang(lang, false));
            assert!(!review_scope_label_for_lang(lang).trim().is_empty());
            assert!(!review_scope_note_for_lang(lang).trim().is_empty());
            if lang != i18n::Lang::English {
                assert_ne!(review_scope_note_for_lang(lang), review_scope_note_for_lang(i18n::Lang::English));
            }
        }

        // 2. Real native_friends_chat_rows -> chat_filter::rows multi-frame flow
        // with narrow widths at 100% and 150%, zero writes on Cancel, Saving non-cancellable,
        // stale gamepad hold rejection, async late refresh, Back, and account switch.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        with_filter_fixture(|| crate::app::SteamApp::new(&cc, None), |app| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            app.client = client::Client::from_sender(tx);
            app.demo = false;
            app.exiting = false;
            with_filter_fixture(BigPicture::default, |bp| {
                replay_filter_review(&ctx, &mut textures, app, bp, &mut rx);
            });
        });
    }

    #[inline(never)]
    fn replay_filter_review(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        app: &mut crate::app::SteamApp,
        bp: &mut BigPicture,
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<client::Command>,
    ) {
        bp.active = true;
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.open(Page::Settings, 1.0);
        bp.settings.section = FRIENDS_CHAT;

        let mut o = origin();
        o.page = bp.page_focus_epoch;
        o.since = bp.page_since.to_bits();
        o.account_generation = crate::bigpicture::settings::security::personal_action_generation();
        // Replace the whole state, as before. Fill a fresh pinned default by
        // reference; swap out and drop the old host state before the first frame.
        with_filter_fixture(client::State::default, |fresh| {
            fill_synthetic_state(fresh, o);
            std::mem::swap(&mut app.state, fresh);
        });

        // Measure 100%/150% narrow-width wrapping for all 5 languages so copy never clips/occludes.
        let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 480.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
            for u in [1.0_f32, 1.5] {
                for width in [370.0_f32, 240.0, 180.0] {
                    let label_font = egui::FontId::proportional(16.0 * u);
                    let note_font = egui::FontId::proportional(12.0 * u);
                    for lang in i18n::Lang::ALL {
                        let card = ManageCard::measure(ui.painter(), width, u,
                            &mode_label_for_lang(lang, ChatFilterSetting::EnabledAllowProfanity),
                            review_scope_note_for_lang(lang),
                            &i18n::steam_loc_for_lang(lang, "#Button_Manage", "Manage"),
                            label_font.clone(), note_font.clone());
                        let row = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, card.height));
                        let btn = card.button(row);
                        let txt = card.text_bounds(row);
                        assert!(row.contains_rect(btn) && row.contains_rect(txt));
                        assert!(!btn.intersects(txt));
                        let g_mode = ui.painter().layout(
                            mode_label_for_lang(lang, ChatFilterSetting::Enabled),
                            label_font.clone(), Color32::WHITE, width);
                        let g_friends = ui.painter().layout(
                            friends_exception_value_for_lang(lang, true),
                            note_font.clone(), Color32::WHITE, width);
                        let g_scope = ui.painter().layout(
                            review_scope_note_for_lang(lang).to_owned(),
                            note_font.clone(), Color32::WHITE, width);
                        assert!(g_mode.size().x <= width + 1.0 && g_mode.size().y > 0.0);
                        assert!(g_friends.size().x <= width + 1.0 && g_friends.size().y > 0.0);
                        assert!(g_scope.size().x <= width + 1.0 && g_scope.size().y > 0.0);
                    }
                }
            }
        });
        textures.finish(&mut out);

        // Open synthetic review visit bound to current origin and context.
        let visit_seq = 77_u64;
        let mut rev = review(o, visit_seq);
        rev.attempt = Some(Attempt::confirmed_save(ChatPolicyEdit::Mode(ChatFilterSetting::Disabled),false));
        let scope_before = rev.visit.scope();
        bp.settings.chat_filter.current = Some(rev);
        let vid = visit_id(o.viewport);
        ctx.data_mut(|d| d.insert_temp(vid, visit_seq));

        let run_rows = |ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
                        bp: &mut BigPicture, app: &mut crate::app::SteamApp,
                        raw: egui::RawInput, run_cancel: bool| -> Vec<Row> {
            let mut captured = Vec::new();
            let mut full = ctx.run_ui(raw, |ui| {
                let mut actions = Vec::new();
                let mut f = Frame {
                    app: &mut *app, actions: &mut actions, t: ui::Theme::default(), s: 1.0,
                    view, pad: 16.0, now: 1.0, x: false, y: false, lt: false, rt: false,
                    lb: false, rb: false, start: false, stick_scroll: 0.0,
                };
                let rows = super::super::native_friends_chat_rows(bp, &mut f, ui.ctx(), AppFlags::default(), true);
                if run_cancel {
                    for row in rows {
                        if let Row::Button { key, act: Act::Effect(run), .. } = row {
                            if key == CANCEL {
                                run(bp, &mut f, ui.ctx());
                                return;
                            }
                        }
                    }
                    panic!("expected CANCEL row");
                } else {
                    captured = rows;
                }
            });
            textures.finish(&mut full);
            captured
        };

        let neutral_raw = || egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() };

        // Frame A (neutral): RefreshRequired shows separate desired_row, review-scope row, and CANCEL.
        let rows = run_rows(ctx, textures, bp, app, neutral_raw(), false);
        assert!(rows.iter().any(|r| matches!(r, Row::Info { label, value }
            if label.contains(t!("Not confirmed")) && *value == mode_label(ChatFilterSetting::Disabled))));
        assert!(rows.iter().any(|r| matches!(r, Row::Info { label, value }
            if label == review_scope_label_for_lang(i18n::language())
                && value == review_scope_note_for_lang(i18n::language()))));
        assert!(rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key == CANCEL)));

        // Frame B (armed press): Cancel clears RefreshRequired intent, keeps same visit, zero writes, reachable focus.
        let gen_before = bp.settings.chat_filter.generation;
        run_rows(ctx, textures, bp, app, neutral_raw(), true);
        let cur = bp.settings.chat_filter.current.as_ref().expect("same visit must stay open");
        assert_eq!(cur.visit.scope(), scope_before);
        assert!(cur.attempt.is_none() && cur.draft.is_none());
        assert!(bp.settings.chat_filter.generation > gen_before);
        assert_eq!(bp.focus.current, Some(row_id(READ)));
        assert!(rx.try_recv().is_err(), "cancel must emit zero writes");

        // Next frame after Cancel: no desired_row and no CANCEL; stale held key cannot arm until released.
        let mut held_raw = neutral_raw();
        held_raw.events.push(egui::Event::Key {
            key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
        });
        let rows = run_rows(ctx, textures, bp, app, held_raw, false);
        assert!(!rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key == CANCEL)));
        assert!(!rows.iter().any(|r| matches!(r, Row::Info { label, .. } if label.contains(t!("Not confirmed")))));

        // Frame C: Async refresh in flight (Refreshing) -> held key cannot cancel; release + neutral -> Cancel -> late readback never restages.
        bp.settings.chat_filter.current.as_mut().unwrap().attempt = Some(Attempt {
            phase: AttemptPhase::Refreshing,
            ..Attempt::confirmed_save(ChatPolicyEdit::ExcludeFriends(true),false)
        });
        let mut release_raw = neutral_raw();
        release_raw.events.push(egui::Event::Key {
            key: egui::Key::Enter, physical_key: None, pressed: false, repeat: false, modifiers: egui::Modifiers::NONE,
        });
        let rows = run_rows(ctx, textures, bp, app, release_raw, false);
        assert!(rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key == CANCEL)));
        // First neutral frame after release arms the turn; next frame's Cancel succeeds.
        let _ = run_rows(ctx, textures, bp, app, neutral_raw(), false);
        run_rows(ctx, textures, bp, app, neutral_raw(), true);
        assert!(bp.settings.chat_filter.current.as_ref().unwrap().attempt.is_none());
        assert_eq!(bp.settings.chat_filter.current.as_ref().unwrap().visit.scope(), scope_before);
        assert!(rx.try_recv().is_err(), "cancel during Refreshing must emit zero writes");
        // Subsequent frame after late readback: still no restaged draft or attempt.
        let rows = run_rows(ctx, textures, bp, app, neutral_raw(), false);
        assert!(bp.settings.chat_filter.current.as_ref().unwrap().draft.is_none());
        assert!(bp.settings.chat_filter.current.as_ref().unwrap().attempt.is_none());
        assert!(!rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key == CONFIRM || key == CANCEL)));

        // Frame D: Saving cannot be fake-cancelled (no CANCEL row while Pending,
        // and even an armed discard_intent is a no-op; once non-Pending without fresh
        // readback, rows() downgrades to RefreshRequired and exposes CANCEL).
        let saving=Attempt::confirmed_save(ChatPolicyEdit::Mode(ChatFilterSetting::EnabledAllowProfanity),true);
        assert_eq!(saving.outcome(ChatPolicyStatus::Pending, None), AttemptOutcome::Unchanged);
        bp.settings.chat_filter.current.as_mut().unwrap().attempt = Some(saving);
        let saving_turn = bp.settings.chat_filter.turn(o);
        let pending_rows = build_review_rows(ChatPolicyStatus::Pending, None, None, Some(saving), o, saving_turn);
        assert!(pending_rows.iter().any(|r| matches!(r, Row::Info { label, .. } if label.contains(t!("Saving…")))));
        assert!(!pending_rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key == CANCEL)));
        assert!(!pending_rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key == READ)));
        let mut arm_frame = ctx.run_ui(neutral_raw(), |ui| {
            assert_eq!(arm(bp, ui.ctx(), o), saving_turn);
        });
        textures.finish(&mut arm_frame);
        let mut full = ctx.run_ui(neutral_raw(), |ui| {
            assert_eq!(arm(bp, ui.ctx(), o), saving_turn);
            let mut actions = Vec::new();
            let f = Frame {
                app: &mut *app, actions: &mut actions, t: ui::Theme::default(), s: 1.0,
                view, pad: 16.0, now: 1.0, x: false, y: false, lt: false, rt: false,
                lb: false, rb: false, start: false, stick_scroll: 0.0,
            };
            discard_intent(bp, &f, ui.ctx(), saving_turn);
            assert!(!consume(ui.ctx(), saving_turn), "armed gesture was consumed before hitting Saving guard");
        });
        textures.finish(&mut full);
        assert!(bp.settings.chat_filter.current.as_ref().unwrap().attempt
            .is_some_and(|a| a.phase == AttemptPhase::Saving));
        assert!(rx.try_recv().is_err(), "Saving must not be fake-undone");
        let downgraded = run_rows(ctx, textures, bp, app, neutral_raw(), false);
        assert!(bp.settings.chat_filter.current.as_ref().unwrap().attempt
            .is_some_and(|a| a.phase == AttemptPhase::RefreshRequired));
        assert!(downgraded.iter().any(|r| matches!(r, Row::Info { label, .. } if label.contains(t!("Not confirmed")))));
        assert!(downgraded.iter().any(|r| matches!(r, Row::Button { key, .. } if key == CANCEL)));

        // Frame E: Account switch retires visit cleanly and returns parent Friends & Chat rows.
        app.state.steam_id = o.owner + 1;
        let rows = run_rows(ctx, textures, bp, app, neutral_raw(), false);
        assert!(bp.settings.chat_filter.current.is_none());
        assert_eq!(bp.focus.current, Some(row_id(MANAGE)));
        assert!(rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key == MANAGE)));
    }

    // This checks the actual projection's pre-callback evidence, not the
    // synthetic visit status or the outcome predicted by the fixture.
    fn assert_refreshing_cancel_projection(
        phase: Option<AttemptPhase>, cancel: usize, read: usize, confirm: usize,
    ) {
        assert_eq!(phase, Some(AttemptPhase::Refreshing), "Pending must not downgrade before Cancel");
        assert_eq!(cancel, 1, "Refreshing must expose exactly one real Cancel action");
        assert_eq!(read, 0, "Pending must not expose a second Read");
        assert_eq!(confirm, 0, "Pending must not offer Confirm");
    }

    #[test]
    fn w53_m39v_chat_filter_cancel_while_pending_refreshing_same_frame() {
        pending_refresh_cancel_fixture(IntentOrigin::SaveConfirmed,ChatPolicyEdit::ExcludeFriends(true));
    }

    #[test]
    fn w53_m42h_chat_filter_expired_unsubmitted_intent_cancel_and_late_refresh() {
        for edit in [ChatPolicyEdit::Mode(ChatFilterSetting::Disabled), ChatPolicyEdit::ExcludeFriends(true)] {
            pending_refresh_cancel_fixture(IntentOrigin::Unsubmitted,edit);
        }
    }

    fn pending_refresh_cancel_fixture(intent_origin: IntentOrigin, edit: ChatPolicyEdit) {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        // Same unpolled, pinned, same-thread fixture stages as the original
        // replay. No app update, real Client, request, or policy change.
        with_filter_fixture(|| crate::app::SteamApp::new(&cc, None), |app| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            app.client = client::Client::from_sender(tx);
            app.demo = false;
            app.exiting = false;
            with_filter_fixture(BigPicture::default, |bp| {
                replay_pending_refresh_cancel(&ctx, &mut textures, app, bp, &mut rx, intent_origin, edit);
            });
        });
    }

    #[inline(never)]
    fn replay_pending_refresh_cancel(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        app: &mut crate::app::SteamApp, bp: &mut BigPicture,
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<client::Command>,
        intent_origin: IntentOrigin,
        edit: ChatPolicyEdit,
    ) {
        bp.active = true;
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.open(Page::Settings, 1.0);
        bp.settings.section = FRIENDS_CHAT;
        let mut o = origin();
        o.page = bp.page_focus_epoch;
        o.since = bp.page_since.to_bits();
        o.account_generation = crate::bigpicture::settings::security::personal_action_generation();
        with_filter_fixture(client::State::default, |fresh| {
            fill_synthetic_state(fresh, o);
            std::mem::swap(&mut app.state, fresh);
        });

        let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 480.0));
        let raw = |now, edge: Option<bool>| {
            let mut input = egui::RawInput {
                screen_rect: Some(view), focused: true, time: Some(now), ..Default::default()
            };
            if let Some(pressed) = edge {
                input.events.push(egui::Event::Key {
                    key: egui::Key::Enter, physical_key: None, pressed, repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            input
        };

        // Hold Enter before this visit exists. A carried key or its release
        // must not authorize Cancel for the newly projected intent.
        let mut old_held = false;
        let mut output = ctx.run_ui(raw(1.0, Some(true)), |ui| {
            old_held = ui.ctx().input(|i| i.key_down(egui::Key::Enter));
        });
        textures.finish(&mut output);
        assert!(old_held);

        let visit_seq = 78_u64;
        let mut rev = review(o, visit_seq);
        let local_intent = match intent_origin {
            IntentOrigin::Unsubmitted => Attempt::expired_draft(edit),
            IntentOrigin::SaveConfirmed => Attempt::confirmed_save(edit,false),
        };
        rev.attempt = Some(Attempt { phase: AttemptPhase::Refreshing, ..local_intent });
        let scope = rev.visit.scope();
        bp.settings.chat_filter.current = Some(rev);
        ctx.data_mut(|d| d.insert_temp(visit_id(o.viewport), visit_seq));
        let generation = bp.settings.chat_filter.generation;

        // Explicit synthetic observation at the production projection seam.
        // There is NO pending ticket in this visit, and NO real readback. The
        // real Cancel callback still uses the actual current turn/State gates.
        // Deliberately attempt the row callback on old held/release too;
        // never substitute a fake callback or claim a renderer activation.
        let draw = |ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
                    app: &mut crate::app::SteamApp, bp: &mut BigPicture,
                    now, edge, observed, activate| {
            let mut before = None;
            let mut after = None;
            let mut counts = (0, 0, 0);
            let mut invoked = 0;
            let mut pending_status = false;
            let mut intended = false;
            let mut wrong_intent_label = false;
            let mut current_scope = false;
            let mut retained = false;
            let mut key_state = (false, false, false);
            let mut actions_empty = false;
            let mut full = ctx.run_ui(raw(now, edge), |ui| {
                let context = ui.ctx();
                let mut actions = Vec::new();
                let mut f = Frame {
                    app: &mut *app, actions: &mut actions, t: ui::Theme::default(), s: 1.0,
                    view, pad: 16.0, now, x: false, y: false, lt: false, rt: false,
                    lb: false, rb: false, start: false, stick_scroll: 0.0,
                };
                current_scope = frame_scope(bp, &f, context) == Some(o);
                retained = context.current_pass_index() == 0 && !context.will_discard();
                key_state = context.input(|i| (
                    i.key_down(egui::Key::Enter), i.key_pressed(egui::Key::Enter),
                    i.key_released(egui::Key::Enter),
                ));
                if current_scope {
                    let deliberate = read_return_navigation(bp, context);
                    if let Some(rows) = project_review_rows(bp, context, o, observed, None, now, deliberate) {
                        before = bp.settings.chat_filter.current.as_ref()
                            .and_then(|r| r.attempt.map(|a| a.phase));
                        for row in &rows {
                            if let Row::Button { key, .. } = row {
                                counts.0 += usize::from(*key == CANCEL);
                                counts.1 += usize::from(*key == READ);
                                counts.2 += usize::from(*key == CONFIRM);
                            }
                            if let Row::Info { label, value } = row {
                                pending_status |= label == t!("Status") && *value == status_text(ChatPolicyStatus::Pending);
                                let (expected,wrong) = match intent_origin {
                                    IntentOrigin::Unsubmitted => (t!("Unsaved changes"),t!("Not confirmed")),
                                    IntentOrigin::SaveConfirmed => (t!("Not confirmed"),t!("Unsaved changes")),
                                };
                                let desired = match edit {
                                    ChatPolicyEdit::Mode(value) => mode_label(value),
                                    ChatPolicyEdit::ExcludeFriends(value) => friends_exception_value_for_lang(i18n::language(),value),
                                };
                                if *value == desired {
                                    intended |= label.contains(expected);
                                    wrong_intent_label |= label.contains(wrong);
                                }
                            }
                        }
                        if activate {
                            for row in rows {
                                if let Row::Button { key, act: Act::Effect(run), .. } = row {
                                    if key == CANCEL {
                                        invoked += 1;
                                        run(bp, &mut f, context);
                                        break;
                                    }
                                }
                            }
                        }
                        after = bp.settings.chat_filter.current.as_ref()
                            .and_then(|r| r.attempt.map(|a| a.phase));
                    }
                }
                actions_empty = f.actions.is_empty();
            });
            // Complete every real egui frame before checking any witness.
            textures.finish(&mut full);
            assert!(current_scope && retained, "the projection must belong to the actual retained visit");
            assert!(actions_empty, "Cancel never emits an app action");
            assert!(!wrong_intent_label, "refresh must retain the local intent's actual origin");
            (before, after, counts, invoked, pending_status, intended, key_state)
        };

        for (now, edge, activate, keys) in [
            (2.0, None, true, (true, false, false)),       // carried held
            (3.0, Some(false), true, (false, false, true)), // carried release
            (4.0, None, false, (false, false, false)),     // neutral only
        ] {
            let (before, after, (cancel, read, confirm), invoked, pending, intended, actual_keys) =
                draw(ctx, textures, app, bp, now, edge, ChatPolicyStatus::Pending, activate);
            assert_refreshing_cancel_projection(before, cancel, read, confirm);
            assert_eq!(actual_keys, keys);
            assert!(pending && intended);
            assert_eq!(invoked, usize::from(activate));
            assert_eq!(after, Some(AttemptPhase::Refreshing));
            assert_eq!(bp.settings.chat_filter.current.as_ref().unwrap().attempt.unwrap().origin, intent_origin);
            assert_eq!(bp.settings.chat_filter.generation, generation);
            assert_eq!(bp.settings.chat_filter.current.as_ref().unwrap().visit.scope(), scope);
            assert!(bp.settings.chat_filter.current.as_ref().unwrap().draft.is_none());
            assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
        }

        let (before, after, (cancel, read, confirm), invoked, pending, intended, keys) =
            draw(ctx, textures, app, bp, 5.0, Some(true), ChatPolicyStatus::Pending, true);
        assert_refreshing_cancel_projection(before, cancel, read, confirm);
        assert_eq!(keys, (true, true, false));
        assert!(pending && intended);
        assert_eq!(invoked, 1);
        assert_eq!(after, None, "fresh Cancel must clear the in-flight local intent");
        let cur = bp.settings.chat_filter.current.as_ref().expect("same visit remains open");
        assert_eq!(cur.visit.scope(), scope);
        assert!(cur.attempt.is_none() && cur.draft.is_none());
        assert!(bp.settings.chat_filter.generation > generation);
        assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));

        // Another synthetic Pending projection and a synthetic Reported
        // observation with no review proof; NOT an actual delayed reply.
        // Neither may recreate a canceled edit or offer Confirm.
        let reported = ChatPolicyStatus::Reported(ChatPolicyValues {
            text_filter_setting: ChatPolicyField::Value(ChatFilterSetting::Enabled),
            ignore_friends: ChatPolicyField::Value(false),
        });
        for (now, edge, observed) in [
            (6.0, Some(false), ChatPolicyStatus::Pending),
            (7.0, None, reported),
        ] {
            let (before, after, (cancel, _, confirm), invoked, _, intended, _) =
                draw(ctx, textures, app, bp, now, edge, observed, false);
            assert_eq!((before, after, cancel, confirm, invoked), (None, None, 0, 0, 0));
            assert!(!intended);
            let cur = bp.settings.chat_filter.current.as_ref().unwrap();
            assert_eq!(cur.visit.scope(), scope);
            assert!(cur.attempt.is_none() && cur.draft.is_none());
            assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
        }

        // Replace this exact synthetic account/visit before projecting the
        // old response; exercise the real rows() prepare path rather than
        // supplying the old observation to a new visit's private seam.
        bp.settings.chat_filter.current.as_mut().unwrap().attempt =
            Some(Attempt { phase: AttemptPhase::Refreshing, ..local_intent });
        let old_turn = bp.settings.chat_filter.turn(o);
        let mut old_cancel = None;
        for row in build_review_rows(ChatPolicyStatus::Pending,None,None,
            bp.settings.chat_filter.current.as_ref().unwrap().attempt,o,old_turn)
        {
            if let Row::Button { key, act: Act::Effect(run), .. } = row {
                if key == CANCEL { old_cancel = Some(run); }
            }
        }
        app.state.steam_id = o.owner + 1;
        let mut retired = false;
        let mut old_invoked = false;
        let mut full = ctx.run_ui(raw(8.0,None), |ui| {
            let mut actions = Vec::new();
            let mut f = Frame {
                app: &mut *app, actions: &mut actions, t: ui::Theme::default(), s: 1.0,
                view, pad: 16.0, now: 8.0, x: false, y: false, lt: false, rt: false,
                lb: false, rb: false, start: false, stick_scroll: 0.0,
            };
            retired = rows(bp,&mut f,ui.ctx()).is_none() && bp.settings.chat_filter.current.is_none();
            if let Some(run) = old_cancel.take() {
                old_invoked = true;
                run(bp,&mut f,ui.ctx());
            }
        });
        textures.finish(&mut full);
        assert!(retired && old_invoked, "current root retires the old visit before a stale callback");
        assert!(bp.settings.chat_filter.current.is_none());
        assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
    }


    #[test]
    fn m54d_back_reentry_isolates_the_old_retry_and_cancel_from_new_intent() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        with_filter_fixture(|| crate::app::SteamApp::new(&cc, None), |app| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            app.client = client::Client::from_sender(tx);
            app.demo = false;
            app.exiting = false;
            with_filter_fixture(BigPicture::default, |bp| {
                bp.active = true;
                bp.skin.set_skin(ActiveSkin::SteamGameMode);
                bp.open(Page::Settings, 1.0);
                bp.settings.section = FRIENDS_CHAT;
                let mut o = origin();
                o.page = bp.page_focus_epoch;
                o.since = bp.page_since.to_bits();
                o.account_generation = crate::bigpicture::settings::security::personal_action_generation();
                with_filter_fixture(client::State::default, |fresh| {
                    fill_synthetic_state(fresh, o);
                    std::mem::swap(&mut app.state, fresh);
                });
                let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 480.0));
                let mut now = 1.0;
                let mut render = |bp: &mut BigPicture, app: &mut crate::app::SteamApp,
                                  events: Vec<egui::Event>,
                                  draw: &mut dyn FnMut(&mut BigPicture, &mut Frame, &egui::Context)| {
                    let mut output = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(view), focused: true, time: Some(now), events,
                        ..Default::default()
                    }, |ui| {
                        let mut actions = Vec::new();
                        let mut f = Frame {
                            app, actions: &mut actions, t: ui::Theme::default(), s: 1.0,
                            view, pad: 16.0, now, x: false, y: false, lt: false, rt: false,
                            lb: false, rb: false, start: false, stick_scroll: 0.0,
                        };
                        draw(bp, &mut f, ui.ctx());
                        assert!(f.actions.is_empty());
                    });
                    textures.finish(&mut output);
                    now += 1.0;
                };
                let enter = |pressed| egui::Event::Key {
                    key: egui::Key::Enter, physical_key: None, pressed, repeat: false,
                    modifiers: egui::Modifiers::NONE,
                };
                let tap = |pressed| {
                    let pos = pos2(32.0, 100.0);
                    let phase = if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End };
                    vec![egui::Event::Touch {
                        device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                        phase, pos, force: None,
                    }, egui::Event::PointerButton {
                        pos, button: egui::PointerButton::Primary, pressed,
                        modifiers: egui::Modifiers::NONE,
                    }]
                };
                let find = |rows: Vec<Row>, target| rows.into_iter().find_map(|row| match row {
                    Row::Button { key, act: Act::Effect(run), .. } if key == target => Some(run),
                    _ => None,
                }).expect("expected action on this projected frame");

                let old_intent = ChatPolicyEdit::ExcludeFriends(true);
                let new_intent = ChatPolicyEdit::ExcludeFriends(false);
                // Model a previous explicitly confirmed edit whose admission failed.
                // The real custom-sender client must refuse both old and new reads
                // without dispatching anything to an actor or service.
                let old_visit = next_visit().expect("synthetic old visit");
                let mut first = review(o, old_visit);
                first.attempt = Some(Attempt::confirmed_save(old_intent, false));
                bp.settings.chat_filter.current = Some(first);
                ctx.data_mut(|d| d.insert_temp(visit_id(o.viewport), old_visit));
                let mut old_cancel = None;
                render(bp, app, vec![], &mut |bp, f, ctx| {
                    old_cancel = Some(find(rows(bp, f, ctx).unwrap(), CANCEL));
                });
                render(bp, app, tap(true), &mut |bp, f, ctx| {
                    let _ = rows(bp, f, ctx).unwrap();
                });
                render(bp, app, tap(false), &mut |bp, f, ctx| {
                    let retry = find(rows(bp, f, ctx).unwrap(), READ);
                    retry(bp, f, ctx);
                });
                assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
                let mut old_retry = None;
                render(bp, app, vec![], &mut |bp, f, ctx| {
                    let projected = rows(bp, f, ctx).unwrap();
                    assert!(projected.iter().any(|r| matches!(r, Row::Info { label, value }
                        if label == t!("Status") && *value == status_text(ChatPolicyStatus::Restricted))));
                    old_retry = Some(find(projected, READ));
                });
                // The first native Back dismisses the unconfirmed edit. It must
                // not exit the visit or restore the parent's scroll prematurely.
                render(bp, app, vec![], &mut |bp, f, ctx| {
                    let scroll = bp.scroller("rows");
                    (scroll.pos, scroll.target) = (71.0, 82.0);
                    assert!(back(bp));
                    let visit = bp.settings.chat_filter.current.as_ref()
                        .expect("first Back must keep the original visit");
                    assert_eq!(visit.visit.scope().visit, old_visit);
                    assert!(visit.attempt.is_none() && visit.draft.is_none());
                    assert_eq!(bp.focus.current, Some(row_id(BACK)));
                    assert_eq!(bp.preferred, Some(row_id(BACK)));
                    let scroll = bp.scroller("rows");
                    assert_eq!((scroll.pos, scroll.target), (71.0, 82.0));
                    let projected = rows(bp, f, ctx).expect("same-frame retained visit");
                    assert!(!projected.iter().any(|row| matches!(row,
                        Row::Button { key, .. } if *key == CANCEL || *key == CONFIRM)));
                });
                // A separate Back now returns to the parent in this frame.
                render(bp, app, vec![], &mut |bp, f, ctx| {
                    assert!(back(bp));
                    assert!(bp.settings.chat_filter.current.is_none());
                    assert!(rows(bp, f, ctx).is_none());
                    assert_eq!(bp.focus.current, Some(row_id(MANAGE)));
                    assert_eq!(bp.preferred, Some(row_id(MANAGE)));
                    let scroll = bp.scroller("rows");
                    assert_eq!((scroll.pos, scroll.target), (23.0, 24.0));
                });
                assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
                render(bp, app, vec![], &mut |bp, f, ctx| {
                    let _ = manage_row(bp, f, ctx);
                });
                render(bp, app, vec![enter(true)], &mut |bp, f, ctx| {
                    let manage = find(vec![manage_row(bp, f, ctx)], MANAGE);
                    manage(bp, f, ctx);
                });
                assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
                render(bp, app, vec![enter(false)], &mut |bp, f, ctx| {
                    let projected = rows(bp, f, ctx).unwrap();
                    assert!(projected.iter().any(|r| matches!(r, Row::Info { label, value }
                        if label == t!("Status") && *value == status_text(ChatPolicyStatus::Restricted))));
                    let visit = bp.settings.chat_filter.current.as_ref().unwrap();
                    assert_ne!(visit.visit.scope().visit, old_visit);
                    assert!(visit.attempt.is_none());
                });

                // Seed the opposite local intent at the actual projection seam.
                // A previous visit's already-rendered callbacks cannot clear it
                // or consume the new visit's only armed edge.
                bp.settings.chat_filter.current.as_mut().unwrap().attempt =
                    Some(Attempt::confirmed_save(new_intent, false));
                render(bp, app, vec![], &mut |bp, f, ctx| {
                    let projected = rows(bp, f, ctx).unwrap();
                    assert!(projected.iter().any(|r| matches!(r, Row::Info { label, value }
                        if label == t!("Status") && *value == status_text(ChatPolicyStatus::Restricted))));
                    assert!(projected.iter().any(|r| matches!(r, Row::Info { label, value }
                        if label.starts_with(t!("Not confirmed")) &&
                            *value == friends_exception_value_for_lang(i18n::language(), false))));
                });
                render(bp, app, vec![enter(true)], &mut |bp, f, ctx| {
                    let current = find(rows(bp, f, ctx).unwrap(), CANCEL);
                    old_retry.take().unwrap()(bp, f, ctx);
                    old_cancel.take().unwrap()(bp, f, ctx);
                    assert_eq!(bp.settings.chat_filter.current.as_ref().unwrap().attempt.unwrap().edit,
                        new_intent, "old callback must not discard the latest opposite intent");
                    current(bp, f, ctx);
                    assert!(bp.settings.chat_filter.current.as_ref().unwrap().attempt.is_none());
                });
                assert_eq!(bp.focus.current, Some(row_id(READ)));
                assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));

                app.state.steam_id = o.owner + 1;
                render(bp, app, vec![enter(false)], &mut |bp, f, ctx| {
                    assert!(rows(bp, f, ctx).is_none());
                    assert!(bp.settings.chat_filter.current.is_none());
                    assert_eq!(bp.focus.current, Some(row_id(MANAGE)));
                });
                assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
            });
        });
    }

}
