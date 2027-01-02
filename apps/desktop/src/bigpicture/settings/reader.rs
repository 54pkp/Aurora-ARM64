//! Reader preference controls and public, same-pass focus label data.
//! This panel never speaks directly or consumes private/raw UI strings.
use super::*;
use std::sync::{Arc, Mutex};
use crate::bigpicture::steam_skin::SpPalette;
use crate::bigpicture::system::accessibility::{AccessibilityConfig, ReaderLanguage, ReaderSettings, reader};

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum Slider { Volume, Rate, Pitch }
impl Slider {
    const ALL:[Self;3]=[Self::Volume,Self::Rate,Self::Pitch];
    fn key(self)->&'static str { match self {
        Self::Volume=>"disp-reader-volume",Self::Rate=>"disp-reader-rate",Self::Pitch=>"disp-reader-pitch"
    }}
    fn label(self)->String {
        let (token,fallback)=match self {
            Self::Volume=>("#Settings_ScreenReader_Volume","Reader Volume"),
            Self::Rate=>("#Settings_ScreenReader_Rate","Reader Rate"),
            Self::Pitch=>("#Settings_ScreenReader_Pitch","Reader Pitch"),
        };
        i18n::steam_loc_or(token,fallback)
    }
    fn get(self,p:ReaderSettings)->u8 {
        (match self{Self::Volume=>p.volume,Self::Rate=>p.rate,Self::Pitch=>p.pitch}).min(100)
    }
    fn next(self,mut p:ReaderSettings,change:ChoiceChange)->Option<ReaderSettings>{
        if !p.enabled{return None;}
        let next=match change {
            ChoiceChange::Step(delta)=>i32::from(self.get(p)).saturating_add(delta).clamp(0,100) as u8,
            ChoiceChange::Pick(index) if index<=100=>index as u8,
            ChoiceChange::Pick(_)=>return None,
        };
        match self{Self::Volume=>p.volume=next,Self::Rate=>p.rate=next,Self::Pitch=>p.pitch=next}
        Some(p)
    }
}
fn enable_label()->String{i18n::steam_loc_or("#Settings_ScreenReader_Enabled","Enable Screen Reader")}
fn heading()->String{i18n::steam_loc_or("#Settings_ScreenReader_Section","Screen Reader")}
fn on_off(value:bool)->&'static str{if value{t!("On")}else{t!("Off")}}

const LANGUAGE_ROW: &str = "disp-reader-language";

fn language_label()->String {
    i18n::steam_loc_or("#Settings_ScreenReader_Locale",t!("Reader Language"))
}

// Auto names the actual current interface language. Manual entries are the
// five fixed language autonyms, never arbitrary persisted/provider strings.
fn language_caption(language:ReaderLanguage, interface:i18n::Lang)->String {
    language.settings_caption_for_reader(interface)
}

impl ReaderLanguage {
    pub(in crate::bigpicture) fn settings_caption_for_reader(self, interface: i18n::Lang) -> String {
        let name = self.resolve(interface).native_name();
        if self == Self::Auto {
            format!("{} ({name})", t!("Automatic"))
        } else {
            name.into()
        }
    }
}

pub(in crate::bigpicture::settings) fn language_picker_reader_known(bp: &BigPicture, ctx: &egui::Context) -> bool {
    Scope::capture(bp, ctx).is_some_and(|scope|
        read_known(ctx, scope) && !reader_settings_speech_cutover(ctx, Some(scope)))
        && bp.settings.accessibility_cfg.reader_settings().enabled && reader::accepts_public_focus()
}

fn choose_language(mut current:ReaderSettings,change:ChoiceChange)->Option<ReaderSettings>{
    // This is a standard dropdown; movement, dismissal and an invalid
    // index cannot change the preference before a distinct selection.
    let ChoiceChange::Pick(index)=change else{return None;};
    current.language=*ReaderLanguage::ALL.get(index)?;
    Some(current)
}

fn revoke_reader_frame(ctx: &egui::Context, cancel: impl FnOnce()) {
    if ctx.viewport_id() != egui::ViewportId::ROOT {
        return;
    }
    // A preference/readback boundary owns the whole paint frame. A discarded
    // pass must not replace the revoked ticket using pre-edit labels, even
    // when the new settings happen to resolve to the same language.
    let _ = crate::bigpicture::focus::reader::revoke_frame(ctx);
    cancel();
}

fn revoke_reader(ctx: &egui::Context) {
    revoke_reader_frame(ctx, reader::cancel);
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct Scope {viewport:egui::ViewportId,visit:u64,since:u64,in_game:bool,wake:u64,owner:Option<PreferenceOwner>}
impl Scope {
    fn capture(bp:&BigPicture,ctx:&egui::Context)->Option<Self>{
        (ctx.viewport_id()==egui::ViewportId::ROOT
            &&bp.active&&bp.is_steam_skin()&&bp.page()==Page::Settings
            &&bp.settings.section==ACCESSIBILITY&&listed_dropdown_root(bp)
            &&!bp.is_lock_screen_active()&&!bp.launch_modal_owns_input()
            &&!bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings))
            .then_some(Self{viewport:ctx.viewport_id(),visit:bp.page_focus_epoch,
                since:bp.page_since.to_bits(),in_game:bp.in_game(),wake:reader::live_wake_epoch(),owner:current_owner(ctx)})
    }
    fn current(self,bp:&BigPicture,f:&Frame,ctx:&egui::Context)->bool{
        Self::capture(bp,ctx)==Some(self)&&PreferenceOwner::capture(f).is_some_and(|owner| Some(owner)==current_owner(ctx))
            &&!ctx.will_discard()
            &&ctx.current_pass_index()==0&&!settings_dropdown_open(bp)
            &&!f.app.exiting&&!f.app.demo&&!f.app.overlay.is_visible()&&f.app.launch_popup.is_none()
            &&crate::bigpicture::handoff::focused(ctx)
    }
}
// Actual session identity, not a stored account name. Never sent to the
// persistence provider; used only to reject a stale UI completion.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct PreferenceOwner { owner:model::SteamId, launch:u64, login:u64 }
impl PreferenceOwner {
    fn capture(f:&Frame)->Option<Self>{
        let owner=crate::offline_ui::session_owner(&f.app.state)?;
        let launch=f.app.state.launch_epoch;
        let login=f.app.qam_identity_epochs().0;
        (launch!=0&&login!=0&&!f.app.demo&&!f.app.exiting&&!f.app.overlay.is_visible()
            &&f.app.launch_popup.is_none()).then_some(Self{owner,launch,login})
    }
}
fn owner_id(ctx:&egui::Context)->Id{Id::new(("m29x-reader-preference-owner",ctx.viewport_id()))}
fn current_owner(ctx:&egui::Context)->Option<PreferenceOwner>{
    let id=owner_id(ctx);
    ctx.data(|d|d.get_temp::<PreferenceOwner>(id))
}
fn set_owner(ctx:&egui::Context,owner:Option<PreferenceOwner>){
    let id=owner_id(ctx);
    ctx.data_mut(|d|{if let Some(owner)=owner{d.insert_temp(id,owner);}else{d.remove::<PreferenceOwner>(id);}});
}

#[derive(Clone,Copy)]
struct ReadStatus{scope:Scope,owner:Option<PreferenceOwner>,known:bool,confirmed:Option<ReaderSettings>,failed_write:bool,frame:u64,receipt_frame:u64,revision:u64}
fn status_id(ctx:&egui::Context)->Id{Id::new(("w50-reader-panel-status",ctx.viewport_id()))}
fn set_status(ctx:&egui::Context,scope:Scope,known:bool){
    set_status_result(ctx,scope,known,false,None);
}
fn set_status_result(ctx:&egui::Context,scope:Scope,known:bool,failed_write:bool,confirmed:Option<ReaderSettings>){
    let id=status_id(ctx);
    let frame=ctx.cumulative_frame_nr();
    let owner=current_owner(ctx);
    ctx.data_mut(|d|{
        let revision=d.get_temp::<ReadStatus>(id).map_or(1,|old|old.revision.wrapping_add(1));
        d.insert_temp(id,ReadStatus{scope,owner,known,confirmed,failed_write,frame,receipt_frame:frame,revision});
    });
    crate::bigpicture::focus::reader::set_preference_read_known(ctx,known);
}
fn known_readback(ctx:&egui::Context,scope:Scope)->Option<ReadStatus>{
    let id=status_id(ctx);
    let frame=ctx.cumulative_frame_nr();
    let owner=current_owner(ctx);
    ctx.data(|d|d.get_temp::<ReadStatus>(id)).filter(|v|v.scope==scope&&v.owner==owner&&v.known
        &&frame.checked_sub(v.frame).is_some_and(|gap|gap<=1))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReaderSaveFeedback { ConfirmedFailure }

impl ReaderSaveFeedback {
    fn reason(self, lang: i18n::Lang) -> &'static str {
        match self {
            Self::ConfirmedFailure => i18n::tr_for_language(lang, "Could not save accessibility settings."),
        }
    }
}

fn confirmed_save_feedback(ctx: &egui::Context, scope: Scope, prefs: ReaderSettings) -> Option<ReaderSaveFeedback> {
    let receipt = known_readback(ctx, scope)?;
    let frame = ctx.cumulative_frame_nr();
    // Only the fresh, authenticated readback of a write failure is eligible.
    // Its own frame is intentionally revoked. A contiguous paint may retain
    // the visual note, but must never renew the one-pass speech witness.
    (scope.owner.is_some() && scope.owner == current_owner(ctx)
        && receipt.confirmed == Some(prefs) && prefs.enabled && receipt.failed_write
        && receipt.frame == frame && receipt.receipt_frame.checked_add(1) == Some(frame) && flight(ctx).is_none())
        .then_some(ReaderSaveFeedback::ConfirmedFailure)
}

fn read_known(ctx:&egui::Context,scope:Scope)->bool{
    known_readback(ctx,scope).is_some()
}

// An unfinished transaction is not a negative readback. Keep only a
// previously confirmed value for this exact owner, root and wake. Across
// a visit this can paint the old value, but cannot renew an input ticket.
fn pending_readback(ctx:&egui::Context,scope:Scope,live:ReaderSettings)->Option<ReadStatus>{
    let id=status_id(ctx);
    let owner=current_owner(ctx)?;
    ctx.data(|d|d.get_temp::<ReadStatus>(id)).filter(|v|v.known&&v.confirmed==Some(live)
        &&v.owner==Some(owner)&&scope.owner==Some(owner)
        &&v.scope.viewport==scope.viewport&&v.scope.wake==scope.wake)
}

/// Bind a held rail to the exact confirmed preferences, not the current
/// fraction alone. Another preference or a new receipt can keep its geometry.
pub(in crate::bigpicture::settings) fn rail_readback_scope(bp:&BigPicture,ctx:&egui::Context)->Option<Id>{
    let scope=Scope::capture(bp,ctx)?;
    let receipt=known_readback(ctx,scope)?;
    let prefs=bp.settings.accessibility_cfg.reader_settings();
    (prefs.enabled&&!settings_dropdown_open(bp)&&bp.settings.input_test.is_none()).then(||
        Id::unique(("reader-rail-readback",receipt.revision,prefs.volume,prefs.rate,prefs.pitch,prefs.language.wire())))
}

#[cfg(test)]
pub(in crate::bigpicture::settings) fn seed_test_rail_readback(bp:&BigPicture,ctx:&egui::Context,revision:u64){
    let scope=Scope::capture(bp,ctx).expect("synthetic retained Reader scope");
    let id=status_id(ctx);
    let frame=ctx.cumulative_frame_nr();
    let owner=current_owner(ctx);
    ctx.data_mut(|d|d.insert_temp(id,ReadStatus{scope,owner,known:true,confirmed:None,failed_write:false,frame,receipt_frame:frame,revision}));
}

struct PreferenceOutcome { confirmed:Option<AccessibilityConfig>, failed_write:bool }
#[derive(Clone)]
struct PreferenceFlight {
    scope:Scope,
    owner:PreferenceOwner,
    before:AccessibilityConfig,
    scalar:Option<Slider>,
    speech_cutover:bool,
    last_frame:u64,
    retired:bool,
    result:Arc<Mutex<Option<PreferenceOutcome>>>,
}
enum PreferencePoll { Pending, Stale, Current(PreferenceOutcome) }
impl PreferenceFlight {
    fn spawn(scope:Scope,owner:PreferenceOwner,before:AccessibilityConfig,frame:u64,
        ctx:&egui::Context, work:impl FnOnce()->PreferenceOutcome+Send+'static)->std::io::Result<Self>{
        let result=Arc::new(Mutex::new(None));
        let publish=Arc::clone(&result);
        let repaint=ctx.clone();
        std::thread::Builder::new().name("aurora-reader-preferences".into()).spawn(move||{
            // The result mutex is not held across any provider I/O.
            let outcome=work();
            *publish.lock().unwrap_or_else(|e|e.into_inner())=Some(outcome);
            repaint.request_repaint();
        })?;
        Ok(Self{scope,owner,before,scalar:None,speech_cutover:false,last_frame:frame,retired:false,result})
    }
    fn needs_speech_frame(&self, confirmed:ReaderSettings, failed_write:bool)->bool {
        confirmed.enabled && (failed_write || self.scalar.is_some_and(|which|
            which.get(confirmed) != which.get(self.before.reader_settings())))
    }

    fn poll(&mut self,scope:Scope,owner:Option<PreferenceOwner>,frame:u64,
        live:&AccessibilityConfig)->PreferencePoll{
        self.retired|=self.scope!=scope||Some(self.owner)!=owner
            ||frame.checked_sub(self.last_frame).is_none_or(|gap|gap>1);
        self.last_frame=frame;
        let result=self.result.lock().unwrap_or_else(|e|e.into_inner()).take();
        match result{
            None=>PreferencePoll::Pending,
            Some(_) if self.retired||*live!=self.before=>PreferencePoll::Stale,
            Some(outcome)=>PreferencePoll::Current(outcome),
        }
    }
}
fn flight_id(ctx:&egui::Context)->Id{Id::new(("m29x-reader-preference-flight",ctx.viewport_id()))}
fn flight(ctx:&egui::Context)->Option<PreferenceFlight>{
    let id=flight_id(ctx);
    ctx.data(|d|d.get_temp::<PreferenceFlight>(id))
}
fn store_flight(ctx:&egui::Context,value:Option<PreferenceFlight>){
    let id=flight_id(ctx);
    ctx.data_mut(|d|{if let Some(value)=value{d.insert_temp(id,value);}else{d.remove::<PreferenceFlight>(id);}});
}
fn start_flight(bp:&BigPicture,ctx:&egui::Context,scope:Scope,owner:PreferenceOwner,
    scalar:Option<Slider>,speech_cutover:bool,work:impl FnOnce()->PreferenceOutcome+Send+'static){
    if flight(ctx).is_some(){return;}
    // Retire the speech ticket, not the last confirmed configuration.
    // The in-flight gate below still serializes every provider write.
    revoke_reader(ctx);
    let before=bp.settings.accessibility_cfg.clone();
    let frame=ctx.cumulative_frame_nr();
    if let Ok(mut pending)=PreferenceFlight::spawn(scope,owner,before.clone(),frame,ctx,work){
        pending.scalar=scalar;
        pending.speech_cutover=speech_cutover;
        retain_pending_status(ctx,scope,before.reader_settings(),frame);
        store_flight(ctx,Some(pending));
    }else{
        set_status(ctx,scope,false);
    }
    ctx.request_repaint();
}
fn refresh(bp:&BigPicture,ctx:&egui::Context,scope:Scope){
    let Some(owner)=current_owner(ctx) else{return;};
    let allow_first_use=bp.settings.accessibility_cfg==AccessibilityConfig::default();
    let worker_ctx=ctx.clone();
    start_flight(bp,ctx,scope,owner,None,false,move||PreferenceOutcome{
        confirmed:display_ergonomics::read_live_scale_preferences(&worker_ctx,allow_first_use).ok(),failed_write:false,
    });
}
// A contiguous paint keeps the same receipt (and failed-write diagnostic).
// A newly completed provider read below must instead advance the revision,
// even when its preferences and painted rail position are unchanged.
fn retain_contiguous_status(ctx:&egui::Context,scope:Scope,owner:Option<PreferenceOwner>,frame:u64)->bool{
    let id=status_id(ctx);
    let prior=ctx.data(|d|d.get_temp::<ReadStatus>(id));
    let Some(previous)=prior.filter(|v|v.scope==scope&&v.owner==owner
        &&frame.checked_sub(v.frame).is_some_and(|gap|gap<=1)) else{return false;};
    ctx.data_mut(|d|d.insert_temp(id,ReadStatus{frame,..previous}));
    crate::bigpicture::focus::reader::set_preference_read_known(ctx,previous.known);
    true
}

fn retain_pending_status(ctx:&egui::Context,scope:Scope,live:ReaderSettings,frame:u64){
    if pending_readback(ctx,scope,live).is_some(){
        // Only an actual contiguous registration can keep a page-local
        // receipt. The global confirmed bit does not belong to this visit.
        let _=retain_contiguous_status(ctx,scope,scope.owner,frame);
    }else{
        set_status(ctx,scope,false);
    }
}

pub(super) fn prepare(bp:&mut BigPicture,frame:Option<&Frame>,ctx:&egui::Context){
    let Some(scope)=Scope::capture(bp,ctx) else {return;};
    let owner=frame.and_then(PreferenceOwner::capture)
        .filter(|_|crate::bigpicture::handoff::focused(ctx));
    set_owner(ctx,owner);
    let scope=Scope{owner,..scope};
    if ctx.current_pass_index()!=0 {return;}
    let frame=ctx.cumulative_frame_nr();
    if let Some(mut pending)=flight(ctx){
        match pending.poll(scope,owner,frame,&bp.settings.accessibility_cfg){
            PreferencePoll::Pending=>{
                store_flight(ctx,Some(pending));
                retain_pending_status(ctx,scope,bp.settings.accessibility_cfg.reader_settings(),frame);
                // No spin; the worker requests repaint when it publishes.
                return;
            }
            PreferencePoll::Stale=>{
                store_flight(ctx,None);
                // Never consume a different login/visit or a stale
                // appearance generation. Only a new read may re-admit.
                if owner.is_some(){refresh(bp,ctx,scope);}
                else{set_status(ctx,scope,false);}
                return;
            }
            PreferencePoll::Current(outcome)=>{
                store_flight(ctx,None);
                revoke_reader(ctx);
                if let Some(confirmed)=outcome.confirmed{
                    let prefs=confirmed.reader_settings();
                    bp.settings.publish_view_scale_config(confirmed);
                    set_status_result(ctx,scope,true,outcome.failed_write,Some(prefs));
                    // No speech can use the revoked receipt frame. Arrange a
                    // fresh retained paint even when input/repaint traffic stops.
                    if pending.needs_speech_frame(prefs,outcome.failed_write) { ctx.request_repaint(); }
                }else{
                    set_status_result(ctx,scope,false,outcome.failed_write,None);
                }
                return;
            }
        }
    }
    if owner.is_none(){
        revoke_reader(ctx);
        set_status(ctx,scope,false);
        return;
    }
    if !retain_contiguous_status(ctx,scope,owner,frame){
        refresh(bp,ctx,scope);
    }
}

fn save_with(
    live:&mut AccessibilityConfig,before:ReaderSettings,next:ReaderSettings,
    persist:impl FnOnce(&AccessibilityConfig,&AccessibilityConfig)->std::io::Result<AccessibilityConfig>,
)->std::io::Result<ReaderSettings>{
    use std::io::{Error,ErrorKind};
    if live.reader_settings()!=before{
        return Err(Error::new(ErrorKind::WouldBlock,"reader preferences changed"));
    }
    if next==before{return Ok(before);}
    let expected=live.clone().sanitized();
    let mut desired=expected.clone();
    desired.set_reader_settings(next);
    let actual=persist(&expected,&desired)?;
    if actual.reader_settings()!=next{
        return Err(Error::new(ErrorKind::InvalidData,"reader preference readback differed"));
    }
    *live=actual;
    Ok(next)
}
#[cfg(test)]
fn persist_reader_edit_with(cached:&AccessibilityConfig,before:ReaderSettings,next:ReaderSettings,
    read:impl Fn()->std::io::Result<AccessibilityConfig>,
    persist:impl FnOnce(&AccessibilityConfig,&AccessibilityConfig)->std::io::Result<AccessibilityConfig>,
)->PreferenceOutcome{
    persist_reader_edit_with_recheck(cached,before,next,&read,&read,persist)
}

fn persist_reader_edit_with_recheck(cached:&AccessibilityConfig,before:ReaderSettings,next:ReaderSettings,
    read:impl FnOnce()->std::io::Result<AccessibilityConfig>,
    recheck:impl FnOnce()->std::io::Result<AccessibilityConfig>,
    persist:impl FnOnce(&AccessibilityConfig,&AccessibilityConfig)->std::io::Result<AccessibilityConfig>,
)->PreferenceOutcome{
    let outcome=(||{
        let mut current=read()?;
        if current.reader_settings()!=before||cached.reader_settings()!=before
            ||current.ui_view_scale!=cached.ui_view_scale||current.ui_text_scale_pct!=cached.ui_text_scale_pct{
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        save_with(&mut current,before,next,persist)?;
        Ok::<_,std::io::Error>(current)
    })();
    match outcome{
        Ok(confirmed)=>PreferenceOutcome{confirmed:Some(confirmed),failed_write:false},
        // Reconcile through the same provider on this worker. No raw error
        // details or stale settings escape the receipt.
        Err(_)=>PreferenceOutcome{confirmed:recheck().ok(),failed_write:true},
    }
}
fn apply(scope:Scope,before:ReaderSettings,next:ReaderSettings,bp:&mut BigPicture,f:&mut Frame,ctx:&egui::Context){
    if !scope.current(bp,f,ctx)||!read_known(ctx,scope)||next==before||flight(ctx).is_some(){return;}
    let Some(owner)=PreferenceOwner::capture(f) else{return;};
    let cached=bp.settings.accessibility_cfg.clone();
    let scalar=Slider::ALL.into_iter().find(|which| which.get(before)!=which.get(next));
    let worker_ctx=ctx.clone();
    let allow_first_use=cached==AccessibilityConfig::default();
    start_flight(bp,ctx,scope,owner,scalar,speech_cutover_for_edit(before,next),move||persist_reader_edit_with_recheck(&cached,before,next,
        ||display_ergonomics::read_live_scale_preferences(&worker_ctx,allow_first_use),
        ||display_ergonomics::read_live_scale_preferences(&worker_ctx,false),
        display_ergonomics::commit_accessibility_appearance));
}
/// The chord reads only this page's already confirmed, same-visit snapshot.
/// A cached default/read failure or disabled private/QuickTest surface cannot
/// grant a physical shortcut; the final ROOT page supplies the actual focus.
pub(in crate::bigpicture) fn reader_view_snapshot(bp:&BigPicture,ctx:&egui::Context)->Option<ReaderSettings>{
    let scope=Scope::capture(bp,ctx)?;
    (!settings_dropdown_open(bp)&&bp.settings.input_test.is_none()&&flight(ctx).is_none()&&read_known(ctx,scope))
        .then(||bp.settings.accessibility_cfg.reader_settings())
}

pub(in crate::bigpicture) fn apply_reader_view(scope:crate::bigpicture::input::ReaderViewScope,
    bp:&mut BigPicture,f:&mut Frame,ctx:&egui::Context){
    let Some(panel_scope)=Scope::capture(bp,ctx) else{return;};
    if reader_view_snapshot(bp,ctx)!=Some(scope.before)||!panel_scope.current(bp,f,ctx){return;}
    let mut next=scope.before;next.enabled=!next.enabled;
    // The existing setting transaction performs the exact disk CAS,
    // confirmed readback, failure refresh and voice-ticket revocation.
    apply(panel_scope,scope.before,next,bp,f,ctx);
}

#[derive(Clone,Copy,Debug)]
struct ReaderViewHintGates {
    host_allowed: bool,
    public_scope: bool,
    has_snapshot: bool,
    login_generation: u64,
    in_game: bool,
    playback: crate::bigpicture::Playback,
    playing: bool,
    launching: bool,
    overlay_visible: bool,
    menu_open: bool,
    qam_open: bool,
}

impl ReaderViewHintGates {
    fn allowed(self) -> bool {
        self.host_allowed && self.public_scope && self.has_snapshot && self.login_generation != 0
            && !self.in_game && self.playback == crate::bigpicture::Playback::Idle
            && !self.playing && !self.launching && !self.overlay_visible
            && !self.menu_open && !self.qam_open
    }
}

pub(in crate::bigpicture) fn reader_view_hint_allowed(bp:&BigPicture,f:&Frame,ctx:&egui::Context)->bool{
    // Visual availability uses the same authenticated public page and
    // confirmed preference, not the transient first-pass action flag.
    // As with the physical chord, a deck presentation flag alone is not an Odin session.
    // The actual chord still requires the last genuine retained focus.
    ReaderViewHintGates {
        host_allowed: bp.reader_view_host_allowed(ctx, f.app.demo),
        public_scope: bp.public_reader_scope(ctx,f.app,crate::bigpicture::focus::reader::Layer::Page).is_some(),
        has_snapshot: reader_view_snapshot(bp,ctx).is_some(),
        login_generation: f.app.qam_identity_epochs().0,
        in_game: bp.in_game(),
        playback: bp.playback,
        playing: f.app.state.playing.is_some(),
        launching: f.app.state.launching.is_some(),
        overlay_visible: f.app.overlay.is_visible(),
        menu_open: bp.menu.is_some(),
        qam_open: bp.quick_access.is_some(),
    }.allowed()
}

pub(in crate::bigpicture) struct ReaderViewHint {
    keys:[Rect;2],plus:Rect,
    pub(in crate::bigpicture) height:f32,
}

// Official Accessibility row shows only the native circular Steam badge + "+"
// + compact View pill below "Enable Screen Reader", with no extra caption.
pub(in crate::bigpicture) fn layout_reader_view_hint(p:&egui::Painter,room:f32,s:f32,_font:egui::FontId)->Option<ReaderViewHint>{
    use crate::bigpicture::steam_ui::glyphs::{measure_glyph,SteamGlyph};
    const GUIDE_CSS:f32=24.0;
    const VIEW_H_CSS:f32=15.5;
    const VIEW_W_REF_CSS:f32=18.5;
    const GAP_CSS:f32=4.0;
    const PLUS_W_CSS:f32=8.0;
    const LEFT_INSET_CSS:f32=2.0;
    let family=paint::GlyphFamily::SteamDeck;
    if !room.is_finite()||room<=0.0||!s.is_finite()||s<=0.0{return None;}
    let metrics=|h:f32|{
        let u=h/GUIDE_CSS;
        let inset=LEFT_INSET_CSS*u;
        let guide_w=measure_glyph(p,SteamGlyph::XboxGuide,family,h,s);
        let view_h=VIEW_H_CSS*u;
        let view_w=measure_glyph(p,SteamGlyph::View,family,VIEW_W_REF_CSS*u,s);
        let gap=GAP_CSS*u;
        let plus_w=PLUS_W_CSS*u;
        let total=inset+guide_w+gap+plus_w+gap+view_w;
        (inset,guide_w,view_h,view_w,gap,plus_w,total)
    };
    let mut h=GUIDE_CSS*s;
    let mut m=metrics(h);
    if m.6>room{
        h*=room/m.6;
        m=metrics(h);
    }
    let (inset,guide_w,view_h,view_w,gap,plus_w,total)=m;
    if !total.is_finite()||total>room+0.01||h<2.0||view_h<1.0{return None;}
    let first=Rect::from_min_size(pos2(inset,0.0),vec2(guide_w,h));
    let plus=Rect::from_min_size(pos2(first.right()+gap,0.0),vec2(plus_w,h));
    let last=Rect::from_min_size(pos2(plus.right()+gap,(h-view_h)*0.5),vec2(view_w,view_h));
    Some(ReaderViewHint{keys:[first,last],plus,height:h})
}
pub(in crate::bigpicture) fn paint_reader_view_hint(p:&egui::Painter,origin:egui::Pos2,hint:&ReaderViewHint,s:f32,ink:egui::Color32){
    use crate::bigpicture::steam_ui::glyphs::{GlyphStyle,SteamGlyph,paint_glyph,paint_home_deck_badge};
    // The official Accessibility row uses the circular Steam badge + compact
    // View capsule pill rather than text pills. Reuse the native vectors.
    paint_home_deck_badge(p,hint.keys[0].translate(origin.to_vec2()),SteamGlyph::XboxGuide,s);
    paint_glyph(p,hint.keys[1].translate(origin.to_vec2()),SteamGlyph::View,paint::GlyphFamily::SteamDeck,GlyphStyle::FooterLight,s);
    let plus=hint.plus.translate(origin.to_vec2());
    let c=plus.center();
    let stroke_w=(plus.width()*0.175).clamp(1.0,2.5).min(plus.width()*0.35);
    let d=(plus.width()*0.40).min((plus.width()-stroke_w)*0.5).max(0.0);
    let stroke=egui::Stroke::new(stroke_w,ink);
    p.line_segment([c-vec2(d,0.0),c+vec2(d,0.0)],stroke);
    p.line_segment([c-vec2(0.0,d),c+vec2(0.0,d)],stroke);
}

fn slider_row(which:Slider,current:ReaderSettings,scope:Scope)->Row{
    let shown=which.get(current);
    // Dedicated 48 CSS Reader geometry shares the real pointer Pick and
    // direction Step path; the disabled rail keeps its confirmed value.
    let step=StepAct{menu:None,run:Box::new(move|bp,f,ctx,change|{
        if let Some(next)=which.next(current,change){apply(scope,current,next,bp,f,ctx);}
    })};
    use_wide_slider(choice(which.key(),&which.label(),"",format!("{shown}%"),shown==0,shown==100,step),
        WideSlider{kind:WideSliderKind::Reader,steps:101,enabled:current.enabled},
        f32::from(shown)/100.0)
}
fn language_row(current:ReaderSettings,scope:Scope)->Row{
    let interface=i18n::language();
    let selected=ReaderLanguage::ALL.iter().position(|v|*v==current.language).unwrap_or(0);
    let options=ReaderLanguage::ALL.into_iter().map(|v|(
        v.wire().to_owned(),language_caption(v,interface)
    ));
    choice(LANGUAGE_ROW,&language_label(),"",language_caption(current.language,interface),
        selected==0,selected+1==ReaderLanguage::ALL.len(),
        keyed_menu_step(options,Some(selected),move|bp,f,ctx,change|{
            if let Some(next)=choose_language(current,change){
                apply(scope,current,next,bp,f,ctx);
            }
        }))
}

fn enable_row_note(failed:bool)->&'static str{
    if failed{t!("Screen reader unavailable. Change a setting or disable it to retry.")}else{""}
}

pub(super) fn rows(bp:&BigPicture,ctx:&egui::Context)->Vec<Row>{
    let Some(scope)=Scope::capture(bp,ctx) else {return Vec::new();};
    rows_for_scope(ctx,scope,bp.settings.accessibility_cfg.reader_settings())
}

fn rows_for_scope(ctx:&egui::Context,scope:Scope,current:ReaderSettings)->Vec<Row>{
    let pending=flight(ctx).is_some();
    if !read_known(ctx,scope)&&!(pending&&pending_readback(ctx,scope,current).is_some()){
        // Unknown is not an off toggle or an artificial zero thumb.
        let id=status_id(ctx);
        let failed_write=ctx.data(|d|d.get_temp::<ReadStatus>(id)).is_some_and(|v|v.failed_write);
        let note=if pending{t!("Unknown")}else if failed_write{t!("Could not save accessibility settings.")}else{t!("Screen reader settings unavailable.")};
        let mut out=vec![Row::Info{label:heading(),value:note.into()},
            Row::Info{label:enable_label(),value:t!("Unknown").into()}];
        out.extend(Slider::ALL.into_iter().map(|which|Row::Info{label:which.label(),value:t!("Unknown").into()}));
        out.push(Row::Info{label:language_label(),value:t!("Unknown").into()});
        if !pending{
            out.push(action_row("disp-reader-retry",icons::REFRESH,t!("Retry"),act(move|bp,f,ctx|{
                if scope.current(bp,f,ctx){refresh(bp,ctx,scope);}
            })));
        }
        return out;
    }
    // Same settings + locale publish is idempotent; engine owns dispatch.
    // Reading/painting a row never starts the speech worker itself.
    let failed=current.enabled&&reader::failed();
    let id=status_id(ctx);
    let failed_write=ctx.data(|d|d.get_temp::<ReadStatus>(id)).is_some_and(|v|v.failed_write);
    let note=if failed_write{t!("Could not save accessibility settings.")}else{enable_row_note(failed)};
    let mut out=vec![Row::Info{label:heading(),value:String::new()},
        toggle("disp-reader-enabled",&enable_label(),note,current.enabled,act(move|bp,f,ctx|{
            let mut next=current;next.enabled=!next.enabled;apply(scope,current,next,bp,f,ctx);
        }))];
    out.extend(Slider::ALL.into_iter().map(|which|slider_row(which,current,scope)));
    // Unlike the three disabled rails, language remains selectable while
    // speech is off. Selection alone never grants permission or starts audio.
    out.push(language_row(current,scope));
    out
}

// Explicit public-only mapping. Never derive speech from arbitrary Row labels,
// account names, chat, game titles, input or provider errors.
fn label_for_key(key:&str,cfg:&AccessibilityConfig,reduced_motion:bool,shown_text_pct:u8)->Option<String>{
    let prefs=cfg.reader_settings();
    Some(match key {
        "disp-acc-text-scale"=>format!("{} {}%",t!("UI Text Scale"),shown_text_pct),
        "disp-acc-high-contrast"=>format!("{} {}",t!("High Contrast"),on_off(cfg.high_contrast)),
        "disp-acc-reduced-motion"=>format!("{} {}",t!("Reduce Motion"),on_off(reduced_motion)),
        "disp-acc-colorblind"=>format!("{} {}",t!("Colorblind Filter"),cfg.colorblind_mode.label(i18n::language())),
        "disp-scale-save"=>t!("Save scale").into(),
        "disp-scale-cancel"=>t!("Cancel preview").into(),
        "disp-reader-enabled"=>format!("{} {}",enable_label(),on_off(prefs.enabled)),
        "disp-reader-retry"=>t!("Retry").into(),
        LANGUAGE_ROW=>format!("{} {}",language_label(),language_caption(prefs.language,i18n::language())),
        key=>{let which=Slider::ALL.into_iter().find(|which|which.key()==key)?;
            format!("{} {}%",which.label(),which.get(prefs))}
    })
}
// A label is an attestation of the painted control, not simply a lookup
// of the most recently saved preference. Reject missing/NaN/wrong thumbs.
fn matches_text_thumb(slider: &WideSlider, fraction: Option<f32>, shown: u8) -> bool {
    let min = TEXT_SCALE_STEPS[0];
    let max = TEXT_SCALE_STEPS[TEXT_SCALE_STEPS.len()-1];
    slider.enabled && slider.kind == WideSliderKind::TextScale
        && slider.steps == TEXT_SCALE_STEPS.len() && (min..=max).contains(&shown)
        && fraction.is_some_and(|f| (0.0..=1.0).contains(&f)
            && (f - f32::from(shown-min)/f32::from(max-min)).abs() <= 1e-5)
}

fn public_row_label(
    row: &Row, cfg: &AccessibilityConfig, reduced_motion: bool, shown_text_pct: u8,
    text_preview: Option<(u8, u8)>, filter_feedback: Option<FilterOutputFeedback>,
) -> Option<(Id, String)> {
    let key = match row {
        Row::Toggle { key, .. } | Row::Choice { key, .. } | Row::Button { key, .. } => key.as_str(),
        _ => return None,
    };
    // Accessibility uses the same typed text-scale preview contract as
    // Display. A retained row from an old visit or retired preview must not
    // announce an uncommitted number as the persisted preference.
    let draft = text_preview.filter(|(expected, next)| {
        *expected == cfg.ui_text_scale_pct && (100..=150).contains(next)
    });
    let label = if key == "disp-acc-text-scale" {
        let Row::Choice { value, wide_slider: Some(slider), slider_fraction, .. } = row else { return None };
        let shown = draft.map_or(cfg.ui_text_scale_pct, |(_, next)| next);
        if !matches_text_thumb(slider, *slider_fraction, shown) || shown != shown_text_pct
            || *value != format!("{shown}%") {
            return None;
        }
        let mut label = label_for_key(key, cfg, reduced_motion, shown)?;
        if draft.is_some() { label.push_str(&format!(" · {}", t!("Not saved"))); }
        label
    } else if matches!(key, "disp-scale-save" | "disp-scale-cancel") {
        if draft.is_none() || !matches!(row, Row::Button { .. }) { return None; }
        label_for_key(key, cfg, reduced_motion, shown_text_pct)?
    } else if key == "disp-acc-colorblind" {
        // Never speak an arbitrary Row note. Reconstruct the same typed
        // public feedback that generated the current choice's short note.
        let Row::Choice { value, note, wide_slider: None, step, .. } = row else { return None };
        let menu = step.menu.as_ref()?;
        let selected = menu.selected.and_then(|index| menu.entries.get(index))
            .map(|(_, caption)| caption.as_str());
        let mode = cfg.colorblind_mode.label(i18n::language());
        if selected != Some(mode) || value.as_str() != mode
            || note.as_str() != accessibility_filter_note(cfg, filter_feedback)
            || ((cfg.colorblind_mode == accessibility::ColorblindFilterMode::None || filter_strength_is_zero(cfg))
                && filter_feedback.is_some()) {
            return None;
        }
        let mut label = label_for_key(key, cfg, reduced_motion, shown_text_pct)?;
        if filter_strength_is_zero(cfg) || filter_feedback.is_some() {
            label.push_str(&format!(" · {}", accessibility_filter_note(cfg, filter_feedback)));
        }
        label
    } else if key == RESTORE_FILTER_STRENGTH_ROW {
        let name = restore_filter_strength_label();
        if !filter_strength_is_zero(cfg) || filter_feedback.is_some()
            || !matches!(row, Row::Button { label, danger: false, checked: false, .. } if label == name) {
            return None;
        }
        name.to_owned()
    } else if key == "disp-acc-mono-audio" {
        // Mono Audio is owned by the live mixer. Its painted toggle carries
        // the routing readback. A locked row can be pending or unsupported,
        // so only name the control there. Never copy the provider's note.
        let Row::Toggle { on, enabled, .. } = row else { return None };
        let name = t!("Mono Audio");
        if *enabled { format!("{name} {}", on_off(*on)) } else { name.to_owned() }
    } else {
        let prefs = cfg.reader_settings();
        match key {
            "disp-acc-high-contrast" | "disp-acc-reduced-motion" | "disp-reader-enabled" => {
                let expected = match key {
                    "disp-acc-high-contrast" => cfg.high_contrast,
                    "disp-acc-reduced-motion" => reduced_motion,
                    _ => prefs.enabled,
                };
                let Row::Toggle { on, enabled: true, .. } = row else { return None };
                if *on != expected { return None; }
            }
            LANGUAGE_ROW => {
                let Row::Choice { value, wide_slider: None, step, .. } = row else { return None };
                let menu = step.menu.as_ref()?;
                let (wire, caption) = menu.selected.and_then(|i| menu.entries.get(i))?;
                let expected = language_caption(prefs.language, i18n::language());
                if wire != prefs.language.wire() || *caption != expected || *value != expected {
                    return None;
                }
            }
            "disp-reader-retry" if !matches!(row, Row::Button { .. }) => return None,
            _ => {}
        }
        if let Some(which) = Slider::ALL.into_iter().find(|which| which.key() == key) {
            let Row::Choice { value, wide_slider: Some(slider), slider_fraction, .. } = row
                else { return None; };
            let prefs = cfg.reader_settings();
            let current = which.get(prefs);
            // A repaint can present an older layout/readback than the
            // settings snapshot. Never speak an unpainted committed value.
            if !prefs.enabled || !slider.enabled || slider.kind != WideSliderKind::Reader
                || slider.steps != 101 || *value != format!("{current}%")
                || *slider_fraction != Some(f32::from(current) / 100.0)
            {
                return None;
            }
        }
        label_for_key(key, cfg, reduced_motion, shown_text_pct)?
    };
    Some((Id::unique(("bp-set-row", ACCESSIBILITY, key)), label))
}

// The actual visible toggle must agree with the confirmed value and
// fixed localized visual note. Never copy arbitrary Row/provider text.
fn matches_save_feedback_row(row: &Row, cfg: &AccessibilityConfig, feedback: ReaderSaveFeedback,
    lang: i18n::Lang) -> bool {
    matches!(row, Row::Toggle { key, note, on: true, enabled: true, .. }
        if key == "disp-reader-enabled" && cfg.reader_settings().enabled
            && note.as_str() == feedback.reason(lang))
}

// Accessibility uses the shared layout preference and its own public row
// IDs. Never speak an unverified note or a stored Auto restore size as current.
fn accessibility_layout_label(row: &Row, saved: Option<ViewScalePreference>, effective: Option<f32>,
    preview: Option<SettingsScalePreview>) -> Option<(Id, String)> {
    let saved = saved?;
    let draft = preview.and_then(|p| p.view()).filter(|(expected, _)| *expected == saved);
    let view = draft.map_or(saved, |(_, candidate)| candidate);
    let (key, mut label) = match row {
        Row::Choice { key, value, wide_slider: Some(slider), slider_fraction, .. }
            if key == "gen-scale" && slider.kind == WideSliderKind::AccessibilityViewScale => {
            if slider.steps != super::super::account::SIZES.len() { return None; }
            let value_label = if view.is_auto() {
                let restore = view.manual_restore_value();
                let fraction = (*slider_fraction)?;
                if value != t!("Automatic") || !slider.enabled || !(0.85..=1.5).contains(&restore)
                    || !(0.0..=1.0).contains(&fraction)
                    || (super::super::account::view_slider_fraction(restore) - fraction).abs() > 1e-5 {
                    return None;
                }
                // The rail shows the manual target, not the effective Auto scale.
                auto_view_scale_status(effective, restore)
            } else {
                let input = view.effective_multiplier();
                let fraction = (*slider_fraction)?;
                if !(0.85..=1.5).contains(&input) || !(0.0..=1.0).contains(&fraction)
                    || (super::super::account::view_slider_fraction(input) - fraction).abs() > 1e-5
                    || !slider.enabled { return None; }
                let pct = format!("{}%", (input * 100.0).round() as u32);
                if *value != pct { return None; }
                pct
            };
            let baseline = (super::super::account::DEFAULT_BP_SCALE * 100.0).round() as u32;
            (key, format!("{} {}. {}: {baseline}%", accessibility_view_label(), value_label, t!("Recommended")))
        }
        Row::Button { key, .. } if draft.is_some() && matches!(key.as_str(), "disp-scale-save" | "disp-scale-cancel") => {
            let (_, shared) = display_scale_label(row, Some(view), 100, effective, preview)?;
            return Some((Id::unique(("bp-set-row", ACCESSIBILITY, key.as_str())), shared));
        }
        _ => return None,
    };
    if draft.is_some() { label.push_str(&format!(" ({})", t!("Not saved"))); }
    Some((Id::unique(("bp-set-row", ACCESSIBILITY, key.as_str())), label))
}

// Construction is not actual visible focus. READER-FOCUS alone can offer a
// same-pass public entry after a genuine fully visible final focus witness.
pub(super) fn publish_public_labels(bp:&BigPicture,ctx:&egui::Context,rows:&[Row],reduced_motion:bool,
    shown_text_pct:u8,filter_feedback:Option<FilterOutputFeedback>,saved_view:Option<ViewScalePreference>){
    let cfg=&bp.settings.accessibility_cfg;
    let scope=Scope::capture(bp,ctx);
    let allowed=scope.is_some_and(|scope|read_known(ctx,scope))
        &&cfg.reader_settings().enabled&&reader::accepts_public_focus();
    let preview = scale_preview(ctx, ACCESSIBILITY)
        .filter(|p| p.visit == bp.page_focus_epoch && p.matches_saved(cfg.ui_text_scale_pct, saved_view));
    let text_preview = preview.and_then(|p| p.text());
    let effective = rendered_settings_scale(ctx);
    let labels:Vec<(Id,String)>=if allowed{
        rows.iter().filter_map(|row| public_row_label(row, cfg, reduced_motion, shown_text_pct,
            text_preview, filter_feedback).or_else(|| accessibility_layout_label(row, saved_view, effective, preview))).collect()
    }else{Vec::new()};
    let failure = allowed && scope
        .and_then(|scope| confirmed_save_feedback(ctx,scope,cfg.reader_settings()))
        .is_some_and(|feedback| rows.iter().filter(|row|
            matches!(row, Row::Toggle { key, .. } if key == "disp-reader-enabled")).count() == 1
            && rows.iter().any(|row| matches_save_feedback_row(row, cfg, feedback, i18n::language())));
    crate::bigpicture::focus::reader::set_reader_save_failure(ctx, failure);
    publish_reader_label_map(ctx,scope,labels);
}

fn speech_cutover_for_edit(before: ReaderSettings, next: ReaderSettings) -> bool {
    before.enabled != next.enabled || before.language != next.language
        || (before.volume == 0) != (next.volume == 0)
}

fn reader_settings_speech_cutover(ctx: &egui::Context, scope: Option<Scope>) -> bool {
    flight(ctx).is_some_and(|pending| Some(pending.scope) == scope && pending.speech_cutover)
}

fn publish_reader_label_map(ctx:&egui::Context,scope:Option<Scope>,mut labels:Vec<(Id,String)>){
    if reader_settings_speech_cutover(ctx, scope) {
        // The confirmed values and focus stay visible while the provider
        // runs, but a later retained paint cannot reopen the retired
        // settings narration in the old voice or before a pending mute.
        publish_label_map(ctx, Vec::new());
        return;
    }
    if let Some(which)=flight(ctx).filter(|pending| Some(pending.scope)==scope).and_then(|pending|pending.scalar){
        // Retain the enabled row and confirmed thumb while the provider is
        // busy. Its old value must not acquire a new speech ticket after the
        // edit revoked the arbiter; unaffected focus rows remain eligible.
        let id=Id::unique(("bp-set-row",ACCESSIBILITY,which.key()));
        labels.retain(|(row,_)| *row!=id);
    }
    publish_label_map(ctx,labels);
}

// Display uses the same retained-pass focus witness as Accessibility, but
// only these five public controls may contribute. Reconstruct numbers from
// the typed draft and match the painted percentage; never speak a Row string.
fn display_scale_label(
    row: &Row, shown_view: Option<ViewScalePreference>, text: u8, effective: Option<f32>,
    preview: Option<SettingsScalePreview>,
) -> Option<(Id, String)> {
    let (key, mut label, edited) = match row {
        Row::Toggle { key, on, enabled: true, .. } if key == "disp-auto-ui-scale" => {
            let view = shown_view?;
            if *on != view.is_auto() { return None; }
            let name = t!("Automatically Scale User Interface");
            let status = if *on { auto_view_scale_status(effective, view.manual_restore_value()) }
                else { on_off(false).to_owned() };
            (key, format!("{name} {status}"), preview.and_then(|p| p.view()).is_some())
        }
        Row::Choice { key, value, wide_slider: Some(slider), slider_fraction, .. } if slider.enabled => {
            let (name, pct, edited) = match (key.as_str(), slider.kind) {
                ("disp-acc-text-scale", WideSliderKind::TextScale) if matches_text_thumb(slider, *slider_fraction, text) =>
                    (t!("UI Text Scale"), text, preview.and_then(|p| p.text()).is_some()),
                ("gen-scale", WideSliderKind::ViewScale) => {
                    let ViewScalePreference::Manual(size) = shown_view? else { return None; };
                    let fraction = (*slider_fraction)?;
                    if !(0.85..=1.5).contains(&size) || !(0.0..=1.0).contains(&fraction)
                        || slider.steps != super::super::account::SIZES.len()
                        || (super::super::account::view_slider_fraction(size) - fraction).abs() > 1e-5 {
                        return None;
                    }
                    (t!("Interface size"), (size * 100.0).round() as u8, preview.and_then(|p| p.view()).is_some())
                }
                _ => return None,
            };
            if *value != format!("{pct}%") { return None; }
            (key, format!("{name} {pct}%"), edited)
        }
        Row::Button { key, .. } if preview.is_some() => {
            let name = match key.as_str() {
                "disp-scale-save" => t!("Save scale"),
                "disp-scale-cancel" => t!("Cancel preview"),
                _ => return None,
            };
            (key, name.to_owned(), false)
        }
        _ => return None,
    };
    if edited { label.push_str(&format!(" · {}", t!("Not saved"))); }
    Some((Id::unique(("bp-set-row", DISPLAY, key.as_str())), label))
}

pub(super) fn publish_display_scale_labels(bp: &BigPicture, ctx: &egui::Context, rows: &[Row], legacy: f32) {
    let cfg = &bp.settings.accessibility_cfg;
    if bp.settings.section != DISPLAY || !bp.active || bp.in_game() || !listed_dropdown_root(bp)
        || settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp, ctx)
        || bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
        || recorded_settings_page_scale(ctx).is_none()
        || !crate::bigpicture::focus::reader::preference_read_known(ctx)
        || !cfg.reader_settings().enabled || !reader::accepts_public_focus()
    {
        publish_label_map(ctx, Vec::new());
        return;
    }
    let saved = bp.settings.cached_view_scale_preference(legacy);
    let preview = scale_preview(ctx, DISPLAY)
        .filter(|p| p.visit == bp.page_focus_epoch && p.matches_saved(cfg.ui_text_scale_pct, saved));
    let shown = preview.and_then(|p| p.view()).map(|(_, next)| next).or(saved);
    let text = preview.and_then(|p| p.text()).map_or(cfg.ui_text_scale_pct, |(_, next)| next);
    let effective = rendered_settings_scale(ctx);
    publish_label_map(ctx, rows.iter().filter_map(|row|
        display_scale_label(row, shown, text, effective, preview)).collect());
}

fn publish_label_map(ctx:&egui::Context,labels:Vec<(Id,String)>){
    let key=Id::new(("w50-reader-accessibility-labels",ctx.viewport_id()));
    let frame=ctx.cumulative_frame_nr();
    let pass=ctx.cumulative_pass_nr();
    ctx.data_mut(|d|d.insert_temp(key,(frame,pass,labels)));
}
#[cfg(test)]
mod tests{
    use crate::test_textures::FrameTextures;
    #[test]
    fn w52_reader_accessibility_layout_uses_manual_or_auto_readback_not_text_or_restore() {
        let view = ViewScalePreference::Manual(1.42);
        let row = super::super::super::account::accessibility_view_slider(view, step_act(|_,_,_,_| {}));
        let (id, label) = accessibility_layout_label(&row, Some(view), None, None).unwrap();
        assert_eq!(id, Id::unique(("bp-set-row", ACCESSIBILITY, "gen-scale")));
        assert!(label.contains("142%") && label.contains("100%"));
        assert!(accessibility_layout_label(&row, None, None, None).is_none());
        assert!(accessibility_layout_label(&row, Some(ViewScalePreference::Manual(1.25)), None, None).is_none());
        let auto = view.request_auto(true).unwrap();
        let row = super::super::super::account::accessibility_view_slider(auto, step_act(|_,_,_,_| {}));
        let (_, known) = accessibility_layout_label(&row, Some(auto), Some(1.68), None).unwrap();
        assert!(known.contains("1.68") && known.contains("142%"));
        let (_, unknown) = accessibility_layout_label(&row, Some(auto), None, None).unwrap();
        assert!(!unknown.contains("1.68") && unknown.contains("142%"));
        let absent = toggle("disp-auto-ui-scale", "private", "private", true, act(|_,_,_| {}));
        assert!(accessibility_layout_label(&absent, Some(auto), Some(1.68), None).is_none());
        let mut wrong = row;
        if let Row::Choice { slider_fraction, .. } = &mut wrong { *slider_fraction = Some(0.2); }
        assert!(accessibility_layout_label(&wrong, Some(auto), None, None).is_none());
    }

    #[test]
    fn m34e_reader_save_feedback_requires_fresh_confirmed_owner_scope_and_matching_toggle() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let owner = PreferenceOwner { owner: 1, login: 2, launch: 3 };
        let scope = Scope { viewport: egui::ViewportId::ROOT, owner: Some(owner),
            visit: 4, since: 5, wake: 6, in_game: false };
        for view in [ViewScalePreference::Auto { restore: 1.0 }, ViewScalePreference::Manual(1.25)] {
            let mut cfg = AccessibilityConfig::default();
            cfg.ui_view_scale = Some(view);
            cfg.ui_text_scale_pct = if view.is_auto() { 100 } else { 150 };
            let prefs = ReaderSettings { enabled: true, ..Default::default() };
            cfg.set_reader_settings(prefs);
            let mut desired = prefs;
            desired.enabled = false;
            let failed = persist_reader_edit_with(&cfg, prefs, desired,
                || Ok(cfg.clone()), |_, _| Err(std::io::ErrorKind::PermissionDenied.into()));
            assert!(failed.failed_write);
            assert_eq!(failed.confirmed.unwrap().reader_settings(), prefs);
            for phase in 0..3 {
                let mut got = None;
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let ctx = ui.ctx();
                    let frame = ctx.cumulative_frame_nr();
                    set_owner(ctx, Some(owner));
                    if phase == 0 { set_status_result(ctx, scope, true, true, Some(prefs)); }
                    else { let _ = retain_contiguous_status(ctx, scope, Some(owner), frame); }
                    let feedback = confirmed_save_feedback(ctx, scope, prefs);
                    let foreign = confirmed_save_feedback(ctx, Scope { visit: scope.visit + 1, ..scope }, prefs);
                    let wake = confirmed_save_feedback(ctx, Scope { wake: scope.wake + 1, ..scope }, prefs);
                    let wrong = confirmed_save_feedback(ctx, scope, desired);
                    let built = rows_for_scope(ctx, scope, prefs);
                    let matching = built.iter().any(|row| matches_save_feedback_row(row, &cfg,
                        ReaderSaveFeedback::ConfirmedFailure, i18n::language()));
                    set_owner(ctx, Some(PreferenceOwner { login: owner.login + 1, ..owner }));
                    let other_owner = confirmed_save_feedback(ctx, scope, prefs);
                    set_owner(ctx, Some(owner));
                    got = Some((feedback, foreign, wake, wrong, matching, other_owner));
                });
                textures.finish(&mut out);
                let (feedback, foreign, wake, wrong, matching, other_owner) = got.unwrap();
                assert_eq!(feedback, (phase == 1).then_some(ReaderSaveFeedback::ConfirmedFailure));
                assert!(foreign.is_none() && wake.is_none() && wrong.is_none() && other_owner.is_none());
                assert!(matching);
            }
            for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
                let feedback = ReaderSaveFeedback::ConfirmedFailure;
                let reason = feedback.reason(lang);
                let row = toggle("disp-reader-enabled", "private fixture", reason, true, act(|_,_,_| {}));
                assert!(matches_save_feedback_row(&row, &cfg, feedback, lang));
                let wrong = toggle("disp-reader-enabled", "private fixture", "private provider error", true, act(|_,_,_| {}));
                assert!(!matches_save_feedback_row(&wrong, &cfg, feedback, lang));
                let wrong = toggle("disp-reader-enabled", "private fixture", reason, false, act(|_,_,_| {}));
                assert!(!matches_save_feedback_row(&wrong, &cfg, feedback, lang));
            }
        }
        let prefs = ReaderSettings { enabled: true, ..Default::default() };
        set_status_result(&ctx, scope, false, true, None);
        assert!(confirmed_save_feedback(&ctx, scope, prefs).is_none());
        set_status_result(&ctx, scope, true, false, Some(prefs));
        assert!(confirmed_save_feedback(&ctx, scope, prefs).is_none());
    }

    #[test]
    fn w52_reader_view_toggle_same_snapshot_fake_cas_success_and_failure(){
        let mut live=AccessibilityConfig::default();
        for expected in [false,true]{
            let before=live.reader_settings();assert_eq!(before.enabled,expected);
            let mut next=before;next.enabled=!before.enabled;
            let mut calls=0;
            assert_eq!(save_with(&mut live,before,next,|old,desired|{
                calls+=1;assert_eq!(old.reader_settings(),before);Ok(desired.clone())
            }).unwrap(),next);
            assert_eq!(calls,1);assert_eq!(live.reader_settings(),next);
        }
        let before=live.reader_settings();let mut next=before;next.enabled=!before.enabled;
        assert!(save_with(&mut live,before,next,|_,_|Err(std::io::ErrorKind::PermissionDenied.into())).is_err());
        assert_eq!(live.reader_settings(),before);
        assert!(save_with(&mut live,before,next,|old,_|Ok(old.clone())).is_err());
        assert_eq!(live.reader_settings(),before);
    }


    #[test]
    fn m29zg_reader_rail_revision_tracks_provider_receipt_not_paint_or_foreign_owner(){
        let ctx=egui::Context::default();
        let owner=PreferenceOwner{owner:1,launch:2,login:3};
        let scope=Scope{viewport:egui::ViewportId::ROOT,visit:4,since:8,in_game:false,wake:0,owner:Some(owner)};
        set_owner(&ctx,Some(owner));
        set_status_result(&ctx,scope,true,true,None);
        let first=known_readback(&ctx,scope).expect("confirmed read after a failed write");
        let frame=ctx.cumulative_frame_nr();
        assert!(retain_contiguous_status(&ctx,scope,Some(owner),frame));
        let same=known_readback(&ctx,scope).unwrap();
        assert!(same.failed_write);
        assert_eq!(same.revision,first.revision);
        assert!(!retain_contiguous_status(&ctx,scope,Some(owner),frame+2));
        let other=PreferenceOwner{login:4,..owner};
        set_owner(&ctx,Some(other));
        assert!(known_readback(&ctx,scope).is_none());
        assert!(!retain_contiguous_status(&ctx,Scope{owner:Some(other),..scope},Some(other),frame));
        set_owner(&ctx,Some(owner));
        set_status(&ctx,scope,false);
        assert!(known_readback(&ctx,scope).is_none());
        set_status_result(&ctx,scope,true,false,None);
        let fresh=known_readback(&ctx,scope).unwrap();
        assert!(!fresh.failed_write);
        assert_ne!(fresh.revision,first.revision);
    }

    #[test]
    fn m29v_reader_slow_preference_write_keeps_root_painting(){
        use std::sync::{mpsc,atomic::{AtomicUsize,Ordering}};
        use std::time::Duration;
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let owner=PreferenceOwner{owner:1,launch:2,login:3};
        let scope=Scope{viewport:egui::ViewportId::ROOT,visit:4,since:8,in_game:false,wake:0,owner:Some(owner)};
        let mut cfg=AccessibilityConfig::default();
        cfg.ui_text_scale_pct=150;
        cfg.ui_view_scale=Some(ViewScalePreference::Manual(1.25));
        let before=cfg.reader_settings();
        let next=ReaderSettings{enabled:!before.enabled,..before};
        let cached=cfg.clone();
        let calls=Arc::new(AtomicUsize::new(0));
        let count=Arc::clone(&calls);
        let (entered,was_entered)=mpsc::channel();
        let (release,blocked)=mpsc::channel();
        let (finished,was_finished)=mpsc::channel();
        let mut flight=PreferenceFlight::spawn(scope,owner,cfg.clone(),0,&ctx,move||{
            let out=persist_reader_edit_with(&cached,before,next,||Ok(cached.clone()),|_,wanted|{
                count.fetch_add(1,Ordering::SeqCst);
                entered.send(()).unwrap();
                blocked.recv().unwrap();
                Ok(wanted.clone())
            });
            finished.send(()).unwrap();
            out
        }).unwrap();
        was_entered.recv_timeout(Duration::from_secs(2)).unwrap();
        for i in 1..=3 {
            let mut output=ctx.run_ui(egui::RawInput::default(),|ui|{
                assert!(matches!(flight.poll(scope,Some(owner),i,&cfg),PreferencePoll::Pending));
                ui.label("Public reader control");
                assert_eq!(cfg.reader_settings(),before);
            });
            textures.finish(&mut output);
            assert!(!output.shapes.is_empty());
        }
        // B leaves the visit; a later draw has a different owner and cannot
        // take the old receipt even when the write completes successfully.
        let other=PreferenceOwner{login:4,..owner};
        assert!(matches!(flight.poll(Scope{visit:5,owner:Some(other),..scope},Some(other),4,&cfg),PreferencePoll::Pending));
        release.send(()).unwrap();
        was_finished.recv_timeout(Duration::from_secs(2)).unwrap();
        let deadline=std::time::Instant::now()+Duration::from_secs(2);
        loop{
            match flight.poll(scope,Some(owner),5,&cfg){
                PreferencePoll::Pending if std::time::Instant::now()<deadline=>std::thread::yield_now(),
                PreferencePoll::Stale=>break,
                _=>panic!("retired write was published"),
            }
        }
        assert_eq!(calls.load(Ordering::SeqCst),1);
        let cached=cfg.clone();
        let count=Arc::clone(&calls);
        let mut fresh=PreferenceFlight::spawn(scope,owner,cfg.clone(),6,&ctx,move||
            persist_reader_edit_with(&cached,before,next,||Ok(cached.clone()),|_,wanted|{
                count.fetch_add(1,Ordering::SeqCst);
                Ok(wanted.clone())
            })).unwrap();
        let deadline=std::time::Instant::now()+Duration::from_secs(2);
        loop{
            match fresh.poll(scope,Some(owner),7,&cfg){
                PreferencePoll::Pending if std::time::Instant::now()<deadline=>std::thread::yield_now(),
                PreferencePoll::Current(successful)=>{
                    assert!(!successful.failed_write);
                    cfg=successful.confirmed.unwrap();
                    break;
                }
                _=>panic!("current confirmed write receipt required"),
            }
        }
        assert_eq!(cfg.reader_settings(),next);
        assert_eq!(cfg.ui_text_scale_pct,150);
        assert_eq!(cfg.ui_view_scale,Some(ViewScalePreference::Manual(1.25)));
        assert_eq!(calls.load(Ordering::SeqCst),2); // one actual CAS per intent
        assert!(matches!(fresh.poll(scope,Some(owner),7,&cfg),PreferencePoll::Pending));
        let failure=persist_reader_edit_with(&cfg,next,before,||Ok(cfg.clone()),|_,_|Err(std::io::ErrorKind::PermissionDenied.into()));
        assert!(failure.failed_write);
        assert_eq!(failure.confirmed.unwrap().reader_settings(),next);
    }


    #[test]
    fn w53_reader_confirmed_flight_retains_rows_focus_and_enabled_scalars(){
        use crate::bigpicture::focus::{Focus,Place,reader::preference_read_known};
        let ctx=egui::Context::default();
        let mut textures=FrameTextures::default();
        let mut focus=Focus::default();
        let owner=PreferenceOwner{owner:1,launch:2,login:3};
        let scope=Scope{viewport:egui::ViewportId::ROOT,visit:4,since:8,in_game:false,wake:0,owner:Some(owner)};
        let mut cfg=AccessibilityConfig::default();
        let initial=ReaderSettings{enabled:true,volume:40,rate:50,pitch:60,..Default::default()};
        cfg.set_reader_settings(initial);
        let mut expected=initial;
        let scale=Id::unique(("bp-set-row",ACCESSIBILITY,"gen-scale"));
        for (adjustment,which) in Slider::ALL.into_iter().enumerate(){
            let key=Id::unique(("bp-set-row",ACCESSIBILITY,which.key()));
            focus.current=Some(key);
            let old=expected;
            let changed=which.next(old,ChoiceChange::Step(1)).unwrap();
            let mut desired=cfg.clone();
            desired.set_reader_settings(changed);
            let receipt=Arc::new(Mutex::new(None));
            for step in 0..4{
                let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
                    let ctx=ui.ctx();
                    let frame=ctx.cumulative_frame_nr();
                    set_owner(ctx,Some(owner));
                    match step{
                        0=>{
                            set_status_result(ctx,scope,true,false,Some(old));
                            store_flight(ctx,Some(PreferenceFlight{scope,owner,before:cfg.clone(),scalar:None,speech_cutover:false,
                                last_frame:frame,retired:false,result:Arc::clone(&receipt)}));
                            retain_pending_status(ctx,scope,old,frame);
                        }
                        1|2=>{
                            let mut pending=flight(ctx).expect("pending synthetic provider receipt");
                            assert!(matches!(pending.poll(scope,Some(owner),frame,&cfg),PreferencePoll::Pending));
                            store_flight(ctx,Some(pending));
                            retain_pending_status(ctx,scope,old,frame);
                            assert_eq!(cfg.reader_settings(),old,"a pending edit is never optimistic");
                        }
                        _=>{
                            let mut pending=flight(ctx).unwrap();
                            *receipt.lock().unwrap()=Some(PreferenceOutcome{
                                confirmed:Some(desired.clone()),failed_write:false,
                            });
                            let PreferencePoll::Current(outcome)=pending.poll(scope,Some(owner),frame,&cfg)
                                else{panic!("same-visit provider readback must be accepted");};
                            store_flight(ctx,None);
                            cfg=outcome.confirmed.unwrap();
                            expected=cfg.reader_settings();
                            set_status_result(ctx,scope,true,outcome.failed_write,Some(expected));
                            assert_eq!(expected,changed);
                        }
                    }
                    assert!(preference_read_known(ctx)&&cfg.reader_settings().enabled,
                        "ROOT never sees a disable/enable transition during a confirmed scalar edit");
                    assert_eq!(cfg.reader_settings().language,initial.language);
                    let rows=rows_for_scope(ctx,scope,cfg.reader_settings());
                    let mut keys=Vec::new();
                    focus.begin(ui,None,false);
                    let clip=ui.clip_rect();
                    let scale_rect=ui.allocate_exact_size(vec2(240.0,28.0),egui::Sense::hover()).0;
                    let _=focus.item(ui,scale,scale_rect,clip,Place::Page);
                    for row in &rows{
                        let id=match row{
                            Row::Toggle{key,on,..}=>{
                                assert!(*on);
                                key
                            }
                            Row::Choice{key,value,wide_slider,slider_fraction,..}=>{
                                if let Some(slider_kind)=Slider::ALL.into_iter().find(|s|s.key()==key.as_str()){
                                    let spec=wide_slider.as_ref().expect("real reader slider row");
                                    assert!(spec.enabled&&spec.kind==WideSliderKind::Reader);
                                    assert_eq!(value,&format!("{}%",slider_kind.get(cfg.reader_settings())));
                                    assert_eq!(*slider_fraction,Some(f32::from(slider_kind.get(cfg.reader_settings()))/100.0));
                                }
                                key
                            }
                            _=>continue,
                        };
                        keys.push(id.as_str());
                        let rect=ui.allocate_exact_size(vec2(240.0,28.0),egui::Sense::hover()).0;
                        let _=focus.item(ui,Id::unique(("bp-set-row",ACCESSIBILITY,id.as_str())),rect,clip,Place::Page);
                    }
                    assert_eq!(keys,["disp-reader-enabled","disp-reader-volume","disp-reader-rate",
                        "disp-reader-pitch",LANGUAGE_ROW],"stable row identities during transaction {adjustment}");
                    assert!(!focus.end(&[scale],scale));
                    assert_eq!(focus.current,Some(key),"the actual registration must retain the scalar focus");
                });
                textures.finish(&mut out);
            }
        }
    }


    // Synthetic retained paints, never the speech backend. A pending write
    // keeps the confirmed value painted but must not reopen a retired offer.
    fn pending_reader_cutover_case(next: ReaderSettings, scalar: Option<Slider>, expect_pending_speech: bool) {
        use crate::bigpicture::focus::reader as focus_reader;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let owner = PreferenceOwner { owner: 1, launch: 2, login: 3 };
        let panel = Scope { viewport: egui::ViewportId::ROOT, visit: 4, since: 8,
            in_game: false, wake: 0, owner: Some(owner) };
        let public = focus_reader::Scope { owner: 1, login: 3, visit: 4, layer: focus_reader::Layer::Page };
        let before = ReaderSettings { enabled:true, volume:40, ..ReaderSettings::default() };
        let mut config = AccessibilityConfig::default();
        config.set_reader_settings(before);
        let initial = Id::unique(("bp-set-row", ACCESSIBILITY, Slider::Rate.key()));
        let other = Id::unique(("bp-set-row", ACCESSIBILITY, "disp-acc-high-contrast"));
        let mut spoken = Vec::new();

        for step in 0..6 {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let face = ui.allocate_exact_size(egui::vec2(140.0, 28.0), egui::Sense::hover()).0;
                assert!(ui.clip_rect().contains_rect(face));
                let ctx = ui.ctx();
                let stamp = ctx.cumulative_frame_nr();
                let shown = if step >= 4 { next } else { before };
                let scope = (step != 2).then_some(public);
                focus_reader::begin(ctx, shown.enabled);
                focus_reader::begin_layer(ctx, scope);
                match step {
                    1 => {
                        revoke_reader_frame(ctx, || {});
                        store_flight(ctx, Some(PreferenceFlight {
                            scope: panel, owner, before: config.clone(), scalar,
                            speech_cutover: speech_cutover_for_edit(before,next),
                            last_frame: stamp, retired: false, result: Arc::new(Mutex::new(None)),
                        }));
                    }
                    2 => revoke_reader_frame(ctx, || {}), // an actual private cover
                    4 => {
                        store_flight(ctx, None); // the current provider receipt retires its frame too
                        revoke_reader_frame(ctx, || {});
                    }
                    _ => {}
                }
                let focus = if step == 0 { initial } else { other };
                let labels = if shown.enabled {
                    vec![(initial, "Public rate".into()), (other, "Public high contrast".into())]
                } else { Vec::new() };
                publish_reader_label_map(ctx, Some(panel), labels);
                focus_reader::offer_accessibility(ctx, focus, true);
                let _ = focus_reader::select_public(ctx, scope, Some(focus), Some(focus));
                match focus_reader::end(ctx, true) {
                    focus_reader::Effect::Speak(label) | focus_reader::Effect::RecoverClipped(label) => {
                        spoken.push((step,label));
                    }
                    _ => {}
                }
            });
            textures.finish(&mut output);
        }
        assert_eq!(spoken.first(), Some(&(0,"Public rate".into())));
        assert_eq!(spoken.iter().any(|(step,_)| *step == 3), expect_pending_speech,
            "returning from a private cover must not reopen a pending speech cutover");
        // The test observes only retained arbiter effects. The unchanged
        // Mailbox still separately denies real handoff at zero volume.
        if next.enabled {
            assert_eq!(spoken.last(), Some(&(5,"Public high contrast".into())));
        }
        assert!(spoken.iter().all(|(step,_)| matches!(step, 0|3|5)));
    }

    #[test]
    fn w53_m46d_reader_pending_disable_keeps_old_settings_silent() {
        pending_reader_cutover_case(ReaderSettings { enabled:false, volume:40, ..ReaderSettings::default() },
            None, false);
    }

    #[test]
    fn w53_m46d_reader_pending_voice_keeps_old_settings_silent() {
        pending_reader_cutover_case(ReaderSettings { enabled:true, volume:40, language:ReaderLanguage::French,
            ..ReaderSettings::default() }, None, false);
    }

    #[test]
    fn w53_m46d_reader_mute_only_cuts_over_at_zero() {
        pending_reader_cutover_case(ReaderSettings { enabled:true, volume:0, ..ReaderSettings::default() },
            Some(Slider::Volume), false);
    }

    #[test]
    fn w53_m46d_reader_pending_nonzero_scalar_preserves_unrelated_public_offer() {
        pending_reader_cutover_case(ReaderSettings { enabled:true, volume:45, ..ReaderSettings::default() },
            Some(Slider::Volume), true);
    }

    #[test]
    fn m42h_reader_scalar_feedback_waits_for_its_receipt_and_fresh_focus() {
        use crate::bigpicture::focus::reader as focus_reader;

        let ctx=egui::Context::default();
        let mut textures=FrameTextures::default();
        let owner=PreferenceOwner{owner:1,launch:2,login:3};
        let panel=Scope{viewport:egui::ViewportId::ROOT,visit:4,since:8,in_game:false,wake:0,owner:Some(owner)};
        let public=focus_reader::Scope{owner:1,login:3,visit:4,layer:focus_reader::Layer::Page};
        let mut cfg=AccessibilityConfig::default();
        cfg.set_reader_settings(ReaderSettings{enabled:true,rate:50,volume:40,..Default::default()});
        let rate=Id::unique(("bp-set-row",ACCESSIBILITY,Slider::Rate.key()));
        let volume=Id::unique(("bp-set-row",ACCESSIBILITY,Slider::Volume.key()));
        let initial=cfg.reader_settings();
        let changed=Slider::Rate.next(initial,ChoiceChange::Step(1)).unwrap();
        let pending_result=Arc::new(Mutex::new(None));
        let mut spoken=Vec::new();
        for frame in 0..10 {
            let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
                let ctx=ui.ctx();
                set_owner(ctx,Some(owner));
                focus_reader::begin(ctx,true);
                let stamp=ctx.cumulative_frame_nr();
                let scoped=if frame == 3 || frame == 8 {None} else {Some(public)};
                focus_reader::begin_layer(ctx,scoped);
                if frame == 1 || frame == 7 {
                    revoke_reader_frame(ctx,||{});
                    let scalar=if frame == 1 {Slider::Rate} else {Slider::Volume};
                    store_flight(ctx,Some(PreferenceFlight{scope:panel,owner,before:cfg.clone(),
                        scalar:Some(scalar),speech_cutover:false,last_frame:stamp,retired:false,result:Arc::clone(&pending_result)}));
                }
                if frame == 5 {
                    let mut pending=flight(ctx).unwrap();
                    let mut confirmed=cfg.clone();
                    confirmed.set_reader_settings(changed);
                    *pending_result.lock().unwrap()=Some(PreferenceOutcome{confirmed:Some(confirmed),failed_write:false});
                    // Keep this fixture's provider publication contiguous;
                    // window/cover authority is tested independently below.
                    pending.last_frame=stamp-1;
                    let PreferencePoll::Current(result)=pending.poll(panel,Some(owner),stamp,&cfg)
                        else {panic!("same-visit fresh receipt expected")};
                    cfg=result.confirmed.unwrap();
                    assert!(pending.needs_speech_frame(cfg.reader_settings(),false));
                    assert!(!pending.needs_speech_frame(initial,false));
                    revoke_reader_frame(ctx,||{});
                    store_flight(ctx,None);
                }
                let shown=cfg.reader_settings();
                publish_reader_label_map(ctx,Some(panel),vec![
                    (rate,format!("Rate {}%",Slider::Rate.get(shown))),
                    (volume,format!("Volume {}%",Slider::Volume.get(shown))),
                ]);
                let active=if matches!(frame,4|7|8|9){volume}else{rate};
                focus_reader::offer_accessibility(ctx,active,true);
                let _=focus_reader::select_public(ctx,scoped,Some(active),Some(active));
                if let focus_reader::Effect::Speak(text)=focus_reader::end(ctx,frame!=8) {
                    spoken.push((frame,text));
                }
            });
            textures.finish(&mut out);
        }
        assert_eq!(spoken,[(0,"Rate 50%".to_owned()),(4,"Volume 40%".to_owned()),(6,"Rate 51%".to_owned())],
            "a pending scalar may not replay the old value and fresh confirmed focus speaks only once");
    }

    #[test]
    fn w53_reader_pending_revisit_preserves_confirmation_but_failure_and_new_owner_close(){
        use crate::bigpicture::focus::reader::preference_read_known;
        let ctx=egui::Context::default();
        let mut textures=FrameTextures::default();
        let owner=PreferenceOwner{owner:1,launch:2,login:3};
        let scope=Scope{viewport:egui::ViewportId::ROOT,visit:4,since:8,in_game:false,wake:0,owner:Some(owner)};
        let next=Scope{visit:5,..scope};
        let mut cfg=AccessibilityConfig::default();
        cfg.set_reader_settings(ReaderSettings{enabled:true,volume:70,..Default::default()});
        let prefs=cfg.reader_settings();
        for step in 0..6{
            let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
                let ctx=ui.ctx();
                let frame=ctx.cumulative_frame_nr();
                match step{
                    0=>{
                        set_owner(ctx,Some(owner));
                        // No provider receipt: pending initial read is fail-closed.
                        retain_pending_status(ctx,scope,prefs,frame);
                        assert!(!preference_read_known(ctx));
                    }
                    1=>{
                        set_status_result(ctx,scope,true,false,Some(prefs));
                        store_flight(ctx,Some(PreferenceFlight{scope,owner,before:cfg.clone(),scalar:None,speech_cutover:false,
                            last_frame:frame,retired:false,result:Arc::new(Mutex::new(None))}));
                        retain_pending_status(ctx,scope,prefs,frame);
                        assert!(preference_read_known(ctx)&&read_known(ctx,scope));
                    }
                    2=>{
                        // Another section paints, not Reader::prepare. The
                        // confirmed global configuration stays available.
                        assert!(preference_read_known(ctx));
                    }
                    3=>{
                        let mut pending=flight(ctx).unwrap();
                        assert!(matches!(pending.poll(next,Some(owner),frame,&cfg),PreferencePoll::Pending));
                        assert!(pending.retired);
                        store_flight(ctx,Some(pending));
                        retain_pending_status(ctx,next,prefs,frame);
                        assert!(preference_read_known(ctx)&&!read_known(ctx,next));
                        assert!(rows_for_scope(ctx,next,prefs).iter().any(|row|
                            matches!(row,Row::Choice{key,..} if key=="disp-reader-volume")));
                    }
                    4=>{
                        let other=PreferenceOwner{login:4,..owner};
                        let foreign=Scope{owner:Some(other),..next};
                        set_owner(ctx,Some(other));
                        retain_pending_status(ctx,foreign,prefs,frame);
                        assert!(!preference_read_known(ctx));
                        assert!(rows_for_scope(ctx,foreign,prefs).iter().all(|row|matches!(row,Row::Info{..})));
                    }
                    _=>{
                        set_owner(ctx,Some(owner));
                        store_flight(ctx,None);
                        // This is the same production status transition as
                        // a provider result with no confirmed readback.
                        set_status_result(ctx,next,false,true,None);
                        assert!(!preference_read_known(ctx)&&!read_known(ctx,next));
                        assert!(rows_for_scope(ctx,next,prefs).iter().any(|row|
                            matches!(row,Row::Button{key,..} if key=="disp-reader-retry")));
                    }
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_reader_view_hint_actual_native_geometry_remains_below_original_toggle(){
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        for scale in [1.0,1.25,1.42,1.5]{
            for (room,text_zoom) in [(40.0,1.0),(60.0,1.0),(110.0,1.0),(190.0,1.0),(400.0,1.0),(110.0,1.5),(400.0,1.5)]{
                let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
                    let hint=layout_reader_view_hint(ui.painter(),room,scale,egui::FontId::proportional(14.0*scale*text_zoom)).unwrap();
                    let base=Rect::from_min_size(pos2(10.0,20.0),vec2(room,46.0*scale));
                    let origin=pos2(base.left(),base.bottom()+3.0*scale);
                    let hint_area=Rect::from_min_size(origin,vec2(room,hint.height));
                    let keys=hint.keys.map(|key|key.translate(origin.to_vec2()));
                    let plus=hint.plus.translate(origin.to_vec2());
                    assert!(keys.into_iter().all(|key|key.is_positive()&&hint_area.expand(0.05).contains_rect(key)&&!base.intersects(key)));
                    assert!(hint_area.expand(0.05).contains_rect(plus)&&!base.intersects(plus));
                    assert!(keys[0].right()<plus.left()&&plus.right()<keys[1].left());
                    assert!((keys[0].center().y-plus.center().y).abs()<0.05);
                    assert!((keys[0].center().y-keys[1].center().y).abs()<0.05);
                    assert!(keys[1].height()<keys[0].height());
                    paint_reader_view_hint(&ui.painter().with_clip_rect(hint_area),origin,&hint,scale,SpPalette::HIGH_EMPHASIS);
                });
                textures.finish(&mut out);
                assert!(!out.shapes.is_empty());
                assert!(out.shapes.iter().all(|s|!matches!(s.shape,egui::Shape::Text(_))),
                    "official chord hint paints pure native vectors without invented caption text");
            }
        }
        let mut out = ctx.run_ui(egui::RawInput::default(),|ui|{
            for (room,scale) in [(0.0,1.0),(-10.0,1.0),(f32::NAN,1.0),(100.0,0.0),(100.0,f32::INFINITY),(1.0,1.0)]{
                assert!(layout_reader_view_hint(ui.painter(),room,scale,egui::FontId::proportional(14.0)).is_none());
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w53_reader_enable_row_omits_invented_copy_and_admits_odin_deck_preview_surface(){
        for deck_preview in [true,false]{
            let ctx=egui::Context::default();
            let mut bp=BigPicture{active:true,deck_preview,..Default::default()};
            bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
            bp.stack=vec![Page::Settings];
            bp.settings.section=ACCESSIBILITY;
            let scope=Scope::capture(&bp,&ctx).expect("authenticated steam Accessibility scope");
            assert!(reader_view_snapshot(&bp,&ctx).is_none(),"unknown read must not authorize chord");
            set_status(&ctx,scope,true);
            for enabled_pref in [false,true]{
                let mut prefs=bp.settings.accessibility_cfg.reader_settings();
                prefs.enabled=enabled_pref;
                bp.settings.accessibility_cfg.set_reader_settings(prefs);
                assert_eq!(reader_view_snapshot(&bp,&ctx),Some(prefs));
                let built=rows(&bp,&ctx);
                let enable_row=built.iter().find(|row|matches!(row,Row::Toggle{key,..} if key=="disp-reader-enabled"))
                    .expect("enable reader toggle");
                let Row::Toggle{note,on,enabled,..}=enable_row else{unreachable!()};
                let expected_note=enable_row_note(enabled_pref&&reader::failed());
                assert_eq!((note.as_str(),*on,*enabled),(expected_note,enabled_pref,true),
                    "healthy toggle must not carry invented subtitle text");
                let (id,label)=public_row_label(enable_row,&bp.settings.accessibility_cfg,false,100,None,None)
                    .expect("public toggle label");
                assert_eq!(id,Id::unique(("bp-set-row",ACCESSIBILITY,"disp-reader-enabled")));
                assert_eq!(label,format!("{} {}",enable_label(),on_off(enabled_pref)));
            }
            assert_eq!(enable_row_note(false),"");
            assert_eq!(enable_row_note(true),t!("Screen reader unavailable. Change a setting or disable it to retry."));
            // Unknown readback still fails closed with explicit Unknown/Retry controls.
            set_status(&ctx,scope,false);
            assert!(reader_view_snapshot(&bp,&ctx).is_none());
            assert!(rows(&bp,&ctx).iter().any(|row|matches!(row,Row::Button{key,..} if key=="disp-reader-retry")));
        }
        let ready = ReaderViewHintGates {
            host_allowed: true,
            public_scope: true,
            has_snapshot: true,
            login_generation: 1,
            in_game: false,
            playback: crate::bigpicture::Playback::Idle,
            playing: false,
            launching: false,
            overlay_visible: false,
            menu_open: false,
            qam_open: false,
        };
        assert!(ready.allowed());
        for blocked in [
            ReaderViewHintGates { host_allowed: false, ..ready },
            ReaderViewHintGates { public_scope: false, ..ready },
            ReaderViewHintGates { has_snapshot: false, ..ready },
            ReaderViewHintGates { login_generation: 0, ..ready },
            ReaderViewHintGates { in_game: true, ..ready },
            ReaderViewHintGates { playback: crate::bigpicture::Playback::Steam(570), ..ready },
            ReaderViewHintGates { playback: crate::bigpicture::Playback::Shortcut { serial: 1, profile: None }, ..ready },
            ReaderViewHintGates { playback: crate::bigpicture::Playback::Multiple, ..ready },
            ReaderViewHintGates { playing: true, ..ready },
            ReaderViewHintGates { launching: true, ..ready },
            ReaderViewHintGates { overlay_visible: true, ..ready },
            ReaderViewHintGates { menu_open: true, ..ready },
            ReaderViewHintGates { qam_open: true, ..ready },
        ] {
            assert!(!blocked.allowed());
        }
    }


    use super::*;
    #[test]
    fn w52_reader_speaks_only_the_confirmed_value_of_the_painted_slider() {
        let mut cfg = AccessibilityConfig::default();
        let initial = ReaderSettings { enabled: true, ..Default::default() };
        let scope = Scope { viewport: egui::ViewportId::ROOT, visit: 1, since: 2, in_game: false, wake: 0, owner: None };
        for slider in Slider::ALL {
            for pct in [0, 28, 72, 100] {
                let painted = slider.next(initial, ChoiceChange::Pick(pct)).unwrap();
                let row = slider_row(slider, painted, scope);
                cfg.set_reader_settings(painted);
                let (id, label) = public_row_label(&row, &cfg, false, 100, None, None).unwrap();
                assert_eq!(id, Id::unique(("bp-set-row", ACCESSIBILITY, slider.key())));
                assert!(label.ends_with(&format!(" {pct}%")));
                for next in [0, 28, 72, 100] {
                    let current = slider.next(initial, ChoiceChange::Pick(next)).unwrap();
                    cfg.set_reader_settings(current);
                    assert_eq!(public_row_label(&row, &cfg, false, 100, None, None).is_some(), pct == next);
                }
            }
            cfg.set_reader_settings(initial);
            let mut row = slider_row(slider, initial, scope);
            if let Row::Choice { slider_fraction, .. } = &mut row { *slider_fraction = Some(f32::NAN); }
            assert!(public_row_label(&row, &cfg, false, 100, None, None).is_none());
        }
    }

    #[test]
    fn w50_reader_sliders_bound_and_disable_without_modifying_other_fields(){
        let mut p=ReaderSettings::default();
        assert_eq!((p.enabled,p.volume,p.rate,p.pitch),(false,100,50,50));
        assert_eq!(p.language,ReaderLanguage::Auto);
        assert!(Slider::Rate.next(p,ChoiceChange::Pick(70)).is_none());
        p.enabled=true;
        let next=Slider::Volume.next(p,ChoiceChange::Step(999)).unwrap();
        assert_eq!((next.volume,next.rate,next.pitch),(100,50,50));
        let next=Slider::Pitch.next(next,ChoiceChange::Pick(17)).unwrap();
        assert_eq!((next.volume,next.rate,next.pitch),(100,50,17));
        assert!(Slider::Rate.next(next,ChoiceChange::Pick(101)).is_none());
        assert_eq!(Slider::Rate.next(next,ChoiceChange::Step(i32::MIN)).unwrap().rate,0);
    }
    #[test]
    fn w50_reader_language_dropdown_is_separate_and_selectable_when_off(){
        let ctx=egui::Context::default();
        let scope=Scope{viewport:ctx.viewport_id(),visit:1,since:2,in_game:false,wake:0,owner:None};
        let mut current=ReaderSettings::default();current.volume=80;
        let old_locale=i18n::language();
        for (index,expected) in ReaderLanguage::ALL.into_iter().enumerate(){
            let next=choose_language(current,ChoiceChange::Pick(index)).unwrap();
            assert_eq!(next.language,expected);
            assert!(!next.enabled);
            assert_eq!((next.volume,next.rate,next.pitch),(80,50,50));
            let Row::Choice{key,step,wide_slider,..}=language_row(next,scope) else{panic!("language dropdown")};
            assert_eq!(key,LANGUAGE_ROW);
            assert!(wide_slider.is_none());
            let menu=step.menu.unwrap();
            assert_eq!(menu.selected,Some(index));
            assert_eq!(menu.entries.iter().map(|(key,_)|key.as_str()).collect::<Vec<_>>(),
                ReaderLanguage::ALL.map(ReaderLanguage::wire).to_vec());
        }
        assert!(choose_language(current,ChoiceChange::Step(1)).is_none());
        assert!(choose_language(current,ChoiceChange::Pick(6)).is_none());
        assert_eq!(i18n::language(),old_locale);
        let mut cfg=AccessibilityConfig::default();
        let before=cfg.reader_settings();
        let desired=choose_language(before,ChoiceChange::Pick(3)).unwrap();
        let original=cfg.clone();
        assert!(save_with(&mut cfg,before,desired,|old,_|Ok(old.clone())).is_err());
        assert_eq!(cfg,original);
        assert!(save_with(&mut cfg,before,desired,|_,_|Err(std::io::Error::other("synthetic"))).is_err());
        assert_eq!(cfg,original);
        assert_eq!(save_with(&mut cfg,before,desired,|_,wanted|Ok(wanted.clone())).unwrap(),desired);
        assert_eq!(cfg.reader_settings().language,ReaderLanguage::French);
        assert!(!cfg.reader_settings().enabled);
        assert_eq!(i18n::language(),old_locale);
    }
    #[test]
    fn w50_reader_save_receipt_preserves_appearance_and_rolls_back_on_failure(){
        let mut cfg=AccessibilityConfig::default();cfg.high_contrast=true;cfg.ui_text_scale_pct=125;
        let before=cfg.reader_settings();let mut next=before;next.enabled=true;next.pitch=71;
        let original=cfg.clone();
        assert!(save_with(&mut cfg,before,next,|_,_|Err(std::io::Error::other("synthetic failure"))).is_err());
        assert_eq!(cfg,original);
        assert!(save_with(&mut cfg,before,next,|old,_|Ok(old.clone())).is_err());
        assert_eq!(cfg,original);
        assert_eq!(save_with(&mut cfg,before,next,|_,desired|Ok(desired.clone())).unwrap(),next);
        assert!(cfg.high_contrast);assert_eq!(cfg.ui_text_scale_pct,125);
        assert!(save_with(&mut cfg,before,next,|_,_|panic!("stale edit must not persist")).is_err());
    }
    #[test]
    fn w50_reader_save_preserves_unknown_legacy_json(){
        let mut cfg=AccessibilityConfig::from_json(r#"{"high_contrast":true,"ui_text_scale_pct":125,"future_reader_sibling":{"sentinel":7}}"#).unwrap();
        let before=cfg.reader_settings();let mut next=before;next.enabled=true;next.rate=24;
        assert_eq!(save_with(&mut cfg,before,next,|_,desired|Ok(desired.clone())).unwrap(),next);
        let raw:serde_json::Value=serde_json::from_str(&cfg.to_json_pretty().unwrap()).unwrap();
        assert_eq!(raw["future_reader_sibling"]["sentinel"],serde_json::json!(7));
        assert_eq!(raw["high_contrast"],serde_json::json!(true));
        assert_eq!(raw["ui_text_scale_pct"],serde_json::json!(125));
    }
    #[test]
    fn w52_reader_preference_boundary_retires_old_output_and_all_same_frame_offers() {
        use crate::bigpicture::focus::reader as arb;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        let scope = arb::Scope { owner: 1, login: 2, visit: 3, layer: arb::Layer::Page };
        let id = Id::new("reader-public-control-fixture");
        let stage = |ctx: &egui::Context| {
            arb::begin(ctx, true);
            arb::begin_layer(ctx, Some(scope));
            arb::offer_reader_label(ctx, id, true, "Public control");
            arb::select_with_scope(ctx, Some(scope), Some(id));
        };
        let mut pending = None;
        let current = || arb::Effect::Speak("Public control".to_owned());
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            stage(ctx);
            let effect = arb::end(ctx, true);
            assert_eq!(effect, current());
            pending = Some(effect);
        });
        textures.finish(&mut out);
        let mut passes = 0;
        let mut revoked = 0;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            passes += 1;
            stage(ctx);
            if ctx.current_pass_index() == 0 {
                revoke_reader_frame(ctx, || {
                    revoked += 1;
                    assert_eq!(pending.take(), Some(current()));
                });
                ctx.request_discard("synthetic reader preference change");
            }
            assert_eq!(arb::end(ctx, true), arb::Effect::None);
        });
        textures.finish(&mut out);
        assert_eq!((passes, revoked), (2, 1));
        assert!(pending.is_none());
        for expected in [current(), arb::Effect::None] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ctx = ui.ctx();
                stage(ctx);
                assert_eq!(arb::end(ctx, true), expected);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_access_speech_drain_panel_known_read_cannot_cross_wake_or_missing_frames(){
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let scope=Scope{viewport:ctx.viewport_id(),visit:9,since:17,in_game:false,wake:0,owner:None};
        let mut out = ctx.run_ui(egui::RawInput::default(),|ui|{
            set_status(ui.ctx(),scope,true);
            assert!(read_known(ui.ctx(),scope));
            assert!(!read_known(ui.ctx(),Scope{wake:1,..scope}));
        });
        textures.finish(&mut out);
        // Skip the actual settings paint; the old read must not serve a
        // later frame just because the same logical row/visit reappears.
        let mut out = ctx.run_ui(egui::RawInput::default(),|ui|{
            assert!(read_known(ui.ctx(),scope));
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(),|ui|{
            assert!(!read_known(ui.ctx(),scope));
        });
        textures.finish(&mut out);
    }
    #[test]
    fn w50_reader_panel_stamp_and_unknown_preference_revoke_root_permission(){
        let ctx=egui::Context::default();
        let scope=Scope{viewport:ctx.viewport_id(),visit:9,since:17,in_game:false,wake:0,owner:None};
        let other=Scope{visit:10,..scope};
        use crate::bigpicture::focus::reader::preference_read_known;
        assert!(preference_read_known(&ctx));
        set_status(&ctx,scope,true);
        assert!(read_known(&ctx,scope));
        assert!(!read_known(&ctx,other));
        assert!(preference_read_known(&ctx));
        set_status(&ctx,scope,false);
        assert!(!read_known(&ctx,scope));
        assert!(!preference_read_known(&ctx));
        // A cached enabled preference or the next menu paint must not
        // implicitly restore authority after failed explicit readback.
        let mut cfg=AccessibilityConfig::default();
        cfg.set_reader_settings(ReaderSettings{enabled:true,..Default::default()});
        assert!(cfg.reader_settings().enabled && !preference_read_known(&ctx));
        let id=Id::unique(("bp-set-row",ACCESSIBILITY,"disp-reader-enabled"));
        publish_label_map(&ctx,vec![(id,"Public controls".into())]);
        let map=Id::new(("w50-reader-accessibility-labels",ctx.viewport_id()));
        let (frame,pass,rows)=ctx.data(|d|d.get_temp::<(u64,u64,Vec<(Id,String)>)>(map)).unwrap();
        assert_eq!((frame,pass),(ctx.cumulative_frame_nr(),ctx.cumulative_pass_nr()));
        assert_eq!(rows,vec![(id,"Public controls".into())]);
        set_status(&ctx,scope,true);
        assert!(preference_read_known(&ctx));
    }
    #[test]
    fn w52_display_scale_reader_only_offers_the_visible_typed_control_and_current_value() {
        use crate::bigpicture::focus::reader as arb;
        let ctx = egui::Context::default();
        let scope = arb::Scope { owner: 1, login: 2, visit: 3, layer: arb::Layer::Page };
        let auto = ViewScalePreference::Auto { restore: 1.0 };
        let slider = |key: &str, kind, value: &str| {
            let pct = value.trim_end_matches('%').parse::<u8>().unwrap_or(100);
            let fraction = if kind == WideSliderKind::ViewScale {
                super::super::super::account::view_slider_fraction(f32::from(pct)/100.0)
            } else { (f32::from(pct)-100.0)/50.0 };
            use_wide_slider(choice(key, "private title", "private note", value.into(), false, false,
                step_act(|_,_,_,_| panic!("reader cannot change a preference"))),
                WideSlider { kind, steps: 6, enabled: true }, fraction)
        };
        for pct in [85_u8, 100, 115, 125, 130, 150] {
            let manual = ViewScalePreference::Manual(f32::from(pct) / 100.0);
            let draft = SettingsScalePreview { section:DISPLAY, frame:ctx.cumulative_frame_nr(), visit:3,
                owner:ScaleFocusOwner::ManualView, edit:ScaleEdit::View { expected:auto, next:manual }, deadline:None };
            let row = slider("gen-scale", WideSliderKind::ViewScale, &format!("{pct}%"));
            let (id, label) = display_scale_label(&row, Some(manual), 100, None, Some(draft)).unwrap();
            assert_eq!(id, ScaleFocusOwner::ManualView.row(DISPLAY));
            assert_eq!(label, format!("{} {pct}% · {}", t!("Interface size"), t!("Not saved")));
            assert!(display_scale_label(&row, Some(auto), 100, None, None).is_none());
            let save = action_row("disp-scale-save", icons::CHECK, "private", act(|_,_,_|{}));
            assert!(display_scale_label(&save, Some(manual), 100, None, Some(draft)).is_some());
            assert!(display_scale_label(&save, Some(manual), 100, None, None).is_none());
        }
        let auto_row = toggle("disp-auto-ui-scale", "private", "private", true, act(|_,_,_|{}));
        let (_, label) = display_scale_label(&auto_row, Some(auto), 100, Some(1.42), None).unwrap();
        assert!(label.contains("1.42") && label.contains("100%") && !label.contains("private"));
        let text = slider("disp-acc-text-scale", WideSliderKind::TextScale, "125%");
        let preview = SettingsScalePreview { section:DISPLAY, frame:ctx.cumulative_frame_nr(), visit:3,
            owner:ScaleFocusOwner::Text, edit:ScaleEdit::Text { expected:100, next:125 }, deadline:None };
        let (_, pending) = display_scale_label(&text, Some(auto), 125, None, Some(preview)).unwrap();
        assert_eq!(pending, format!("{} 125% · {}", t!("UI Text Scale"), t!("Not saved")));
        let cancel = action_row("disp-scale-cancel", icons::CHECK, "private", act(|_,_,_|{}));
        assert_eq!(display_scale_label(&cancel, Some(auto), 125, None, Some(preview)).unwrap().1, t!("Cancel preview"));
        assert!(display_scale_label(&cancel, Some(auto), 100, None, None).is_none());
        let (id,label) = display_scale_label(&text, Some(auto), 125, None, None).unwrap();
        assert_eq!(label, format!("{} 125%", t!("UI Text Scale")));
        assert!(display_scale_label(&text, Some(auto), 100, None, None).is_none());
        for row in [slider("disp-brightness", WideSliderKind::Brightness, "125%"),
            slider("gen-scale", WideSliderKind::ViewScale, "private"),
            slider("gen-scale", WideSliderKind::TextScale, "125%")]
        {
            assert!(display_scale_label(&row, Some(ViewScalePreference::Manual(1.25)), 125, None, None).is_none());
        }
        for visible in [false, true] {
            let pass = egui::Context::default();
            arb::begin(&pass, true);
            arb::begin_layer(&pass, Some(scope));
            publish_label_map(&pass, vec![(id, label.clone())]);
            arb::offer_accessibility(&pass, id, visible);
            arb::select_with_scope(&pass, Some(scope), Some(id));
            assert_eq!(arb::end(&pass, true), if visible { arb::Effect::Speak(label.clone()) } else { arb::Effect::None });
        }
    }

    #[test]
    fn w52_accessibility_reader_text_preview_tracks_real_value_and_retired_controls() {
        let mut cfg = AccessibilityConfig::default();
        cfg.ui_text_scale_pct = 100;
        let slider = |value:u8, kind| use_wide_slider(
            choice("disp-acc-text-scale", "private fixture", "private note", format!("{value}%"), false, false,
                step_act(|_,_,_,_| panic!("reading never changes text scale"))),
            WideSlider { kind, steps: 6, enabled: true }, (f32::from(value)-100.0)/50.0);
        let save = action_row("disp-scale-save", icons::CHECK, "private fixture", act(|_,_,_|{}));
        let cancel = action_row("disp-scale-cancel", icons::X, "private fixture", act(|_,_,_|{}));
        let name = t!("UI Text Scale");
        for value in [100_u8, 125, 150] {
            let row = slider(value, WideSliderKind::TextScale);
            let draft = (value != 100).then_some((100,value));
            let (id,label) = public_row_label(&row,&cfg,false,value,draft,None).unwrap();
            assert_eq!(id,Id::unique(("bp-set-row",ACCESSIBILITY,"disp-acc-text-scale")));
            let expected = if draft.is_some() {
                format!("{name} {value}% · {}",t!("Not saved"))
            } else { format!("{name} {value}%") };
            assert_eq!(label,expected);
            assert_eq!(public_row_label(&save,&cfg,false,value,draft,None).is_some(),draft.is_some());
            assert_eq!(public_row_label(&cancel,&cfg,false,value,draft,None).is_some(),draft.is_some());
            if value != 100 {
                assert!(public_row_label(&row,&cfg,false,value,None,None).is_none());
                assert!(public_row_label(&row,&cfg,false,value,Some((115,value)),None).is_none());
            }
        }
        assert!(public_row_label(&slider(125,WideSliderKind::ViewScale), &cfg,false,125,Some((100,125)),None).is_none());
        assert!(public_row_label(&slider(100,WideSliderKind::TextScale), &cfg,false,125,Some((100,125)),None).is_none());
        assert!(public_row_label(&save,&cfg,false,125,Some((115,125)),None).is_none());
    }

    #[test]
    fn m28g_accessibility_reader_rejects_stale_toggle_language_and_text_thumb() {
        let scope=Scope{viewport:egui::ViewportId::ROOT,visit:1,since:2,in_game:false,wake:0,owner:None};
        let mut cfg=AccessibilityConfig::default();
        let mut prefs=cfg.reader_settings();
        prefs.enabled=true;
        prefs.language=ReaderLanguage::French;
        cfg.set_reader_settings(prefs);
        for (key,expected) in [("disp-reader-enabled",true),("disp-acc-high-contrast",false),
            ("disp-acc-reduced-motion",true)] {
            let mut row=toggle(key,"synthetic","",expected,act(|_,_,_|{}));
            assert!(public_row_label(&row,&cfg,true,100,None,None).is_some());
            if let Row::Toggle{on,..}=&mut row{*on=!*on;}
            assert!(public_row_label(&row,&cfg,true,100,None,None).is_none());
            if let Row::Toggle{on,enabled,..}=&mut row{*on=expected;*enabled=false;}
            assert!(public_row_label(&row,&cfg,true,100,None,None).is_none());
        }
        let mut language=language_row(prefs,scope);
        assert!(public_row_label(&language,&cfg,true,100,None,None).is_some());
        if let Row::Choice{step,..}=&mut language{step.menu.as_mut().unwrap().selected=Some(0);}
        assert!(public_row_label(&language,&cfg,true,100,None,None).is_none());
        let mut text=use_wide_slider(choice("disp-acc-text-scale","","","125%".into(),false,false,
            step_act(|_,_,_,_|{})),WideSlider{kind:WideSliderKind::TextScale,steps:6,enabled:true},0.5);
        assert!(public_row_label(&text,&cfg,true,125,Some((100,125)),None).is_some());
        assert!(display_scale_label(&text,None,125,None,None).is_some());
        for fraction in [None,Some(f32::NAN),Some(0.0),Some(0.8)] {
            if let Row::Choice{slider_fraction,..}=&mut text{*slider_fraction=fraction;}
            assert!(public_row_label(&text,&cfg,true,125,Some((100,125)),None).is_none());
            assert!(display_scale_label(&text,None,125,None,None).is_none());
        }
    }

    #[test]
    fn w52_reader_mono_uses_only_visible_toggle_readback_and_public_name() {
        use crate::bigpicture::focus::reader as focus_reader;
        let cfg = AccessibilityConfig::default();
        let key = "disp-acc-mono-audio";
        let id = Id::unique(("bp-set-row", ACCESSIBILITY, key));
        let scope = focus_reader::Scope { owner: 1, login: 2, visit: 3, layer: focus_reader::Layer::Page };
        for (enabled, on, visible) in [(true, true, true), (true, false, true),
            (false, false, true), (false, true, true), (true, true, false)]
        {
            let ctx = egui::Context::default();
            let row = toggle_enabled(key, "private fixture", "untrusted note", on, enabled,
                act(|_, _, _| panic!("focus must never change audio routing")));
            let entry = public_row_label(&row, &cfg, false, 125, None, None).unwrap();
            assert_eq!(entry.0, id);
            // Exercise the retained-pass arbiter only. No backend or speech worker.
            focus_reader::begin(&ctx, true);
            focus_reader::begin_layer(&ctx, Some(scope));
            publish_label_map(&ctx, vec![entry]);
            focus_reader::offer_accessibility(&ctx, id, visible);
            focus_reader::select_with_scope(&ctx, Some(scope), Some(id));
            let expected = if !visible {
                focus_reader::Effect::None
            } else if enabled {
                focus_reader::Effect::Speak(format!("{} {}", t!("Mono Audio"), on_off(on)))
            } else {
                focus_reader::Effect::Speak(t!("Mono Audio").to_owned())
            };
            assert_eq!(focus_reader::end(&ctx, true), expected);
        }
        let wrong_kind = action_row(key, icons::REFRESH, "private fixture", act(|_, _, _| {}));
        assert!(public_row_label(&wrong_kind, &cfg, false, 125, None, None).is_none());
        let unknown = toggle("disp-acc-mono-audio-private", "private fixture", "", true, act(|_, _, _| {}));
        assert!(public_row_label(&unknown, &cfg, false, 125, None, None).is_none());
    }

    #[test]
    fn w52_reader_filter_uses_only_matching_public_feedback_and_visible_choice() {
        use accessibility::ColorblindFilterMode as Mode;
        use FilterOutputFeedback as Status;
        let mut cfg = AccessibilityConfig::default();
        let key = "disp-acc-colorblind";
        let id = Id::unique(("bp-set-row", ACCESSIBILITY, key));
        let make_row = |mode: Mode, note: &str| choice(key, "private fixture", note,
            mode.label(i18n::language()).to_owned(), false, false,
            menu_step(Mode::ALL.map(|m| m.label(i18n::language())),
                Mode::ALL.iter().position(|candidate| *candidate == mode),
                |_,_,_,_| panic!("reader never edits filter")));
        let base = |mode: Mode| format!("{} {}", t!("Colorblind Filter"), mode.label(i18n::language()));
        for (mode, feedback) in [
            (Mode::None, None),
            (Mode::Protanopia, Some(Status::HdrPaused)),
            (Mode::Protanopia, Some(Status::ProtectionOnly)),
            (Mode::Protanopia, Some(Status::Unconfirmed)),
            (Mode::Deuteranopia, Some(Status::DirectScanoutPaused)),
            (Mode::Tritanopia, Some(Status::Approximate)),
        ] {
            cfg.colorblind_mode = mode;
            let row = make_row(mode, filter_row_note(feedback));
            let (actual_id, label) = public_row_label(&row, &cfg, false, 125, None, feedback).unwrap();
            let expected = feedback.map_or_else(|| base(mode), |f| format!("{} · {}", base(mode), f.reason()));
            assert_eq!((actual_id, label.clone()), (id, expected.clone()));
            // The ordinary final-focus arbiter alone may speak this public
            // label. Construction and a clipped/covered control do not speak.
            use crate::bigpicture::focus::reader as focus_reader;
            let scope = focus_reader::Scope { owner: 1, login: 2, visit: 3, layer: focus_reader::Layer::Page };
            for visible in [true, false] {
                let ctx = egui::Context::default();
                focus_reader::begin(&ctx, true);
                focus_reader::begin_layer(&ctx, Some(scope));
                publish_label_map(&ctx, vec![(id, label.clone())]);
                focus_reader::offer_accessibility(&ctx, id, visible);
                focus_reader::select_with_scope(&ctx, Some(scope), Some(id));
                assert_eq!(focus_reader::end(&ctx, true), if visible {
                    focus_reader::Effect::Speak(expected.clone())
                } else { focus_reader::Effect::None });
            }
            let mut stale = make_row(mode, filter_row_note(feedback));
            if let Row::Choice { step, .. } = &mut stale {
                step.menu.as_mut().unwrap().selected = Some((Mode::ALL.iter().position(|m| *m == mode).unwrap() + 1) % Mode::ALL.len());
            }
            assert!(public_row_label(&stale, &cfg, false, 125, None, feedback).is_none());
            assert!(public_row_label(&make_row(mode, "private provider data"), &cfg, false, 125, None, feedback).is_none());
            if mode != Mode::None {
                assert!(public_row_label(&make_row(Mode::None, filter_row_note(feedback)), &cfg, false, 125, None, feedback).is_none());
                assert!(public_row_label(&row, &cfg, false, 125, None, None).is_none());
            }
        }
        cfg.colorblind_mode = Mode::Tritanopia;
        cfg.colorblind_strength = 0.0;
        let zero = make_row(Mode::Tritanopia, filter_zero_strength_note());
        let spoken = format!("{} · {}", base(Mode::Tritanopia), filter_zero_strength_note());
        assert_eq!(public_row_label(&zero, &cfg, false, 125, None, None), Some((id, spoken.clone())));
        use crate::bigpicture::focus::reader as focus_reader;
        let scope = focus_reader::Scope { owner: 1, login: 2, visit: 3, layer: focus_reader::Layer::Page };
        for visible in [true, false] {
            let ctx = egui::Context::default();
            focus_reader::begin(&ctx, true);
            focus_reader::begin_layer(&ctx, Some(scope));
            publish_label_map(&ctx, vec![(id, spoken.clone())]);
            focus_reader::offer_accessibility(&ctx, id, visible);
            focus_reader::select_with_scope(&ctx, Some(scope), Some(id));
            assert_eq!(focus_reader::end(&ctx, true), if visible {
                focus_reader::Effect::Speak(spoken.clone())
            } else { focus_reader::Effect::None });
        }
        let general = make_row(Mode::Tritanopia, filter_row_note(None));
        assert!(public_row_label(&general, &cfg, false, 125, None, None).is_none());
        assert!(public_row_label(&zero, &cfg, false, 125, None, Some(Status::Approximate)).is_none());
        let restore = action_row(RESTORE_FILTER_STRENGTH_ROW, icons::REFRESH,
            restore_filter_strength_label(), act(|_, _, _| panic!("reader never edits strength")));
        let restore_id = Id::unique(("bp-set-row", ACCESSIBILITY, RESTORE_FILTER_STRENGTH_ROW));
        assert_eq!(public_row_label(&restore, &cfg, false, 125, None, None),
            Some((restore_id, restore_filter_strength_label().into())));
        let wrong_restore = action_row(RESTORE_FILTER_STRENGTH_ROW, icons::REFRESH,
            "private fixture", act(|_, _, _| {}));
        assert!(public_row_label(&wrong_restore, &cfg, false, 125, None, None).is_none());
        cfg.colorblind_strength = accessibility::DEFAULT_COLORBLIND_STRENGTH;
        assert!(public_row_label(&zero, &cfg, false, 125, None, None).is_none());
        assert!(public_row_label(&restore, &cfg, false, 125, None, None).is_none());

        cfg.colorblind_mode = Mode::None;
        let wrong = make_row(Mode::None, filter_row_note(Some(Status::HdrPaused)));
        assert!(public_row_label(&wrong, &cfg, false, 125, None, Some(Status::HdrPaused)).is_none());
        let wrong = action_row(key, icons::REFRESH, "private fixture", act(|_,_,_| {}));
        assert!(public_row_label(&wrong, &cfg, false, 125, None, None).is_none());
    }

    #[test]
    fn w50_reader_public_keys_are_explicit_and_never_accept_private_strings(){
        let cfg=AccessibilityConfig::default();
        for key in ["disp-acc-text-scale","disp-acc-high-contrast","disp-acc-reduced-motion","disp-acc-colorblind",
            "disp-scale-save","disp-scale-cancel","disp-reader-enabled","disp-reader-volume","disp-reader-rate","disp-reader-pitch",
            LANGUAGE_ROW]{
            assert!(label_for_key(key,&cfg,false,125).is_some());
        }
        for key in ["account-name","chat-message","osk-input","pin","password","game-title","disp-reader-private",
            "disp-reader-volume-secret","disp-reader-language-secret","arbitrary text"]{
            assert!(label_for_key(key,&cfg,false,125).is_none());
        }
    }
}

#[cfg(test)]
mod m56j_reader_scale_receipt_tests {
    use super::*;

    #[test]
    fn failed_reader_edit_distinguishes_cold_absence_from_an_observed_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accessibility.json");
        let cold = AccessibilityConfig::default();
        let before = cold.reader_settings();
        let mut next = before;
        next.enabled = !before.enabled;
        let read = |first| display_ergonomics::read_accessibility_preferences_at(&path, first, false);
        let failed = persist_reader_edit_with_recheck(&cold, before, next,
            || read(true), || read(false), |_, _| Err(std::io::ErrorKind::PermissionDenied.into()));
        assert!(failed.failed_write && failed.confirmed.is_none());
        assert!(!path.exists());

        std::fs::write(&path, br#"{"ui_text_scale_pct":145,"ui_view_scale":{"manual":1.35}}"#).unwrap();
        let cached = read(false).unwrap();
        let failed = persist_reader_edit_with_recheck(&cached, before, next,
            || read(false), || read(false), |expected, _| {
                assert_eq!(expected, &cached);
                // A separate, genuine update lands while this edit is rejected.
                std::fs::write(&path, br#"{"ui_text_scale_pct":100,"future":7}"#)?;
                Err(std::io::ErrorKind::WouldBlock.into())
            });
        assert!(failed.failed_write);
        let observed = failed.confirmed.unwrap();
        assert_eq!(observed.ui_text_scale_pct, 100);
        assert_eq!(observed.ui_view_scale, None);
        assert_eq!(observed.reader_settings(), before);
        let json: serde_json::Value = serde_json::from_str(&observed.to_json_pretty().unwrap()).unwrap();
        assert_eq!(json["future"], 7);
    }
}
