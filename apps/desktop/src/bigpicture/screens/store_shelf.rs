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
        store_link_notice(ui,f,y);
        return y-top+400.0*s;
    }
    bp.store_shelf_live=Some(visit);
    let allow_start=current(bp,f,ui,kind,visit);
    let Some(snap)=with_store(f.app,f.actions,|store,cx|store.native_shelf_page(cx,kind,visit,allow_start)).flatten() else {
        store_link_notice(ui,f,y);
        return y-top+400.0*s;
    };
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
                let key=Id::unique(("native-shelf-item",&snap.stamp,item.app_id));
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
                    return y-top+row_h*(row+1) as f32;
                }
            }
            y+=row_h*items.len().div_ceil(columns) as f32;
        },
    }
    y-top+22.0*s
}
