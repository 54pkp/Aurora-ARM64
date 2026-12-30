//! Explicit, visit-local wishlist category notification checklist.
//! Private labels are borrowed only from the live backend snapshot for visible paint.
use super::*;
use client::{WishlistCategory, WishlistCategoryEdit, WishlistCategoryReadout,
    WishlistCategoryResult, WishlistCategorySnapshot, WishlistCategoryWatch};
use crate::bigpicture::{Press, focus::{Focus, Place}};
use egui::{Color32, FontId, Stroke, StrokeKind};
use tokio::sync::oneshot::{Receiver, error::TryRecvError};

pub(super) const ROW_KEY: &str = "wish-category-notifications";
fn opener() -> Id { Id::unique(("bp-set-row", NOTIFICATIONS, ROW_KEY)) }

#[derive(Clone, Copy, PartialEq, Eq)]
struct Scope {
    owner: model::SteamId,
    epoch: u64,
    page: u64,
    entered_at: u64,
    viewport: egui::ViewportId,
}

fn root(bp: &BigPicture, ctx: &egui::Context) -> bool {
    listed_dropdown_root(bp) && bp.active && !bp.in_game()
        && bp.settings.section == NOTIFICATIONS && !bp.is_lock_screen_active()
        && !bp.launch_modal_owns_input() && !bp.guide_chord_sheet
        && bp.shortcut_picker.is_none() && bp.game_gear_menu.is_none()
        && bp.library_filter_drawer.is_none() && !bp.settings.quick_chat_owned
        && !bp.settings.steam_theme_nav.is_open()
        && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
        && crate::bigpicture::handoff::focused(ctx)
}

impl Scope {
    fn current(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Self> {
        let state = &f.app.state;
        if !root(bp,ctx) || f.app.demo || f.app.exiting || !state.online()
            || state.phase != client::state::Phase::LoggedIn || state.launch_epoch == 0
        { return None; }
        let owner = crate::bigpicture::identity::viewer(state)?;
        Some(Self { owner, epoch: state.launch_epoch, page: bp.page_focus_epoch,
            entered_at: bp.page_since.to_bits(), viewport: ctx.viewport_id() })
    }
    fn visit_matches(self, bp: &BigPicture, ctx: &egui::Context) -> bool {
        root(bp,ctx) && self.page == bp.page_focus_epoch
            && self.entered_at == bp.page_since.to_bits() && self.viewport == ctx.viewport_id()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Choice { Category(u64), DisableAll }

impl Choice {
    fn id(self, root: Id) -> Id { root.with(self) }
    fn edit(self) -> WishlistCategoryEdit {
        match self {
            Self::Category(id) => WishlistCategoryEdit::Flip(id),
            Self::DisableAll => WishlistCategoryEdit::DisableAllOptedIn,
        }
    }
}

// No private text enters the input model, ID ordering, QA, or widget metadata.
#[derive(Clone, Copy, PartialEq, Eq)]
struct RowModel { choice: Choice, checked: bool, count: u32 }

fn project_values(rows: impl IntoIterator<Item=(u64,u32,bool)>) -> Option<Vec<RowModel>> {
    let mut items = Vec::new();
    let mut ids = std::collections::HashSet::new();
    for (id,count,checked) in rows {
        if id == 0 || id == u64::MAX || !ids.insert(id) || items.len() == 256 {
            return None;
        }
        items.push(RowModel { choice: Choice::Category(id), checked, count });
    }
    if items.len() >= 10 {
        items.retain(|row| row.count > 0 || row.checked);
    }
    // Stable order within the two actual groups. Never sort by a private name.
    items.sort_by_key(|row| !row.checked);
    if items.iter().any(|row| row.checked) {
        items.insert(0, RowModel { choice: Choice::DisableAll, checked: false, count: 0 });
    }
    Some(items)
}

fn project(rows: &[WishlistCategory]) -> Option<Vec<RowModel>> {
    project_values(rows.iter().map(|row| (row.id(),row.item_count(),row.notification_opt_in())))
}

#[derive(Default)]
struct Surface {
    focus: Focus,
    geometry: SettingsPickerGeometry,
    offset: f32,
    painted: Option<u64>,
    presented: Option<(u64,Vec<RowModel>)>,
    blocked_contact: Option<u64>,
    drag: Option<(egui::Pos2,egui::Pos2,bool)>,
    #[cfg(test)]
    visible_rows: Vec<(Choice,Rect)>,
}

impl Surface {
    fn continuous(&self, frame: u64) -> bool {
        self.painted.is_some_and(|last| last == frame || last.checked_add(1) == Some(frame))
    }
}

#[derive(Clone, Copy)]
struct EntryGate {
    scope: Scope,
    frame: u64,
    blocked_contact: Option<u64>,
    armed: bool,
}

impl EntryGate {
    fn observe(prior:Option<Self>,scope:Scope,frame:u64,contact:bool)->Self {
        let same=prior.filter(|old|old.scope==scope
            && (old.frame==frame||old.frame.checked_add(1)==Some(frame)));
        let mut blocked=same.and_then(|old|old.blocked_contact);
        if same.is_none() && contact {blocked=Some(frame);}
        if blocked.is_some() {
            if contact {blocked=Some(frame);}
            else if blocked!=Some(frame) {blocked=None;}
        }
        let armed=blocked.is_none() && same.is_some_and(|old|
            old.frame.checked_add(1)==Some(frame)||(old.frame==frame&&old.armed));
        Self{scope,frame,blocked_contact:blocked,armed}
    }
}

pub(super) struct Picker {
    scope: Scope,
    opened: u64,
    root_scroll: (f32,f32),
    watch: WishlistCategoryWatch,
    pending: Option<Receiver<WishlistCategoryResult>>,
    failed: bool,
    surface: Surface,
}

impl Picker {
    pub(super) fn visit_matches(&self, bp: &BigPicture, ctx: &egui::Context) -> bool {
        self.scope.visit_matches(bp,ctx)
            && (self.opened == ctx.cumulative_frame_nr() || self.surface.continuous(ctx.cumulative_frame_nr()))
    }
}

pub(in crate::bigpicture::settings) fn append(rows: &mut Vec<Row>, bp: &BigPicture, f: &Frame, ctx: &egui::Context) {
    let label = t!("Wishlist category notifications");
    let Some(scope) = Scope::current(bp,f,ctx) else {
        rows.push(Row::Info { label: label.into(), value: t!("Unavailable").into() });
        return;
    };
    let frame = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    let contact=ctx.input(|i|i.pointer.primary_pressed()||i.pointer.primary_down()
        ||i.pointer.primary_released()||i.events.iter().any(|e|matches!(e,egui::Event::Touch{..})));
    let gate_id=opener().with(("current-entry",ctx.viewport_id()));
    let gate=ctx.data_mut(|data|{
        let next=EntryGate::observe(data.get_temp::<EntryGate>(gate_id),scope,frame,contact);
        data.insert_temp(gate_id,next);
        next
    });
    // Only a current user activation of this actual root row opens a watch.
    // An opener rebuilt for another scope must first see a fresh neutral contact.
    rows.push(action_row(ROW_KEY, icons::BELL, label, act(move |bp,f,ctx| {
        if !gate.armed || Scope::current(bp,f,ctx) != Some(scope) || frame != ctx.cumulative_frame_nr()
            || pass != ctx.cumulative_pass_nr() || ctx.will_discard() || ctx.current_pass_index() != 0
            || settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp,ctx)
        { return; }
        let Some(watch) = f.app.client.try_watch_wishlist_categories(&f.app.state) else {
            f.actions.push(Action::Toast(t!("Wishlist categories are unavailable.").into()));
            return;
        };
        if watch.owner() != scope.owner || watch.login_epoch() != scope.epoch { return; }
        let scroll=bp.scroller("rows");
        let picker=Picker{scope,opened:frame,root_scroll:(scroll.pos,scroll.target),
            watch,pending:None,failed:false,surface:Surface::default()};
        bp.settings.listed_dropdown.context=Some(ctx.clone());
        bp.settings.listed_dropdown.wishlist_categories=Some(picker);
        restore_listed_choice(bp,NOTIFICATIONS,opener());
        ctx.request_repaint();
    })));
}

pub(super) fn cancel(bp: &mut BigPicture, ctx: &egui::Context) -> bool {
    let Some(picker)=bp.settings.listed_dropdown.wishlist_categories.take() else { return false; };
    let restore=picker.scope.visit_matches(bp,ctx);
    let scroll=picker.root_scroll;
    // Revoke the non-Clone lease and any pending receipt *before* restoring focus.
    drop(picker);
    bp.settings.listed_dropdown.context=None;
    bp.settings.listed_dropdown.closed_frame=Some(ctx.cumulative_frame_nr());
    if restore { return_to_root(bp,scroll); }
    ctx.request_repaint();
    true
}

fn return_to_root(bp:&mut BigPicture,scroll:(f32,f32)) {
    let root=bp.scroller("rows");
    (root.pos,root.target)=scroll;
    restore_listed_choice(bp,NOTIFICATIONS,opener());
}

fn input_batch(presses:&[(Press,bool)],escape:bool)->(bool,SettingsDropdownFrame) {
    let mut out=SettingsDropdownFrame{blocks_background:true,..Default::default()};
    let back=escape||presses.iter().any(|&(p,repeat)|p==Press::B&&!repeat);
    if back {return (true,out);}
    out.raw_move=presses.iter().any(|&(p,_)|matches!(p,Press::Move(_)));
    for &(p,_) in presses {
        if let Press::Move(dir @ (Dir::Up | Dir::Down))=p {out.dir=Some(dir);}
    }
    out.confirm=!out.raw_move && presses.iter().filter(|&&(p,repeat)|p==Press::A&&!repeat).count()==1
        && !presses.iter().any(|&(p,repeat)|p==Press::A&&repeat);
    (false,out)
}

pub(super) fn capture(bp:&mut BigPicture,ctx:&egui::Context,
    presses:&[(Press,bool)],focused:bool)->SettingsDropdownFrame {
    let valid=focused&&bp.settings.listed_dropdown.wishlist_categories.as_ref()
        .is_some_and(|p|p.visit_matches(bp,ctx));
    let escape=ctx.input(|i|i.events.iter().any(|e|matches!(e,egui::Event::Key{
        key:egui::Key::Escape,pressed:true,repeat:false,..})));
    let (back,out)=input_batch(presses,escape);
    if !valid||back {
        cancel(bp,ctx);
        SettingsDropdownFrame{blocks_background:true,..Default::default()}
    }else{out}
}

fn body_rect(ui: &Ui, screen: Rect) -> Option<Rect> {
    let body=screen.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
    (ui.is_enabled() && ui.is_visible() && body.is_positive() && body.is_finite()).then_some(body)
}

fn message(surface:&mut Surface, ui:&Ui, screen:Rect, scale:f32, text:&str) {
    let s=primitives::sanitize_scale(scale);
    let width=(620.0*s).min(screen.width()*0.94);
    let font=FontId::proportional(20.0*s);
    let g=ui.painter().layout(text.to_owned(),font,Color32::WHITE,(width-32.0*s).max(1.0));
    let card=Rect::from_center_size(screen.center(),vec2(width,(g.size().y+32.0*s).min(screen.height())));
    let _=primitives::sp_modal_shell(ui,screen,card,1.0,None,s);
    ui.painter().with_clip_rect(card).galley(card.center()-g.size()*0.5,g,Color32::WHITE);
    surface.presented=None;
    surface.drag=None;
    // Keep the same real category focus/scroll while a confirmed reply is pending.
    if picker_pointer_active(ui) { surface.blocked_contact=Some(ui.ctx().cumulative_frame_nr()); }
    surface.painted=Some(ui.ctx().cumulative_frame_nr());
}

fn category_widget_info(row:RowModel,enabled:bool)->egui::WidgetInfo {
    match row.choice {
        Choice::Category(_)=>egui::WidgetInfo::selected(
            egui::WidgetType::CheckBox,enabled,row.checked,t!("Wishlist category")),
        Choice::DisableAll=>egui::WidgetInfo::labeled(
            egui::WidgetType::Button,enabled,t!("Disable all category notifications")),
    }
}

fn visible_label(p:&egui::Painter, text:&str, font:FontId, ink:Color32, width:f32, lines:usize)
    -> std::sync::Arc<egui::Galley> {
    let mut job=egui::text::LayoutJob::simple(text.to_owned(),font,ink,width.max(1.0));
    job.wrap.max_rows=lines.max(1);
    job.wrap.break_anywhere=true;
    p.layout_job(job)
}

// Geometry is bounded independently of private label length. Only actual
// visible rows request a galley; long labels wrap with an ellipsis at the
// finite viewport, and the right-hand item count/check never disappears.
fn draw_list<'a>(surface:&mut Surface, ui:&Ui, screen:Rect, scale:f32, opened:u64, version:u64,
    items:Vec<RowModel>, name:impl Fn(u64)->Option<&'a str>, input:&SettingsDropdownFrame) -> Option<Choice> {
    let ctx=ui.ctx();
    let frame=ctx.cumulative_frame_nr();
    let fresh=frame>opened && surface.painted.is_some_and(|last|last.checked_add(1)==Some(frame))
        && !ctx.will_discard() && ctx.current_pass_index()==0;
    let s=primitives::sanitize_scale(scale);
    let text_pct=crate::bigpicture::steam_ui::settings_paint::native_text_scale_pct(ctx) as f32/100.0;
    let font=FontId::proportional(18.0*s*text_pct);
    let width=(720.0*s).min(screen.width()*0.94);
    let pad=(12.0*s).min(width*0.05);
    let check=(24.0*s).min(width*0.08);
    let title=ui.painter().layout(t!("Wishlist category notifications").into(),font.clone(),Color32::WHITE,
        (width-2.0*pad).max(1.0));
    let title_h=(title.size().y+2.0*pad).max(42.0*s).min(screen.height()*0.25);
    let max_body=(screen.height()*0.92-title_h).max(1.0);
    let row_h=(font.size*2.6+2.0*pad).max(48.0*s).min(max_body);
    let total=row_h*items.len() as f32;
    let body_h=total.min(max_body);
    if body_h<=0.0 { return None; }
    let card=Rect::from_center_size(screen.center(),vec2(width,title_h+body_h));
    let body=Rect::from_min_max(pos2(card.left(),card.top()+title_h),card.max);
    let _=primitives::sp_modal_shell(ui,screen,card,1.0,None,s);
    let p=ui.painter();
    p.with_clip_rect(card).galley(pos2(card.left()+pad,card.top()+(title_h-title.size().y)*0.5),title,Color32::WHITE);
    let (wheel,pos,pressed,down,released,contact)=ui.input(|i| {
        let pointer=&i.pointer;
        let wheel=if pointer.hover_pos().is_some_and(|pt|body.contains(pt)){i.smooth_scroll_delta.y}else{0.0};
        let pressed=pointer.primary_pressed();let down=pointer.primary_down();let released=pointer.primary_released();
        (wheel,pointer.interact_pos(),pressed,down,released,
            pressed||down||released||i.events.iter().any(|e|matches!(e,egui::Event::Touch{..})))
    });
    let (geom_changed,retired)=surface.geometry.observe_surface(ctx,screen,s,None,contact);
    let changed=surface.presented.as_ref().is_none_or(|(old_version,old)|*old_version!=version||old!=&items);
    if changed||geom_changed {
        if contact {surface.blocked_contact=Some(frame);}
        surface.drag=None;
    }
    if surface.blocked_contact.is_some() {
        if contact {surface.blocked_contact=Some(frame);}
        else if surface.blocked_contact!=Some(frame) {surface.blocked_contact=None;}
    }
    let allowed=fresh&&!changed&&!geom_changed&&!retired&&surface.blocked_contact.is_none();
    let mut drag_delta=0.0;
    let mut scrolling=false;
    if allowed {
        if pressed {surface.drag=pos.filter(|pt|body.contains(*pt)).map(|pt|(pt,pt,false));}
        if let Some((start,last,dragging))=surface.drag.as_mut() {
            if let Some(pos)=pos {
                if down && (pos-*start).length()>8.0*s {*dragging=true;}
                if *dragging {drag_delta=pos.y-last.y;*last=pos;scrolling=true;}
            }
        }
        if released||!down {surface.drag=None;}
    } else {surface.drag=None;}
    // Let the same drag continue scrolling; Focus retires that whole contact before any row activation.
    let root=opener().with(("wishlist-checklist",opened));
    let previous=surface.focus.current;
    surface.focus.begin_drawer(ui,input.dir.filter(|_|allowed&&!contact),
        allowed&&!contact&&input.confirm&&!input.raw_move, |_|false,false);
    if !items.iter().any(|row|Some(row.choice.id(root))==surface.focus.current) {
        surface.focus.current=items.iter().find(|row|matches!(row.choice,Choice::Category(_)))
            .or_else(||items.first()).map(|row|row.choice.id(root));
    }
    if !allowed||scrolling||input.raw_move||wheel.abs()>0.01 {
        surface.focus.take_press();
        surface.focus.retire_drawer_pointer_for_repaint();
    }
    let active=items.iter().position(|row|Some(row.choice.id(root))==surface.focus.current).unwrap_or(0);
    let top=active as f32*row_h;
    if allowed {surface.offset=(surface.offset-wheel-drag_delta).clamp(0.0,(total-body_h).max(0.0));}
    if previous!=surface.focus.current||geom_changed||changed||surface.focus.moved {
        if top<surface.offset {surface.offset=top;}
        else if top+row_h>surface.offset+body_h {surface.offset=top+row_h-body_h;}
    }
    surface.offset=surface.offset.clamp(0.0,(total-body_h).max(0.0));
    #[cfg(test)]
    surface.visible_rows.clear();
    let mut picked=None;
    for (i,row) in items.iter().enumerate() {
        let rect=Rect::from_min_size(pos2(body.left(),body.top()+i as f32*row_h-surface.offset),vec2(body.width(),row_h));
        let visible=rect.intersect(body).intersect(ui.clip_rect());
        let full=visible.is_positive()&&visible.height()+0.5>=rect.height()&&visible.width()+0.5>=rect.width();
        #[cfg(test)]
        if full {surface.visible_rows.push((row.choice,rect));}
        let hit=surface.focus.item(ui,row.choice.id(root),rect,if full&&!scrolling{body}else{Rect::NOTHING},Place::Page);
        if let Some(response)=&hit.response {
            // Deliberately static class label and checked bit only.
            response.widget_info(||category_widget_info(*row,ui.is_enabled()));
        }
        if allowed&&!scrolling&&wheel.abs()<=0.01&&!input.raw_move&&hit.activated {
            if full && picked.is_none() {picked=Some(row.choice);}
            else if !full {
                let top=i as f32*row_h;
                surface.offset=if top<surface.offset{top}else{top+row_h-body_h};
                ctx.request_repaint();
            }
        }
        if !visible.is_positive() {continue;}
        let focus=surface.focus.current==Some(row.choice.id(root));
        let ink=if focus{Color32::from_rgb(35,38,46)}else{Color32::from_rgb(220,222,223)};
        let painter=p.with_clip_rect(visible);
        if focus {painter.rect_filled(rect,0,Color32::WHITE);}
        let count=match row.choice {
            Choice::Category(_)=>painter.layout_no_wrap(format!("{}",row.count),font.clone(),ink),
            Choice::DisableAll=>painter.layout_no_wrap(String::new(),font.clone(),ink),
        };
        let right=rect.right()-pad-check-pad;
        let label_right=if matches!(row.choice,Choice::Category(_)){right-count.size().x-pad}else{rect.right()-pad};
        let lines=((row_h-2.0*pad)/(font.size*1.22)).floor().max(1.0) as usize;
        let label=match row.choice {
            Choice::Category(id)=>name(id).unwrap_or(""),
            Choice::DisableAll=>t!("Disable all category notifications"),
        };
        let g=visible_label(&painter,label,font.clone(),ink,(label_right-rect.left()-pad).max(1.0),lines);
        let label_clip=Rect::from_min_max(pos2(rect.left()+pad,rect.top()),pos2(label_right.max(rect.left()+pad),rect.bottom()));
        painter.with_clip_rect(label_clip.intersect(visible)).galley(pos2(rect.left()+pad,rect.center().y-g.size().y*0.5),g,ink);
        if matches!(row.choice,Choice::Category(_)) {
            painter.galley(pos2(right-count.size().x,rect.center().y-count.size().y*0.5),count,ink);
            let square=Rect::from_center_size(pos2(rect.right()-pad-check*0.5,rect.center().y),vec2(check,check));
            painter.rect_stroke(square,2,Stroke::new(1.5*s,ink),StrokeKind::Inside);
            if row.checked {painter.text(square.center(),Align2::CENTER_CENTER,"✓",font.clone(),ink);}
        }
    }
    if total>body_h+0.5 {
        let thumb=(body_h*body_h/total).max(4.0).min(body_h);
        let top=body.top()+(body_h-thumb)*surface.offset/(total-body_h);
        p.with_clip_rect(body).rect_filled(Rect::from_min_size(pos2(body.right()-3.0,top),vec2(3.0,thumb)),1,Color32::GRAY);
    }
    surface.focus.hide_ring();
    surface.presented=Some((version,items));
    surface.painted=Some(frame);
    picked
}

fn confirmed_request(receipt:u64,receipt_current:bool,ready:Option<(u64,bool)>)->bool {
    receipt_current&&ready==Some((receipt,true))
}

pub(super) fn draw(bp:&mut BigPicture, ui:&Ui, f:&mut Frame, screen:Rect,input:&SettingsDropdownFrame) {
    let ctx=ui.ctx();
    let Some(mut picker)=bp.settings.listed_dropdown.wishlist_categories.take() else {return;};
    let valid=Scope::current(bp,f,ctx)==Some(picker.scope) && picker.visit_matches(bp,ctx);
    let body=body_rect(ui,screen.intersect(f.view));
    if !valid || body.is_none() {
        // No retained watch / rows when the actual private surface cannot paint.
        drop(picker);
        bp.settings.listed_dropdown.context=None;
        bp.settings.listed_dropdown.closed_frame=Some(ctx.cumulative_frame_nr());
        ctx.request_repaint();
        return;
    }
    let body=body.unwrap();
    let mut readout=picker.watch.readout(&f.app.state);
    use WishlistCategoryReadout::*;
    if matches!(&readout,Unavailable(client::WishlistCategoryError::NotCurrent)) {
        drop(picker);
        bp.settings.listed_dropdown.context=None;
        bp.settings.listed_dropdown.closed_frame=Some(ctx.cumulative_frame_nr());
        restore_listed_choice(bp,NOTIFICATIONS,opener());
        ctx.request_repaint();
        return;
    }
    let mut confirmed:Option<WishlistCategorySnapshot>=None;
    if let Some(rx)=picker.pending.as_mut() {
        match rx.try_recv() {
            Err(TryRecvError::Empty)=>{},
            Ok(Ok(snapshot))=>{
                picker.pending=None;
                readout=picker.watch.readout(&f.app.state);
                let live=match &readout {Ready(live)=>Some((live.request_id(),live.is_current(&f.app.state))),_=>None};
                if confirmed_request(snapshot.request_id(),snapshot.is_current(&f.app.state),live) {
                    confirmed=Some(snapshot);
                } else {picker.failed=true;}
            }
            Ok(Err(_))|Err(TryRecvError::Closed)=>{picker.pending=None;picker.failed=true;}
        }
    }
    if picker.failed {
        message(&mut picker.surface,ui,body,f.s,t!("Wishlist category change could not be confirmed."));
    } else if picker.pending.is_some() {
        message(&mut picker.surface,ui,body,f.s,t!("Saving…"));
        ctx.request_repaint_after(std::time::Duration::from_millis(80));
    } else {
        let ready=confirmed.or_else(||match &readout {Ready(snapshot)=>Some(snapshot.clone()),_=>None});
        if let Some(snapshot)=ready {
            if let Some(rows)=snapshot.categories(&f.app.state) {
                match project(rows) {
                    Some(items) if !items.is_empty()=>{
                        let choice=draw_list(&mut picker.surface,ui,body,f.s,picker.opened,snapshot.request_id(),
                            items,|id|rows.iter().find(|r|r.id()==id).map(|r|r.name_for_current_visual_ui()),input);
                        if let Some(choice)=choice && Scope::current(bp,f,ctx)==Some(picker.scope)
                            && snapshot.is_current(&f.app.state) && !ctx.will_discard()
                            && ctx.current_pass_index()==0
                        {
                            picker.pending=f.app.client.try_set_wishlist_category_notifications(
                                &f.app.state,&picker.watch,&snapshot,choice.edit());
                            if picker.pending.is_none(){picker.failed=true;}
                            ctx.request_repaint();
                        }
                    }
                    Some(_)=>message(&mut picker.surface,ui,body,f.s,t!("No wishlist categories to show.")),
                    None=>message(&mut picker.surface,ui,body,f.s,t!("Wishlist categories are unavailable.")),
                }
            } else {
                message(&mut picker.surface,ui,body,f.s,t!("Wishlist categories are unavailable."));
            }
        } else {
            match &readout {
                Loading|Saving=>{
                    message(&mut picker.surface,ui,body,f.s,t!("Loading…"));
                    ctx.request_repaint_after(std::time::Duration::from_millis(80));
                }
                _=>message(&mut picker.surface,ui,body,f.s,t!("Wishlist categories are unavailable.")),
            }
        }
    }
    bp.settings.listed_dropdown.wishlist_categories=Some(picker);
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_wish_category_picker_nine_ten_hidden_zero_and_exact_edit() {
        let nine=project_values((1..=9).map(|id|(id,0,id==7))).unwrap();
        assert_eq!(nine.len(),10); // 9 actual categories + separate disable-all action
        assert_eq!(nine[0].choice,Choice::DisableAll);
        assert_eq!(nine[1].choice,Choice::Category(7));
        assert!(nine.iter().any(|r|r.choice==Choice::Category(1)));
        let ten=project_values((1..=10).map(|id|(id,if id==4{1}else{0},id==7))).unwrap();
        assert_eq!(ten.iter().map(|r|r.choice).collect::<Vec<_>>(),
            [Choice::DisableAll,Choice::Category(7),Choice::Category(4)]);
        assert_eq!(Choice::Category(7).edit(),WishlistCategoryEdit::Flip(7));
        assert_eq!(Choice::DisableAll.edit(),WishlistCategoryEdit::DisableAllOptedIn);
        assert!(project_values(std::iter::empty()).unwrap().is_empty());
        assert!(project_values((1..=10).map(|id|(id,0,false))).unwrap().is_empty());
        assert!(project_values([(3,4,false),(3,5,true)]).is_none());
        assert!(project_values([(0,1,false)]).is_none());
        assert!(project_values((1..=257).map(|id|(id,1,false))).is_none());
    }

    #[test]
    fn w52_wish_category_picker_duplicate_batch_receipt_and_static_metadata() {
        let (back,incoming)=input_batch(&[(Press::A,false),(Press::A,false)],false);
        assert!(!back&&!incoming.confirm);
        let (_,repeat)=input_batch(&[(Press::A,true)],false);
        assert!(!repeat.confirm);
        let (_,move_a)=input_batch(&[(Press::Move(Dir::Down),false),(Press::A,false)],false);
        assert!(!move_a.confirm&&move_a.raw_move);
        let (back,both)=input_batch(&[(Press::A,false),(Press::B,false)],false);
        assert!(back&&!both.confirm);
        let (back,repeat_b)=input_batch(&[(Press::B,true)],false);
        assert!(!back&&!repeat_b.confirm);
        let (_,fresh)=input_batch(&[(Press::A,false)],false);
        assert!(fresh.confirm);

        assert!(confirmed_request(8,true,Some((8,true))));
        assert!(!confirmed_request(8,true,Some((9,true))));
        assert!(!confirmed_request(8,false,Some((8,true))));
        assert!(!confirmed_request(8,true,Some((8,false))));
        assert!(!confirmed_request(8,true,None)); // unconfirmed/error/stale watch never equals actual success

        let scope=Scope{owner:42,epoch:5,page:7,entered_at:0,viewport:egui::ViewportId::ROOT};
        let first=EntryGate::observe(None,scope,1,false);
        assert!(!first.armed);
        let next=EntryGate::observe(Some(first),scope,2,true);
        assert!(next.armed);
        let switched=Scope{owner:43,..scope};
        let stale_down=EntryGate::observe(Some(next),switched,3,true);
        assert!(!stale_down.armed);
        let stale_release=EntryGate::observe(Some(stale_down),switched,4,true);
        assert!(!stale_release.armed);
        assert!(EntryGate::observe(Some(stale_release),switched,5,false).armed);
        assert!(!EntryGate::observe(Some(next),scope,7,false).armed);

        let row=RowModel{choice:Choice::Category(3),checked:true,count:123};
        let widget=category_widget_info(row,true);
        let info=format!("{widget:?}");
        assert!(info.contains(t!("Wishlist category")));
        assert!(!info.contains("PRIVATE-SYNTHETIC-CATEGORY")&&!info.contains("123"));
    }

    #[test]
    fn w52_wish_category_picker_256_long_names_150_scroll_and_reorder() {
        let ctx=egui::Context::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(640.0,360.0));
        let opened=ctx.cumulative_frame_nr();
        let mut surface=Surface::default();
        let mut items=project_values((1..=256).map(|id|(id,1,false))).unwrap();
        let private_name="PRIVATE-SYNTHETIC-CATEGORY ".repeat(19);
        let root_id=opener().with(("wishlist-checklist",opened));
        let mut time=0.0;
        let mut pass=|surface:&mut Surface, version:u64, rows:&[RowModel], scale:f32,
            presses:&[(Press,bool)], events:Vec<egui::Event>| {
            time+=1.0/120.0;
            let (back,input)=input_batch(presses,false);
            let mut result=None;
            let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),
                time:Some(time),events,..Default::default()},|ui|{
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx,150);
                if !back {result=draw_list(surface,ui,screen,scale,opened,version,rows.to_vec(),
                    |_|Some(private_name.as_str()),&input);}
            });
            // No private string in any outgoing widget event. Actual self-painted
            // text in shapes is permitted for this current synthetic visit.
            assert!(!format!("{:?}",out.platform_output.events).contains("PRIVATE-SYNTHETIC-CATEGORY"));
            out.textures_delta.clear();
            result
        };
        assert_eq!(pass(&mut surface,1,&items,1.5,&[(Press::A,false)],vec![]),None);
        assert_eq!(pass(&mut surface,1,&items,1.5,&[],vec![]),None);
        assert_eq!(surface.focus.current,Some(Choice::Category(1).id(root_id)));
        assert!(surface.visible_rows.iter().any(|(c,r)|*c==Choice::Category(1)&&screen.contains_rect(*r)));
        assert_eq!(pass(&mut surface,1,&items,1.5,&[(Press::A,false)],vec![]),Some(Choice::Category(1)));
        // The next actual registered row follows controller movement, not private names.
        for id in 2..=256 {
            assert_eq!(pass(&mut surface,1,&items,1.5,&[(Press::Move(Dir::Down),false)],vec![]),None);
            assert_eq!(pass(&mut surface,1,&items,1.5,&[],vec![]),None);
            assert_eq!(surface.focus.current,Some(Choice::Category(id).id(root_id)));
            assert!(surface.visible_rows.iter().any(|(c,r)|*c==Choice::Category(id)&&screen.contains_rect(*r)));
        }
        assert!(surface.offset>0.0);
        let rect=surface.visible_rows.iter().find(|(c,_)|*c==Choice::Category(256)).unwrap().1;
        let edge=|pos,pressed|vec![egui::Event::Touch{device_id:egui::TouchDeviceId(1),id:egui::TouchId(1),
            phase:if pressed{egui::TouchPhase::Start}else{egui::TouchPhase::End},pos,force:None},
            egui::Event::PointerMoved(pos),egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,
                pressed,modifiers:egui::Modifiers::NONE}];
        assert_eq!(pass(&mut surface,1,&items,1.5,&[],edge(rect.center(),true)),None);
        items.rotate_right(1); // same stable ID, new order and new backend receipt
        assert_eq!(pass(&mut surface,2,&items,1.5,&[],edge(rect.center(),false)),None);
        assert_eq!(surface.focus.current,Some(Choice::Category(256).id(root_id)));
        assert_eq!(pass(&mut surface,2,&items,1.5,&[],vec![]),None);
        assert_eq!(pass(&mut surface,2,&items,1.5,&[],vec![]),None);
        let rect=surface.visible_rows.iter().find(|(c,_)|*c==Choice::Category(256)).unwrap().1;
        assert_eq!(pass(&mut surface,2,&items,1.5,&[],edge(rect.center(),true)),None);
        assert_eq!(pass(&mut surface,2,&items,1.5,&[],edge(rect.center(),false)),Some(Choice::Category(256)));
        assert_eq!(pass(&mut surface,2,&items,1.5,&[(Press::B,false),(Press::A,false)],vec![]),None);
        let mut bp=BigPicture::default();
        bp.open_settings_at(NOTIFICATIONS,0.0);
        return_to_root(&mut bp,(27.0,53.0));
        assert_eq!(bp.focus.current,Some(opener()));
        let scroll=bp.scroller("rows");
        assert_eq!((scroll.pos,scroll.target),(27.0,53.0));
    }
}
