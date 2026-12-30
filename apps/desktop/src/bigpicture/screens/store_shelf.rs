//! Native read-only shelf controller. The Store extension owns the exact
//! query, market, price, content and cursor authority; paint never invents it.
use super::*;
use crate::builtin::store::{NativeShelf,NativeShelfScope,NativeShelfStamp,NativeShelfPage,NativeShelfStatus,NativeShelfAction};

fn current(bp:&BigPicture,f:&Frame,ui:&Ui,kind:NativeShelf,visit:u64)->bool {
    bp.page()==Page::StoreShelf(kind,visit) && bp.active && !bp.in_game()
        && bp.menu.is_none() && bp.quick_access.is_none() && !bp.pin_modal_open()
        && !bp.is_lock_screen_active()
        && !bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Store)
        && !f.app.demo && !f.app.exiting && f.app.state.online()
        && ui.is_enabled() && ui.is_visible()
        && ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard()
        && crate::bigpicture::handoff::focused(ui.ctx())
}

#[derive(Clone, PartialEq)]
struct ShelfProjection {
    // The stamp remains the backend's action authority. This memo contains
    // only paint identity and geometry, never a price or availability cache.
    stamp: Id,
    cards: Vec<Id>,
    controls: (bool, bool, Option<&'static str>, u8),
    anchor: egui::Pos2,
    width: f32,
    scale: f32,
    clip: Rect,
}

impl ShelfProjection {
    fn source_changed(&self, old: &Self) -> bool {
        self.stamp != old.stamp || self.cards != old.cards || self.controls != old.controls
    }
}

#[derive(Clone)]
struct ShelfMemo {
    projection: ShelfProjection,
    retired_contact: bool,
}

fn fence_projection(bp: &mut BigPicture, ui: &Ui, next: ShelfProjection) {
    let key = Id::unique("native-shelf-input-projection");
    let previous = ui.ctx().data(|d| d.get_temp::<ShelfMemo>(key));
    let changed = previous.as_ref().is_some_and(|old| old.projection != next);
    // Asynchronously admitted cards can insert ahead of an existing card
    // with the same request stamp. Never forward an old A to a changed list.
    if previous.as_ref().is_some_and(|old| next.source_changed(&old.projection)) {
        let _ = bp.focus.take_press();
    }
    let (blocked, retired_contact) = ui.input(|i| super::store_editions::pointer_fence(
        previous.as_ref().is_some_and(|old| old.retired_contact), changed,
        i.pointer.primary_down(), i.pointer.primary_pressed(), i.pointer.primary_released()));
    if blocked {
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    ui.ctx().data_mut(|d| d.insert_temp(key, ShelfMemo {projection: next, retired_contact}));
}

fn visible_hit(hit:&Hit,rect:Rect,ui:&Ui,f:&Frame)->bool {
    hit.activated && rect.is_positive() && ui.clip_rect().intersect(f.view).contains_rect(rect)
}

pub(super) fn opener(bp:&mut BigPicture,ui:&Ui,f:&mut Frame,y:&mut f32,
    kind:NativeShelf,scope:&NativeShelfScope)->bool {
    let key=Id::unique(("bp-store-shelf-see-all",kind,scope));
    let left=f.view.left()+f.pad;
    let (rect,hit)=button(bp,ui,f,key,pos2(left,*y),0.0,Some(icons::CARET_RIGHT),t!("See all"),Kind::Secondary,None);
    *y=rect.bottom()+16.0*f.s;
    if !visible_hit(&hit,rect,ui,f) || bp.page()!=Page::Tab(Tab::Store) || !bp.active
        || bp.in_game() || bp.menu.is_some() || bp.quick_access.is_some() || bp.pin_modal_open()
        || bp.is_lock_screen_active() || f.app.demo || f.app.exiting || !f.app.state.online()
        || !ui.is_enabled() || ui.ctx().will_discard() || ui.ctx().current_pass_index()!=0
        || bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Store)
        || !crate::bigpicture::handoff::focused(ui.ctx()) {
        return false;
    }
    let fresh=with_store(f.app,f.actions,|store,cx|store.native_shelf_scope(cx)).flatten();
    if fresh.as_ref()!=Some(scope){return false;}
    // Same actual Store row is remembered by the ordinary root stack. The
    // scope is part of its ID, so old-market B cannot target a new shelf.
    bp.focus.current=Some(key);
    bp.focus.pause_frame();
    let visit=bp.page_focus_epoch.wrapping_add(1);
    bp.open(Page::StoreShelf(kind,visit),f.now);
    bp.page()==Page::StoreShelf(kind,visit)
}

// Detail navigation remembers only the painted id, not a Store capability or
// cached product. The Store still owns every visibility and action decision.
#[derive(Clone, Copy)]
struct ShelfReturn { kind: NativeShelf, visit: u64, row: Id }

impl ShelfReturn {
    fn same_visit(self, kind: NativeShelf, visit: u64) -> bool {
        self.kind == kind && self.visit == visit
    }

    fn destination(self, kind: NativeShelf, visit: u64, focus: Option<Id>,
        still_visible: impl FnOnce(Id) -> bool, fallback: Id) -> Option<Id>
    {
        if !self.same_visit(kind, visit) {
            return None;
        }
        match focus {
            Some(row) if row == self.row => Some(if still_visible(row) { row } else { fallback }),
            None => Some(fallback),
            Some(_) => None,
        }
    }
}

fn return_slot(ctx: &egui::Context) -> Id {
    Id::unique(("native-shelf-detail-return", ctx.viewport_id()))
}

// A shelf return is only a local focus anchor. Do not retain it across a
// retired shelf, Family View restriction or loss of the online Store route.
pub(super) fn retire_detail_return_elsewhere(bp: &BigPicture, ctx: &egui::Context, online: bool) {
    let slot = return_slot(ctx);
    ctx.data_mut(|data| {
        let keep = online && !bp.is_surface_pin_restricted(
            crate::bigpicture::system::family_pin::RestrictedSurface::Store)
            && data.get_temp::<Option<ShelfReturn>>(slot).flatten().is_some_and(|anchor|
                bp.stack.iter().any(|page| matches!(page, Page::StoreShelf(kind, visit)
                    if anchor.same_visit(*kind, *visit))));
        if !keep { let _ = data.remove_temp::<Option<ShelfReturn>>(slot); }
    });
}

fn control_id(stamp: &NativeShelfStamp, key: &str) -> Id {
    Id::unique(("native-shelf-control", stamp, key))
}

fn item_id(stamp: &NativeShelfStamp, app: AppId) -> Id {
    Id::unique(("native-shelf-item", stamp, app))
}

fn restore_card(bp: &mut BigPicture, ui: &Ui, snap: &NativeShelfPage, kind: NativeShelf, visit: u64) {
    let slot = return_slot(ui.ctx());
    let Some(anchor) = ui.ctx().data_mut(|d| d.remove_temp::<Option<ShelfReturn>>(slot)).flatten() else { return; };
    let visible = |row| matches!(&snap.status, NativeShelfStatus::Ready { items, .. }
        if items.iter().any(|card| item_id(&snap.stamp, card.item.app_id) == row));
    if !anchor.same_visit(kind, visit) { return; }
    // Fence the entire exact return frame even if its original focus was
    // revoked before paint. Do not transfer the detail's A or trailing up.
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    let Some(target) = anchor.destination(kind, visit, bp.focus.current, visible, control_id(&snap.stamp, "any")) else { return; };
    if target != anchor.row {
        bp.focus.redirect_direction(target);
        bp.preferred = Some(target);
        ui.ctx().request_repaint();
    }
}

// No interactive registration for a missing cursor. Kind::Muted alone still
// participates in focus navigation and emits a confirmation on pointer up.
fn navigation_button(bp: &mut BigPicture, ui: &Ui, theme: &ui::Theme, s: f32, id: Id,
    at: egui::Pos2, label: &str, selected: bool, enabled: bool) -> (Rect, Option<Hit>)
{
    if enabled {
        let (r, hit) = button_with_theme(bp, ui, theme, s, id, at, 0.0, None, label,
            if selected { Kind::Primary } else { Kind::Secondary }, None);
        return (r, Some(hit));
    }
    let slot = Rect::from_min_size(at, vec2(paint::pill_width(ui, false, label, s), 72.0*s));
    if is_steam_skin(ui.ctx()) {
        use crate::bigpicture::steam_skin::{SpMetrics, SpPalette, SpTypography};
        let height = (50.0*s).max(paint::MIN_HIT_TARGET_PX).min(slot.height());
        let face = Rect::from_center_size(slot.center(), vec2(slot.width(), height));
        let radius = paint::radius(SpMetrics::RADIUS_SM * s);
        let p = ui.painter();
        p.rect_filled(face, radius, SpPalette::GREYNEUTRAL_5);
        p.rect_stroke(face, radius, egui::Stroke::new(1.0, SpPalette::GREYNEUTRAL_8), egui::StrokeKind::Inside);
        paint::line(p, face.center(), Align2::CENTER_CENTER, label, w::font_bold(SpTypography::FIELD_LABEL * s),
            SpPalette::GREYNEUTRAL_10, (face.width() - 20.0*s).max(1.0));
    } else {
        let inert = Hit { focused: false, activated: false, glow: 0.0, response: None };
        paint::pill(ui, theme, slot, None, label, Kind::Muted, &inert, s, None);
    }
    (slot, None)
}

fn control(bp:&mut BigPicture,ui:&Ui,f:&Frame,snap:&NativeShelfPage,
    x:&mut f32,y:&mut f32,key:&str,label:&str,selected:bool,enabled:bool)->bool {
    let left=f.view.left()+f.pad;
    let right=f.view.right()-f.pad;
    let predicted=paint::pill_width(ui,false,label,f.s);
    if *x>left && *x+predicted>right { *x=left;*y+=76.0*f.s; }
    let (rect,hit)=navigation_button(bp,ui,&f.t,f.s,control_id(&snap.stamp,key),
        pos2(*x,*y),label,selected,enabled);
    *x=rect.right()+16.0*f.s;
    hit.is_some_and(|hit|visible_hit(&hit,rect,ui,f))
}

fn applied(bp:&mut BigPicture,f:&mut Frame,ui:&Ui,kind:NativeShelf,visit:u64,
    stamp:&NativeShelfStamp,action:NativeShelfAction)->bool {
    if !current(bp,f,ui,kind,visit){return false;}
    if with_store(f.app,f.actions,|store,cx|store.native_shelf_action(cx,stamp,action))!=Some(true){return false;}
    bp.focus.pause_frame();
    bp.focus.current=None;
    let scroll=bp.scroller("page");
    scroll.pos=0.0;scroll.target=0.0;
    ui.ctx().request_repaint();
    true
}

pub(super) fn page(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame,top:f32,
    kind:NativeShelf,visit:u64)->f32 {
    let s=f.s;
    paint_steam_viewport_bg(ui,f,top);
    let mut y=top+16.0*s;
    let left=f.view.left()+f.pad;
    let width=(f.view.width()-2.0*f.pad).max(1.0);
    heading(ui,f,&mut y,&kind.title());
    if !f.app.state.online() || f.app.demo || f.app.exiting || bp.in_game()
        || bp.is_lock_screen_active() || bp.pin_modal_open()
        || bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Store) {
        store_link_notice(ui,f,y);
        return y-top+400.0*s;
    }
    bp.store_shelf_live=Some(visit);
    let allow_start=current(bp,f,ui,kind,visit);
    let Some(snap)=with_store(f.app,f.actions,|store,cx|store.native_shelf_page(cx,kind,visit,allow_start)).flatten() else {
        store_link_notice(ui,f,y);
        return y-top+400.0*s;
    };
    if allow_start {
        let (cards, mode) = match &snap.status {
            NativeShelfStatus::Loading => (Vec::new(), 0),
            NativeShelfStatus::Failed => (Vec::new(), 1),
            NativeShelfStatus::Ready {items, ..} => (items.iter().map(|card|
                Id::unique(("native-shelf-item",&snap.stamp,card.item.app_id))).collect(), 2),
        };
        fence_projection(bp,ui,ShelfProjection {
            stamp: Id::unique(("native-shelf-projection",&snap.stamp)),
            cards, controls:(snap.previous,snap.next,snap.currency,mode),
            anchor:pos2(left,y), width, scale:s, clip:ui.clip_rect().intersect(f.view),
        });
        restore_card(bp,ui,&snap,kind,visit);
    }
    let mut x=left;
    let mut action=None;
    if control(bp,ui,f,&snap,&mut x,&mut y,"any",t!("Any price"),snap.limit.is_none(),true) {
        action=Some(NativeShelfAction::Price(None));
    }
    if let Some(code)=snap.currency {
        for (key,max) in [("500",500),("1000",1000),("2000",2000),("4000",4000)] {
            let label=t!("Under {price}",price=store::Price::format(u64::from(max),code));
            if control(bp,ui,f,&snap,&mut x,&mut y,key,&label,snap.limit==Some(max),true) {
                action=Some(NativeShelfAction::Price(Some(max)));
            }
        }
        y+=76.0*s;
    }else{
        y+=76.0*s;
        y=paint::wrapped(ui.painter(),pos2(left,y),t!("Wallet currency is unknown."),
            w::font(18.0*s),f.t.text_dim,width,usize::MAX).bottom()+12.0*s;
    }
    x=left;
    if control(bp,ui,f,&snap,&mut x,&mut y,"previous",t!("Previous"),false,snap.previous) {
        action=Some(NativeShelfAction::Previous);
    }
    if control(bp,ui,f,&snap,&mut x,&mut y,"next",t!("Next"),false,snap.next) {
        action=Some(NativeShelfAction::Next);
    }
    y+=76.0*s;
    let label=t!("Page {page}",page=snap.page.saturating_add(1));
    y=paint::wrapped(ui.painter(),pos2(left,y),&label,w::font(18.0*s),f.t.text_dim,width,usize::MAX).bottom()+14.0*s;
    if let Some(action)=action && applied(bp,f,ui,kind,visit,&snap.stamp,action){return y-top;}
    match &snap.status {
        NativeShelfStatus::Loading=>{
            store_status_readout(ui,f,y,icons::STORE,t!("Loading…"),"");
            y+=400.0*s;
        },
        NativeShelfStatus::Failed=>{
            y=paint::wrapped(ui.painter(),pos2(left,y),t!("The store didn't load"),
                w::font(22.0*s),f.t.text_dim,width,usize::MAX).bottom()+16.0*s;
            x=left;
            if control(bp,ui,f,&snap,&mut x,&mut y,"retry",t!("Try again"),false,true)
                && applied(bp,f,ui,kind,visit,&snap.stamp,NativeShelfAction::Retry) {return y-top;}
            y+=80.0*s;
        },
        NativeShelfStatus::Ready{items,checking,total:_}=>{
            if items.is_empty(){
                let label=if *checking {t!("Loading…")}else{t!("No results on this page.")};
                y=paint::wrapped(ui.painter(),pos2(left,y),label,w::font(22.0*s),f.t.text_dim,width,usize::MAX).bottom()+18.0*s;
                // Next is driven by the real advancing source cursor above,
                // not by the count of visible or authorized items.
            }
            let gap=26.0*s;
            let columns=(((width+gap)/(380.0*s+gap)).floor() as usize).clamp(1,4);
            let tile_w=((width-gap*(columns.saturating_sub(1) as f32))/columns as f32).max(1.0);
            let tile_h=tile_w*215.0/460.0;
            let row_h=tile_h+90.0*s;
            let clip=ui.clip_rect().intersect(f.view);
            for (i,card) in items.iter().enumerate(){
                let item=&card.item;
                let row=i/columns;let column=i%columns;
                let rect=Rect::from_min_size(pos2(left+column as f32*(tile_w+gap),y+row as f32*row_h),vec2(tile_w,tile_h));
                let key=item_id(&snap.stamp,item.app_id);
                let mut hit=bp.focus.item(ui,key,rect,clip,Place::Page);
                let opened=visible_hit(&hit,rect,ui,f);
                // Use the existing safe projection and art/text skin. Only
                // the freshly revalidated shelf route below may navigate.
                hit.activated=false;
                if rect.expand(80.0*s).intersect(clip).is_positive(){
                    store_tile_with_query_price(bp,ui,f,rect,&hit,i.min(8),item,Some(true),false,
                        Some(card.price_label.as_deref()));
                }
                if opened && current(bp,f,ui,kind,visit)
                    && with_store(f.app,f.actions,|store,cx|store.native_shelf_action(
                        cx,&snap.stamp,NativeShelfAction::Open(item.app_id)))==Some(true) {
                    bp.focus.current=Some(key);
                    bp.open(Page::StoreApp(item.app_id),f.now);
                    if bp.page()==Page::StoreApp(item.app_id) {
                        let slot=return_slot(ui.ctx());
                        ui.ctx().data_mut(|d|d.insert_temp(slot,Some(ShelfReturn{kind,visit,row:key})));
                    }
                    return y-top+row_h*(row+1) as f32;
                }
            }
            y+=row_h*items.len().div_ceil(columns) as f32;
        },
    }
    y-top+22.0*s
}

#[cfg(test)]
mod family_store_nav_tests {
    use super::*;

    #[test]
    fn w52_shelf_detail_return_preserves_only_current_row_and_origin() {
        let mut bp = BigPicture::default();
        bp.switch_tab(Tab::Store, 1.0, true);
        let opener = Id::new("fixture see all");
        bp.focus.current = Some(opener);
        let kind = NativeShelf::Specials;
        let visit = bp.page_focus_epoch.wrapping_add(1);
        let page = Page::StoreShelf(kind, visit);
        bp.open(page.clone(), 2.0);
        let row = Id::new(("fixture stamp", 17));
        let fallback = Id::new(("next fixture stamp", "any"));
        let anchor = ShelfReturn { kind, visit, row };
        bp.focus.current = Some(row);
        bp.open(Page::StoreApp(17), 3.0);
        bp.back(4.0);
        assert_eq!(bp.page(), page);
        assert_eq!(anchor.destination(kind, visit, bp.focus.current, |id| id == row, fallback), Some(row));
        assert_eq!(anchor.destination(kind, visit, bp.focus.current, |_| false, fallback), Some(fallback));
        assert_eq!(anchor.destination(kind, visit + 1, bp.focus.current, |_| true, fallback), None);
        assert_eq!(anchor.destination(kind, visit, None, |_| panic!("old row must not be read"), fallback), Some(fallback));
        assert_eq!(anchor.destination(kind, visit, Some(opener), |_| true, fallback), None);
        bp.back(5.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Store));
        assert_eq!(bp.focus.current, Some(opener));
    }

    #[test]
    fn w52_shelf_return_ticket_drops_when_online_route_is_retired() {
        let mut bp = BigPicture::default();
        let ctx = egui::Context::default();
        let key = return_slot(&ctx);
        let kind = NativeShelf::Specials;
        let visit = 19;
        let ticket = ShelfReturn { kind, visit, row: Id::new("synthetic row") };
        bp.stack.push(Page::StoreShelf(kind, visit));
        ctx.data_mut(|data| data.insert_temp(key, Some(ticket)));
        retire_detail_return_elsewhere(&bp, &ctx, true);
        assert!(ctx.data(|data| data.get_temp::<Option<ShelfReturn>>(key).flatten()).is_some());
        retire_detail_return_elsewhere(&bp, &ctx, false);
        assert!(ctx.data(|data| data.get_temp::<Option<ShelfReturn>>(key).flatten()).is_none());
        ctx.data_mut(|data| data.insert_temp(key, Some(ticket)));
        let _ = bp.stack.pop();
        retire_detail_return_elsewhere(&bp, &ctx, true);
        assert!(ctx.data(|data| data.get_temp::<Option<ShelfReturn>>(key).flatten()).is_none());

        use crate::bigpicture::system::family_pin::{LockScreenPolicy, PinCode, PinLockController, PinLockRecord};
        bp.stack.push(Page::StoreShelf(kind, visit));
        let code = PinCode::from_digits("1234").expect("synthetic fixture PIN");
        bp.pin_controller = Some(PinLockController::from_record(
            PinLockRecord::with_salt(&code, "abcdef0123456789", LockScreenPolicy::default())));
        ctx.data_mut(|data| data.insert_temp(key, Some(ticket)));
        retire_detail_return_elsewhere(&bp, &ctx, true);
        assert!(ctx.data(|data| data.get_temp::<Option<ShelfReturn>>(key).flatten()).is_none());
    }

    #[test]
    fn w52_shelf_unavailable_paging_does_not_capture_a_or_page_entry() {
        let mut bp = BigPicture::default();
        let ctx = egui::Context::default();
        let out = ctx.run_ui(Default::default(), |ui| {
            let old = Id::new("fixture previous"); let live = Id::new("fixture next");
            let t = ui::Theme::default();
            bp.focus.current = Some(old);
            bp.focus.begin(ui, None, true);
            let (slot, hit) = navigation_button(&mut bp, ui, &t, 1.0, old, pos2(8.0,8.0), "Previous", false, false);
            assert!(slot.is_positive() && hit.is_none());
            assert!(bp.focus.controller_press_on(old));
            bp.focus.take_press();
            let (next, hit) = navigation_button(&mut bp, ui, &t, 1.0, live, pos2(slot.right()+8.0,8.0), "Next", false, true);
            assert!(next.is_positive() && hit.is_some());
            bp.focus.end_drawer_entry(&[old, live], Id::new("fixture rail"));
            assert_eq!(bp.focus.current, Some(live));
        });
        out.drop_without_applying_deltas();
    }

    #[test]
    fn w52_offline_store_explains_confirmed_filter_without_reading_hidden_or_unknown_data() {
        assert!(matches!(offline_store_detail::<()>(Some(false), || panic!("no read")), OfflineStoreDetail::Hidden));
        assert!(matches!(offline_store_detail::<()>(None, || panic!("no read")), OfflineStoreDetail::Unavailable));
        assert!(matches!(offline_store_detail(Some(true), || Some(17)), OfflineStoreDetail::Cached(17)));
        assert!(matches!(offline_store_detail::<()>(Some(true), || None), OfflineStoreDetail::Unavailable));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, TouchPhase};

    // The real fence runs before a card is registered. The source request
    // remains identical while a newly admitted card moves the old one down.
    #[test]
    fn w52_native_shelf_same_stamp_reflow_cancels_old_contact_but_keeps_exact_back_card() {
        let ctx=egui::Context::default();
        let mut bp=BigPicture { active: true, ..Default::default() };
        let a=Id::unique("shelf fixture app 42");
        let b=Id::unique("shelf fixture app 43");
        let stamp=Id::unique("same accepted request");
        let clip=Rect::from_min_max(pos2(0.0,0.0),pos2(600.0,450.0));
        let rect=|i:usize| Rect::from_min_size(pos2(40.0,40.0+i as f32*90.0),vec2(260.0,80.0));
        let pt=pos2(100.0,80.0);
        let edge=|pressed| Event::PointerButton {pos:pt,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
        let touch=|id,phase| Event::Touch {device_id:egui::TouchDeviceId(9),
            id:egui::TouchId(id),phase,pos:pt,force:None};
        bp.focus.current=Some(a);
        let mut frame=|cards:&[Id],events,press,expected:Option<Id>| {
            let output=ctx.run_ui(egui::RawInput {screen_rect:Some(clip),events,..Default::default()},|ui| {
                bp.focus.begin(ui,None,press);
                fence_projection(&mut bp,ui,ShelfProjection {
                    stamp,cards:cards.to_vec(),controls:(false,true,Some("USD"),2),
                    anchor:pos2(40.0,40.0),width:260.0,scale:1.0,clip,
                });
                let mut fired=None;
                for (i,id) in cards.iter().copied().enumerate() {
                    if bp.focus.item(ui,id,rect(i),clip,Place::Page).activated {
                        assert!(fired.replace(id).is_none());
                    }
                }
                assert_eq!(fired,expected);
            });
            output.drop_without_applying_deltas();
        };
        frame(&[a],vec![],false,None);
        frame(&[a],vec![],false,None);
        frame(&[a],vec![touch(1,TouchPhase::Start),Event::PointerMoved(pt),edge(true)],false,None);
        frame(&[b,a],vec![],true,None);
        frame(&[b,a],vec![touch(1,TouchPhase::End),edge(false)],false,None);
        frame(&[b,a],vec![touch(2,TouchPhase::Start),Event::PointerMoved(pt),edge(true)],false,None);
        frame(&[b,a],vec![touch(2,TouchPhase::End),edge(false)],false,Some(b));
        assert_eq!(bp.focus.current,Some(b));
        let shelf=Page::StoreShelf(NativeShelf::Specials,7);
        bp.open(shelf.clone(),1.0);
        bp.focus.current=Some(b);
        bp.open(Page::StoreApp(43),2.0);
        bp.back(3.0);
        assert_eq!(bp.page(),shelf);
        assert_eq!(bp.focus.current,Some(b));
    }
}
