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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShelfReturn {
    kind:NativeShelf,
    visit:u64,
    domain:Id,
    page:usize,
    limit:Option<u32>,
    product:AppId,
    opener:Id,
    waiting:Option<u64>,
}

fn return_key()->Id {Id::unique("native-shelf-logical-return")}

fn shelf_card(stamp:&NativeShelfStamp,app:AppId)->Id {
    Id::unique(("native-shelf-item",stamp,app))
}

/// A return is earned by the root's original opener ID, not an arbitrary
/// Shelf visit. Incomplete data can hold that return until the exact product
/// appears; current input or a changed scope/query revokes it.
fn resolve_return(ticket:ShelfReturn,kind:NativeShelf,visit:u64,domain:Id,
    page:usize,limit:Option<u32>,epoch:u64,current:Option<Id>,deliberate:bool,
    found:Option<Id>,complete:bool)->(Option<ShelfReturn>,Option<Id>)
{
    if (ticket.kind,ticket.visit,ticket.domain,ticket.page,ticket.limit)!=(kind,visit,domain,page,limit) {
        return (None,None);
    }
    let (wait,focus)=resolve_browse_return(ticket.opener,ticket.waiting,epoch,current,deliberate,found,complete);
    (wait.map(|epoch|ShelfReturn{waiting:Some(epoch),..ticket}),focus)
}

// The accepted opener is stronger than the release used to return from
// detail. After that first return, new browsing input always revokes it.
fn resolve_browse_return(opener:Id,waiting:Option<u64>,epoch:u64,current:Option<Id>,
    deliberate:bool,found:Option<Id>,complete:bool)->(Option<u64>,Option<Id>) {
    let first=waiting.is_none()&&current==Some(opener);
    let waiting=waiting==Some(epoch)&&!deliberate;
    if !first&&!waiting {return (None,None);}
    if let Some(id)=found {return (None,Some(id));}
    if complete {return (None,None);}
    (Some(epoch),None)
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct HomeReturn {
    domain:Id,
    product:AppId,
    opener:Id,
    direct_return_epoch:u64,
    waiting:Option<u64>,
}

fn home_return_key()->Id {Id::unique("native-store-home-logical-return")}
fn home_domain(scope:&NativeShelfScope)->Id {Id::unique(("native-store-home-return",scope))}

fn home_owner_current(bp:&BigPicture,f:&Frame)->bool {
    bp.page()==Page::Tab(Tab::Store) && bp.active && !bp.in_game()
        && bp.menu.is_none() && bp.quick_access.is_none() && !bp.pin_modal_open()
        && !bp.is_lock_screen_active()
        && !bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Store)
        && !f.app.demo && !f.app.exiting && f.app.state.online()
}
fn home_current(bp:&BigPicture,ui:&Ui,f:&Frame)->bool {
    home_owner_current(bp,f) && ui.is_enabled() && ui.is_visible()
        && ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard()
        && crate::bigpicture::handoff::focused(ui.ctx())
}

pub(super) fn home_featured_id(app:AppId)->Id {Id::unique(("bp-feat",app))}
pub(super) fn home_section_id(section:&str,app:AppId)->Id {Id::unique(("bp-sec",section,app))}
pub(super) fn home_sections(sections:&[store::Section])->impl Iterator<Item=&store::Section> {
    sections.iter().filter(|s| !s.items.is_empty() || NativeShelf::from_key(&s.id).is_some()).take(6)
}

// Same IDs and visible-section bounds used by the actual preview paint.
// A different Pending card cannot extend this product's return. Denied
// content cannot get a focus ID; a real replacement section for the same
// product is eligible only after the original visibility gate has accepted it.
fn home_projection(ticket:HomeReturn,featured:&[store::Item],sections:&[store::Section],
    shown:&std::collections::HashMap<AppId,Option<bool>>)->(Option<Id>,bool) {
    let mut candidates=featured.iter().filter(|item|item.app_id==ticket.product)
        .map(|item|home_featured_id(item.app_id))
        .chain(home_sections(sections).flat_map(|sec|sec.items.iter()
            .filter(move |item|item.app_id==ticket.product)
            .map(move |item|home_section_id(&sec.id,item.app_id))));
    let first=candidates.next();
    if first.is_none(){return (None,true);}
    match shown.get(&ticket.product).copied().flatten() {
        Some(true)=>{
            let found=if first==Some(ticket.opener)||candidates.any(|id|id==ticket.opener){
                Some(ticket.opener)
            }else{first};
            (found,true)
        },
        Some(false)=>(None,true),
        None=>(None,false),
    }
}

fn resolve_home(ticket:HomeReturn,domain:Option<Id>,epoch:u64,current:Option<Id>,
    deliberate:bool,found:Option<Id>,complete:bool)->(Option<HomeReturn>,Option<Id>) {
    if domain!=Some(ticket.domain)||epoch!=ticket.direct_return_epoch{return (None,None);}
    let (wait,focus)=resolve_browse_return(ticket.opener,ticket.waiting,epoch,current,deliberate,found,complete);
    (wait.map(|epoch|HomeReturn{waiting:Some(epoch),..ticket}),focus)
}

pub(super) fn home_opener(bp:&BigPicture,ui:&Ui,f:&mut Frame,hit:&Hit)->Option<(Id,Id)> {
    if !home_current(bp,ui,f)||!hit.activated||!hit.focused{return None;}
    let opener=bp.focus.current?;
    if hit.response.as_ref().is_some_and(|r|r.id!=opener){return None;}
    let scope=with_store(f.app,f.actions,|st,cx|st.native_shelf_scope(cx)).flatten()?;
    Some((home_domain(&scope),opener))
}

pub(super) fn remember_home(bp:&BigPicture,ui:&Ui,product:AppId,origin:Option<(Id,Id)>) {
    if let Some((domain,opener))=origin && bp.page()==Page::StoreApp(product) {
        ui.ctx().data_mut(|d|d.insert_temp(home_return_key(),HomeReturn{
            domain,product,opener,direct_return_epoch:bp.page_focus_epoch.wrapping_add(1),waiting:None,
        }));
    }
}

pub(super) fn recover_home(bp:&mut BigPicture,ui:&Ui,f:&Frame,scope:Option<&NativeShelfScope>,
    projection:Option<(&[store::Item],&[store::Section],&std::collections::HashMap<AppId,Option<bool>>)>,
    complete:bool) {
    let key=home_return_key();
    let Some(ticket)=ui.ctx().data(|d|d.get_temp::<HomeReturn>(key)) else{return;};
    // Do not consume the ticket on a discarded layout pass. A transient
    // paint-only return may arm the original opener, but cannot reveal it.
    if ui.ctx().current_pass_index()!=0||ui.ctx().will_discard(){return;}
    let domain=scope.filter(|_|home_owner_current(bp,f)&&crate::bigpicture::handoff::focused(ui.ctx())).map(home_domain);
    let (found,complete)=if ui.is_enabled()&&ui.is_visible(){
        projection.map_or((None,complete),|(featured,sections,shown)|home_projection(ticket,featured,sections,shown))
    }else{(None,false)};
    // Hover can intentionally change the selected card without a press.
    let deliberate=super::store_editions::fresh_browse_input(bp,ui)
        || ui.input(|i|i.pointer.delta()!=egui::Vec2::ZERO);
    let (next,focus)=resolve_home(ticket,domain,bp.page_focus_epoch,bp.focus.current,deliberate,found,complete);
    ui.ctx().data_mut(|d|if let Some(next)=next{d.insert_temp(key,next)}else{d.remove::<HomeReturn>(key)});
    if let Some(focus)=focus{super::store_editions::reveal_browse_focus(bp,ui,focus);}
}

fn recover_return(bp:&mut BigPicture,ui:&Ui,snap:&NativeShelfPage,kind:NativeShelf,visit:u64,domain:Id) {
    let key=return_key();
    let Some(ticket)=ui.ctx().data(|d|d.get_temp::<ShelfReturn>(key)) else{return;};
    let (found,complete)=match &snap.status {
        NativeShelfStatus::Loading=>(None,false),
        NativeShelfStatus::Failed=>(None,true),
        NativeShelfStatus::Ready{items,checking,..}=>(
            items.iter().find(|card|card.item.app_id==ticket.product)
                .map(|card|shelf_card(&snap.stamp,card.item.app_id)),!*checking),
    };
    let (next,focus)=resolve_return(ticket,kind,visit,domain,snap.page,snap.limit,
        bp.page_focus_epoch,bp.focus.current,super::store_editions::fresh_browse_input(bp,ui),found,complete);
    ui.ctx().data_mut(|d|if let Some(next)=next{d.insert_temp(key,next)}else{d.remove::<ShelfReturn>(key)});
    if let Some(focus)=focus {super::store_editions::reveal_browse_focus(bp,ui,focus);}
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

fn control(bp:&mut BigPicture,ui:&Ui,f:&Frame,snap:&NativeShelfPage,
    x:&mut f32,y:&mut f32,key:&str,label:&str,selected:bool,enabled:bool)->bool {
    let left=f.view.left()+f.pad;
    let right=f.view.right()-f.pad;
    let predicted=paint::pill_width(ui,false,label,f.s);
    if *x>left && *x+predicted>right { *x=left;*y+=76.0*f.s; }
    let k=Id::unique(("native-shelf-control",&snap.stamp,key));
    let (rect,hit)=button(bp,ui,f,k,pos2(*x,*y),0.0,None,label,
        if !enabled{Kind::Muted}else if selected{Kind::Primary}else{Kind::Secondary},None);
    *x=rect.right()+16.0*f.s;
    enabled && visible_hit(&hit,rect,ui,f)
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
        ui.ctx().data_mut(|d|d.remove::<ShelfReturn>(return_key()));
        store_link_notice(ui,f,y);
        return y-top+400.0*s;
    }
    bp.store_shelf_live=Some(visit);
    let allow_start=current(bp,f,ui,kind,visit);
    let Some((scope,snap))=with_store(f.app,f.actions,|store,cx|{
        let scope=store.native_shelf_scope(cx)?;
        Some((scope,store.native_shelf_page(cx,kind,visit,allow_start)?))
    }).flatten() else {
        ui.ctx().data_mut(|d|d.remove::<ShelfReturn>(return_key()));
        store_link_notice(ui,f,y);
        return y-top+400.0*s;
    };
    let domain=Id::unique(("native-shelf-return-scope",&scope));
    if allow_start {
        let (cards, mode) = match &snap.status {
            NativeShelfStatus::Loading => (Vec::new(), 0),
            NativeShelfStatus::Failed => (Vec::new(), 1),
            NativeShelfStatus::Ready {items, ..} => (items.iter().map(|card|
                shelf_card(&snap.stamp,card.item.app_id)).collect(), 2),
        };
        fence_projection(bp,ui,ShelfProjection {
            stamp: Id::unique(("native-shelf-projection",&snap.stamp)),
            cards, controls:(snap.previous,snap.next,snap.currency,mode),
            anchor:pos2(left,y), width, scale:s, clip:ui.clip_rect().intersect(f.view),
        });
        recover_return(bp,ui,&snap,kind,visit,domain);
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
                let key=shelf_card(&snap.stamp,item.app_id);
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
                        ui.ctx().data_mut(|d|d.insert_temp(return_key(),ShelfReturn{
                            kind,visit,domain,page:snap.page,limit:snap.limit,
                            product:item.app_id,opener:key,waiting:None,
                        }));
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
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, TouchPhase};

    // The real fence runs before a card is registered. The source request
    // remains identical while a newly admitted card moves the old one down.
    #[test]
    fn w52_shelf_back_recovers_late_product_not_a_reordered_neighbor() {
        let ctx=egui::Context::default();
        let mut bp=BigPicture{active:true,..Default::default()};
        let kind=NativeShelf::Specials;
        let shelf=Page::StoreShelf(kind,7);
        let old=Id::unique("old product 42/cursor");
        let next=Id::unique("fresh product 42/cursor");
        let neighbor=Id::unique("other product 43");
        let domain=Id::unique("same authenticated shelf scope");
        bp.open(shelf.clone(),1.0);
        bp.focus.current=Some(old);
        bp.open(Page::StoreApp(42),2.0);
        bp.back(3.0);
        assert_eq!(bp.page(),shelf);
        assert_eq!(bp.focus.current,Some(old));
        let epoch=bp.page_focus_epoch;
        let ticket=ShelfReturn{kind,visit:7,domain,page:1,limit:Some(1000),product:42,opener:old,waiting:None};
        // The first return may itself carry a touch release: it cannot
        // replace the real root opener or spend input on a different card.
        let (wait,focus)=resolve_return(ticket,kind,7,domain,1,Some(1000),epoch,Some(old),true,None,false);
        let wait=wait.unwrap();
        assert!(focus.is_none());
        assert_eq!(wait.waiting,Some(epoch));
        bp.focus.current=Some(neighbor); // root fallback while the catalog is incomplete
        let (done,focus)=resolve_return(wait,kind,7,domain,1,Some(1000),epoch,Some(neighbor),false,Some(next),true);
        assert!(done.is_none());
        assert_eq!(focus,Some(next));
        let clip=Rect::from_min_max(pos2(0.0,0.0),pos2(800.0,600.0));
        let out=ctx.run_ui(egui::RawInput{screen_rect:Some(clip),..Default::default()},|ui|{
            bp.focus.begin(ui,None,true);
            super::super::store_editions::reveal_browse_focus(&mut bp,ui,next);
            let left=Rect::from_min_size(pos2(20.0,20.0),vec2(200.0,100.0));
            let right=left.translate(vec2(240.0,0.0));
            assert!(!bp.focus.item(ui,neighbor,left,clip,Place::Page).activated);
            let hit=bp.focus.item(ui,next,right,clip,Place::Page);
            assert!(hit.focused&&!hit.activated);
        });
        out.drop_without_applying_deltas();
        for (different_domain,different_page,different_epoch,deliberate) in [
            (Id::new("other account"),1,epoch,false),(domain,2,epoch,false),
            (domain,1,epoch+1,false),(domain,1,epoch,true),
        ]{
            assert_eq!(resolve_return(wait,kind,7,different_domain,different_page,Some(1000),
                different_epoch,Some(neighbor),deliberate,Some(next),true),(None,None));
        }
        assert_eq!(resolve_return(wait,kind,7,domain,1,Some(1000),epoch,Some(neighbor),false,None,true),(None,None));
    }

    #[test]
    fn w52_store_home_return_late_same_app_uses_real_preview_id_and_revokes_on_navigation() {
        let ctx=egui::Context::default();
        let mut bp=BigPicture{active:true,..Default::default()};
        let item=|app|store::Item{app_id:app,name:String::new(),header:String::new(),large:None,
            price:store::Price::default(),windows:true};
        let section=|id:&str,apps:&[AppId]|store::Section{id:id.into(),title:String::new(),
            items:apps.iter().copied().map(item).collect()};
        bp.switch_tab(Tab::Store,1.0,true);
        let opener=home_section_id("synthetic original section",42);
        bp.focus.current=Some(opener);
        bp.open(Page::StoreApp(42),2.0);
        let domain=Id::new("synthetic home scope");
        let ticket=HomeReturn{domain,product:42,opener,direct_return_epoch:bp.page_focus_epoch.wrapping_add(1),waiting:None};
        bp.back(3.0);
        let epoch=bp.page_focus_epoch;
        assert_eq!(epoch,ticket.direct_return_epoch);
        assert_eq!(bp.page(),Page::Tab(Tab::Store));
        assert_eq!(bp.focus.current,Some(opener));
        let mut shown=std::collections::HashMap::from([(42,None),(43,Some(true)),(44,None)]);
        let neighbor=home_featured_id(43);
        let replacement=home_section_id("synthetic replacement",42);
        let featured=vec![item(43)];
        let sections=vec![section("synthetic replacement",&[43,42,44])];
        let (found,complete)=home_projection(ticket,&featured,&sections,&shown);
        assert_eq!((found,complete),(None,false));
        let (wait,focus)=resolve_home(ticket,Some(domain),epoch,Some(opener),true,found,complete);
        let wait=wait.unwrap();
        assert!(focus.is_none());
        bp.focus.current=Some(neighbor);
        shown.insert(42,Some(true));
        let (found,complete)=home_projection(wait,&featured,&sections,&shown);
        assert_eq!((found,complete),(Some(replacement),true));
        assert_eq!(resolve_home(wait,Some(domain),epoch,Some(neighbor),false,found,complete),(None,Some(replacement)));
        for (scope,visit,manual) in [(None,epoch,false),(Some(Id::new("different scope")),epoch,false),
            (Some(domain),epoch+1,false),(Some(domain),epoch,true)]{
            assert_eq!(resolve_home(wait,scope,visit,Some(neighbor),manual,found,complete),(None,None));
        }
        assert_eq!(resolve_home(ticket,Some(domain),epoch+1,Some(opener),false,found,complete),(None,None));
        let denied=std::collections::HashMap::from([(42,Some(false)),(44,None)]);
        assert_eq!(home_projection(wait,&featured,&sections,&denied),(None,true));
        let missing=vec![section("unrelated",&[43,44])];
        assert_eq!(home_projection(wait,&featured,&missing,&shown),(None,true));
        let both=vec![section("synthetic replacement",&[42]),section("synthetic original section",&[42])];
        assert_eq!(home_projection(wait,&featured,&both,&shown),(Some(opener),true));
        let mut outside=(0..6).map(|i|section(&format!("visible-{i}"),&[43])).collect::<Vec<_>>();
        outside.push(section("synthetic replacement",&[42]));
        assert_eq!(home_projection(wait,&featured,&outside,&shown),(None,true));
        let clip=Rect::from_min_max(pos2(0.0,0.0),pos2(800.0,600.0));
        let out=ctx.run_ui(egui::RawInput{screen_rect:Some(clip),..Default::default()},|ui|{
            bp.focus.begin(ui,None,true);
            super::super::store_editions::reveal_browse_focus(&mut bp,ui,replacement);
            let left=Rect::from_min_size(pos2(20.0,20.0),vec2(200.0,100.0));
            assert!(!bp.focus.item(ui,neighbor,left,clip,Place::Page).activated);
            let returned=bp.focus.item(ui,replacement,left.translate(vec2(240.0,0.0)),clip,Place::Page);
            assert!(returned.focused&&!returned.activated);
        });
        out.drop_without_applying_deltas();
    }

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
