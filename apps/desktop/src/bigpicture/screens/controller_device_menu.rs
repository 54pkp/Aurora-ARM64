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
fn close_with_gear(bp:&mut BigPicture,restore:bool,allow_gear:bool)->bool{
    let Some(active)=bp.settings.controller_device_menu.active.take() else{return false;};
    let same=active.origin.same_page(bp);
    if same && restore {
        let app = active.origin.app();
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        let eligible = allow_gear
            && super::controller_layout::overview_selected_endpoint(bp,&client::poll_controllers())
                .as_ref() == Some(&active.origin.endpoint);
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        let eligible = false;
        let target = close_focus_target(app, allow_gear, eligible);
        restore_focus(bp,target,active.scroll);
    }
    let ctx=active.context;
    let frame=ctx.cumulative_frame_nr();
    bp.settings.controller_device_menu.closed=Some((ctx.clone(),frame,active.origin.app(),active.origin.page_epoch));
    ctx.request_repaint();
    true
}
fn close(bp:&mut BigPicture,restore:bool)->bool{
    close_with_gear(bp,restore,true)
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
        close_with_gear(bp, restore, allow_gear);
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
    target: super::controller_layout::ReadOnlyStickTarget<E>,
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
            close_with_gear(bp, restore, allow_gear);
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
        if !still_current{close(bp,true);return Some(height);}
        // Capture the actual return before invoking an established route.
        close(bp,true);
        bp.focus.moved=false; // this is the already witnessed single menu edge
        bp.focus.take_press();
        let gear=crate::bigpicture::steam_ui::controller::settings_id(game);
        match action{
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            Choice::Mapping if origin.mutable=>{
                super::controller_layout::open_mapping_from_device_gear(bp,ui,f,game,&origin.endpoint);
            }
            Choice::Preferences if origin.mutable=>{
                crate::bigpicture::steam_ui::game_menus::open_device_preferences_from_controller(
                    bp,ui,origin.visit.owner,game,crate::bigpicture::steam_ui::game_menus::DeviceTarget::Preset,f.now,gear);
            }
            Choice::SteamInput if origin.mutable=>{
                crate::bigpicture::steam_ui::game_menus::open_controller_properties(bp,ui,origin.visit.owner,game,
                    crate::bigpicture::steam_ui::game_menus::GamePropertiesTab::Controller,f.now);
            }
            Choice::Calibration=>{
                // Carry the already revalidated native proof, not a new lookup or
                // floating roster selection. This remains a passive read-only route.
                let target = super::controller_layout::ReadOnlyStickTarget::from_native(origin.endpoint);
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
