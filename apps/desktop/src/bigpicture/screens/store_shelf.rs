//! Native read-only shelf controller. The Store extension owns the exact
//! query, market, price, content and cursor authority; paint never invents it.
use super::*;
use crate::builtin::store::{NativeShelf,NativeShelfScope,NativeShelfStamp,NativeShelfPage,NativeShelfStatus,NativeShelfClassification,NativeShelfAction};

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
    offers: Vec<Id>,
    controls: (bool, bool, Option<&'static str>, u8),
    anchor: egui::Pos2,
    width: f32,
    scale: f32,
    clip: Rect,
}

impl ShelfProjection {
    fn source_changed(&self, old: &Self) -> bool {
        self.stamp != old.stamp || self.cards != old.cards || self.offers != old.offers
            || self.controls != old.controls
    }

    fn removed_focused_card(&self, old:&Self, focus:Id)->bool {
        self.stamp==old.stamp && old.cards.contains(&focus) && !self.cards.contains(&focus)
    }
}

#[derive(Clone)]
struct ShelfMemo {
    projection: ShelfProjection,
    retired_contact: bool,
}

fn fence_projection(bp: &mut BigPicture, ui: &Ui, next: ShelfProjection) -> Option<Id> {
    let key=Id::unique(("native-shelf-input-projection",ui.ctx().viewport_id()));
    let removed=bp.focus.current.filter(|id| ui.ctx().data(|d|d.get_temp::<ShelfMemo>(key))
        .is_some_and(|old|next.removed_focused_card(&old.projection,*id)));
    fence_projection_at(bp,ui,key,next);
    removed
}

pub(super) fn offer_fence_id(app:AppId,label:Option<&str>,discount:Option<u8>)->Id {
    // Hash readout identity only; no price cache or action authority.
    Id::unique(("native-readout-offer",app,label,discount))
}

pub(super) fn fence_wishlist(bp:&mut BigPicture,ui:&Ui,stamp:Id,cards:Vec<Id>,offers:Vec<Id>,
    anchor:egui::Pos2,width:f32,scale:f32,clip:Rect,same_membership:bool,fallback:Id) {
    let key=Id::unique(("native-wishlist-input-projection",ui.ctx().viewport_id()));
    let lost=bp.focus.current.is_some_and(|id| (!same_membership || !cards.contains(&id))
        && ui.ctx().data(|d|d.get_temp::<ShelfMemo>(key))
            .is_some_and(|old|old.projection.cards.contains(&id)));
    fence_projection_at(bp,ui,key,ShelfProjection {stamp,cards,offers,controls:(false,false,None,0),
        anchor,width,scale,clip});
    if lost {
        bp.focus.take_press();
        bp.focus.redirect_direction(fallback);
        bp.preferred=Some(fallback);
    }
}

fn fence_projection_at(bp: &mut BigPicture, ui: &Ui, key:Id, next: ShelfProjection) {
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

fn return_key(ctx: &egui::Context) -> Id {
    Id::unique(("native-shelf-logical-return", ctx.viewport_id()))
}

// Context::viewport_id reads Context state itself. Snapshot the viewport key
// before entering egui's data lock so shelf return stays isolated per viewport
// without reentering Context::write or nesting locks.
fn clear_return(ctx: &egui::Context) {
    let key = return_key(ctx);
    ctx.data_mut(|d| d.remove::<ShelfReturn>(key));
}

fn open_detail(bp: &mut BigPicture, ctx: &egui::Context, now: f64, anchor: ShelfReturn) {
    bp.focus.current = Some(anchor.opener);
    bp.open(Page::StoreApp(anchor.product), now);
    if bp.page() == Page::StoreApp(anchor.product) {
        let key = return_key(ctx);
        ctx.data_mut(|d| d.insert_temp(key, anchor));
    }
}

fn shelf_card(stamp:&NativeShelfStamp,app:AppId)->Id {
    Id::unique(("native-shelf-item",stamp,app))
}

/// A return is earned by the root's original opener ID, not an arbitrary
/// Shelf visit. Incomplete data can hold that return until the exact product
/// appears; current input or a changed scope/query revokes it.
fn resolve_return(ticket:ShelfReturn,kind:NativeShelf,visit:u64,domain:Id,
    page:usize,limit:Option<u32>,epoch:u64,current:Option<Id>,deliberate:bool,
    found:Option<Id>,complete:bool,fallback:Id)->(Option<ShelfReturn>,Option<Id>)
{
    if (ticket.kind,ticket.visit,ticket.domain,ticket.page,ticket.limit)!=(kind,visit,domain,page,limit) {
        return (None,None);
    }
    // Shelf has a safe filter fallback; Home has no matching fallback row.
    if ticket.waiting.is_none()
        && (current.is_none() || (current == Some(ticket.opener) && complete && found.is_none()))
    {
        return (None, Some(fallback));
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

// Match the exact IDs, order and section cap used by the preview paint.
pub(super) fn home_visible_cards(featured: &[store::Item], sections: &[store::Section],
    shown: &std::collections::HashMap<AppId, Option<bool>>) -> Vec<Id> {
    let mut seen = std::collections::HashSet::new();
    featured.iter().map(|item| (item.app_id, home_featured_id(item.app_id)))
        .chain(home_sections(sections).flat_map(|sec| sec.items.iter()
            .map(move |item| (item.app_id, home_section_id(&sec.id, item.app_id)))))
        .filter_map(|(app, id)| (shown.get(&app) == Some(&Some(true)) && seen.insert(id)).then_some(id))
        .collect()
}

// Pending and denied cards cannot receive focus. Only this product may wait for its own evidence.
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
    complete:bool) -> Option<Id> {
    let key=home_return_key();
    let ticket=ui.ctx().data(|d|d.get_temp::<HomeReturn>(key))?;
    // Do not consume the ticket on a discarded layout pass. A transient
    // paint-only return may arm the original opener, but cannot reveal it.
    if ui.ctx().current_pass_index()!=0||ui.ctx().will_discard(){return None;}
    let domain=scope.filter(|_|home_owner_current(bp,f)&&crate::bigpicture::handoff::focused(ui.ctx())).map(home_domain);
    let (found,complete)=if ui.is_enabled()&&ui.is_visible(){
        projection.map_or((None,complete),|(featured,sections,shown)|home_projection(ticket,featured,sections,shown))
    }else{(None,false)};
    // Hover can intentionally change the selected card without a press.
    let deliberate=super::store_editions::fresh_browse_input(bp,ui)
        || ui.input(|i|i.pointer.delta()!=egui::Vec2::ZERO);
    let (next,focus)=resolve_home(ticket,domain,bp.page_focus_epoch,bp.focus.current,deliberate,found,complete);
    ui.ctx().data_mut(|d| {
        if let Some(next) = next {
            d.insert_temp(key, next);
        } else {
            d.remove::<HomeReturn>(key);
        }
    });
    if let Some(focus)=focus{super::store_editions::reveal_browse_focus(bp,ui,focus);}
    focus
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct HomeRailCard {
    pub focus: Id,
    pub offer: Id,
}

#[derive(Clone)]
struct HomeRailMemo {
    domain: Option<Id>,
    // Previous paint aperture and tile geometry, not action authority.
    pointer_geometry: Option<HomeRailGeometry>,
    visit: u64,
    frame: u64,
    cards: Vec<HomeRailCard>,
    // Paint identity is the section's stable AppID focus key, independent
    // of its current price. The complete card/offer projection above is
    // still compared separately to retire stale activation and contacts.
    anchor: Option<(Id, f32, usize)>,
    manual_in_flight: bool,
    retired_contact: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct HomeRailGeometry {
    row: Rect,
    aperture: Rect,
    left: f32,
    tile: Vec2,
    pitch: f32,
}

fn home_rail_anchor(
    previous: &HomeRailMemo, cards: &[HomeRailCard], focused: Option<Id>, deliberate: bool,
) -> Option<(usize, f32, usize)> {
    let (id, inset, order) = previous.anchor?;
    if deliberate || previous.manual_in_flight || Some(id) != focused {
        return None;
    }
    let mut matches = cards.iter().enumerate().filter(|(_, card)| card.focus == id);
    let i = matches.next()?.0;
    matches.next().is_none().then_some((i, inset, order))
}

pub(super) fn home_rail_domain(
    bp: &BigPicture, ui: &Ui, f: &Frame, scope: Option<&NativeShelfScope>,
) -> Option<Id> {
    scope.filter(|_| home_current(bp, ui, f)).map(home_domain)
}

/// Only committed Store Home cards use this path. Library shelves and
/// ordinary navigation keep their existing scroll/activation contract.
#[allow(clippy::too_many_arguments)]
pub(super) fn home_rail(
    bp: &mut BigPicture, ui: &mut Ui, view: Rect, pad: f32, scale: f32, y: &mut f32,
    rail: &str, tile: Vec2, domain: Option<Id>, cards: &[HomeRailCard], returned: Option<Id>,
    order: usize,
) -> Option<Vec<(usize, Rect, Hit, usize)>> {
    let ctx = ui.ctx();
    if ctx.current_pass_index() != 0 || ctx.will_discard() {
        return None;
    }
    let key = Id::unique(("bp-store-home-rail", ctx.viewport_id(), rail));
    let previous = ctx.data(|d| d.get_temp::<HomeRailMemo>(key));
    let frame = ctx.cumulative_frame_nr();
    let visit = bp.page_focus_epoch;
    let (sweep, down, pressed, released, hover_move, pointer, press_origin) = ui.input(|i| {
        (i.smooth_scroll_delta, i.pointer.primary_down(), i.pointer.primary_pressed(),
         i.pointer.primary_released(), i.pointer.delta() != Vec2::ZERO,
         i.pointer.interact_pos(), i.pointer.press_origin())
    });
    let Some(domain) = domain else {
        // Discard the verified witness, but drain an already-retired contact
        // through release even if this frame uses the ordinary fallback.
        if let Some(old) = previous {
            let scope_retired = old.domain.is_some();
            let (blocked, retired_contact) = super::store_editions::pointer_fence(
                old.retired_contact, scope_retired, down, pressed, released,
            );
            if scope_retired {
                *bp.scroller(rail) = Default::default();
                if old.cards.iter().any(|card| Some(card.focus) == bp.focus.current) {
                    let _ = bp.focus.take_press();
                }
            }
            if blocked {
                bp.focus.retire_drawer_pointer_for_repaint();
            }
            ui.ctx().data_mut(|d| {
                if retired_contact {
                    d.insert_temp(key, HomeRailMemo {
                        domain: None, pointer_geometry: None, visit, frame, cards: Vec::new(), anchor: None,
                        manual_in_flight: false, retired_contact,
                    });
                } else {
                    d.remove::<HomeRailMemo>(key);
                }
            });
        }
        return None;
    };
    let uninterrupted = previous.as_ref().filter(|old| {
        old.visit == visit && old.domain == Some(domain) && old.frame.wrapping_add(1) == frame
    });
    let retired = previous.is_some() && uninterrupted.is_none();
    let reset_scroll = previous.as_ref().is_some_and(|old|
        old.domain != Some(domain) || (old.visit == visit && retired));
    let changed = retired || uninterrupted.is_some_and(|old| old.cards.as_slice() != cards);
    let left = view.left() + pad;
    let width = (view.width() - 2.0 * pad).max(0.0);
    let gap = 26.0 * scale;
    let pitch = tile.x + gap;
    let content = (cards.len() as f32 * pitch - gap).max(0.0);
    let row = Rect::from_min_max(pos2(view.left(), *y), pos2(view.right(), *y + tile.y));
    let clip = ui.clip_rect().intersect(view);
    let wheel = if ui.rect_contains_pointer(row) { sweep.x } else { 0.0 };
    let directional = bp.focus.last_dir.is_some();
    // A stale A or touch spanning the change is fenced below; neither is
    // permission to move the rail. Actual navigation and scrolling are.
    let deliberate = directional || sweep != Vec2::ZERO
        || (hover_move && !down && !pressed && !released);
    let focused = bp.focus.current;
    let card_index = cards.iter().position(|card| Some(card.focus) == focused);
    let witness = uninterrupted.and_then(|old| home_rail_anchor(old, cards, focused, deliberate));
    let retained = witness.filter(|_| changed).map(|(i, inset, _)| (i, inset));
    let exact_return = card_index.filter(|i| returned == Some(cards[*i].focus));
    let pointer_geometry = HomeRailGeometry { row, aperture: clip.intersect(row), left, tile, pitch };
    // A group above this rail may vanish while our IDs and offers stay the
    // same. An overlapping old down is not a click on the shifted card.
    // Scope the geometry fence to the actual rail, leaving unrelated rows and
    // physical controller A alone; once retired, the old release still drains.
    let pointer_reflow = (down || pressed || released)
        && uninterrupted.and_then(|old| old.pointer_geometry).is_some_and(|old|
            old != pointer_geometry && pointer.into_iter().chain(press_origin).any(|pos|
                old.aperture.contains(pos) || pointer_geometry.aperture.contains(pos)));
    let (block_pointer, retired_contact) = super::store_editions::pointer_fence(
        previous.as_ref().is_some_and(|old| old.retired_contact), changed || pointer_reflow,
        down, pressed, released,
    );
    if block_pointer {
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    if changed && (card_index.is_some() || previous.as_ref().is_some_and(|old|
        old.cards.iter().any(|card| Some(card.focus) == focused)))
    {
        let _ = bp.focus.take_press();
    }

    let mut placed = false;
    let pos = {
        let sc = bp.scroller(rail);
        if reset_scroll {
            *sc = Default::default();
        }
        // Clamp before drawing or registering anything. The first frame of a
        // shrink cannot use the former far-end offset.
        sc.clamp(content, width);
        if let Some((i, inset)) = retained.or(exact_return.map(|i| (i, pad)))
            && clip.intersect(row).is_positive()
        {
            let aperture = clip.intersect(row);
            let safe_left = aperture.left();
            let safe_right = (aperture.right() - tile.x).max(safe_left);
            let x = (safe_left + inset).clamp(safe_left, safe_right);
            sc.target = left + i as f32 * pitch - x;
            sc.pos = sc.target;
            sc.clamp(content, width);
            placed = true;
        }
        sc.pos
    };

    let mut tiles = Vec::new();
    let mut anchor = None;
    for (i, &card) in cards.iter().enumerate() {
        let at = i as f32 * pitch;
        let rect = Rect::from_min_size(pos2(left + at - pos, *y), tile);
        let hit = bp.focus.item(ui, card.focus, rect, clip, Place::Page);
        // Inserting cards must not restart the visible card's staggered
        // entry animation at its new ordinal and hide the rebased artwork.
        let paint_order = witness.filter(|(slot, _, _)| *slot == i)
            .map_or(order + i, |(_, _, old_order)| old_order);
        if hit.focused {
            if rect.intersect(clip).is_positive() {
                anchor = Some((card.focus, rect.left() - clip.left(), paint_order));
            }
            if bp.focus.moved && !placed {
                bp.scroller(rail).reveal(at, at + tile.x, width, tile.x * 0.6 + gap);
            }
        }
        if rect.right() > clip.left() - tile.x && rect.left() < clip.right() + tile.x {
            tiles.push((i, rect, hit, paint_order));
        }
    }
    let sc = bp.scroller(rail);
    sc.target -= wheel;
    sc.clamp(content, width);
    let manual = wheel != 0.0
        || (!directional && uninterrupted.is_some_and(|old| old.manual_in_flight));
    let moving = sc.step(ui);
    // The last painted position is not a retention witness if this frame
    // intentionally scrolled (including an instant/reduced-motion snap).
    let anchor = if manual { None } else { anchor };
    ui.ctx().data_mut(|d| d.insert_temp(key, HomeRailMemo {
        domain: Some(domain), pointer_geometry: Some(pointer_geometry), visit, frame, cards: cards.to_vec(), anchor,
        manual_in_flight: manual && moving, retired_contact,
    }));
    *y += tile.y;
    Some(tiles)
}

fn recover_return(bp:&mut BigPicture,ui:&Ui,snap:&NativeShelfPage,kind:NativeShelf,visit:u64,domain:Id) {
    let key=return_key(ui.ctx());
    let Some(ticket)=ui.ctx().data(|d|d.get_temp::<ShelfReturn>(key)) else{return;};
    let (found,complete)=match &snap.status {
        NativeShelfStatus::Loading=>(None,false),
        NativeShelfStatus::Failed=>(None,true),
        NativeShelfStatus::Ready{items,classification,..}=>(
            items.iter().find(|card|card.item.app_id==ticket.product)
                .map(|card|shelf_card(&snap.stamp,card.item.app_id)),
            *classification != NativeShelfClassification::Checking),
    };
    let deliberate=super::store_editions::fresh_browse_input(bp,ui);
    // Fence the first exact return frame, even if the opener was just retired
    // by layout. A later deliberate input cancels waiting but is not consumed.
    if ticket.waiting.is_none()
        && (ticket.kind,ticket.visit,ticket.domain,ticket.page,ticket.limit)==(kind,visit,domain,snap.page,snap.limit) {
        let _=bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    let (next,focus)=resolve_return(ticket,kind,visit,domain,snap.page,snap.limit,
        bp.page_focus_epoch,bp.focus.current,deliberate,found,complete,control_id(&snap.stamp,"any"));
    ui.ctx().data_mut(|d| {
        if let Some(next) = next {
            d.insert_temp(key, next);
        } else {
            d.remove::<ShelfReturn>(key);
        }
    });
    if let Some(focus)=focus {super::store_editions::reveal_browse_focus(bp,ui,focus);}
}

fn recover_removed_card(bp:&mut BigPicture,ui:&Ui,removed:Option<Id>,fallback:Id) {
    // A retained B-return ticket is stronger while the exact card is loading.
    if removed.is_some() && removed==bp.focus.current {
        let key=return_key(ui.ctx());
        if ui.ctx().data(|d|d.get_temp::<ShelfReturn>(key).is_none()) {
            super::store_editions::reveal_browse_focus(bp,ui,fallback);
        }
    }
}

fn contained_hit(hit: &Hit, rect: Rect, clip: Rect) -> bool {
    hit.activated && rect.is_positive() && clip.contains_rect(rect)
}

fn visible_hit(hit:&Hit,rect:Rect,ui:&Ui,f:&Frame)->bool {
    contained_hit(hit, rect, ui.clip_rect().intersect(f.view))
}

struct ShelfGrid {
    columns: usize,
    stride: f32,
    tile: egui::Vec2,
    row_height: f32,
}

impl ShelfGrid {
    // Matches `screens::wide()` below-capsule typography: 12*s gap + up to 6*s
    // focus lift + 26*s title-to-sub offset + ~20*s price/identity line height.
    const CAPTION_RESERVE: f32 = 64.0;

    fn caption_height(s: f32) -> f32 {
        Self::CAPTION_RESERVE * s
    }

    fn new(width: f32, s: f32, clip: Rect) -> Self {
        let gap = 26.0 * s;
        let columns = (((width + gap) / (380.0 * s + gap)).floor() as usize).clamp(1, 4);
        let cell = ((width - gap * (columns - 1) as f32) / columns as f32).max(1.0);
        // Preserve the capsule aspect, reserve the title + price/identity caption
        // band below the cover, and leave scrolling/rounding room.
        // Do not relax the contained-hit rule just to admit a clipped card.
        let max_h = (clip.height() - Self::caption_height(s) - 16.0 * s).max(0.0);
        let tile_w = cell.min(max_h * (460.0 / 215.0));
        let tile_h = tile_w * (215.0 / 460.0);
        Self { columns, stride: cell + gap, tile: vec2(tile_w, tile_h),
            row_height: tile_h + 90.0 * s }
    }

    fn rect(&self, origin: egui::Pos2, index: usize) -> Rect {
        Rect::from_min_size(origin + vec2((index % self.columns) as f32 * self.stride,
            (index / self.columns) as f32 * self.row_height), self.tile)
    }

    #[cfg(test)]
    fn card_rect(&self, origin: egui::Pos2, index: usize, s: f32) -> Rect {
        let art = self.rect(origin, index);
        Rect::from_min_max(art.min, pos2(art.max.x, art.max.y + Self::caption_height(s)))
    }

    fn hit(&self, bp: &mut BigPicture, ui: &Ui, key: Id, rect: Rect, clip: Rect) -> (Hit, bool) {
        let mut hit = bp.focus.item(ui, key, rect, clip, Place::Page);
        let opened = contained_hit(&hit, rect, clip);
        hit.activated = false; // Only the stamped shelf route may navigate.
        (hit, opened)
    }
}

#[derive(Clone, Copy)]
struct ButtonBounds {
    slot: Rect,
    // Stable face before transient hover/press effects. Keep the layout
    // padding out of Steam route admission, not out of spacing.
    face: Rect,
}

fn steam_button_face(slot: Rect, s: f32) -> Rect {
    let h = (50.0 * s).max(paint::MIN_HIT_TARGET_PX).min(slot.height());
    Rect::from_center_size(slot.center(), vec2(slot.width(), h))
}

#[allow(clippy::too_many_arguments)]
fn clamped_button(bp: &mut BigPicture, ui: &Ui, theme: &ui::Theme, s: f32, id: Id,
    at: egui::Pos2, icon: Option<&str>, label: &str, kind: Kind, max_width: f32) -> (ButtonBounds, Hit)
{
    let wdt = paint::pill_width(ui, icon.is_some(), label, s).min(max_width.max(1.0));
    let slot = Rect::from_min_size(at, vec2(wdt, 72.0 * s));
    if is_steam_skin(ui.ctx()) {
        use crate::bigpicture::steam_ui::primitives::{SpButtonKind, sp_button};
        let face = steam_button_face(slot, s);
        let sp_kind = match kind {
            Kind::Play => SpButtonKind::PlayGreen,
            Kind::Primary => SpButtonKind::InstallBlue,
            Kind::Danger => SpButtonKind::Danger,
            Kind::Secondary | Kind::Muted => SpButtonKind::Neutral,
        };
        let hit = sp_button(ui, &mut bp.focus, id, face, ui.clip_rect(), icon, label, sp_kind, None, s);
        return (ButtonBounds { slot, face }, hit);
    }
    let hit = bp.focus.item(ui, id, slot, ui.clip_rect(), Place::Page);
    let shown = paint::pill(ui, theme, slot, icon, label, kind, &hit, s, None);
    if hit.focused {
        bp.focus.ring_around(shown, shown.height() / 2.0);
    }
    (ButtonBounds { slot, face: slot }, hit)
}

fn shelf_text_scale(bp: &mut BigPicture, s: f32) -> f32 {
    s * bp.settings.ensure_accessibility_loaded().ui_text_scale_factor()
}

pub(super) fn opener(bp:&mut BigPicture,ui:&Ui,f:&mut Frame,y:&mut f32,
    kind:NativeShelf,scope:&NativeShelfScope)->bool {
    let key=Id::unique(("bp-store-shelf-see-all",kind,scope));
    let left=f.view.left()+f.pad;
    let right=f.view.right()-f.pad;
    let (bounds,hit)=clamped_button(bp,ui,&f.t,f.s,key,pos2(left,*y),
        Some(icons::CARET_RIGHT),t!("See all"),Kind::Secondary,(right-left).max(1.0));
    *y=bounds.slot.bottom()+16.0*f.s;
    if !visible_hit(&hit,bounds.face,ui,f) || bp.page()!=Page::Tab(Tab::Store) || !bp.active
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

// This ticket is a focus anchor only, not Store action authority. Keep the
// cumulative route, Family View and stack retirement checks for the new ticket.
pub(super) fn retire_detail_return_elsewhere(bp: &BigPicture, ctx: &egui::Context, online: bool) {
    let key=return_key(ctx);
    ctx.data_mut(|data| {
        let keep=online && !bp.is_surface_pin_restricted(
            crate::bigpicture::system::family_pin::RestrictedSurface::Store)
            && data.get_temp::<ShelfReturn>(key).is_some_and(|anchor|
                bp.stack.iter().any(|page| matches!(page, Page::StoreShelf(kind,visit)
                    if (anchor.kind,anchor.visit)==(*kind,*visit))));
        if !keep {data.remove::<ShelfReturn>(key);}
    });
}

fn control_id(stamp: &NativeShelfStamp, key: &str) -> Id {
    Id::unique(("native-shelf-control", stamp, key))
}

// No interactive registration for a missing cursor. Kind::Muted alone still
// participates in focus navigation and emits a confirmation on pointer up.
#[allow(clippy::too_many_arguments)]
fn navigation_button(bp: &mut BigPicture, ui: &Ui, theme: &ui::Theme, s: f32, id: Id,
    at: egui::Pos2, label: &str, selected: bool, enabled: bool, max_width: f32) -> (ButtonBounds, Option<Hit>)
{
    let max_w = max_width.max(1.0);
    if enabled {
        let (r, hit) = clamped_button(bp, ui, theme, s, id, at, None, label,
            if selected { Kind::Primary } else { Kind::Secondary }, max_w);
        return (r, Some(hit));
    }
    let slot = Rect::from_min_size(at, vec2(paint::pill_width(ui, false, label, s).min(max_w), 72.0*s));
    let face = if is_steam_skin(ui.ctx()) {
        use crate::bigpicture::steam_skin::{SpMetrics, SpPalette, SpTypography};
        let face = steam_button_face(slot, s);
        let radius = paint::radius(SpMetrics::RADIUS_SM * s);
        let p = ui.painter();
        p.rect_filled(face, radius, SpPalette::GREYNEUTRAL_5);
        p.rect_stroke(face, radius, egui::Stroke::new(1.0, SpPalette::GREYNEUTRAL_8), egui::StrokeKind::Inside);
        paint::line(p, face.center(), Align2::CENTER_CENTER, label, w::font_bold(SpTypography::FIELD_LABEL * s),
            SpPalette::GREYNEUTRAL_10, (face.width() - 20.0*s).max(1.0));
        face
    } else {
        let inert = Hit { focused: false, activated: false, glow: 0.0, response: None };
        paint::pill(ui, theme, slot, None, label, Kind::Muted, &inert, s, None);
        slot
    };
    (ButtonBounds { slot, face }, None)
}

#[allow(clippy::too_many_arguments)]
fn draw_control(bp:&mut BigPicture,ui:&Ui,f:&Frame,snap:&NativeShelfPage,
    x:&mut f32,y:&mut f32,key:&str,label:&str,selected:bool,enabled:bool)->(ButtonBounds,Option<Hit>) {
    let left=f.view.left()+f.pad;
    let right=f.view.right()-f.pad;
    let max_w=(right-left).max(1.0);
    let predicted=paint::pill_width(ui,false,label,f.s).min(max_w);
    if *x>left && *x+predicted>right { *x=left;*y+=76.0*f.s; }
    let (bounds,hit)=navigation_button(bp,ui,&f.t,f.s,control_id(&snap.stamp,key),
        pos2(*x,*y),label,selected,enabled,max_w);
    *x=bounds.slot.right()+16.0*f.s;
    (bounds,hit)
}

#[allow(clippy::too_many_arguments)]
fn control(bp:&mut BigPicture,ui:&Ui,f:&Frame,snap:&NativeShelfPage,
    x:&mut f32,y:&mut f32,key:&str,label:&str,selected:bool,enabled:bool)->bool {
    let (bounds,hit)=draw_control(bp,ui,f,snap,x,y,key,label,selected,enabled);
    hit.is_some_and(|hit|visible_hit(&hit,bounds.slot,ui,f))
}

fn pager(bp:&mut BigPicture,ui:&Ui,f:&Frame,snap:&NativeShelfPage,x:&mut f32,y:&mut f32)
    -> Option<NativeShelfAction>
{
    let mut action = None;
    for (key,label,enabled,route) in [
        ("previous",t!("Previous"),snap.previous,NativeShelfAction::Previous),
        ("next",t!("Next"),snap.next,NativeShelfAction::Next),
    ] {
        let (bounds,hit)=draw_control(bp,ui,f,snap,x,y,key,label,false,enabled);
        if hit.is_some_and(|hit|visible_hit(&hit,bounds.face,ui,f)) {
            action=Some(route);
        }
    }
    action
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
    let text_s=shelf_text_scale(bp,s);
    paint_steam_viewport_bg(ui,f,top);
    let mut y=top+16.0*s;
    let left=f.view.left()+f.pad;
    let width=(f.view.width()-2.0*f.pad).max(1.0);
    heading(ui,f,&mut y,&kind.title());
    if !f.app.state.online() || f.app.demo || f.app.exiting || bp.in_game()
        || bp.is_lock_screen_active() || bp.pin_modal_open()
        || bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Store) {
        clear_return(ui.ctx());
        store_link_notice(ui,f,y);
        return y-top+400.0*s;
    }
    bp.store_shelf_live=Some(visit);
    let allow_start=current(bp,f,ui,kind,visit);
    let Some((scope,snap))=with_store(f.app,f.actions,|store,cx|{
        let scope=store.native_shelf_scope(cx)?;
        Some((scope,store.native_shelf_page(cx,kind,visit,allow_start)?))
    }).flatten() else {
        clear_return(ui.ctx());
        store_link_notice(ui,f,y);
        return y-top+400.0*s;
    };
    let domain=Id::unique(("native-shelf-return-scope",&scope));
    if allow_start {
        let (cards, offers, mode) = match &snap.status {
            NativeShelfStatus::Loading => (Vec::new(), Vec::new(), 0),
            NativeShelfStatus::Failed => (Vec::new(), Vec::new(), 1),
            NativeShelfStatus::Ready {items, classification, ..} => (items.iter().map(|card|
                shelf_card(&snap.stamp,card.item.app_id)).collect(),
                items.iter().map(|card| offer_fence_id(card.item.app_id, card.price_label.as_deref(), card.discount)).collect(),
                match classification {
                    NativeShelfClassification::Complete => 2,
                    NativeShelfClassification::Checking => 3,
                    NativeShelfClassification::Unavailable { can_retry: false } => 4,
                    NativeShelfClassification::Unavailable { can_retry: true } => 5,
                }),
        };
        let removed=fence_projection(bp,ui,ShelfProjection {
            stamp: Id::unique(("native-shelf-projection",&snap.stamp)),
            cards, offers, controls:(snap.previous,snap.next,snap.currency,mode),
            anchor:pos2(left,y), width, scale:s, clip:ui.clip_rect().intersect(f.view),
        });
        recover_return(bp,ui,&snap,kind,visit,domain);
        recover_removed_card(bp,ui,removed,control_id(&snap.stamp,"any"));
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
            w::font(18.0*text_s),f.t.text_dim,width,usize::MAX).bottom()+12.0*s;
    }
    x=left;
    action=pager(bp,ui,f,&snap,&mut x,&mut y).or(action);
    y+=76.0*s;
    let label=t!("Page {page}",page=snap.page.saturating_add(1));
    y=paint::wrapped(ui.painter(),pos2(left,y),&label,w::font(18.0*text_s),f.t.text_dim,width,usize::MAX).bottom()+14.0*s;
    if let Some(action)=action && applied(bp,f,ui,kind,visit,&snap.stamp,action){return y-top;}
    match &snap.status {
        NativeShelfStatus::Loading=>{
            store_status_readout(ui,f,y,icons::STORE,t!("Loading…"),"");
            y+=400.0*s;
        },
        NativeShelfStatus::Failed=>{
            y=paint::wrapped(ui.painter(),pos2(left,y),t!("The store didn't load"),
                w::font(22.0*text_s),f.t.text_dim,width,usize::MAX).bottom()+16.0*s;
            x=left;
            if control(bp,ui,f,&snap,&mut x,&mut y,"retry",t!("Try again"),false,true)
                && applied(bp,f,ui,kind,visit,&snap.stamp,NativeShelfAction::Retry) {return y-top;}
            y+=80.0*s;
        },
        NativeShelfStatus::Ready{items,classification,total:_}=>{
            if items.is_empty() && !matches!(classification, NativeShelfClassification::Unavailable { .. }) {
                let label=if *classification == NativeShelfClassification::Checking {
                    t!("Loading…")
                } else {
                    t!("No results on this page.")
                };
                y=paint::wrapped(ui.painter(),pos2(left,y),label,w::font(22.0*text_s),f.t.text_dim,width,usize::MAX).bottom()+18.0*s;
                // Next still follows the provider cursor, not this projection.
            }
            let clip=ui.clip_rect().intersect(f.view);
            let grid=ShelfGrid::new(width,s,clip);
            for (i,card) in items.iter().enumerate(){
                let item=&card.item;
                let rect=grid.rect(pos2(left,y), i);
                let key=shelf_card(&snap.stamp,item.app_id);
                let (hit, opened)=grid.hit(bp,ui,key,rect,clip);
                // Keep the existing filtered and priced projection and skin.
                if rect.is_positive() && rect.expand(80.0*s).intersect(clip).is_positive(){
                    store_tile_with_query_price(bp,ui,f,rect,&hit,i.min(8),item,Some(true),false,
                        Some((card.price_label.as_deref(),card.discount)));
                }
                if opened && current(bp,f,ui,kind,visit)
                    && with_store(f.app,f.actions,|store,cx|store.native_shelf_action(
                        cx,&snap.stamp,NativeShelfAction::Open(item.app_id)))==Some(true) {
                    open_detail(bp,ui.ctx(),f.now,ShelfReturn{
                        kind,visit,domain,page:snap.page,limit:snap.limit,
                        product:item.app_id,opener:key,waiting:None,
                    });
                    return y-top+grid.row_height*(i/grid.columns+1) as f32;
                }
            }
            y+=grid.row_height*items.len().div_ceil(grid.columns) as f32;
            if let NativeShelfClassification::Unavailable { can_retry } = classification {
                let label = if i18n::language() == i18n::Lang::SimplifiedChinese {
                    "部分内容评级暂不可用，相关商品已隐藏。".to_owned()
                } else {
                    i18n::tr_dyn("Some content ratings are temporarily unavailable. Those items are hidden.")
                };
                y=paint::wrapped(ui.painter(),pos2(left,y),&label,w::font(22.0*text_s),f.t.text_dim,width,usize::MAX)
                    .bottom()+16.0*s;
                x=left;
                if control(bp,ui,f,&snap,&mut x,&mut y,"retry-ratings",t!("Try again"),false,*can_retry)
                    && current(bp,f,ui,kind,visit)
                    && with_store(f.app,f.actions,|store,cx|store.native_shelf_action(
                        cx,&snap.stamp,NativeShelfAction::RetryRatings))==Some(true)
                {
                    bp.focus.pause_frame();
                    ui.ctx().request_repaint();
                }
                y+=80.0*s;
            }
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
        let domain=Id::new("fixture actual scope");
        let anchor = ShelfReturn { kind, visit, domain, page:0, limit:None,
            product:17, opener:row, waiting:None };
        bp.focus.current = Some(row);
        bp.open(Page::StoreApp(17), 3.0);
        bp.back(4.0);
        assert_eq!(bp.page(), page);
        let resolve=|visit,focus,found| resolve_return(
            anchor,kind,visit,domain,0,None,bp.page_focus_epoch,focus,false,found,true,fallback).1;
        assert_eq!(resolve(visit,bp.focus.current,Some(row)),Some(row));
        assert_eq!(resolve(visit,bp.focus.current,None),Some(fallback));
        assert_eq!(resolve(visit+1,bp.focus.current,Some(row)),None);
        assert_eq!(resolve(visit,None,Some(row)),Some(fallback));
        assert_eq!(resolve(visit,Some(opener),Some(row)),None);
        bp.back(5.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Store));
        assert_eq!(bp.focus.current, Some(opener));
    }

    #[test]
    fn w52_shelf_return_ticket_drops_when_online_route_is_retired() {
        let mut bp = BigPicture::default();
        let ctx = egui::Context::default();
        let key = return_key(&ctx);
        let kind = NativeShelf::Specials;
        let visit = 19;
        let ticket = ShelfReturn { kind, visit, domain:Id::new("fixture scope"),page:0,
            limit:None,product:17,opener:Id::new("synthetic row"),waiting:None };
        bp.stack.push(Page::StoreShelf(kind, visit));
        ctx.data_mut(|data| data.insert_temp(key, ticket));
        retire_detail_return_elsewhere(&bp, &ctx, true);
        assert!(ctx.data(|data| data.get_temp::<ShelfReturn>(key)).is_some());
        retire_detail_return_elsewhere(&bp, &ctx, false);
        assert!(ctx.data(|data| data.get_temp::<ShelfReturn>(key)).is_none());
        ctx.data_mut(|data| data.insert_temp(key, ticket));
        let _ = bp.stack.pop();
        retire_detail_return_elsewhere(&bp, &ctx, true);
        assert!(ctx.data(|data| data.get_temp::<ShelfReturn>(key)).is_none());

        use crate::bigpicture::system::family_pin::{LockScreenPolicy, PinCode, PinLockController, PinLockRecord};
        bp.stack.push(Page::StoreShelf(kind, visit));
        let code = PinCode::from_digits("1234").expect("synthetic fixture PIN");
        bp.pin_controller = Some(PinLockController::from_record(
            PinLockRecord::with_salt(&code, "abcdef0123456789", LockScreenPolicy::default())));
        ctx.data_mut(|data| data.insert_temp(key, ticket));
        retire_detail_return_elsewhere(&bp, &ctx, true);
        assert!(ctx.data(|data| data.get_temp::<ShelfReturn>(key)).is_none());
    }

    #[test]
    fn w52_shelf_unavailable_paging_does_not_capture_a_or_page_entry() {
        let mut bp = BigPicture::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let t = ui::Theme::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let old = Id::new("fixture previous"); let live = Id::new("fixture next");
            bp.focus.current = Some(old);
            bp.focus.begin(ui, None, true);
            let (slot, hit) = navigation_button(&mut bp, ui, &t, 1.0, old, pos2(8.0,8.0), "Previous", false, false, 600.0);
            let slot = slot.slot;
            assert!(slot.is_positive() && hit.is_none());
            assert!(bp.focus.controller_press_on(old));
            bp.focus.take_press();
            let (next, hit) = navigation_button(&mut bp, ui, &t, 1.0, live, pos2(slot.right()+8.0,8.0), "Next", false, true, 600.0);
            assert!(next.slot.is_positive() && hit.is_some());
            bp.focus.end_drawer_entry(&[old, live], Id::new("fixture rail"));
            assert_eq!(bp.focus.current, Some(live));
        });
        textures.finish(&mut out);

        // Narrow widths (360/480px) at high scale (1.5/2.0) with long ru/fr/zh-CN labels
        // must clamp within available content width so whole-control clip.contains_rect
        // stays true and clean gamepad A / pointer presses activate, while occlusion still fences.
        let labels = [
            ("ru-price", "До 40,00 USD"),
            ("ru-prev", "Назад"),
            ("ru-retry", "Повторить попытку"),
            ("ru-see-all", "Показать все"),
            ("fr-price", "Moins de 40,00 USD"),
            ("fr-prev", "Précédent"),
            ("fr-retry", "Réessayer"),
            ("fr-see-all", "Tout voir"),
            ("zh-price", "低于 40.00 USD"),
            ("zh-prev", "上一页"),
            ("zh-retry", "重试"),
            ("zh-see-all", "查看全部"),
        ];
        for width in [360.0_f32, 480.0_f32] {
            for s in [1.5_f32, 2.0_f32] {
                let pad = 24.0 * s;
                let max_w = (width - 2.0 * pad).max(1.0);
                let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 600.0));
                for (tag, label) in labels {
                    let id = Id::new(("narrow-shelf-ctl", width as u32, (s * 100.0) as u32, tag));
                    let disabled_id = Id::new(("narrow-shelf-dis", width as u32, (s * 100.0) as u32, tag));
                    let opener_id = Id::new(("narrow-shelf-open", width as u32, (s * 100.0) as u32, tag));
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                        ui.set_clip_rect(clip);
                        bp.focus.current = Some(id);
                        bp.focus.begin(ui, None, true);
                        let (rect, hit) = navigation_button(&mut bp, ui, &t, s, id, pos2(pad, 20.0), label, false, true, max_w);
                        let rect = rect.slot;
                        let hit = hit.expect("enabled shelf control must register hit");
                        assert!(rect.is_positive() && rect.width() <= max_w + 0.01);
                        assert!(clip.contains_rect(rect), "clamped control {tag} ({width}px @ {s}x) must stay in clip");
                        assert!(contained_hit(&hit, rect, clip), "clean A on clamped {tag} must activate");
                        let occluded = Rect::from_min_max(clip.min, pos2(clip.max.x, rect.center().y));
                        assert!(!contained_hit(&hit, rect, occluded), "whole-control occlusion fence must remain intact");

                        let (dis_rect, dis_hit) = navigation_button(&mut bp, ui, &t, s, disabled_id, pos2(pad, rect.bottom() + 12.0), label, false, false, max_w);
                        let dis_rect = dis_rect.slot;
                        assert!(dis_rect.is_positive() && dis_rect.width() <= max_w + 0.01 && clip.contains_rect(dis_rect));
                        assert!(dis_hit.is_none());
                    });
                    textures.finish(&mut out);

                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                        ui.set_clip_rect(clip);
                        bp.focus.current = Some(opener_id);
                        bp.focus.begin(ui, None, true);
                        let (open_rect, open_hit) = clamped_button(&mut bp, ui, &t, s, opener_id, pos2(pad, 20.0), Some(icons::CARET_RIGHT), label, Kind::Secondary, max_w);
                        let open_rect = open_rect.slot;
                        assert!(open_rect.is_positive() && open_rect.width() <= max_w + 0.01 && clip.contains_rect(open_rect));
                        assert!(contained_hit(&open_hit, open_rect, clip), "clean A on clamped See all ({tag}) must activate");
                        let occluded = Rect::from_min_max(clip.min, pos2(clip.max.x, open_rect.center().y));
                        assert!(!contained_hit(&open_hit, open_rect, occluded), "See all occlusion fence must remain intact");
                    });
                    textures.finish(&mut out);
                }
            }
        }

        // Clean pointer press+release on a clamped narrow control (360px @ 2.0x).
        bp.focus.current = None;
        let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 600.0));
        let pad = 48.0_f32;
        let max_w = (360.0_f32 - 2.0 * pad).max(1.0);
        let ptr_id = Id::new("narrow-shelf-pointer-retry");
        let click_pt = pos2(pad + 40.0, 20.0 + 72.0);
        for (events, expect_activate) in [
            (vec![egui::Event::PointerMoved(click_pt)], false),
            (vec![egui::Event::PointerMoved(click_pt), egui::Event::PointerButton {
                pos: click_pt, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE }], false),
            (vec![egui::Event::PointerMoved(click_pt), egui::Event::PointerButton {
                pos: click_pt, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }], true),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(narrow), events, ..Default::default() }, |ui| {
                ui.set_clip_rect(narrow);
                bp.focus.begin(ui, None, false);
                let (rect, hit) = navigation_button(&mut bp, ui, &t, 2.0, ptr_id, pos2(pad, 20.0), "Повторить попытку", false, true, max_w);
                let rect = rect.slot;
                assert!(narrow.contains_rect(rect));
                let hit = hit.expect("enabled pointer target");
                assert_eq!(contained_hit(&hit, rect, narrow), expect_activate);
            });
            textures.finish(&mut out);
        }

        // Shelf status typography must scale with ui_text_scale_factor().
        bp.settings.set_accessibility_for_test(
            crate::bigpicture::system::accessibility::AccessibilityConfig {
                ui_text_scale_pct: 150,
                ..Default::default()
            },
        );
        assert!((shelf_text_scale(&mut bp, 1.5) - 2.25).abs() < 1e-4);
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
    fn w52_shelf_back_recovers_late_product_not_a_reordered_neighbor() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp=BigPicture{active:true,..Default::default()};
        let kind=NativeShelf::Specials;
        let shelf=Page::StoreShelf(kind,7);
        let old=Id::unique("old product 42/cursor");
        let next=Id::unique("fresh product 42/cursor");
        let neighbor=Id::unique("other product 43");
        let fallback=Id::unique("any-price filter");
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
        let (wait,focus)=resolve_return(ticket,kind,7,domain,1,Some(1000),epoch,Some(old),true,None,false,fallback);
        let wait=wait.unwrap();
        assert!(focus.is_none());
        assert_eq!(wait.waiting,Some(epoch));
        bp.focus.current=Some(neighbor); // root fallback while the catalog is incomplete
        let (done,focus)=resolve_return(wait,kind,7,domain,1,Some(1000),epoch,Some(neighbor),false,Some(next),true,fallback);
        assert!(done.is_none());
        assert_eq!(focus,Some(next));
        let clip=Rect::from_min_max(pos2(0.0,0.0),pos2(800.0,600.0));
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(clip),..Default::default()},|ui|{
            bp.focus.begin(ui,None,true);
            super::super::store_editions::reveal_browse_focus(&mut bp,ui,next);
            let left=Rect::from_min_size(pos2(20.0,20.0),vec2(200.0,100.0));
            let right=left.translate(vec2(240.0,0.0));
            assert!(!bp.focus.item(ui,neighbor,left,clip,Place::Page).activated);
            let hit=bp.focus.item(ui,next,right,clip,Place::Page);
            assert!(hit.focused&&!hit.activated);
        });
        textures.finish(&mut out);
        for (different_domain,different_page,different_epoch,deliberate) in [
            (Id::new("other account"),1,epoch,false),(domain,2,epoch,false),
            (domain,1,epoch+1,false),(domain,1,epoch,true),
        ]{
            assert_eq!(resolve_return(wait,kind,7,different_domain,different_page,Some(1000),
                different_epoch,Some(neighbor),deliberate,Some(next),true,fallback),(None,None));
        }
        assert_eq!(resolve_return(wait,kind,7,domain,1,Some(1000),epoch,Some(neighbor),false,None,true,fallback),(None,None));
    }


    #[test]
    fn w53_store_home_anchor_does_not_use_offer_as_paint_identity() {
        let app = home_section_id("featured supplements", 42);
        let neighbour = home_section_id("featured supplements", 43);
        let other_section = home_section_id("top sellers", 42);
        let card = |focus, price| HomeRailCard { focus, offer: Id::unique(price) };
        let old = card(app, "unknown");
        let refreshed = card(app, "32,99 EUR");
        let sibling = card(neighbour, "32,99 EUR");
        let other_rail = card(other_section, "32,99 EUR");
        let mut prior = HomeRailMemo {
            domain: Some(Id::unique("store home")), pointer_geometry: None, visit: 7, frame: 19,
            cards: vec![old], anchor: Some((app, 32.0, 5)),
            manual_in_flight: false, retired_contact: false,
        };

        // Insertion and quote changes still count as an input projection
        // change, but do not invalidate the actual visible card's position.
        assert!(prior.cards.as_slice() != &[sibling, refreshed]);
        assert_eq!(home_rail_anchor(&prior, &[sibling, refreshed], Some(app), false), Some((1, 32.0, 5)));
        assert_eq!(home_rail_anchor(&prior, &[sibling, other_rail], Some(app), false), None);
        assert_eq!(home_rail_anchor(&prior, &[old, refreshed], Some(app), false), None);
        assert_eq!(home_rail_anchor(&prior, &[sibling, refreshed], Some(neighbour), false), None);
        assert_eq!(home_rail_anchor(&prior, &[sibling, refreshed], Some(app), true), None);
        prior.manual_in_flight = true;
        assert_eq!(home_rail_anchor(&prior, &[sibling, refreshed], Some(app), false), None);
    }


    #[test]
    fn m57g_home_rail_retires_contact_when_preceding_group_moves_same_cards() {
        for shift_on_release in [false, true] {
            m57g_play_home_rail_reflow(shift_on_release);
        }
    }

    fn m57g_play_home_rail_reflow(shift_on_release: bool) {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture { active: true, ..Default::default() };
        let a = home_section_id("recommendations", 510);
        let b = home_section_id("recommendations", 511);
        let cards = [HomeRailCard { focus: a, offer: Id::unique("a") },
                     HomeRailCard { focus: b, offer: Id::unique("b") }];
        let view = Rect::from_min_size(pos2(0., 0.), vec2(620., 500.));
        let point = pos2(55., 170.);
        let event = |id, down| {
            let touch = Event::Touch { device_id: egui::TouchDeviceId(57),
                id: egui::TouchId(id), phase: if down { TouchPhase::Start } else { TouchPhase::End },
                pos: point, force: None };
            let edge = Event::PointerButton { pos: point, button: PointerButton::Primary,
                pressed: down, modifiers: Modifiers::NONE };
            if down { vec![touch, Event::PointerMoved(point), edge] } else { vec![touch, edge] }
        };
        bp.focus.current = Some(a);
        bp.focus.set_first_page_entry(false);
        let mut frame = |mut y, events, press, expected: Option<Id>| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true,
                events, ..Default::default() }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, press);
                let tiles = home_rail(&mut bp, ui, view, 24., 1., &mut y, "fixture-same-rail",
                    vec2(200., 140.), Some(Id::unique("fixture-same-scope")), &cards, None, 0).unwrap();
                let activated: Vec<_> = tiles.iter().filter_map(|(i, _, hit, _)|
                    hit.activated.then_some(cards[*i].focus)).collect();
                assert_eq!(activated, expected.into_iter().collect::<Vec<_>>());
                assert_eq!(bp.focus.current, Some(a));
                bp.focus.end(&[], a);
            });
            textures.finish(&mut out);
        };
        frame(120., vec![], false, None);
        frame(120., vec![], false, None);
        // The old point lies inside both rectangles, so ordinary egui
        // overlap alone cannot guarantee that the two paints are one row.
        frame(120., event(1, true), false, None);
        if !shift_on_release { frame(86., vec![], false, None); }
        frame(86., event(1, false), false, None);
        frame(86., event(2, true), false, None);
        frame(86., event(2, false), false, Some(a));
        // Geometry-only movement must not suppress physical controller A
        // for the same semantic, still-visible focused card.
        frame(100., vec![], true, Some(a));
    }

    #[test]
    fn m57g_home_rail_reflow_does_not_swallow_an_unrelated_contact() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture { active: true, ..Default::default() };
        let app = home_featured_id(520);
        let control = Id::unique("fixture untouched Store controller");
        let cards = [HomeRailCard { focus: app, offer: Id::unique("offer") }];
        let view = Rect::from_min_size(pos2(0., 0.), vec2(620., 500.));
        let control_rect = Rect::from_min_size(pos2(24., 315.), vec2(200., 60.));
        let point = control_rect.center();
        let events = |id, down| {
            let mut result = vec![Event::Touch { device_id: egui::TouchDeviceId(57),
                id: egui::TouchId(id), phase: if down { TouchPhase::Start } else { TouchPhase::End },
                pos: point, force: None }];
            if down { result.push(Event::PointerMoved(point)); }
            result.push(Event::PointerButton { pos: point, button: PointerButton::Primary,
                pressed: down, modifiers: Modifiers::NONE });
            result
        };
        bp.focus.current = Some(control);
        bp.focus.set_first_page_entry(false);
        for (mut y, events, activated) in [
            (120., vec![], false), (120., vec![], false),
            (120., events(1, true), false),
            (86., vec![], false), (86., events(1, false), true),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true,
                events: events.clone(), ..Default::default() }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, false);
                let tiles = home_rail(&mut bp, ui, view, 24., 1., &mut y, "fixture-same-rail",
                    vec2(200., 140.), Some(Id::unique("fixture-same-scope")), &cards, None, 0).unwrap();
                assert!(tiles.iter().all(|(_, _, hit, _)| !hit.activated));
                assert_eq!(bp.focus.item(ui, control, control_rect, view, Place::Page).activated, activated);
                bp.focus.end(&[], control);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w53_native_store_rail_rebases_surviving_return_card_after_readback() {
        use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
        const CHILD: &str = "AURORA_W53_NATIVE_STORE_RAIL_CHILD";
        const DONE: &str = "W53_NATIVE_STORE_RAIL_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let test = format!("{module}::w53_native_store_rail_rebases_surviving_return_card_after_readback");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1")
                .env("AURORA_ISOLATED_PROBE", "1").env("RUST_MIN_STACK", "8388608");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"] {
                child.env(key, home.path());
            }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

        const E: AppId = 205;
        const DENIED_RATING: AppId = 207;
        const DENIED_TAG: AppId = 208;
        const E_ART: &str = "https://store-home-fixture.invalid/card-e.jpg";
        const NEW_ART: &str = "https://store-home-fixture.invalid/current-e.jpg";
        struct Art([egui::TextureHandle; 2]);
        impl TextureLoader for Art {
            fn id(&self) -> &str { "w53-local-store-home-rail-fixture" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint)
                -> TextureLoadResult
            {
                let texture = match w::parse_sized(uri).map_or(uri, |(uri, ..)| uri) {
                    E_ART => &self.0[0],
                    NEW_ART => &self.0[1],
                    _ => return Err(LoadError::NotSupported),
                };
                Ok(TexturePoll::Ready { texture: SizedTexture::new(texture.id(), vec2(16.0, 8.0)) })
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 2 * 16 * 8 * 4 }
        }

        for (scale, width, lang, name) in [(1.0, 640.0, i18n::Lang::English, "Return card"),
            (1.42, 515.0, i18n::Lang::French, "Produit retrouvé"),
            (1.5, 455.0, i18n::Lang::SimplifiedChinese, "返回商品")]
        {
            i18n::set_language(lang);
            let ctx = egui::Context::default();
            let mut app = crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
            assert!(app.demo && app.local.games.is_empty());
            app.registry = extensions::Registry::default();
            app.registry.register(Store::new(rt.handle().clone(), ctx.clone()));
            // Real transport stays disabled. Only this demo client's view
            // receives an in-memory, verified-looking synthetic session.
            app.demo = false;
            app.prefs.bigpicture_instant_menus = true;
            app.state = client::State::default();
            app.state.apply(&client::Event::LoggedIn { steam_id: 7, account: "synthetic rail".into() });
            app.state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 12 });
            app.state.apply(&client::Event::Link(client::Link::Online));
            app.state.country = "US".into();
            app.state.apply(&client::Event::Wallet { balance: 0, currency: 1, pending: 0 });
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            crate::bigpicture::steam_skin_switch::publish_active_skin(
                &ctx, crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
            paint::set_reduced_motion_ctx(&ctx, true);
            let art = std::sync::Arc::new(Art([Color32::GREEN, Color32::BLUE].map(|color| {
                ctx.load_texture("synthetic Store card", egui::ColorImage::filled([16, 8], color),
                    egui::TextureOptions::LINEAR)
            })));
            ctx.add_texture_loader(art.clone());
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture { active: true, ..Default::default() };
            bp.switch_tab(Tab::Store, 1.0, true);
            let retained = home_section_id("fixture-rail", E);
            bp.focus.current = Some(retained);
            bp.focus.set_first_page_entry(false);
            let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(width * scale, 1500.0 * scale));
            let mut sections = vec![store::Section {
                id: "fixture-rail".into(), title: name.into(),
                items: (201..=208).map(|app_id| store::Item {
                    app_id, name: if app_id == E { name.into() } else { format!("Card {app_id}") },
                    header: match app_id {
                        E => E_ART.into(),
                        DENIED_RATING | DENIED_TAG => NEW_ART.into(),
                        _ => String::new(),
                    },
                    large: None, windows: true, price: store::Price {
                        final_: (app_id != E).then_some(799), currency: "USD".into(), ..Default::default()
                    },
                }).collect(),
            }];
            let pending = [E, 206];
            let approved = [201, 202, 203, 204, E, 206];
            let mut tick = 1.0;
            let mut frame = |app: &mut crate::app::SteamApp, bp: &mut BigPicture,
                sections: &[store::Section], admitted: &[AppId], a: bool, events: Vec<Event>| {
                let mut actions = Vec::new();
                assert_eq!(with_store(app, &mut actions, |store, cx|
                    store.fixture_seed_native_store_home(cx, sections.to_vec(), admitted, DENIED_RATING, DENIED_TAG)),
                    Some(true));
                let mut focus_rect = None;
                tick += 0.1;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(clip), focused: true, time: Some(tick), events,
                    ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(clip);
                    bp.focus.begin(ui, None, a);
                    let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                        s: scale, view: clip, pad: 24.0 * scale, now: tick,
                        x: false, y: false, lt: false, rt: false, lb: false, rb: false,
                        start: false, stick_scroll: 0.0 };
                    super::super::store_tab(bp, ui, &mut f, 16.0 * scale);
                    focus_rect = bp.focus.focused().map(|(rect, _)| rect);
                    bp.focus.end(&[Id::unique("bp-store-search")], retained);
                });
                let painted = textures.with_frame(&mut out, |resident, output| {
                    let meshes = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                    let mut paint_rects = [None, None];
                    for (k, texture) in art.0.iter().enumerate() {
                        let rect = output.shapes.iter().find_map(|shape| match &shape.shape {
                            egui::Shape::Rect(rect) if rect.brush.as_ref()
                                .is_some_and(|brush| brush.fill_texture_id == texture.id())
                                && rect.rect.intersect(shape.clip_rect).is_positive() => Some(rect.rect),
                            _ => None,
                        });
                        if let Some(rect) = rect {
                            assert_eq!(resident.image(texture.id()).unwrap().pixels[0],
                                [Color32::GREEN, Color32::BLUE][k]);
                            assert!(meshes.iter().any(|p| matches!(&p.primitive,
                                egui::epaint::Primitive::Mesh(m) if m.texture_id == texture.id()
                                    && !m.indices.is_empty() && rect.intersect(p.clip_rect).is_positive())));
                            paint_rects[k] = Some(rect);
                        }
                    }
                    paint_rects
                });
                assert!(actions.is_empty(), "no extension action leaves the isolated harness");
                (focus_rect, bp.page(), painted)
            };
            let touch = |point, down| {
                let mut events = vec![Event::Touch { device_id: egui::TouchDeviceId(53),
                    id: egui::TouchId(1), phase: if down { TouchPhase::Start } else { TouchPhase::End },
                    pos: point, force: None }];
                if down { events.push(Event::PointerMoved(point)); }
                events.push(Event::PointerButton { pos: point, button: PointerButton::Primary,
                    pressed: down, modifiers: Modifiers::NONE });
                events
            };

            let home = Page::Tab(Tab::Store);
            frame(&mut app, &mut bp, &sections, &pending, false, vec![]);
            let (_, initial_open, _) = frame(&mut app, &mut bp, &sections, &pending, true, vec![]);
            assert_eq!(initial_open, Page::StoreApp(E));
            bp.back(1.21);
            let (old_rect, first, old_paint) =
                frame(&mut app, &mut bp, &sections, &pending, true, vec![]);
            let old_rect = old_rect.unwrap();
            assert_eq!(first, home);
            assert!(clip.contains_rect(old_rect));
            assert!(old_paint[0].is_some_and(|r| clip.contains_rect(r)));
            assert!(old_paint[1].is_none(), "denied tag/rating must not paint");
            assert!(!ctx.data(|d| d.get_temp::<HomeReturn>(home_return_key()).is_some()));
            assert_eq!(bp.focus.current, Some(retained));

            let point = old_rect.center();
            frame(&mut app, &mut bp, &sections, &pending, false, touch(point, true));
            // On the first post-return reflow, the exact card gets a late
            // offer as unrelated, same-title recommendations insert before it.
            for item in &mut sections[0].items[..4] {
                item.name = name.into();
            }
            sections[0].items[4].price = store::Price {
                initial: Some(1599), final_: Some(799), discount: 50, currency: "USD".into(),
            };
            let (new_rect, stale, new_paint) =
                frame(&mut app, &mut bp, &sections, &approved, true, vec![]);
            let new_rect = new_rect.unwrap();
            assert_eq!(stale, home);
            assert!(clip.contains_rect(new_rect));
            assert!((new_rect.left() - old_rect.left()).abs() < 0.1, "{name}: retained card moved");
            assert!(new_paint[0].is_some_and(|r| clip.contains_rect(r)));
            assert!(new_paint[1].is_none(), "denied cards cannot inherit an old texture");
            let (_, stale_release, _) =
                frame(&mut app, &mut bp, &sections, &approved, false, touch(point, false));
            assert_eq!(stale_release, home);
            let (_, fresh_reordered, _) =
                frame(&mut app, &mut bp, &sections, &approved, true, vec![]);
            assert_eq!(fresh_reordered, Page::StoreApp(E));
            assert_eq!(bp.stack.iter().filter(|page| *page == &Page::StoreApp(E)).count(), 1);
            bp.back(1.71);
            frame(&mut app, &mut bp, &sections, &approved, false, vec![]);

            // The old far-end offset must clamp before the first shrink paint.
            let (small_rect, shrink_a, small_paint) =
                frame(&mut app, &mut bp, &sections, &pending, true, vec![]);
            assert_eq!(shrink_a, home);
            assert!(clip.contains_rect(small_rect.unwrap()));
            assert!(small_paint[0].is_some_and(|r| clip.contains_rect(r)));
            let (_, fresh, _) = frame(&mut app, &mut bp, &sections, &pending, true, vec![]);
            assert_eq!(fresh, Page::StoreApp(E));
            assert_eq!(bp.stack.iter().filter(|page| *page == &Page::StoreApp(E)).count(), 1);

            bp.back(2.01);
            frame(&mut app, &mut bp, &sections, &pending, false, vec![]);
            let wheel = Event::MouseWheel { unit: egui::MouseWheelUnit::Point,
                delta: vec2(-12.0, 0.0), phase: TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel, modifiers: Modifiers::NONE };
            let (manual_rect, page, _) = frame(&mut app, &mut bp, &sections, &approved, false,
                vec![wheel]);
            assert_eq!(page, home);
            assert!(!manual_rect.unwrap().intersect(clip).is_positive());
            assert_eq!(bp.focus.current, Some(retained), "manual scroll must not retarget focus");

            frame(&mut app, &mut bp, &[], &pending, false, vec![]);
            sections[0].items[4].header = NEW_ART.into();
            app.state.country = "CA".into();
            app.state.wallet = None;
            let (_, retired, retired_paint) =
                frame(&mut app, &mut bp, &sections, &pending, false, vec![]);
            assert_eq!(retired, home);
            assert_ne!(bp.focus.current, Some(retained), "a retired group cannot reclaim focus");
            assert!(retired_paint[0].is_none()
                && retired_paint[1].is_some_and(|rect| clip.contains_rect(rect)));
        }
        println!("{DONE}");
    }

    #[test]
    fn w52_store_home_return_late_same_app_uses_real_preview_id_and_revokes_on_navigation() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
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
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(clip),..Default::default()},|ui|{
            bp.focus.begin(ui,None,true);
            super::super::store_editions::reveal_browse_focus(&mut bp,ui,replacement);
            let left=Rect::from_min_size(pos2(20.0,20.0),vec2(200.0,100.0));
            assert!(!bp.focus.item(ui,neighbor,left,clip,Place::Page).activated);
            let returned=bp.focus.item(ui,replacement,left.translate(vec2(240.0,0.0)),clip,Place::Page);
            assert!(returned.focused&&!returned.activated);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn m24g_store_preference_refresh_shares_exact_return_and_focus_admission() {
        let item = |app| store::Item { app_id: app, name: String::new(), header: String::new(),
            large: None, price: store::Price::default(), windows: true };
        let section = |id: &str, apps: &[AppId]| store::Section { id: id.into(), title: String::new(),
            items: apps.iter().copied().map(item).collect() };
        let opener = home_section_id("old", 42);
        let neighbor = home_featured_id(43);
        let replacement = home_section_id("new", 42);
        let domain = Id::new("synthetic store owner and visit");
        let ticket = HomeReturn { domain, product: 42, opener, direct_return_epoch: 9, waiting: None };
        let featured = [item(43), item(43)];
        let sections = [section("new", &[42, 44])];
        let mut shown = std::collections::HashMap::from([(42, None), (43, Some(true)), (44, Some(false))]);
        let search = Id::new("search");
        let previous = [opener, neighbor];

        assert_eq!(home_visible_cards(&featured, &sections, &shown), vec![neighbor]);
        let (found, complete) = home_projection(ticket, &featured, &sections, &shown);
        let (waiting, focus) = resolve_home(ticket, Some(domain), 9, Some(opener), false, found, complete);
        assert_eq!(focus, None);
        let waiting = waiting.expect("only an unconfirmed exact opener may wait");
        let fallback = super::super::store_filtered_focus(Some(opener), &previous, &[neighbor], search);
        assert_eq!(fallback, Some(neighbor));

        shown.insert(42, Some(true));
        let visible = home_visible_cards(&featured, &sections, &shown);
        assert_eq!(visible, vec![neighbor, replacement]);
        let (found, complete) = home_projection(waiting, &featured, &sections, &shown);
        let (_, focus) = resolve_home(waiting, Some(domain), 9, fallback, false, found, complete);
        assert_eq!(focus, Some(replacement));
        assert_eq!(super::super::store_filtered_focus(focus, &previous, &visible, search), None);
        assert_eq!(resolve_home(waiting, Some(domain), 9, fallback, true, found, complete), (None, None));
        assert_eq!(resolve_home(waiting, Some(Id::new("another owner")), 9, fallback, false, found, complete), (None, None));

        shown.insert(42, Some(false));
        assert_eq!(home_projection(waiting, &featured, &sections, &shown), (None, true));
        assert_eq!(home_visible_cards(&featured, &sections, &shown), vec![neighbor]);
    }

#[test]
    fn m54l_store_refresh_keeps_semantic_duplicates_and_exact_return_or_first_visible() {
        let item = |app_id| store::Item {
            app_id, name: String::new(), header: String::new(), large: None,
            price: store::Price::default(), windows: true,
        };
        let section = |id: &str, ids: &[AppId]| store::Section {
            id: id.into(), title: id.into(), items: ids.iter().copied().map(item).collect(),
        };

        let featured = [item(42), item(42)];
        let original = home_section_id("specials", 42);
        let featured_copy = home_featured_id(42);
        let top_copy = home_section_id("top_sellers", 42);
        let successor = home_section_id("new_releases", 43);
        let mut seen = std::collections::HashMap::from([
            (42, Some(true)), (43, Some(true)), (44, Some(false)), (45, None),
        ]);
        let epoch = 8;
        let domain = Id::unique("M54L same Store market, owner and content revision");
        let ticket = HomeReturn {
            domain, product: 42, opener: original, direct_return_epoch: epoch, waiting: None,
        };

        let refreshed = [
            section("top_sellers", &[42, 42]),
            section("coming_soon", &[]),
            section("specials", &[42, 44, 45, 42]),
            section("new_releases", &[43]),
        ];
        // Reorder has moved two copies ahead of the exact opener. Duplicates
        // within each rail are coalesced; distinct semantic rails survive.
        let cards = home_visible_cards(&featured, &refreshed, &seen);
        assert_eq!(cards, [featured_copy, top_copy, original, successor]);
        let (found, done) = home_projection(ticket, &featured, &refreshed, &seen);
        assert_eq!((found, done), (Some(original), true));
        assert_eq!(
            resolve_home(ticket, Some(domain), epoch, Some(original), false, found, done),
            (None, Some(original)),
        );

        // A present but unclassified app isn't an available replacement.
        seen.insert(42, None);
        let (found, done) = home_projection(ticket, &featured, &refreshed, &seen);
        assert_eq!((found, done), (None, false));
        let (wait, focus) = resolve_home(ticket, Some(domain), epoch, Some(original), false, found, done);
        let wait = wait.expect("pending exact product");
        assert_eq!(focus, None);
        assert_eq!(home_visible_cards(&featured, &refreshed, &seen), [successor]);

        // The original rail disappears during the wait. Once same-scope
        // classification arrives, select the first visible copy of the same
        // product, not a different card that inherited the old rail ordinal.
        let without_original = [
            section("top_sellers", &[42, 42]), section("coming_soon", &[]),
            section("new_releases", &[43]),
        ];
        seen.insert(42, Some(true));
        let (found, done) = home_projection(wait, &featured, &without_original, &seen);
        assert_eq!((found, done), (Some(featured_copy), true));
        assert_eq!(
            resolve_home(wait, Some(domain), epoch, Some(successor), false, found, done),
            (None, Some(featured_copy)),
        );
        assert_eq!(
            resolve_home(wait, Some(domain), epoch, Some(successor), true, found, done),
            (None, None),
        );

        // Losing every allowed copy must not reveal a hidden one. The normal
        // painted focus fallback is the only currently visible card.
        seen.insert(42, Some(false));
        let admitted = home_visible_cards(&featured, &without_original, &seen);
        assert_eq!(admitted, [successor]);
        assert_eq!(home_projection(wait, &featured, &without_original, &seen), (None, true));
        assert_eq!(
            super::super::store_filtered_focus(Some(original), &cards, &admitted, Id::unique("M54L search")),
            Some(successor),
        );
    }

    #[test]
    fn m54l_empty_store_refresh_does_not_invent_a_card_or_confirm_unclassified_content() {
        use super::super::{StoreEmptyCards, store_empty_cards};

        let native = store::Section {
            id: "specials".into(), title: "Synthetic specials".into(), items: vec![],
        };
        let item = store::Item {
            app_id: 61, name: String::new(), header: String::new(), large: None,
            price: store::Price::default(), windows: true,
        };
        let seen = |state| std::collections::HashMap::from([(61, state)]);
        // An empty typed rail may still expose an existing read-only Browse
        // entry; it is never a card or an empty result for an unclassified app.
        assert_eq!(home_sections(std::slice::from_ref(&native)).count(), 1);
        assert!(home_visible_cards(&[], std::slice::from_ref(&native), &seen(None)).is_empty());
        assert_eq!(store_empty_cards([]), Some(StoreEmptyCards::Empty));
        for (state, status) in [(None, StoreEmptyCards::Loading), (Some(false), StoreEmptyCards::Filtered)] {
            let admitted = seen(state);
            assert!(home_visible_cards(std::slice::from_ref(&item), std::slice::from_ref(&native), &admitted).is_empty());
            assert_eq!(store_empty_cards([admitted[&item.app_id]]), Some(status));
        }
        let admitted = seen(Some(true));
        assert_eq!(
            home_visible_cards(std::slice::from_ref(&item), &[native], &admitted),
            [home_featured_id(61)],
        );
        assert_eq!(store_empty_cards([admitted[&item.app_id]]), None);
    }

    #[test]
    fn w52_m25h_wishlist_projection_keeps_same_visit_card_and_retires_foreign_focus() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp=BigPicture {active:true,..Default::default()};
        let card=Id::unique(("bp-wish-row",42_u32));
        let fallback=Id::unique("bp-wish-filter-sale");
        let clip=Rect::from_min_size(pos2(0.,0.),vec2(600.,450.));
        bp.focus.current=Some(card);
        for (stamp,offers,cards,same_member,expected) in [
            (Id::unique("market-a"),vec![offer_fence_id(42,Some("$5"),Some(20))],vec![card],true,card),
            (Id::unique("market-b"),vec![offer_fence_id(42,Some("5€"),Some(0))],vec![card],true,card),
            (Id::unique("new account"),vec![offer_fence_id(42,Some("5€"),Some(0))],vec![card],false,fallback),
        ] {
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(clip),..Default::default()},|ui| {
                bp.focus.begin(ui,None,true);
                fence_wishlist(&mut bp,ui,stamp,cards.clone(),offers.clone(),pos2(0.,0.),600.,1.,clip,
                    same_member,fallback);
                assert_eq!(bp.focus.current,Some(expected));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_m25h_shelf_same_item_offer_change_retires_press_without_renaming_focus() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp=BigPicture {active:true,..Default::default()};
        let card=Id::unique("synthetic exact card");
        let stamp=Id::unique("same request");
        let clip=Rect::from_min_size(pos2(0.,0.),vec2(600.,450.));
        let rect=Rect::from_min_size(pos2(40.,40.),vec2(260.,80.));
        bp.focus.current=Some(card);
        for (label,discount,press,activated) in [
            (Some("$4.99"),Some(20),false,false),
            (Some("$4.99"),Some(20),false,false),
            (Some("4,99€"),Some(0),true,false),
            (Some("4,99€"),Some(0),true,true),
            (None,None,true,false),
        ] {
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(clip),..Default::default()},|ui| {
                bp.focus.begin(ui,None,press);
                let _=fence_projection(&mut bp,ui,ShelfProjection{stamp,cards:vec![card],
                    offers:vec![offer_fence_id(42,label,discount)],controls:(false,true,None,2),
                    anchor:rect.min,width:260.,scale:1.,clip});
                let hit=bp.focus.item(ui,card,rect,clip,Place::Page);
                assert!(hit.focused);
                assert_eq!(hit.activated,activated);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn filtered_shelf_card_retires_old_press_and_returns_to_filter() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp=BigPicture {active:true,..Default::default()};
        let old=Id::unique("synthetic selected special");
        let neighbor=Id::unique("synthetic remaining special");
        let fallback=Id::unique("synthetic any-price control");
        let stamp=Id::unique("same shelf request");
        let clip=Rect::from_min_size(pos2(0.,0.),vec2(600.,450.));
        let rect=|y| Rect::from_min_size(pos2(40.,y),vec2(260.,60.));
        bp.focus.current=Some(old);
        for (cards,press,expected) in [
            (vec![old,neighbor],false,old),
            (vec![neighbor],true,fallback),
            (vec![],false,fallback),
        ] {
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(clip),..Default::default()},|ui| {
                bp.focus.begin(ui,None,press);
                let removed=fence_projection(&mut bp,ui,ShelfProjection {
                    stamp,cards:cards.clone(),offers:Vec::new(),controls:(false,true,None,2),
                    anchor:rect(80.).min,width:260.,scale:1.,clip,
                });
                recover_removed_card(&mut bp,ui,removed,fallback);
                let control=bp.focus.item(ui,fallback,rect(10.),clip,Place::Page);
                assert!(!control.activated,"old A does not activate the new focus");
                for (i,id) in cards.iter().copied().enumerate() {
                    let hit=bp.focus.item(ui,id,rect(80. + 66. * i as f32),clip,Place::Page);
                    assert!(!hit.activated);
                }
                assert_eq!(bp.focus.current,Some(expected));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w53_native_shelf_pager_uses_painted_face_at_scroll_edge() {
        // Reuse the headless app isolation pattern: the real page and Store
        // run, but the client is demo-only and all replies are seeded in memory.
        const CHILD: &str = "AURORA_W53_NATIVE_PAGER_CHILD";
        const DONE: &str = "W53_NATIVE_PAGER_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let test = format!("{module}::w53_native_shelf_pager_uses_painted_face_at_scroll_edge");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1").env("RUST_MIN_STACK", "8388608");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"] {
                child.env(key, home.path());
            }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE),
                "{out:?}");
            return;
        }

        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        crate::bigpicture::steam_skin_switch::publish_active_skin(
            &ctx, crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
        );
        let mut app = crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
        assert!(app.demo && app.local.games.is_empty());
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        app.registry = extensions::Registry::default();
        app.registry.register(crate::builtin::store::Store::new(rt.handle().clone(), ctx.clone()));
        // The native page deliberately rejects the demo marker. Keep the demo
        // client transport and give only the Store scope synthetic identity.
        app.demo = false;
        app.state = client::State::default();
        app.state.apply(&client::Event::LoggedIn { steam_id: 7, account: "synthetic pager".into() });
        app.state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 12 });
        app.state.apply(&client::Event::Link(client::Link::Online));
        app.state.country = "US".into();
        app.state.apply(&client::Event::Wallet { balance: 0, currency: 1, pending: 0 });

        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 1000.0));
        let kind = NativeShelf::Specials;
        let mut tick = 0u32;
        let mut frame = |app: &mut crate::app::SteamApp, bp: &mut BigPicture,
            scope: Option<&NativeShelfScope>, visit, s, top, bottom, focus: Id,
            press, events: Vec<Event>| {
            tick += 1;
            let now = 1.0 + f64::from(tick) * 0.1;
            let clip = Rect::from_min_max(screen.min, pos2(166.0, bottom));
            let mut actions = Vec::new();
            let mut focus_rect = None;
            let mut unused_press = false;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), focused: true, events, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(clip);
                bp.focus.current = Some(focus);
                bp.focus.begin(ui, None, press);
                let mut f = Frame { app, actions: &mut actions, t: ui::Theme::default(),
                    s, view: clip, pad: 8.0 * s, now, x: false, y: false, lb: false, rb: false,
                    lt: false, rt: false, start: false, stick_scroll: 0.0 };
                if let Some(scope) = scope {
                    let mut slot_y = top;
                    opener(bp, ui, &mut f, &mut slot_y, kind, scope);
                } else {
                    page(bp, ui, &mut f, top, kind, visit);
                }
                focus_rect = bp.focus.focused().map(|(rect, _)| rect);
                unused_press = bp.focus.controller_press_on(focus);
            });
            textures.finish(&mut out);
            assert!(actions.is_empty(), "no client action leaves the isolated harness");
            let painted = focus_rect.is_some_and(|face| out.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Rect(r)
                    if r.rect.min.distance(face.min) < 0.02 && r.rect.max.distance(face.max) < 0.02)
                    && shape.clip_rect == clip
            }));
            (focus_rect, painted, unused_press)
        };
        let cursor = |app: &mut crate::app::SteamApp| {
            with_store(app, &mut Vec::new(), |store, _| store.fixture_native_shelf_cursor_state())
                .flatten().unwrap()
        };
        let seed = |app: &mut crate::app::SteamApp, visit, next| {
            with_store(app, &mut Vec::new(), |store, cx|
                store.fixture_seed_native_shelf_cursor(cx, kind, visit, next))
                .flatten().unwrap()
        };
        let touch = |id, point, down| {
            let mut events = vec![Event::Touch { device_id: egui::TouchDeviceId(9),
                id: egui::TouchId(id), phase: if down { TouchPhase::Start } else { TouchPhase::End },
                pos: point, force: None }];
            if down { events.push(Event::PointerMoved(point)); }
            events.push(Event::PointerButton { pos: point, button: PointerButton::Primary,
                pressed: down, modifiers: Modifiers::NONE });
            events
        };

        // Keep the actual route owner for the entire matrix. A fresh root would
        // reuse its first visit number while the Store still holds the old cursor.
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.switch_tab(Tab::Store, 0.0, true);
        let mut previous_visit: Option<NativeShelfStamp> = None;
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::French, i18n::Lang::Russian, i18n::Lang::English] {
            i18n::set_language(lang); // This test is alone in the child process.
            for (pct, s) in [(142, 1.42_f32), (150, 1.50_f32)] {
                bp.settings.set_accessibility_for_test(crate::bigpicture::system::accessibility::AccessibilityConfig {
                    ui_text_scale_pct: pct, ..Default::default()
                });
                let scope = with_store(&mut app, &mut Vec::new(), |store, cx| store.native_shelf_scope(cx))
                    .flatten().unwrap();
                let opener_id = Id::unique(("bp-store-shelf-see-all", kind, &scope));
                let visit = bp.page_focus_epoch.wrapping_add(1);
                // Cut only the opener's allocation padding, then enter via its
                // real controller route, not by pushing a Page in the test.
                let top = 16.0;
                let opener_clip = top + 66.0 * s;
                frame(&mut app, &mut bp, Some(&scope), visit, s, top, opener_clip, opener_id,
                    false, vec![Event::PointerGone]);
                frame(&mut app, &mut bp, Some(&scope), visit, s, top, opener_clip, opener_id,
                    true, vec![]);
                assert_eq!(bp.page(), Page::StoreShelf(kind, visit));

                let first = seed(&mut app, visit, Some(48));
                let first_cursor = cursor(&mut app);
                assert_eq!((first_cursor.0, first_cursor.1), (0, 0));
                if let Some(old) = previous_visit.take() {
                    assert_ne!(old, first, "reopening must mint a new shelf receipt");
                    assert_eq!(with_store(&mut app, &mut Vec::new(), |store, cx|
                        store.native_shelf_action(cx, &old, NativeShelfAction::Next)), Some(false));
                    assert_eq!(cursor(&mut app), first_cursor, "old input cannot move the new cursor");
                }
                assert_eq!(with_store(&mut app, &mut Vec::new(), |store, cx|
                    store.native_shelf_action(cx, &first, NativeShelfAction::Next)), Some(true));
                let second = seed(&mut app, visit, Some(113));
                let next = control_id(&second, "next");
                let prev = control_id(&second, "previous");
                let stable = cursor(&mut app);
                assert_eq!((stable.0, stable.1), (1, 48));

                frame(&mut app, &mut bp, None, visit, s, top, 970.0, prev, false, vec![]);
                let (prev_rect, prev_painted, _) =
                    frame(&mut app, &mut bp, None, visit, s, top, 970.0, prev, false, vec![]);
                let (next_rect, next_painted, _) =
                    frame(&mut app, &mut bp, None, visit, s, top, 970.0, next, false, vec![]);
                let prev_face = prev_rect.unwrap();
                let next_face = next_rect.unwrap();
                assert!(prev_painted && next_painted, "native painter and focus must agree");
                assert!((next_face.height() - 50.0 * s).abs() < 0.02);
                assert!((next_face.top() - prev_face.top() - 76.0 * s).abs() < 0.02,
                    "{lang:?} at {pct}% must wrap without changing row stride");
                assert!((next_face.left() - prev_face.left()).abs() < 0.02);
                let point = next_face.center();
                let cropped = next_face.bottom() - 3.0 * s;
                let padding_only = next_face.bottom() + 4.0 * s;
                assert!(next_face.bottom() < padding_only && padding_only < next_face.bottom() + 11.0 * s);
                // Focus stays on the cropped face, but neither A nor a fresh
                // touch in its still-visible center may spend the cursor.
                frame(&mut app, &mut bp, None, visit, s, top, cropped, next, false, vec![]);
                let (focused, painted, _) = frame(&mut app, &mut bp, None, visit, s,
                    top, cropped, next, true, vec![]);
                assert_eq!(focused, Some(next_face));
                assert!(painted && bp.focus.current == Some(next));
                for down in [true, false] {
                    frame(&mut app, &mut bp, None, visit, s, top, cropped, next, false,
                        touch(1, point, down));
                }
                assert_eq!(cursor(&mut app), stable);

                // Keep the face visible across a small scroll, but retire the
                // contact that began against the prior geometry.
                frame(&mut app, &mut bp, None, visit, s, top, padding_only, next, false, vec![]);
                frame(&mut app, &mut bp, None, visit, s, top, padding_only, next, false,
                    touch(2, point, true));
                let scrolled = top - 4.0 * s;
                frame(&mut app, &mut bp, None, visit, s, scrolled, padding_only, next, false,
                    touch(2, point, false));
                assert_eq!(cursor(&mut app), stable);

                frame(&mut app, &mut bp, None, visit, s, scrolled, padding_only, next, false, vec![]);
                frame(&mut app, &mut bp, None, visit, s, scrolled, padding_only, next, false,
                    touch(3, point, true));
                let refreshed = seed(&mut app, visit, Some(113));
                let refreshed_next = control_id(&refreshed, "next");
                let new_request = cursor(&mut app);
                assert_ne!(next, refreshed_next);
                assert_eq!(with_store(&mut app, &mut Vec::new(), |store, cx|
                    store.native_shelf_action(cx, &second, NativeShelfAction::Next)), Some(false));
                assert_eq!((new_request.0, new_request.1, new_request.3),
                    (stable.0, stable.1, stable.3 + 1));
                frame(&mut app, &mut bp, None, visit, s, scrolled, padding_only, refreshed_next,
                    false, touch(3, point, false));
                assert_eq!(cursor(&mut app), new_request);

                frame(&mut app, &mut bp, None, visit, s, top, padding_only, refreshed_next,
                    false, vec![]);
                frame(&mut app, &mut bp, None, visit, s, top, padding_only, refreshed_next,
                    true, vec![]);
                assert_eq!(cursor(&mut app), (2, 113, 0, new_request.3));
                assert_eq!(bp.focus.current, None);

                let last = seed(&mut app, visit, None);
                let no_next = control_id(&last, "next");
                let last_prev = control_id(&last, "previous");
                let end = cursor(&mut app);
                assert_eq!(end, (2, 113, new_request.3 + 1, new_request.3 + 1));
                // End the transition's focus reveal against a real control
                // before testing what the absent control does with A.
                frame(&mut app, &mut bp, None, visit, s, top, 970.0, last_prev, false, vec![]);
                let (focused, _, unclaimed) =
                    frame(&mut app, &mut bp, None, visit, s, top, 970.0, no_next, true, vec![]);
                assert!(focused.is_none() && unclaimed, "last-page Next is not a focus target");
                for down in [true, false] {
                    frame(&mut app, &mut bp, None, visit, s, top, 970.0, no_next, false,
                        touch(4, point, down));
                }
                assert_eq!(with_store(&mut app, &mut Vec::new(), |store, cx|
                    store.native_shelf_action(cx, &last, NativeShelfAction::Next)), Some(false));
                assert_eq!(cursor(&mut app), end);

                let (_, painted, _) = frame(&mut app, &mut bp, None, visit, s, top,
                    prev_face.bottom() + 4.0 * s, last_prev, false, vec![]);
                assert!(painted);
                for down in [true, false] {
                    frame(&mut app, &mut bp, None, visit, s, top, prev_face.bottom() + 4.0 * s,
                        last_prev, false, touch(5, prev_face.center(), down));
                }
                assert_eq!(cursor(&mut app), (1, 48, 0, end.3),
                    "a fresh touch with only padding hidden returns to the proven previous cursor");
                assert_eq!(bp.focus.current, None);
                // Seed a valid Next on this visit before leaving; it would
                // move a page if mistakenly accepted on the next same-market visit.
                previous_visit = Some(seed(&mut app, visit, Some(113)));
                bp.back(ctx.input(|i| i.time));
                assert_eq!(bp.page(), Page::Tab(Tab::Store));
            }
        }
        println!("{DONE}");
    }

    #[test]
    fn w53_shelf_card_fits_short_aperture_without_releasing_old_touch() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture { active:true,..Default::default() };
        let kind = NativeShelf::Specials;
        let visit = 17;
        let shelf = Page::StoreShelf(kind,visit);
        bp.switch_tab(Tab::Store,0.0,true);
        bp.open(shelf.clone(),1.0);
        let a = Id::new("short shelf 42");
        let b = Id::new("short shelf 43");
        let stamp = Id::new("same short source cursor");
        let domain = Id::new("same short scope");
        let screen = Rect::from_min_size(pos2(0.,0.),vec2(840.,480.));
        let clip = Rect::from_min_size(pos2(0.,60.),vec2(840.,300.));
        let pt = pos2(130.,145.);
        let border = pos2(130.,clip.top()-1.);
        let start = |id, pos| vec![Event::Touch {device_id:egui::TouchDeviceId(9),
            id:egui::TouchId(id),phase:TouchPhase::Start,pos,force:None},
            Event::PointerMoved(pos),
            Event::PointerButton{pos,button:PointerButton::Primary,pressed:true,modifiers:Modifiers::NONE}];
        let end = |id, pos| vec![Event::Touch {device_id:egui::TouchDeviceId(9),
            id:egui::TouchId(id),phase:TouchPhase::End,pos,force:None},
            Event::PointerButton{pos,button:PointerButton::Primary,pressed:false,modifiers:Modifiers::NONE}];
        assert!(780. * 215. / 460. > clip.height(), "old unbounded card cannot fit");
        for s in [1.0,1.42,1.5,2.0] {
            let grid=ShelfGrid::new(780.,s,clip);
            let rect=grid.rect(pos2(30.,70.),0);
            let card=grid.card_rect(pos2(30.,70.),0,s);
            assert!(rect.is_positive() && clip.contains_rect(rect));
            assert!(card.bottom() >= rect.bottom() + 62.0 * s, "caption band must cover title + price/identity");
            assert!(clip.contains_rect(card), "cover + title/price identity must fit inside 300px clip at s={s}");
            assert!((rect.width()/rect.height() - 460./215.).abs() < 0.001);
        }

        // A tap and a long press are different inputs to egui. Advance
        // ordinary events by 50 ms; explicitly cross its real timeout below.
        let clock = std::cell::Cell::new(2.0);
        let max_tap = ctx.options(|o| o.input_options.max_click_duration);
        let mut frame = |bp: &mut BigPicture, cards: &[(Id, AppId)], origin_y, events, press, expected: Option<AppId>| {
            let now = clock.get() + 0.05;
            clock.set(now);
            let mut fired = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),events,time:Some(now),
                ..Default::default()}, |ui| {
                ui.set_clip_rect(clip);
                bp.focus.begin(ui,None,press);
                let origin = pos2(30.,origin_y);
                let scale = 1.5;
                let grid = ShelfGrid::new(780.,scale,clip);
                fence_projection(bp,ui,ShelfProjection {
                    stamp,cards:cards.iter().map(|(key,_)|*key).collect(),offers:Vec::new(),
                    controls:(false,true,None,2),anchor:origin,width:780.,scale,clip,
                });
                for (i,(key,id)) in cards.iter().copied().enumerate() {
                    let (_, opened) = grid.hit(bp, ui, key, grid.rect(origin,i), clip);
                    if opened {
                        fired.push(id);
                        open_detail(bp,ui.ctx(),now,ShelfReturn {
                            kind,visit,domain,page:0,limit:None,product:id,opener:key,waiting:None,
                        });
                    }
                }
            });
            textures.finish(&mut out);
            assert_eq!(fired.as_slice(), expected.as_slice(), "at most the exact requested card opens");
        };
        let single = [(a,42)];
        let reordered = [(b,43),(a,42)];
        frame(&mut bp,&single,70.,vec![],false,None);
        frame(&mut bp,&single,70.,vec![],false,None);
        frame(&mut bp,&single,70.,start(1,pt),false,None);
        frame(&mut bp,&reordered,70.,end(1,pt),false,None);
        assert_eq!(bp.page(),shelf,"old contact cannot open the reordered neighbor");
        frame(&mut bp,&reordered,70.,start(2,border),false,None);
        frame(&mut bp,&reordered,70.,end(2,border),false,None);
        let occluded_pt = pos2(130., 220.);
        assert!(!clip.contains_rect(ShelfGrid::new(780., 1.5, clip).rect(pos2(30., 190.), 0)));
        frame(&mut bp,&reordered,190.,vec![],false,None);
        frame(&mut bp,&reordered,190.,start(3,occluded_pt),false,None);
        frame(&mut bp,&reordered,190.,end(3,occluded_pt),false,None); // bottom lies outside the clip
        assert_eq!(bp.page(),shelf,"whole-card occlusion still fences the visible intersection");
        frame(&mut bp,&reordered,70.,vec![],false,None);
        frame(&mut bp,&reordered,70.,start(6,pt),false,None);
        clock.set(clock.get()+max_tap);
        frame(&mut bp,&reordered,70.,end(6,pt),false,None);
        assert_eq!(bp.page(),shelf,"the same stationary contact held beyond click time is not a tap");
        frame(&mut bp,&reordered,70.,start(4,pt),false,None);
        frame(&mut bp,&reordered,70.,end(4,pt),false,Some(43));
        assert_eq!(bp.page(),Page::StoreApp(43));
        let ticket_key = return_key(&ctx);
        let anchor = ctx.data(|d|d.get_temp::<ShelfReturn>(ticket_key)).unwrap();
        assert_eq!((anchor.product,anchor.opener),(43,b));
        bp.back(clock.get());
        assert_eq!(bp.page(),shelf);
        assert_eq!(bp.focus.current,Some(b));
        frame(&mut bp,&reordered,70.,vec![],false,None);
        frame(&mut bp,&reordered,70.,vec![],true,Some(43));
        assert_eq!(bp.page(),Page::StoreApp(43),"fresh A can open the exact restored card");
    }

    #[test]
    fn w52_native_shelf_same_stamp_reflow_cancels_old_contact_but_keeps_exact_back_card() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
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
            let mut output=ctx.run_ui(egui::RawInput {screen_rect:Some(clip),events,..Default::default()},|ui| {
                bp.focus.begin(ui,None,press);
                let _=fence_projection(&mut bp,ui,ShelfProjection {
                    stamp,cards:cards.to_vec(),offers:Vec::new(),controls:(false,true,Some("USD"),2),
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
            textures.finish(&mut output);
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

    #[test]
    fn w53_m29rr_shelf_return_lock_safe_and_viewport_isolated() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 600.0));
        let root_vp = egui::ViewportId::ROOT;
        let secondary_vp = egui::ViewportId::from_hash_of("w53-m29rr-secondary-shelf-viewport");
        let fallback = Id::unique("w53-m29rr-any-price");

        let mut bp_root = BigPicture { active: true, ..Default::default() };
        let root_shelf = Page::StoreShelf(NativeShelf::Specials, 7);
        bp_root.open(root_shelf.clone(), 1.0);
        let root_anchor = ShelfReturn {
            kind: NativeShelf::Specials,
            visit: 7,
            domain: Id::unique("w53-m29rr-root-scope"),
            page: 0,
            limit: Some(1000),
            product: 42,
            opener: Id::unique("w53-m29rr-root-card-42"),
            waiting: None,
        };

        let mut bp_secondary = BigPicture { active: true, ..Default::default() };
        let secondary_shelf = Page::StoreShelf(NativeShelf::TopSellers, 9);
        bp_secondary.open(secondary_shelf.clone(), 1.0);
        let secondary_anchor = ShelfReturn {
            kind: NativeShelf::TopSellers,
            visit: 9,
            domain: Id::unique("w53-m29rr-secondary-scope"),
            page: 1,
            limit: None,
            product: 99,
            opener: Id::unique("w53-m29rr-secondary-card-99"),
            waiting: None,
        };

        let projection = |cards| ShelfProjection {
            // Deliberately reuse the stamp: the viewport, not a difference
            // in the query, must isolate each frame's projection and ticket.
            stamp: Id::unique("w53-m29rr-shared-projection"),
            cards,
            offers: Vec::new(),
            controls: (false, true, Some("USD"), 2),
            anchor: pos2(40.0, 40.0),
            width: 280.0,
            scale: 1.0,
            clip,
        };
        let mut frame = |viewport_id, paint: &mut dyn FnMut(&mut Ui)| {
            let mut input = egui::RawInput { viewport_id, screen_rect: Some(clip), ..Default::default() };
            if viewport_id != root_vp {
                input.viewports.entry(viewport_id).or_default().parent = Some(root_vp);
            }
            let mut out = ctx.run_ui(input, paint);
            textures.finish(&mut out);
        };

        let mut root_key = None;
        frame(root_vp, &mut |ui| {
            root_key = Some(return_key(ui.ctx()));
            bp_root.focus.begin(ui, None, false);
            let _ = fence_projection(&mut bp_root, ui, projection(vec![root_anchor.opener]));
            open_detail(&mut bp_root, ui.ctx(), 2.0, root_anchor);
        });
        let root_key = root_key.expect("root viewport return key");
        assert_eq!(bp_root.page(), Page::StoreApp(42));
        // Forward navigation changes the focus domain. The opener belongs
        // to the remembered shelf, not the newly entered detail.
        assert_eq!(bp_root.focus.current, None);
        assert_eq!(ctx.data(|d| d.get_temp::<ShelfReturn>(root_key)), Some(root_anchor));

        let mut secondary_key = None;
        frame(secondary_vp, &mut |ui| {
            secondary_key = Some(return_key(ui.ctx()));
            bp_secondary.focus.begin(ui, None, false);
            let _ = fence_projection(&mut bp_secondary, ui, projection(vec![secondary_anchor.opener]));
            open_detail(&mut bp_secondary, ui.ctx(), 3.0, secondary_anchor);
        });
        let secondary_key = secondary_key.expect("secondary viewport return key");
        assert_ne!(secondary_key, root_key);
        assert_eq!(bp_secondary.page(), Page::StoreApp(99));
        assert_eq!(bp_secondary.focus.current, None);
        assert_eq!(ctx.data(|d| d.get_temp::<ShelfReturn>(secondary_key)), Some(secondary_anchor));
        assert_eq!(ctx.data(|d| d.get_temp::<ShelfReturn>(root_key)), Some(root_anchor));

        let mut secondary_return = None;
        frame(secondary_vp, &mut |ui| {
            bp_secondary.back(4.0);
            let restored = bp_secondary.focus.current;
            bp_secondary.focus.begin(ui, None, false);
            let removed = fence_projection(&mut bp_secondary, ui, projection(Vec::new()));
            recover_removed_card(&mut bp_secondary, ui, removed, fallback);
            let retained = bp_secondary.focus.current;

            // Only clearing this viewport lets its filter take focus.
            clear_return(ui.ctx());
            recover_removed_card(&mut bp_secondary, ui, removed, fallback);
            secondary_return = Some((restored, removed, retained));
        });
        assert_eq!(bp_secondary.page(), secondary_shelf);
        assert_eq!(secondary_return, Some((
            Some(secondary_anchor.opener), Some(secondary_anchor.opener), Some(secondary_anchor.opener)
        )));
        assert_eq!(bp_secondary.focus.current, Some(fallback));
        assert_eq!(ctx.data(|d| d.get_temp::<ShelfReturn>(secondary_key)), None);
        assert_eq!(ctx.data(|d| d.get_temp::<ShelfReturn>(root_key)), Some(root_anchor));
        assert_eq!(bp_root.page(), Page::StoreApp(42));

        let mut root_return = None;
        frame(root_vp, &mut |ui| {
            bp_root.back(5.0);
            let restored = bp_root.focus.current;
            bp_root.focus.begin(ui, None, false);
            let removed = fence_projection(&mut bp_root, ui, projection(Vec::new()));
            // The root still detects its own removed card, and its retained
            // ticket blocks fallback without nesting Context locks.
            recover_removed_card(&mut bp_root, ui, removed, fallback);
            root_return = Some((restored, removed, bp_root.focus.current));
            clear_return(ui.ctx());
        });
        assert_eq!(bp_root.page(), root_shelf);
        assert_eq!(root_return, Some((
            Some(root_anchor.opener), Some(root_anchor.opener), Some(root_anchor.opener)
        )));
        assert_eq!(ctx.data(|d| d.get_temp::<ShelfReturn>(root_key)), None);
    }
}
