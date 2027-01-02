//! Native same-device menu entered from the Controller Overview gear.
//! The selected endpoint is a witness for navigation, not a write grant.
use crate::{app::SteamApp,bigpicture::{BigPicture,Frame,Page,Playback,focus::{Place,Scroller},input::Press,paint}};
use client::pads::NativeEndpoint;
use egui::{Color32,Context,Id,Rect,Ui,pos2,vec2};
use i18n::t;
use model::AppId;
use ui::widgets as w;
use super::{controller_view,ControllerCalibrationVisit};
use crate::bigpicture::steam_ui::controller::OverviewDeviceGear;

#[derive(Clone)]
pub(super) struct Origin {
    view:controller_view::ViewOrigin,
    visit:ControllerCalibrationVisit,
    page_epoch:u64,
    viewport:egui::ViewportId,
    endpoint:NativeEndpoint,
    device_name:String,
    mutable:bool,
}
// Label/slot changes cannot transfer or retire an otherwise identical live
// connection. The current roster paints the label, never the captured ticket.
impl PartialEq for Origin {
    fn eq(&self, other: &Self) -> bool {
        self.view == other.view && self.visit == other.visit && self.page_epoch == other.page_epoch
            && self.viewport == other.viewport && self.endpoint == other.endpoint
            && self.mutable == other.mutable
    }
}
impl Eq for Origin {}

impl Origin {
    fn app(&self)->AppId {self.visit.app}
    fn same_page(&self,bp:&BigPicture)->bool {
        bp.page()==Page::Controller(self.app()) && bp.page_focus_epoch==self.page_epoch
            && bp.page_since.to_bits()==self.visit.opened
    }
    fn current(&self,bp:&BigPicture,ctx:&Context,app:&SteamApp)->bool {
        let source=ctx.data(|d|d.get_temp::<crate::odin_resume::Input>(Id::NULL));
        let wake=source.as_ref().map(crate::odin_resume::Input::stamp);
        self.visit.wake==wake && !source.as_ref().zip(wake).is_some_and(|(source,stamp)|!source.accepts(stamp))
            && self.same_page(bp) && self.viewport==ctx.viewport_id()
            && !app.demo && !app.exiting && app.state.online()
            && app.state.phase==client::state::Phase::LoggedIn
            && app.state.steam_id==self.visit.owner && app.state.launch_epoch==self.visit.actor_login
            && app.qam_identity_epochs().0==self.visit.login
            && self.visit.playing_revision==super::running_calibration_revision(
                bp.playback,app.state.playing,app.state.playing_revision,self.app())
            && (self.visit.playing_revision.is_some() || (bp.playback==Playback::Idle
                && app.state.playing.is_none() && app.state.launching.is_none()))
    }
}

pub(super) fn origin(bp:&BigPicture,ui:&Ui,f:&Frame,app:AppId,
    observed:Option<&client::DetectionSnapshot>,can_edit:bool)->Option<Origin>
{
    if !can_edit || !foreground(bp) || !super::controller_calibration_visible(bp,ui)
        || !f.app.state.online() {return None;}
    #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
    {let _=(f,app,observed);None}
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    {
        let observed=observed?;
        let endpoint=super::controller_layout::overview_selected_endpoint(bp,observed)?;
        let mut rows=observed.controllers.iter().enumerate().filter(|(_,p)|
            client::pads::native_edit_endpoint(p).as_ref()==Some(&endpoint));
        let (index,device)=rows.next()?;
        if rows.next().is_some() || !device.name.chars().any(|c| !c.is_control() && !c.is_whitespace()){
            return None;
        }
        let visit=super::controller_calibration_context(bp,ui,f.app,app)?;
        let view=controller_view::live_origin(bp,ui,f,app)?;
        let mutable=visit.playing_revision.is_none() && !bp.in_game() && bp.playback==Playback::Idle
            && !f.app.state.download_held(app);
        let device_name=crate::bigpicture::steam_ui::controller::roster_device_labels(observed)
            .into_iter().nth(index)?;
        Some(Origin{view,visit,page_epoch:bp.page_focus_epoch,viewport:ui.ctx().viewport_id(),
            endpoint,device_name,mutable})
    }
}

#[derive(Clone,Copy,Debug,PartialEq,Eq,Hash)]
enum Choice {Mapping,Preferences,SteamInput,Calibration,Back}
fn row_id(proof:Id,choice:Choice)->Id{proof.with(choice)}
fn foreground(bp:&BigPicture)->bool{
    bp.is_steam_skin()&&bp.active&&bp.menu.is_none()&&bp.quick_access.is_none()
        && !bp.launch_dialog&&!bp.launch_modal_owns_input()&&!bp.osk_open()
        && !bp.pin_modal_open()&&!bp.is_lock_screen_active()&&!bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open()&&!bp.guide_chord_sheet&&bp.game_gear_menu.is_none()
        && bp.library_filter_drawer.is_none()&&bp.shortcut_picker.is_none()
}

struct Active {
    origin:Origin,
    proof:Id,
    context:Context,
    opened_frame:u64,
    scroll:Scroller,
}

struct Tracker<T> {current:Option<T>,serial:u64,changed_frame:u64}
impl<T> Default for Tracker<T>{fn default()->Self{Self{current:None,serial:0,changed_frame:0}}}
impl<T:Clone+Eq> Tracker<T>{
    fn present(&mut self,origin:Option<&T>,frame:u64)->Option<u64>{
        if self.current.as_ref()!=origin {
            self.serial=self.serial.checked_add(1)?;
            self.current=origin.cloned();
            self.changed_frame=frame;
        }
        // A second pass in the replacement frame isn't a confirmed new target.
        (self.current.is_some() && frame>self.changed_frame).then_some(self.serial)
    }
}

#[derive(Default)]
pub(in crate::bigpicture) struct State {
    observed:Tracker<Origin>,
    active:Option<Active>,
    closed:Option<(Context,u64,AppId,u64)>,
    preset:Option<PresetReturn>,
}

// Only the native gear's preset gets this witness. The stored comparison
// captures the entire NativeEndpoint; display names and slot numbers are
// deliberately not credentials. The passive reader runs only on dismissal.
struct PresetReturn {
    proof:Id,
    visit:ControllerCalibrationVisit,
    parent_epoch:u64,
    viewport:egui::ViewportId,
    child:(u64,u64),
    checked_frame:u64,
    same_endpoint:Box<dyn Fn(&BigPicture,&Context)->bool + Send + Sync>,
}

fn open_preset<T:PartialEq + Send + Sync + 'static>(
    bp:&mut BigPicture,ui:&mut Ui,visit:ControllerCalibrationVisit,parent_epoch:u64,
    viewport:egui::ViewportId,proof:Id,now:f64,endpoint:T,
    selected:impl Fn(&BigPicture,&Context)->Option<T> + Send + Sync + 'static,
) {
    if visit.owner==0 || visit.actor_login==0 || visit.login==0
        || bp.page()!=Page::Controller(visit.app) || bp.page_focus_epoch!=parent_epoch
        || bp.page_since.to_bits()!=visit.opened || ui.ctx().viewport_id()!=viewport { return; }
    crate::bigpicture::steam_ui::game_menus::open_device_preferences_from_controller(
        bp,ui,visit.owner,visit.app,now,proof);
    let child=(bp.page_focus_epoch,bp.page_since.to_bits());
    if bp.page()!=Page::GameManage(visit.app) || bp.stack.iter().rev().nth(1)!=Some(&Page::Controller(visit.app))
        || child!=(parent_epoch.wrapping_add(1),now.to_bits()) { return; }
    bp.settings.controller_device_menu.preset=Some(PresetReturn {
        proof,visit,parent_epoch,viewport,child,checked_frame:ui.ctx().cumulative_frame_nr(),
        same_endpoint:Box::new(move |bp,ctx| selected(bp,ctx).as_ref()==Some(&endpoint)),
    });
}

fn preset_child_matches(bp:&BigPicture,ctx:&Context,w:&PresetReturn)->bool {
    bp.page()==Page::GameManage(w.visit.app) && bp.stack.iter().rev().nth(1)==Some(&Page::Controller(w.visit.app))
        && (bp.page_focus_epoch,bp.page_since.to_bits())==w.child && w.child.0==w.parent_epoch.wrapping_add(1)
        && ctx.viewport_id()==w.viewport && foreground(bp) && crate::bigpicture::handoff::focused(ctx)
        && !bp.manage.confirm_uninstall && bp.manage.cleanup_plan.is_none() && bp.manage.beta_preview.is_none()
        && bp.manage.dlc_plan.is_none() && bp.manage.launch.is_none()
}

fn refresh_preset(bp:&mut BigPicture,ctx:&Context,session:Option<(model::SteamId,u64,u64)>,
    wake:Option<crate::odin_resume::InputStamp>,uncovered:bool) {
    let Some(w)=bp.settings.controller_device_menu.preset.as_ref() else { return; };
    if !uncovered || !preset_child_matches(bp,ctx,w) || session!=Some((w.visit.owner,w.visit.actor_login,w.visit.login))
        || wake!=w.visit.wake {
        bp.settings.controller_device_menu.preset=None;
    } else if let Some(w)=bp.settings.controller_device_menu.preset.as_mut() {
        w.checked_frame=ctx.cumulative_frame_nr();
    }
}

pub(in crate::bigpicture) fn preset_visit_current(bp:&BigPicture,ctx:&Context,
    owner:model::SteamId,app:AppId,proof:Id)->bool {
    bp.settings.controller_device_menu.preset.as_ref().is_some_and(|w|
        w.proof==proof && w.visit.owner==owner && w.visit.app==app && w.checked_frame==ctx.cumulative_frame_nr()
            && preset_child_matches(bp,ctx,w))
}

pub(in crate::bigpicture) fn take_preset_return(bp:&mut BigPicture,ctx:&Context,
    owner:model::SteamId,app:AppId,proof:Id)->Option<Id> {
    if !preset_visit_current(bp,ctx,owner,app,proof) { return None; }
    let w=bp.settings.controller_device_menu.preset.take()?;
    Some(close_focus_target(app,true,(w.same_endpoint)(bp,ctx)))
}

pub(in crate::bigpicture) fn is_open(bp:&BigPicture)->bool{
    bp.settings.controller_device_menu.active.is_some()
}

pub(super) fn present(bp:&mut BigPicture,ctx:&Context,origin:Option<&Origin>)->Option<OverviewDeviceGear>{
    let serial=bp.settings.controller_device_menu.observed.present(origin,ctx.cumulative_frame_nr());
    let origin=origin?;
    let Some(serial)=serial else { ctx.request_repaint(); return None; };
    let proof=Id::unique(("controller-device-gear",origin.app(),origin.page_epoch,origin.viewport,serial));
    Some(if origin.mutable {OverviewDeviceGear::Settings(proof)} else {OverviewDeviceGear::ReadOnly(proof)})
}
fn fenced(bp:&BigPicture,ctx:&Context)->bool{
    bp.settings.controller_device_menu.closed.as_ref().is_some_and(|(viewport,frame,app,epoch)|
        viewport.viewport_id()==ctx.viewport_id() && *frame==ctx.cumulative_frame_nr()
        && bp.page()==Page::Controller(*app) && bp.page_focus_epoch==*epoch)
}
fn restore_focus(bp:&mut BigPicture,target:Id,scroll:Scroller){
    *bp.scroller("page")=scroll;
    bp.focus.current=Some(target);
    bp.focus.by_pointer=false;
    bp.focus.moved=true;
    bp.focus.take_press();
    bp.preferred=Some(target);
}
#[cfg(test)]
fn restore_gear(bp:&mut BigPicture,app:AppId,scroll:Scroller){
    restore_focus(bp,crate::bigpicture::steam_ui::controller::settings_id(app),scroll);
}
const fn retire_restore_policy(
    uncovered: bool,
    foreground: bool,
    same_page: bool,
    same_origin: bool,
) -> (bool, bool) {
    let restore = uncovered && foreground && same_page;
    (restore, restore && same_origin)
}
fn close_focus_target(app: AppId, allow_gear: bool, endpoint_eligible: bool) -> Id {
    if allow_gear && endpoint_eligible {
        crate::bigpicture::steam_ui::controller::settings_id(app)
    } else {
        crate::bigpicture::steam_ui::controller::choose_layout_id(app)
    }
}
// The same final observation owns both the return target and whether the
// witnessed edge can enter a child. A replaced endpoint must do neither.
fn close_keeps_endpoint<T: PartialEq>(allow_gear: bool, opened: &T, selected: Option<&T>) -> bool {
    allow_gear && selected == Some(opened)
}
fn close_with_gear(bp:&mut BigPicture,restore:bool,allow_gear:bool)->Option<bool>{
    let active=bp.settings.controller_device_menu.active.take()?;
    let same=active.origin.same_page(bp);
    let retained = if same && restore {
        let app = active.origin.app();
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        let selected = allow_gear.then(||
            super::controller_layout::overview_selected_endpoint(bp,&client::poll_controllers())).flatten();
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        let selected: Option<NativeEndpoint> = None;
        let retained = close_keeps_endpoint(allow_gear, &active.origin.endpoint, selected.as_ref());
        let target = close_focus_target(app, allow_gear, retained);
        restore_focus(bp,target,active.scroll);
        retained
    } else {
        false
    };
    let ctx=active.context;
    let frame=ctx.cumulative_frame_nr();
    bp.settings.controller_device_menu.closed=Some((ctx.clone(),frame,active.origin.app(),active.origin.page_epoch));
    ctx.request_repaint();
    Some(retained)
}
fn close(bp:&mut BigPicture,restore:bool)->bool{
    close_with_gear(bp,restore,true).is_some()
}

pub(in crate::bigpicture) fn handle_direct_back(bp:&mut BigPicture)->bool{
    if !foreground(bp)||!matches!(bp.page(),Page::Controller(_)){return false;}
    if let Some(active)=&bp.settings.controller_device_menu.active {
        if !active.origin.same_page(bp){return false;}
        if active.opened_frame==active.context.cumulative_frame_nr(){return true;}
        return close(bp,true);
    }
    bp.settings.controller_device_menu.closed.as_ref().is_some_and(|(ctx,_,_,_)|fenced(bp,ctx))
}

/// ROOT owns all original batch edges until the menu has been retired.
/// A newly covered or changed visit cannot keep the old endpoint alive.
pub(in crate::bigpicture) fn capture(bp:&mut BigPicture,ctx:&Context,app:&SteamApp,
    presses:&mut Vec<(Press,bool)>,uncovered:bool)->bool
{
    if bp.settings.controller_device_menu.preset.is_some() {
        // ROOT supplies the live account before physical B / keyboard Esc,
        // including the frame before the Properties picker is first painted.
        let source=ctx.data(|d| d.get_temp::<crate::odin_resume::Input>(Id::NULL));
        let wake=source.as_ref().map(crate::odin_resume::Input::stamp);
        let valid=source.as_ref().zip(wake).is_none_or(|(s,stamp)|s.accepts(stamp));
        let session=(!app.demo && !app.exiting && !app.login.cancelling && app.login.signing_in.is_none()
            && !bp.in_game() && bp.playback==Playback::Idle && app.state.playing.is_none() && app.state.launching.is_none()
            && app.state.online() && app.state.phase==client::state::Phase::LoggedIn)
            .then(||(app.state.steam_id,app.state.launch_epoch,app.qam_identity_epochs().0));
        refresh_preset(bp,ctx,session,wake,uncovered && valid);
    }
    if fenced(bp,ctx)&&uncovered{presses.clear();return true;}
    let Some(active)=bp.settings.controller_device_menu.active.as_ref() else {
        if !matches!(bp.page(),Page::Controller(_)){bp.settings.controller_device_menu.observed.current=None;}
        return false;
    };
    let same=active.origin.current(bp,ctx,app);
    let same_page=active.origin.same_page(bp);
    let fg=foreground(bp);
    if !uncovered || !fg || !crate::bigpicture::handoff::focused(ctx) || !same {
        let (restore, allow_gear) = retire_restore_policy(uncovered, fg, same_page, same);
        let _ = close_with_gear(bp, restore, allow_gear);
        bp.settings.controller_device_menu.observed.current=None;
        if uncovered && fg && same {presses.clear();return true;}
        // A higher modal or different actual page has its own owner/fence.
        if uncovered && fg && !same && matches!(bp.page(),Page::Controller(_)){
            presses.clear();return true;
        }
        return false;
    }
    if active.opened_frame==ctx.cumulative_frame_nr(){presses.clear();return true;}
    if let Some(edge)=presses.iter().find(|(p,_)|matches!(p,Press::Guide|Press::QuickAccess)).copied(){
        close(bp,true);
        presses.clear();presses.push(edge);
        return true;
    }
    if presses.iter().any(|(p,_)|*p==Press::B)||ctx.input(|i|i.key_pressed(egui::Key::Escape)){
        close(bp,true);
        presses.clear();
        return true;
    }
    if presses.len()!=1 {presses.retain(|(p,_)|matches!(p,Press::Move(_)|Press::Scroll(_)));}
    else {presses.retain(|(p,_)|matches!(p,Press::Move(_)|Press::Scroll(_)|Press::A));}
    true
}

pub(super) fn open(bp:&mut BigPicture,ui:&Ui,f:&Frame,origin:Origin,proof:Id)->bool{
    if !foreground(bp)||!origin.current(bp,ui.ctx(),f.app)
        || !super::controller_calibration_visible(bp,ui)
        || !crate::bigpicture::steam_ui::controller::axis_review_input_live(ui)||is_open(bp)||fenced(bp,ui.ctx())
        || present(bp,ui.ctx(),Some(&origin)).map(OverviewDeviceGear::proof)!=Some(proof)
        || controller_view::live_origin(bp,ui,f,origin.app()).as_ref()!=Some(&origin.view){return false;}
    // Revalidate with the existing current live inventory and exact producer.
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    if super::controller_layout::overview_selected_endpoint(bp,&client::poll_controllers()).as_ref()!=Some(&origin.endpoint){
        return false;
    }
    let scroll=*bp.scroller("page");
    *bp.scroller("page")=Default::default();
    let ctx=ui.ctx();
    let first=if origin.mutable{Choice::Mapping}else{Choice::Calibration};
    bp.settings.controller_device_menu.active=Some(Active{origin,proof,context:ctx.clone(),
        opened_frame:ctx.cumulative_frame_nr(),scroll});
    bp.focus.current=Some(row_id(proof,first));
    bp.focus.by_pointer=false;
    bp.focus.take_press();
    bp.preferred=bp.focus.current;
    ctx.request_repaint();
    true
}

fn label(choice:Choice)->&'static str{
    match choice{
        Choice::Mapping=>t!("Edit Layout"),
        Choice::Preferences=>t!("Device emulation preset"),
        Choice::SteamInput=>t!("Steam Input"),
        Choice::Calibration=>t!("Calibration"),
        Choice::Back=>t!("Back"),
    }
}

fn row(bp:&mut BigPicture,ui:&Ui,s:f32,dim:Color32,proof:Id,choice:Choice,enabled:bool,
    left:f32,y:f32,width:f32,clip:Rect)->(f32,bool){
    let p=ui.painter().with_clip_rect(clip);
    let mut job=egui::text::LayoutJob::simple(label(choice).to_owned(),w::font(19.0*s),
        Color32::WHITE,(width-24.0*s).max(1.0));
    job.wrap.break_anywhere=true;
    let galley=p.layout_job(job);
    let height=(48.0*s).max(galley.size().y+18.0*s).max(paint::MIN_HIT_TARGET_PX);
    let rect=Rect::from_min_size(pos2(left,y),vec2(width,height));
    let id=row_id(proof,choice);
    let visible=enabled&&clip.contains_rect(rect);
    let hit=bp.focus.item(ui,id,rect,if visible{clip}else{Rect::NOTHING},Place::Page);
    let clicked=hit.response.as_ref().is_some_and(|r|r.clicked_by(egui::PointerButton::Primary));
    let witnessed=crate::bigpicture::steam_ui::controller::device_menu_row_witness(ui,id,rect,clip,proof,visible,clicked);
    p.rect_filled(rect,0.0,if hit.focused&&enabled{Color32::from_rgb(56,80,105)}else{Color32::from_rgb(44,48,54)});
    p.galley(pos2(left+12.0*s,rect.center().y-galley.size().y*0.5),galley,
        if enabled{Color32::WHITE}else{dim});
    if hit.focused&&enabled{bp.focus.ring_around(rect,0.0);}
    (rect.bottom()+6.0*s,witnessed&&hit.activated&&!bp.focus.moved&&bp.focus.last_dir.is_none())
}

// The gear never asks for the global passive route: it has an already
// revalidated, mandatory endpoint ticket.
pub(super) fn open_calibration<E: Clone + Send + Sync + 'static>(
    bp: &mut BigPicture, ui: &Ui, now: f64, owner: model::SteamId, app: AppId,
    target: super::controller_stick_feed::ReadOnlyStickTarget<E>,
    context: impl FnOnce(&BigPicture) -> Option<ControllerCalibrationVisit>,
) {
    super::open_controller_calibration(bp, ui, now, owner, app, Some(target), context);
}

#[cfg(test)]
pub(super) fn draw_calibration_choice_for_test(bp: &mut BigPicture, ui: &Ui, scale: f32, view: Rect) -> bool {
    let proof = Id::new("fixture-device-gear");
    let id = row_id(proof, Choice::Calibration);
    bp.focus.current = Some(id);
    bp.focus.begin(ui, None, false);
    let (_, accepted) = row(bp, ui, scale, Color32::GRAY, proof, Choice::Calibration,
        true, 24.0, 12.0, 350.0, view);
    bp.focus.end(&[id], id);
    accepted
}

pub(super) fn page(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame,top:f32,game:AppId,
    current:Option<&Origin>)->Option<f32>
{
    let ctx=ui.ctx().clone();
    if fenced(bp,&ctx){return Some(f.view.height());}
    let active=bp.settings.controller_device_menu.active.as_ref()?;
    if current!=Some(&active.origin)||!active.origin.current(bp,&ctx,f.app)||!foreground(bp){
        if ctx.current_pass_index()==0 && !ctx.will_discard(){
            let (restore, allow_gear) = retire_restore_policy(true, foreground(bp), active.origin.same_page(bp), false);
            let _ = close_with_gear(bp, restore, allow_gear);
            bp.settings.controller_device_menu.observed.current=None;
        }
        return Some(f.view.height());
    }
    let origin=current?.clone();
    let proof=active.proof;
    let opened=active.opened_frame;
    let clip=f.view.intersect(ui.clip_rect());
    if !clip.is_finite() || !clip.is_positive() || !f.s.is_finite() || f.s<=0.0 {
        close(bp,true);return Some(f.view.height());
    }
    let s=f.s;
    let width=(f.view.width()-2.0*f.pad).min(800.0*s).max(1.0);
    let left=f.view.center().x-width*0.5;
    let p=ui.painter().with_clip_rect(clip);
    let mut y=paint::wrapped(&p,pos2(left,top+12.0*s),t!("Controller settings"),w::font_bold(26.0*s),
        Color32::WHITE,width,usize::MAX).bottom()+12.0*s;
    let game_title=f.app.state.app_name(game).unwrap_or(t!("Controller"));
    y=paint::wrapped(&p,pos2(left,y),game_title,w::font(18.0*s),f.t.text_dim,width,usize::MAX)
        .bottom()+8.0*s;
    let device=crate::bigpicture::steam_ui::controller::device_title_galley(
        &p,&origin.device_name,w::font(18.0*s),f.t.text_dim,width);
    let device_height=device.size().y;
    p.galley(pos2(left,y),device,f.t.text_dim);
    y+=device_height+8.0*s;
    y=paint::wrapped(&p,pos2(left,y),&i18n::tr_dyn("Current game and selected controller"),
        w::font(16.0*s),f.t.text_dim,width,usize::MAX).bottom()+10.0*s;
    if !origin.mutable{
        y=paint::wrapped(&p,pos2(left,y),t!("Game is busy"),w::font(16.0*s),f.t.text_dim,width,usize::MAX).bottom()+8.0*s;
    }
    let eligible=opened!=ctx.cumulative_frame_nr() && crate::bigpicture::steam_ui::controller::axis_review_input_live(ui);
    let mut action=None;
    for choice in [Choice::Mapping,Choice::Preferences,Choice::SteamInput,Choice::Calibration,Choice::Back]{
        let available=origin.mutable||matches!(choice,Choice::Calibration|Choice::Back);
        let (next,activated)=row(bp,ui,s,f.t.text_dim,proof,choice,eligible&&available,left,y,width,clip);
        y=next;
        if activated&&action.is_none(){action=Some(choice);}
    }
    let height=(y-top+22.0*s).max(f.view.height());
    if let Some(action)=action{
        if action==Choice::Back{close(bp,true);return Some(height);}
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        let still_current=super::controller_layout::overview_selected_endpoint(bp,&client::poll_controllers()).as_ref()==Some(&origin.endpoint)
            && origin.current(bp,&ctx,f.app)&&foreground(bp)
            && super::controller_calibration_visible(bp,ui)
            && controller_view::live_origin(bp,ui,f,game).as_ref()==Some(&origin.view);
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        let still_current=false;
        if !still_current{
            let _ = close_with_gear(bp,true,false);
            return Some(height);
        }
        // A replacement observed while closing also retires this edge, even
        // when the previous poll matched. Do not run a child after fall-back.
        if close_with_gear(bp,true,true) != Some(true){return Some(height);}
        bp.focus.moved=false; // this is the already witnessed single menu edge
        bp.focus.take_press();
        match action{
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            Choice::Mapping if origin.mutable=>{
                super::controller_layout::open_mapping_from_device_gear(bp,ui,f,game,&origin.endpoint);
            }
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            Choice::Preferences if origin.mutable=>{
                open_preset(bp,ui,origin.visit,origin.page_epoch,origin.viewport,proof,f.now,origin.endpoint.clone(),
                    |bp,_| super::controller_layout::overview_selected_endpoint(bp,&client::poll_controllers()));
            }
            Choice::SteamInput if origin.mutable=>{
                crate::bigpicture::steam_ui::game_menus::open_controller_properties(bp,ui,origin.visit.owner,game,
                    crate::bigpicture::steam_ui::game_menus::GamePropertiesTab::Controller,f.now);
            }
            Choice::Calibration=>{
                // Carry the already revalidated native proof, not a new lookup or
                // floating roster selection. This remains a passive read-only route.
                let target = super::controller_stick_feed::ReadOnlyStickTarget::from_native(origin.endpoint);
                open_calibration(bp, ui, f.now, origin.visit.owner, game, target,
                    |bp| super::controller_calibration_context(bp, ui, f.app, game));
            }
            _=>{}
        }
    }
    Some(height)
}

#[cfg(test)]
#[test]
fn w53_gear_preset_back_does_not_focus_replaced_endpoint() {
    use crate::bigpicture::steam_ui::{controller as overview,game_menus as child};
    use egui::{Event,Pos2,ViewportId};
    let _skin=crate::bigpicture::SteamSkinFrameGuard::enter(true);
    const APP:AppId=83;
    const OWNER:model::SteamId=701;
    const A:(&str,u32,&str)=("port-a",7,"producer-one");
    const B:(&str,u32,&str)=("port-b",8,"producer-one");
    type Endpoint=(&'static str,u32,&'static str);
    #[derive(Clone)]
    struct Roster { rows:Vec<(&'static str,Endpoint)>, selected:Option<Endpoint> }
    fn sample(bp:&BigPicture,ctx:&Context)->Option<Endpoint> {
        // Passive test source. Ignores the label, like the native observer;
        // duplicates/absence are not an exact selected connection.
        assert_eq!(bp.page(),Page::GameManage(APP));
        let r=ctx.data(|d|d.get_temp::<Roster>(Id::new("w53 synthetic roster")))?;
        let selected=r.selected.or_else(||(r.rows.len()==1).then(||r.rows[0].1))?;
        (r.rows.iter().filter(|(_,e)|e.0==selected.0||e.1==selected.1).count()==1
            && r.rows.iter().any(|(_,e)|*e==selected)).then_some(selected)
    }
    fn snap(ctx:&Context,rows:&[Endpoint],selected:Option<Endpoint>) {
        let r=Roster { rows:rows.iter().map(|e|("Same model",*e)).collect(),selected };
        ctx.data_mut(|d|d.insert_temp(Id::new("w53 synthetic roster"),r));
    }
    fn frame<R>(ctx:&Context,tx:&mut crate::test_textures::FrameTextures,view:Rect,port:ViewportId,
        time:f64,events:Vec<Event>,mut paint:impl FnMut(&mut Ui)->R)->(R,egui::FullOutput) {
        let mut raw=egui::RawInput{screen_rect:Some(view),time:Some(time),focused:true,
            viewport_id:port,events,..Default::default()};
        let vp=raw.viewports.entry(port).or_default();
        vp.native_pixels_per_point=Some(1.42); vp.focused=Some(true);
        let mut result=None;
        let mut out=ctx.run_ui(raw,|ui|result=Some(paint(ui)));
        tx.finish(&mut out);
        (result.unwrap(),out)
    }
    fn overview(bp:&mut BigPicture,ui:&Ui,clip:Rect,s:f32,proof:Id)->Option<overview::ControllerOverviewAction> {
        let model=overview::ControllerOverviewModel {
            app_id:APP,game_title:"Synthetic game",steam_input_preference:overview::ControllerInputPreference::Enabled,
            virtual_target_label:None,virtual_face_label:None,virtual_target_hint:None,device_preset_label:None,
            observed:None,layout_name:"Synthetic layout",can_edit:true,can_view:true,can_open_input:false,
            can_open_calibration:false,rumble_enabled:false,quick:None,
        };
        overview::draw_controller_overview_mode_with_device_gear(ui,&mut bp.focus,clip,0.,s,&model,None,
            Some(OverviewDeviceGear::Settings(proof))).1
    }
    fn paint_child(bp:&mut BigPicture,ui:&mut Ui,s:f32,now:f64)->bool {
        let mut actions=Vec::new();
        let shown=child::draw_device_preferences_frame(bp,ui,APP,Some(OWNER),false,false,s,
            Some(OWNER),13,now,&mut actions,||Ok(Default::default()),|_,_|panic!("cancel must not save"));
        assert!(actions.is_empty());
        shown
    }
    fn label_pos(shape:&egui::Shape,label:&str)->Option<Pos2> {
        match shape {
            egui::Shape::Text(t) if t.galley.text()==label=>Some(t.pos+t.galley.size()*0.5),
            egui::Shape::Vec(v)=>v.iter().find_map(|s|label_pos(s,label)),
            _=>None,
        }
    }
    let ptr=|pos,pressed| Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:Default::default()};
    let touch=|pos,phase| Event::Touch{device_id:egui::TouchDeviceId(1),id:egui::TouchId(4),phase,pos,force:None};
    let esc=|| Event::Key{key:egui::Key::Escape,physical_key:None,pressed:true,repeat:false,modifiers:Default::default()};
    for lang in [i18n::Lang::SimplifiedChinese,i18n::Lang::Russian] {
        crate::builtin::with_language(lang,||for s in [1.0,1.5] {
            // Painted Cancel / B and unpainted Esc each exercise a different real exit.
            for case in 0..10 {
                let ctx=Context::default();
                ui::install_fonts(&ctx);
                ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
                paint::set_reduced_motion_ctx(&ctx,true);
                let mut tx=crate::test_textures::FrameTextures::default();
                let mut bp=BigPicture::default(); bp.active=true;
                let view=Rect::from_min_size(Pos2::ZERO,vec2(1353.5,761.5));
                let root=ViewportId::ROOT;
                let proof=Id::new("synthetic current native gear");
                let gear=overview::settings_id(APP);
                let safe=overview::choose_layout_id(APP);
                let pref=row_id(proof,Choice::Preferences);
                let session=Some((OWNER,13,17));
                bp.open(Page::Controller(APP),1.);
                if case==4 {snap(&ctx,&[A,B],Some(A));} else {snap(&ctx,&[A],None);}
                bp.focus.current=Some(gear);
                let mut gear_pos=Pos2::ZERO;
                for (i,accept) in [false,false,true].into_iter().enumerate() {
                    let (intent,_)=frame(&ctx,&mut tx,view,root,1.1+i as f64*0.1,vec![],|ui| {
                        bp.focus.begin(ui,None,accept);
                        let intent=overview(&mut bp,ui,view,s,proof);
                        gear_pos=ctx.read_response(gear).unwrap().interact_rect.center();
                        bp.focus.end(&[gear],gear); intent
                    });
                    assert_eq!(intent,accept.then_some(overview::ControllerOverviewAction::OpenControllerDeviceGear(Some(proof))));
                }
                let visit=ControllerCalibrationVisit{owner:OWNER,actor_login:13,login:17,app:APP,
                    opened:bp.page_since.to_bits(),playing_revision:None,wake:None};
                let parent_epoch=bp.page_focus_epoch;
                bp.focus.current=Some(pref);
                for (i,accept) in [false,false,true].into_iter().enumerate() {
                    let (activated,_)=frame(&ctx,&mut tx,view,root,1.5+i as f64*0.1,vec![],|ui| {
                        bp.focus.begin(ui,None,accept);
                        let (_,activated)=row(&mut bp,ui,s,Color32::GRAY,proof,Choice::Preferences,true,
                            30.,60.,view.width()-60.,view);
                        bp.focus.end(&[pref],pref);
                        if activated {
                            open_preset(&mut bp,ui,visit,parent_epoch,root,proof,2.,A,sample);
                        }
                        activated
                    });
                    assert_eq!(activated,accept);
                }
                assert_eq!(bp.page(),Page::GameManage(APP));
                let child_visit=bp.page_focus_epoch;
                match case {
                    1=>snap(&ctx,&[],None),
                    2=>snap(&ctx,&[B],None),
                    3=>snap(&ctx,&[(A.0,9,A.2)],None),
                    4=>snap(&ctx,&[B,A],Some(A)),
                    5=>snap(&ctx,&[A,A],Some(A)),
                    _=>{}
                }
                let marker=Id::new("new page or modal target");
                let painted=case%3!=2;
                let mut cancel=None;
                for i in 0..if painted {2}else{0} {
                    let now=2.1+i as f64*0.2;
                    let (shown,out)=frame(&ctx,&mut tx,view,root,now,vec![],|ui| {
                        refresh_preset(&mut bp,&ctx,session,None,true);
                        bp.focus.begin(ui,None,false);
                        let shown=paint_child(&mut bp,ui,s,now);
                        if let Some(row)=bp.focus.current {bp.focus.end(&[row],row);}
                        shown
                    });
                    assert!(shown);
                    cancel=out.shapes.iter().find_map(|cs|label_pos(&cs.shape,t!("Cancel")));
                }
                if painted {assert!(view.contains(cancel.expect("real translated visible Cancel row")));}
                // A press on the child cannot be replayed when the parent appears.
                if case<6 && case%3==0 {
                    let p=cancel.unwrap();
                    for (i,down) in [true,false].into_iter().enumerate() {
                        let now=2.5+i as f64*0.1;
                        let (shown,_)=frame(&ctx,&mut tx,view,root,now,vec![Event::PointerMoved(p),ptr(p,down)],|ui|{
                            refresh_preset(&mut bp,&ctx,session,None,true);
                            bp.focus.begin(ui,None,false);
                            paint_child(&mut bp,ui,s,now)
                        });
                        assert!(shown);
                    }
                } else {
                    if case==6 { bp.open(Page::Game(42),2.55); }
                    if case==8 { bp.launch_dialog=true; }
                    if case>=6 { bp.focus.current=Some(marker); }
                    let port=if case==9 {ViewportId(Id::new("other viewport"))} else {root};
                    // Physical B / keyboard dispatch use the real Properties
                    // arbiters. Model the companion touch and A in that batch.
                    let mut events=vec![touch(gear_pos,egui::TouchPhase::Start),Event::PointerMoved(gear_pos),ptr(gear_pos,true)];
                    if case%3!=1 { events.push(esc()); }
                    let (handled,_)=frame(&ctx,&mut tx,view,port,2.6,events,|ui| {
                        refresh_preset(&mut bp,&ctx,if case==7 {Some((OWNER,14,18))}else{session},None,case!=8);
                        bp.focus.begin(ui,None,true);
                        if case>=6 { bp.focus.current=Some(marker); } // the new owner's own focus
                        if case%3==1 {child::consume_properties_physical_back(&mut bp,&ctx,Some(OWNER))}
                        else {child::dismiss_properties_dropdown_on_back(&mut bp,&ctx,Some(OWNER))}
                    });
                    if case<6 { assert!(handled); }
                }
                if case>=6 {
                    assert_eq!(bp.focus.current,Some(marker),"stale route stole focus: {case}");
                    assert_eq!(bp.page(),if case==6 {Page::Game(42)} else {Page::GameManage(APP)});
                    continue;
                }
                let target=if matches!(case,0|4) {gear} else {safe};
                assert_eq!(bp.page(),Page::Controller(APP));
                assert_ne!(bp.page_focus_epoch,child_visit);
                assert_eq!(bp.focus.current,Some(target));
                assert!(!bp.focus.take_press());
                let events=vec![touch(gear_pos,egui::TouchPhase::End),ptr(gear_pos,false)];
                let ((action,rect),_)=frame(&ctx,&mut tx,view,root,2.9,events,|ui| {
                    bp.focus.begin(ui,None,false);
                    let action=overview(&mut bp,ui,view,s,Id::new(("returned gear visit",case)));
                    (action,ctx.read_response(target).unwrap().interact_rect)
                });
                assert!(action.is_none() && rect.is_positive() && view.contains(rect.center()),
                    "the actual return row must be visible, with no old gesture: {case}");
            }
        });
    }
}

#[cfg(test)]
#[test]
fn w53_device_gear_final_close_observation_fences_child_route() {
    // Synthetic identities: same display name/slot would not matter. Compare
    // the exact producer and hotplug generation, as the native caller does.
    let external = ("usb-a", 7, "producer-one");
    let reconnected = ("usb-a", 8, "producer-one");
    let built_in = ("internal", 9, "producer-one");
    let restarted_producer = ("usb-a", 7, "producer-two");
    for changed in [None, Some(&reconnected), Some(&built_in), Some(&restarted_producer)] {
        // The preceding action poll can still have seen external.
        assert!(close_keeps_endpoint(true, &external, Some(&external)));
        assert!(!close_keeps_endpoint(true, &external, changed));
    }
    // An earlier failed scope check cannot be resurrected by the close poll.
    assert!(!close_keeps_endpoint(false, &external, Some(&external)));
    // The explicit current built-in selection works with its own fresh edge.
    assert!(close_keeps_endpoint(true, &built_in, Some(&built_in)));
}

#[cfg(test)]
#[test]
fn w52_device_gear_tracker_never_reuses_replaced_or_aba_generation(){
    let mut tracker=Tracker::<(u64,u32)>::default();
    assert_eq!(tracker.present(Some(&(7,10)),1),None);
    let first=tracker.present(Some(&(7,10)),2).unwrap();
    assert_eq!(tracker.present(Some(&(7,10)),2),Some(first));
    assert_eq!(tracker.present(Some(&(7,11)),3),None);
    assert_eq!(tracker.present(Some(&(7,11)),3),None); // Same-frame repaints cannot arm.
    let second=tracker.present(Some(&(7,11)),4).unwrap();
    assert_ne!(first,second);
    assert_eq!(tracker.present(None,5),None);
    assert_eq!(tracker.present(Some(&(7,10)),6),None);
    let returned=tracker.present(Some(&(7,10)),7).unwrap();
    assert_ne!(returned,first);
    assert_ne!(returned,second);
}


#[cfg(test)]
#[test]
fn w52_device_gear_menu_row_retires_replaced_contact_and_restores_real_gear() {
    let app=42;
    let ctx=Context::default();
    ui::install_fonts(&ctx);
    let mut bp=BigPicture::default();
    bp.stack.push(Page::Controller(app));
    let gear=crate::bigpicture::steam_ui::controller::settings_id(app);
    let mut original=Scroller::default();
    original.pos=80.0;original.target=100.0;
    restore_gear(&mut bp,app,original);
    assert_eq!(bp.focus.current,Some(gear));
    assert_eq!((bp.scroller("page").pos,bp.scroller("page").target),(80.0,100.0));
    for scale in [1.0,1.42,1.5] {
        let ctx=Context::default();
        ui::install_fonts(&ctx);
        let view=Rect::from_min_size(pos2(0.0,0.0),vec2(640.0,360.0));
        let point=pos2(100.0,35.0);
        let key=|pressed|egui::Event::PointerButton{pos:point,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE};
        let mut bp=BigPicture::default();
        for (proof,events,enabled,expected) in [
            (1,vec![],true,false),(1,vec![egui::Event::PointerMoved(point),key(true)],true,false),
            (2,vec![key(false)],true,false),(2,vec![],true,false),
            (2,vec![egui::Event::PointerMoved(point),key(true)],true,false),(2,vec![key(false)],true,true),
            (2,vec![egui::Event::PointerMoved(point),key(true)],false,false),(2,vec![key(false)],true,false)
        ]{
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(view),focused:true,events,..Default::default()},|ui|{
                let proof=Id::new(proof);
                let id=row_id(proof,Choice::Mapping);
                bp.focus.current=Some(id);
                bp.focus.begin(ui,None,false);
                let (bottom,accepted)=row(&mut bp,ui,scale,Color32::GRAY,proof,
                    Choice::Mapping,enabled,24.0,12.0,250.0,view);
                assert!(bottom>=12.0+48.0*scale);
                assert_eq!(accepted,expected);
                bp.focus.end(&[id],id);
            });
            crate::test_textures::finish_frame(&ctx,&mut out);
        }
    }
}

#[cfg(test)]
#[test]
fn w52_device_gear_retire_restores_safe_target_without_stealing_modal_or_other_game() {
    let app = 42;
    let gear = crate::bigpicture::steam_ui::controller::settings_id(app);
    let fallback = crate::bigpicture::steam_ui::controller::choose_layout_id(app);

    // Same-page window blur with live origin may restore the gear when eligible.
    assert_eq!(retire_restore_policy(true, true, true, true), (true, true));
    assert_eq!(close_focus_target(app, true, true), gear);
    // Disconnected or replaced device falls back to choose_layout_id.
    assert_eq!(close_focus_target(app, true, false), fallback);
    // Same-page origin invalidation (wake/offline/disconnect) restores scroll + safe fallback.
    assert_eq!(retire_restore_policy(true, true, true, false), (true, false));
    assert_eq!(close_focus_target(app, false, true), fallback);
    // Rapid game switch or covering modal never clobbers the new page or modal focus.
    assert_eq!(retire_restore_policy(true, true, false, false), (false, false));
    assert_eq!(retire_restore_policy(false, true, true, true), (false, false));
    assert_eq!(retire_restore_policy(true, false, true, true), (false, false));

    let mut bp = BigPicture::default();
    bp.stack.push(Page::Controller(app));
    let mut saved_scroll = Scroller::default();
    saved_scroll.pos = 64.0;
    saved_scroll.target = 72.0;
    restore_focus(&mut bp, close_focus_target(app, false, true), saved_scroll);
    assert_eq!(bp.focus.current, Some(fallback));
    assert_eq!(bp.preferred, Some(fallback));
    assert_eq!((bp.scroller("page").pos, bp.scroller("page").target), (64.0, 72.0));
}

#[cfg(test)]
#[test]
fn m46q_preset_back_rechecks_the_explicit_selection_after_refresh() {
    use crate::bigpicture::steam_ui::{controller, game_menus};
    use egui::RawInput;

    type Endpoint = (&'static str, u32, &'static str);
    const APP: AppId = 83;
    const OWNER: model::SteamId = 701;
    const A: Endpoint = ("port-a", 7, "producer");
    const B: Endpoint = ("port-b", 8, "producer");

    #[derive(Clone)]
    struct Roster {
        rows: Vec<(&'static str, Endpoint)>,
        selected: Endpoint,
    }

    fn key() -> Id {
        Id::unique("m46q synthetic roster")
    }

    fn selected(bp: &BigPicture, ctx: &Context) -> Option<Endpoint> {
        assert_eq!(bp.page(), Page::GameManage(APP));
        let roster = ctx.data(|d| d.get_temp::<Roster>(key()))?;
        // A stale explicit selection cannot fall back to the sole same-name pad.
        let mut matching = roster.rows.iter().filter(|(_, endpoint)| *endpoint == roster.selected);
        let (_, endpoint) = matching.next()?;
        matching.next().is_none().then_some(*endpoint)
    }

    fn snapshot(ctx: &Context, rows: &[Endpoint], selected: Endpoint) {
        let roster = Roster {
            rows: rows.iter().map(|&endpoint| ("Same model", endpoint)).collect(),
            selected,
        };
        ctx.data_mut(|d| d.insert_temp(key(), roster));
    }

    let _skin = crate::bigpicture::SteamSkinFrameGuard::enter(true);
    let gear = controller::settings_id(APP);
    let fallback = controller::choose_layout_id(APP);
    assert_ne!(gear, fallback);
    for (label, opened, refreshed_rows, current, expected) in [
        ("explicit switch while old pad is still connected", A, &[B, A][..], B, fallback),
        ("hot unplug retaining stale explicit id", A, &[B][..], A, fallback),
        ("second same-name pad stays selected after first unplugs", B, &[B][..], B, gear),
    ] {
        let ctx = Context::default();
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.open(Page::Controller(APP), 1.0);
        let session = Some((OWNER, 13, 17));
        snapshot(&ctx, &[A, B], opened);
        let visit = ControllerCalibrationVisit {
            owner: OWNER, actor_login: 13, login: 17, app: APP,
            opened: bp.page_since.to_bits(), playing_revision: None, wake: None,
        };
        let epoch = bp.page_focus_epoch;
        let proof = Id::unique(("m46q synthetic live gear", label));
        let mut frame = ctx.run_ui(RawInput { time: Some(2.0), focused: true, ..Default::default() }, |ui| {
            open_preset(&mut bp, ui, visit, epoch, ctx.viewport_id(), proof, 2.0, opened, selected);
        });
        crate::test_textures::finish_frame(&ctx, &mut frame);
        assert_eq!(bp.page(), Page::GameManage(APP), "{label}");
        assert_eq!(selected(&bp, &ctx), Some(opened), "{label}");

        // Physical Back before first paint must use the refreshed selection,
        // not a matching model label or mere membership in the roster.
        snapshot(&ctx, refreshed_rows, current);
        let mut frame = ctx.run_ui(RawInput { time: Some(2.1), focused: true, ..Default::default() }, |_| {
            refresh_preset(&mut bp, &ctx, session, None, true);
            assert!(game_menus::consume_properties_physical_back(&mut bp, &ctx, Some(OWNER)), "{label}");
        });
        crate::test_textures::finish_frame(&ctx, &mut frame);
        assert_eq!(bp.page(), Page::Controller(APP), "{label}");
        assert_eq!(bp.focus.current, Some(expected), "{label}");
        assert_eq!(bp.preferred, Some(expected), "{label}");
        assert!(!bp.focus.take_press(), "{label}");
        assert!(bp.settings.controller_device_menu.preset.is_none(), "{label}");
    }
}

#[cfg(test)]
#[test]
fn m52n_modal_cancel_scope_change_drains_old_contact_before_fresh_action() {
    use egui::{Event, RawInput, TouchPhase, ViewportId};
    // Synthetic owner / actor incarnation / layout revision / exact endpoint
    // generation. Each replacement has the same displayed device caption.
    const APP: AppId = 83;
    type Scope = (u64, u64, u64, (&'static str, u32, &'static str));
    let a: Scope = (701, 13, 11, ("usb-a", 7, "producer"));
    let replacements = [
        (702, 14, 11, a.3), // different signed-in owner
        (701, 15, 11, a.3), // same owner, new actor session
        (701, 13, 11, ("usb-a", 8, "producer")), // replug same model
        (701, 13, 12, a.3), // replaced layout, unchanged endpoint
    ];
    let safe = crate::bigpicture::steam_ui::controller::choose_layout_id(APP);
    let gear = crate::bigpicture::steam_ui::controller::settings_id(APP);
    for replacement in replacements {
        for scale in [1.0, 1.5] {
            let ctx = Context::default();
            ui::install_fonts(&ctx);
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut tx = crate::test_textures::FrameTextures::default();
            let view = Rect::from_min_size(pos2(0.,0.), vec2(800.,480.));
            let mut bp = BigPicture::default();
            bp.stack.push(Page::Controller(APP));
            let mut tracker = Tracker::<Scope>::default();
            let point = pos2(120.,35.);
            let ptr = |pressed| Event::PointerButton {
                pos: point, button: egui::PointerButton::Primary, pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let touch = |phase| Event::Touch {
                device_id: egui::TouchDeviceId(1), id: egui::TouchId(5), phase,
                pos: point, force: None,
            };
            let mut saved = Scroller::default();
            saved.pos = 83.; saved.target = 95.;
            let mut last = None;
            let mut previous_scope = None;
            let mut accepted = Vec::new();
            // End the old contact on the replacement's first eligible frame,
            // then perform a genuine fresh activation. Repeat through ABA
            // cancellation/reopening to ensure original IDs are never reused.
            for (scope, events, confirm, expected) in [
                (Some(a), vec![], false, false),
                (Some(a), vec![], false, false),
                (Some(a), vec![touch(TouchPhase::Start), Event::PointerMoved(point), ptr(true)], false, false),
                (Some(replacement), vec![], true, false),
                (Some(replacement), vec![touch(TouchPhase::End), ptr(false)], true, false),
                (Some(replacement), vec![], false, false),
                (Some(replacement), vec![], true, true),
                (Some(replacement), vec![touch(TouchPhase::Start), Event::PointerMoved(point), ptr(true)], false, false),
                (None, vec![], true, false),
                (Some(a), vec![], true, false),
                (Some(a), vec![touch(TouchPhase::End), ptr(false)], true, false),
                (Some(a), vec![], false, false),
                (Some(a), vec![], true, true),
            ] {
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(view), focused: true,
                    viewport_id: ViewportId::ROOT, events, ..Default::default() }, |ui| {
                    let frame=ctx.cumulative_frame_nr();
                    bp.focus.begin(ui,None,confirm);
                    let changed=previous_scope!=scope;
                    previous_scope=scope;
                    let serial=tracker.present(scope.as_ref(),frame);
                    assert_eq!(serial.is_none(), changed || scope.is_none(), "changed scope must be unarmed for this frame");
                    // The hidden/replacement frame must not re-arm on a second
                    // UI pass even if the same identity is re-observed.
                    assert_eq!(tracker.present(scope.as_ref(),frame), serial);
                    let got = if let Some(serial)=serial {
                        let proof=Id::unique(("controller-device-gear",APP,serial));
                        let id=row_id(proof,Choice::Preferences);
                        bp.focus.current=Some(id);
                        let (bottom, activated)=row(&mut bp,ui,scale,Color32::GRAY,proof,
                            Choice::Preferences,true,24.,12.,320.,view);
                        assert!(bottom>=12.+48.*scale && view.contains(ctx.read_response(id).unwrap().interact_rect.center()));
                        bp.focus.end(&[id],id);
                        last=Some(id);
                        if activated {accepted.push((scope.unwrap(),id));}
                        activated
                    } else {
                        let same_scope=scope.is_none();
                        let target=close_focus_target(APP,same_scope,same_scope);
                        restore_focus(&mut bp,target,saved);
                        assert_eq!(bp.focus.current,Some(if same_scope {gear}else{safe}));
                        assert_eq!(bp.preferred,bp.focus.current);
                        assert_eq!((bp.scroller("page").pos,bp.scroller("page").target),(83.,95.));
                        assert!(!bp.focus.take_press());
                        false
                    };
                    assert_eq!(got,expected,"scope {scope:?}, row {last:?}");
                });
                tx.finish(&mut out);
            }
            assert_eq!(accepted.len(),2);
            assert_eq!(accepted[0].0,replacement);
            assert_eq!(accepted[1].0,a);
            assert_ne!(accepted[0].1,accepted[1].1);
        }
    }
}

#[cfg(test)]
#[test]
fn m56d_same_name_reorder_keeps_current_return_without_consuming_it_for_old_proof() {
    use egui::RawInput;

    type Endpoint = (&'static str, u32, &'static str);
    const APP: AppId = 83;
    const OWNER: model::SteamId = 701;
    const A: Endpoint = ("port-a", 7, "producer-a");
    const B: Endpoint = ("port-b", 8, "producer-a");
    const REOPENED_B: Endpoint = ("port-b", 9, "producer-b");

    #[derive(Clone)]
    struct Observation {
        // The caption and the list position are presentation data only.
        rows: Vec<(&'static str, Endpoint)>,
        selected: Endpoint,
    }

    let fixture = Id::unique("m56d controller observation");
    let _skin = crate::bigpicture::SteamSkinFrameGuard::enter(true);
    for (selected, expected) in [
        (B, crate::bigpicture::steam_ui::controller::settings_id(APP)),
        (
            REOPENED_B,
            crate::bigpicture::steam_ui::controller::choose_layout_id(APP),
        ),
    ] {
        let ctx = Context::default();
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.open(Page::Controller(APP), 1.0);
        let visit = ControllerCalibrationVisit {
            owner: OWNER,
            actor_login: 13,
            login: 17,
            app: APP,
            opened: bp.page_since.to_bits(),
            playing_revision: None,
            wake: None,
        };
        let epoch = bp.page_focus_epoch;
        let old_proof = Id::unique(("m56d previous selection", A));
        let proof = Id::unique(("m56d current selection", B));
        let sample = move |_: &BigPicture, ctx: &Context| {
            let observation = ctx.data(|d| d.get_temp::<Observation>(fixture))?;
            let mut matches = observation
                .rows
                .iter()
                .filter(|(_, e)| e.0 == observation.selected.0 || e.1 == observation.selected.1);
            let (_, endpoint) = matches.next()?;
            (matches.next().is_none() && *endpoint == observation.selected).then_some(*endpoint)
        };
        ctx.data_mut(|d| {
            d.insert_temp(
                fixture,
                Observation {
                    rows: vec![("Pad", A), ("Pad", B)],
                    selected: B,
                },
            );
        });
        let mut open = ctx.run_ui(
            RawInput { time: Some(2.0), focused: true, ..Default::default() },
            |ui| open_preset(&mut bp, ui, visit, epoch, ctx.viewport_id(), proof, 2.0, B, sample),
        );
        crate::test_textures::finish_frame(&ctx, &mut open);
        assert_eq!(bp.page(), Page::GameManage(APP));

        ctx.data_mut(|d| {
            d.insert_temp(
                fixture,
                Observation {
                    rows: vec![("#1 Pad", selected), ("#2 Pad", A)],
                    selected,
                },
            );
        });
        let mut returned = ctx.run_ui(
            RawInput { time: Some(2.1), focused: true, ..Default::default() },
            |_| {
                refresh_preset(&mut bp, &ctx, Some((OWNER, 13, 17)), None, true);
                assert_eq!(take_preset_return(&mut bp, &ctx, OWNER, APP, old_proof), None);
                assert!(preset_visit_current(&bp, &ctx, OWNER, APP, proof));
                assert_eq!(take_preset_return(&mut bp, &ctx, OWNER, APP, proof), Some(expected));
                assert_eq!(take_preset_return(&mut bp, &ctx, OWNER, APP, proof), None);
            },
        );
        crate::test_textures::finish_frame(&ctx, &mut returned);
    }
}
