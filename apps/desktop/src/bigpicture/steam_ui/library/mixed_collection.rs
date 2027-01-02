//! One ordered and sparsely registered plan for an authenticated LocalGroup.
//! The typed member, not a title, numeric cross-source ID or row ordinal,
//! owns its focus/action. Geometry is computed from the immutable sorted plan.
use std::{collections::HashMap, hash::Hash, ops::Range};
use egui::Id;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Source { Steam(usize), Shortcut(usize) }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rank {
    Title,
    Recent(u64),
    SteamOrder(usize),
    Unknown,
}

#[derive(Clone, Debug)]
pub(crate) struct Candidate<K> {
    pub key: K,
    pub source: Source,
    pub focus: Id,
    /// The real shortcut route can be restored by the existing detail host.
    /// It is never used as the mixed focus identity or a fallback action.
    pub return_route: Option<Id>,
    pub sort_name: String,
    pub rank: Rank,
}

#[derive(Clone, Debug)]
pub(crate) struct Plan<K> {
    pub rows: Vec<Candidate<K>>,
    pub ranked: usize,
    index: HashMap<Id, usize>,
    // Immutable identity-only order. A focus bookmark shares this allocation
    // across paints, retaining no catalogue, art or mutable member data.
    order: std::sync::Arc<[Id]>,
}

impl<K> Default for Plan<K> {
    fn default() -> Self {
        Self { rows: Vec::new(), ranked: 0, index: HashMap::new(), order: Default::default() }
    }
}
impl<K: Clone + Eq + Ord + Hash> Plan<K> {
    pub(crate) fn build(mut rows: Vec<Candidate<K>>) -> Self {
        // An ambiguous logical key, route source, or focus hash fails closed.
        let mut keys = HashMap::new();
        let mut ids = HashMap::new();
        let mut sources = HashMap::new();
        for r in &rows {
            *keys.entry(r.key.clone()).or_insert(0u32) += 1;
            *ids.entry(r.focus).or_insert(0u32) += 1;
            *sources.entry(r.source).or_insert(0u32) += 1;
        }
        rows.retain(|r| keys[&r.key] == 1 && ids[&r.focus] == 1 && sources[&r.source] == 1);
        use std::cmp::Ordering;
        let rank_kind = |r| match r { Rank::Title=>0,Rank::Recent(_)=>1,Rank::SteamOrder(_)=>2,Rank::Unknown=>3 };
        rows.sort_by(|a,b| {
            let primary = match (a.rank,b.rank) {
                (Rank::Recent(a),Rank::Recent(b))=>b.cmp(&a),
                (Rank::SteamOrder(a),Rank::SteamOrder(b))=>a.cmp(&b),
                _=>rank_kind(a.rank).cmp(&rank_kind(b.rank)),
            };
            if primary != Ordering::Equal { return primary; }
            crate::bigpicture::search_rank::cmp_normalized(&a.sort_name,&b.sort_name)
                .then_with(||a.sort_name.cmp(&b.sort_name)).then_with(||a.key.cmp(&b.key))
        });
        let ranked=rows.partition_point(|r|r.rank!=Rank::Unknown);
        let index=rows.iter().enumerate().map(|(i,r)|(r.focus,i)).collect();
        let order = rows.iter().map(|r| r.focus).collect::<std::sync::Arc<[Id]>>();
        Self { rows, ranked, index, order }
    }
    fn retained_focus(&self, previous: &[Id], index: usize, wanted: Id) -> Option<Id> {
        // Both orders come from Plan::build: uniqueness was proven once, so
        // use its index instead of rebuilding membership sets on recovery.
        retained_mixed_neighbor(previous, index, wanted, |id| self.index(id).is_some())
    }
    pub(crate) fn index(&self,id:Id)->Option<usize>{self.index.get(&id).copied()}
    pub(crate) fn by_focus(&self,id:Id)->Option<&Candidate<K>>{self.rows.get(self.index(id)?)}
}

// Only the previous, verified members are candidates. Look right, then left
// on equal distance, just as the existing collection return did.
fn retained_mixed_neighbor<T: Copy + Eq>(previous: &[T], index: usize, wanted: T,
    mut present: impl FnMut(T) -> bool) -> Option<T>
{
    if previous.get(index) != Some(&wanted) { return None; }
    if present(wanted) { return Some(wanted); }
    let right = &previous[index+1..];
    let left = &previous[..index];
    for distance in 0..right.len().max(left.len()) {
        for candidate in [right.get(distance), left.len().checked_sub(distance + 1).and_then(|i| left.get(i))]
            .into_iter().flatten().copied()
        {
            if present(candidate) { return Some(candidate); }
        }
    }
    None
}

// Retire a removed painted member before any card can see its old contact.
// A release is not a new selection: even on a busy pointer frame, use the
// previous typed order (or the same collection's Back), never generic geometry.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn mixed_removed_focus(
    interactive: bool, current_registered: bool, old: Option<Id>, current: Option<Id>,
    back: Id, recover: impl FnOnce(Id) -> Option<Id>,
) -> Option<Id> {
    let id = old.filter(|&id| interactive && !current_registered && current == Some(id))?;
    Some(recover(id).unwrap_or(back))
}

// Preserve a previously visible tile's relative vertical position on a
// verified same-collection return, refill or reorder. Clamp the old offset
// to the new viewport; the page scroller still owns the content-end clamp.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn mixed_bookmark_scroll(offset: f32, screen_top: f32, tile_height: f32,
    body_top: f32, body_height: f32, position: f32) -> Option<f32>
{
    if ![offset, screen_top, tile_height, body_top, body_height, position]
        .into_iter().all(f32::is_finite)
        || offset < 0.0 || position < 0.0 || tile_height <= 0.0 || body_height <= 0.0
    {
        return None;
    }
    let offset = offset.min((body_height - tile_height).max(0.0));
    let target = position + (screen_top - body_top) - offset;
    target.is_finite().then_some(target.max(0.0))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq)]
enum MixedScrollStep {
    Retarget(f32),
    Hold,
}

// Keep the exact relative destination on later paint frames, rather than
// allowing the generic focus reveal to replace it with its own margin. The
// page scroller is still free to clamp at the end of a shorter projection.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn mixed_scroll_restore_step(
    requested: Option<f32>, continuing: bool, position: f32, target: f32,
) -> Option<MixedScrollStep> {
    if let Some(requested) = requested {
        if !target.is_finite() || (target - requested).abs() > 0.5 {
            return Some(MixedScrollStep::Retarget(requested));
        }
    }
    let animating = position.is_finite() && target.is_finite() && (target - position).abs() > 0.5;
    ((continuing || requested.is_some()) && animating).then_some(MixedScrollStep::Hold)
}

/// Row breaks are arithmetic (two regions), not a per-frame scan or a second
/// list. The unranked region always begins on a new row with its own heading.
#[derive(Clone,Copy,Debug)]
pub(super) struct Packed {
    count:usize, ranked:usize, cols:usize, stride:f32, head:f32,
}
impl Packed {
    pub(super) fn new(count:usize,ranked:usize,cols:usize,stride:f32,head:f32)->Self {
        Self { count,ranked:ranked.min(count),cols:cols.max(1),stride:stride.max(1.0),head:head.max(0.0) }
    }
    fn ranked_rows(self)->usize {self.ranked.div_ceil(self.cols)}
    pub(super) fn rows(self)->usize {self.ranked_rows()+(self.count-self.ranked).div_ceil(self.cols)}
    pub(super) fn heading(self)->Option<f32> {
        (self.ranked<self.count).then_some(self.ranked_rows() as f32*self.stride)
    }
    pub(super) fn row_of(self,index:usize)->usize {
        if index<self.ranked {index/self.cols} else {self.ranked_rows()+(index-self.ranked)/self.cols}
    }
    pub(super) fn col(self,index:usize)->usize {
        if index<self.ranked {index%self.cols} else {(index-self.ranked)%self.cols}
    }
    pub(super) fn row_top(self,row:usize)->f32 {
        row as f32*self.stride+if row>=self.ranked_rows(){self.head}else{0.0}
    }
    pub(super) fn top(self,index:usize)->f32 {self.row_top(self.row_of(index))}
    pub(super) fn start(self,row:usize)->usize {
        if row<self.ranked_rows(){(row*self.cols).min(self.ranked)}
        else{(self.ranked+(row-self.ranked_rows())*self.cols).min(self.count)}
    }
    pub(super) fn end(self,row:usize)->usize {self.start(row.saturating_add(1))}
    pub(super) fn range(self,start:usize,end:usize)->Range<usize>{self.start(start)..self.start(end)}
    fn lower_bound(self, pred:impl Fn(f32)->bool)->usize {
        let(mut low,mut high)=(0,self.rows());
        while low<high {let mid=low+(high-low)/2;if pred(self.row_top(mid)){low=mid+1}else{high=mid}}
        low
    }
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn destination(self, top: f32, clip: egui::Rect, tile_height: f32) -> Range<usize> {
        let first = self.lower_bound(|y| top + y + tile_height <= clip.top());
        let last = self.lower_bound(|y| top + y < clip.bottom());
        self.range(first.min(last), last)
    }
    pub(super) fn registration(self,top:f32,clip:egui::Rect,focus:Option<usize>,jump:Option<usize>)->[Range<usize>;4] {
        let first=self.lower_bound(|y| top+y+2.0*self.stride<=clip.top());
        let last=self.lower_bound(|y| top+y-self.stride<clip.bottom());
        [self.range(first.min(last),last),self.range(0,1),
            focus.map_or(0..0,|i|{let r=self.row_of(i);self.range(r.saturating_sub(1),r+2)}),
            jump.map_or(0..0,|i|i..i+1)]
    }
    pub(super) fn jump(self,current:Option<usize>,forward:bool,page_rows:usize)->Option<usize> {
        if self.count==0||page_rows==0{return None;}
        let Some(i)=current.filter(|&i|i<self.count) else{return forward.then_some(0)};
        let from=self.row_of(i);
        let row=if forward {from.saturating_add(page_rows).min(self.rows()-1)} else {from.saturating_sub(page_rows)};
        (row!=from).then(||(self.start(row)+self.col(i)).min(self.end(row)-1))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuTarget { Steam(u32), Shortcut(Id) }

#[derive(Clone, Copy, Debug, PartialEq)]
struct MenuCard {
    focus: Id,
    target: MenuTarget,
    hit: egui::Rect,
    body: egui::Rect,
}

impl MenuCard {
    fn presented(focus: Id, target: MenuTarget, hit: egui::Rect, body: egui::Rect, previous: Option<egui::Rect>) -> Option<Self> {
        (!matches!(target,MenuTarget::Steam(0)) && hit.is_finite() && hit.is_positive() && body.is_finite()
            && body.contains_rect(hit) && previous == Some(hit))
            .then_some(Self { focus, target, hit, body })
    }
}

// A secondary click synthesized by egui from a long touch is not a
// raw secondary mouse edge. Keep the exact original raw touch contact
// tied to the same complete card; scroll/repack cannot transfer it.
fn menu_touch_edges(card: MenuCard, prior: Option<(MenuCard, crate::bigpicture::RecordingContactDown)>,
    events: &[egui::Event]) -> (Option<crate::bigpicture::RecordingContactDown>, bool) {
    let down = prior.filter(|(old, down)| *old == card
        && matches!(down.contact, crate::bigpicture::RecordingContact::Touch(..))).map(|(_, down)| down);
    if down.is_none() && !events.iter().any(|event| matches!(event, egui::Event::Touch { .. })) {
        return (None, false);
    }
    crate::bigpicture::recording_contact_edges(events, card.hit, down, true)
}

#[derive(Clone, Copy, Debug)]
struct MenuPaint {
    stamp: (u64, u64),
    card: MenuCard,
    secondary: bool,
}

impl MenuPaint {
    fn admit(self, stamp: (u64, u64), focus: Option<Id>, exact: Option<MenuTarget>, requested: bool) -> Option<MenuTarget> {
        (self.stamp == stamp && focus == Some(self.card.focus) && exact == Some(self.card.target)
            && (requested || self.secondary)).then_some(self.card.target)
    }
}

// The same real decoration path serves both member kinds. Source, never a
// display title or numeric shortcut identity, selects the Steam row.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn paint_mixed_member_decorations(
    p: &egui::Painter, shown: egui::Rect, unit: f32, focused: bool,
    source: Source, games: &[super::LibraryCapsuleItem], state: Option<&client::state::State>,
) {
    let Source::Steam(index) = source else { return; };
    let Some(item) = games.get(index) else { return; };
    let badges = super::live_card_badges(state, item);
    super::gallery_paint::paint_library_card_decorations_with_download(
        p, shown, unit,
        super::gallery_paint::RecentCardDecor {
            focused, rim: None, badges: badges.standard, date: None, reserve_date_strip: false,
        }, None, badges.demo, badges.download, false,
    );
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod native {
    use super::{mixed_removed_focus, Candidate, MenuCard, MenuPaint, MenuTarget, Packed, Plan, Rank, Source, MixedScrollStep, menu_touch_edges, mixed_bookmark_scroll, mixed_scroll_restore_step, paint_mixed_member_decorations};
    use super::super::*;
    use std::collections::HashMap;
    use client::collections::local::Member;

    /// Preserve the existing map ABI for non-grid compatibility/test callers.
    /// The mixed production grid consumes only the immutable typed plan.
    #[derive(Clone, Debug, Default)]
    pub(crate) struct MixedMembers {
        routes: HashMap<Id,Member>,
        pub(super) plan: Plan<Member>,
        pub(crate) generation: Option<u64>,
        pub(crate) manual: bool,
        pub(crate) login: u64,
    }
    impl MixedMembers {
        pub(crate) fn insert(&mut self,id:Id,member:Member){self.routes.insert(id,member);}
        pub(crate) fn get(&self,id:&Id)->Option<&Member>{self.routes.get(id)}
        pub(crate) fn set_plan(&mut self,rows:Vec<Candidate<Member>>) {self.plan=Plan::build(rows);}
        pub(crate) fn len(&self)->usize{self.plan.rows.len()}
        pub(crate) fn has_focus(&self, id:Option<Id>)->bool{id.is_some_and(|id|self.plan.by_focus(id).is_some())}
        pub(crate) fn contains_visible_member(&self, focus: Id, member: &Member, owner: u64,
            route: crate::bigpicture::collections::CollectionMemberRoute,
            games: &[LibraryCapsuleItem], shortcuts: &[LibraryShortcutItem]) -> bool {
            use crate::bigpicture::collections::CollectionMemberRoute;
            let Some(row)=self.plan.by_focus(focus) else { return false; };
            if row.key != *member || !member.valid(owner) { return false; }
            match row.source {
                Source::Steam(i) => games.get(i).is_some_and(|game|
                    matches!(member, Member::Steam(id) if *id == game.app_id)
                        && route == CollectionMemberRoute::Steam(game.app_id)),
                Source::Shortcut(i) => shortcuts.get(i).is_some_and(|shortcut|
                    matches!(member, Member::Shortcut {..}) && shortcut.owner == owner
                        && !shortcut.needs_import && row.return_route == Some(shortcut.focus_id)
                        && route == CollectionMemberRoute::Shortcut(shortcut.focus_id)),
            }
        }
        pub(crate) fn steam_target(&self, focus: Id, games: &[LibraryCapsuleItem]) -> Option<AppId> {
            let row = self.plan.by_focus(focus)?;
            let Source::Steam(i) = row.source else { return None; };
            let game = games.get(i)?;
            match &row.key {
                Member::Steam(id) | Member::Legacy(id) if *id == game.app_id => Some(*id),
                _ => None,
            }
        }
        fn menu_target(&self, focus: Id, model: &LibraryModel) -> Option<MenuTarget> {
            let row = self.plan.by_focus(focus)?;
            let owner = model.filter_scope?.owner;
            if !row.key.valid(owner) { return None; }
            match row.source {
                Source::Steam(_) => self.steam_target(focus, &model.games).map(MenuTarget::Steam),
                Source::Shortcut(i) => {
                    let shortcut = model.shortcuts.get(i)?;
                    let route = crate::bigpicture::collections::CollectionMemberRoute::Shortcut(shortcut.focus_id);
                    self.contains_visible_member(focus,&row.key,owner,route,&model.games,&model.shortcuts)
                        .then_some(MenuTarget::Shortcut(shortcut.focus_id))
                }
            }
        }

    }

    fn menu_keys(bp: &BigPicture, ui: &Ui) -> (Id, Id) {
        let owner = (ui.ctx().viewport_id(), bp.in_game());
        (Id::unique(("bp-mixed-menu-paint", owner)), Id::unique(("bp-mixed-menu-contact", owner)))
    }

    pub(in crate::bigpicture::steam_ui::library) fn painted_options_card(
        bp: &BigPicture, ui: &Ui, model: &LibraryModel, requested: bool,
    ) -> Option<LibraryAction> {
        if ui.ctx().will_discard() { return None; }
        let proof = ui.data(|d| d.get_temp::<MenuPaint>(menu_keys(bp, ui).0))?;
        let focus = bp.focus.current?;
        let exact = model.typed_members.menu_target(focus, model);
        match proof.admit((ui.ctx().cumulative_frame_nr(), ui.ctx().cumulative_pass_nr()), Some(focus), exact, requested)? {
            MenuTarget::Steam(id) => Some(LibraryAction::GameOptions(id)),
            MenuTarget::Shortcut(key) => {
                let row = model.typed_members.plan.by_focus(focus)?;
                let collection = model.drilled_collection.as_ref()?.0.clone();
                Some(LibraryAction::OpenMixedShortcutOptions(MixedShortcutTicket {
                    scope: model.filter_scope?, collection, member: row.key.clone(), key,
                    generation: model.typed_members.generation?, login:model.typed_members.login,opened_stamp:proof.stamp,
                }))
            }
        }
    }

    #[derive(Clone, Copy)]
    struct MenuContact {
        frame: u64,
        scope: Id,
        card: MenuCard,
        touch: Option<crate::bigpicture::RecordingContactDown>,
    }

    #[derive(Default)]
    struct Secondary {
        press: Option<Pos2>,
        release: Option<Pos2>,
        down: bool,
        invalid: bool,
    }

    impl Secondary {
        fn read(ui: &Ui) -> Self {
            ui.input(|input| {
                let mut out = Self { down: input.pointer.button_down(egui::PointerButton::Secondary), ..Default::default() };
                for event in &input.raw.events {
                    if let egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, .. } = event {
                        if *pressed {
                            out.invalid |= out.press.replace(*pos).is_some() || out.release.is_some();
                        } else {
                            out.invalid |= out.release.replace(*pos).is_some();
                        }
                    }
                }
                out
            })
        }

        fn busy(&self) -> bool { self.down || self.press.is_some() || self.release.is_some() }
    }

    #[derive(Clone)]
    struct FocusOrder {
        scope: LibraryGridFocusScope,
        collection: CollectionKey,
        selected: Id,
        index: usize,
        ids: std::sync::Arc<[Id]>,
        visible_offset: Option<f32>,
        restoring_offset: bool,
    }

    #[derive(Clone)]
    struct ReturnRoute {
        scope:LibraryGridFocusScope,
        collection:CollectionKey,
        typed:Id,
        member:Member,
        raw:Id,
    }

    pub(crate) fn draw(bp:&mut BigPicture,ui:&mut Ui,left:f32,top:f32,width:f32,clip:Rect,input:&LibraryDrawInput<'_>,
        metrics:&LibraryGridMetrics,model:&LibraryModel,s:f32)->(f32,Option<LibraryAction>)
    {
        let (menu_key, contact_key) = menu_keys(bp, ui);
        let before_contact = ui.data_mut(|d| {
            let contact = d.get_temp::<MenuContact>(contact_key);
            d.remove::<MenuContact>(contact_key);
            d.remove::<MenuPaint>(menu_key);
            contact
        });
        let observation_key=Id::unique(("bp-steam-library-repacked-focus",bp.in_game()));
        let viewport=ui.ctx().viewport_id();
        let order_key=Id::unique(("bp-mixed-collection-focus-order",viewport,bp.in_game()));
        let return_key=Id::unique(("bp-mixed-collection-return",viewport,bp.in_game()));
        let Some((collection,_))=model.drilled_collection.as_ref() else{return (top,None)};
        let Some(scope)=library_grid_focus_scope(input,model).filter(|scope|scope.parent.owner==collection.owner()) else{
            ui.data_mut(|d| {
                d.remove::<FocusOrder>(order_key);
                d.remove::<ReturnRoute>(return_key);
                d.remove::<LibraryGridFocusObservation>(observation_key);
            });
            return (top,None)
        };
        let plan=&model.typed_members.plan;
        let body=clip.intersect(input.view).intersect(ui.clip_rect());
        let interactive=bp.library_filter_drawer.is_none()&&grid_focus_interactive(ui,model,body);
        let old_return=ui.data(|d|d.get_temp::<ReturnRoute>(return_key));
        let mut restored=false;
        if let Some(ticket)=old_return {
            if interactive && ticket.scope.login==scope.login && ticket.scope.parent.owner==scope.parent.owner
                && ticket.collection==*collection && ticket.scope.parent.epoch.wrapping_add(2)==scope.parent.epoch
                && bp.focus.current==Some(ticket.raw)
            {
                ui.data_mut(|d|d.remove::<ReturnRoute>(return_key));
                bp.focus.take_press();bp.focus.suppress_drawer_pointer();
                // Rebind the old *typed* opener before checking the previous
                // observation. A missing member may return to its old stable
                // neighbor, but an inconsistent surviving route goes Back.
                let current=plan.by_focus(ticket.typed);
                bp.focus.current=Some(match current {
                    Some(r) if r.key!=ticket.member || r.return_route!=Some(ticket.raw) =>
                        collection_back_id(collection,Some(scope)),
                    _ => ticket.typed,
                });
                bp.focus.by_pointer=false;bp.focus.moved=false;restored=true;
            } else if interactive || ticket.scope.login!=scope.login
                || ticket.scope.parent.owner!=scope.parent.owner || ticket.collection!=*collection
                || ticket.scope.parent.epoch.wrapping_add(2)!=scope.parent.epoch {
                // If still on the same parent at its next paint, dispatch
                // never opened this detail. Do not keep a speculative ticket.
                ui.data_mut(|d|d.remove::<ReturnRoute>(return_key));
            }
        }
        let cached=ui.data(|d|d.get_temp::<LibraryGridFocusObservation>(observation_key));
        let returning=interactive&&cached.as_ref().is_some_and(|old|
            old.is_detail_return(Some(scope),model.active_tab,Some(collection),bp.focus.current));
        let old=cached.filter(|old|returning||old.matches(Some(scope),model.active_tab,Some(collection)));
        let previous_order=ui.data(|d|d.get_temp::<FocusOrder>(order_key))
            .filter(|order|old.as_ref().is_some_and(|old|
                old.scope==Some(order.scope) && order.collection==*collection
                && old.focused.is_some_and(|(id,_)|id==order.selected)));
        if returning {bp.focus.take_press();bp.focus.suppress_drawer_pointer();}
        if plan.rows.is_empty() {
            if !body.is_finite() || !body.is_positive() { return (top,None); }
            if interactive {
                // Keep only the exact prior identity order through an
                // empty filter result or a verified same-drill catalog wait.
                // Never retain across offline/another login or collection.
                let waiting=old.as_ref().is_some_and(|old|
                    retain_loading_local_identity(model,Some(scope),old,bp.focus.current));
                if let Some(mut order)=previous_order.as_ref().filter(|_|
                    (!model.loading_library || waiting)&&!model.offline_library_empty).cloned() {
                    order.scope=scope;
                    ui.data_mut(|d|d.insert_temp(order_key,order));
                } else {
                    ui.data_mut(|d|d.remove::<FocusOrder>(order_key));
                }
                // Offline retires the old observation instead of parking it.
                // Move only its still-focused member to this collection's
                // registered Back before generic geometry can pick a tab.
                let back = collection_back_id(collection, Some(scope));
                if model.offline_library_empty && old.as_ref().is_some_and(|last| {
                    !last.empty && last.focused.is_some_and(|(id, _)| bp.focus.current == Some(id))
                }) && bp.focus.exists(back) {
                    bp.focus.take_press();
                    bp.focus.suppress_drawer_pointer();
                    bp.focus.redirect_direction(back);
                    ui.ctx().request_repaint();
                }
                // The collection owns its registered Back (or Clear), not an
                // unresolved ordinary-grid install projection on the tab rail.
                observe_empty_grid(bp,ui,model,Some(scope),observation_key,old,false);
            }
            let mut activation=LibraryCardActivation::begin(bp,ui,input,model,"typed-empty",false);
            let result=draw_empty_state(bp,ui,left,top,width,body,model,s,&mut activation);
            activation.finish(ui);return result;
        }
        let size=vec2(metrics.card_w,metrics.card_h);
        let caption=(48.0*s).max(32.0);
        let stride=size.y+caption+metrics.row_gap.max(8.0*s);
        let head=42.0*s;
        let packed=Packed::new(plan.rows.len(),plan.ranked,metrics.cols,stride,head);
        let rect=|i|Rect::from_min_size(pos2(left+packed.col(i) as f32*(size.x+metrics.gap),top+packed.top(i)),size);
        let tile=|i|{let r=rect(i);Rect::from_min_max(r.min,pos2(r.right(),r.bottom()+caption))};
        let bottom = tile(plan.rows.len()-1).bottom();
        if !body.is_finite() || !body.is_positive() { return (bottom,None); }
        let mut viewport_body;
        let ui: &Ui = if body != ui.clip_rect() {
            viewport_body = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()));
            viewport_body.set_clip_rect(body);
            &viewport_body
        } else { ui };
        if let Some(y)=packed.heading() {
            let r=Rect::from_min_size(pos2(left,top+y),vec2(width,head));
            if r.intersects(body) {
                let label=format!("{} · {}", model.current_sort().localized_label(),t!("Unknown"));
                paint_library_section_header(&ui.painter().with_clip_rect(body),r,&label,is_high_contrast_ctx(ui.ctx()),s,None);
            }
        }
        let pointer_in_view=ui.rect_contains_pointer(input.view);
        let reported_scroll=input.stick_scroll!=0.0||ui.input(|i|i.is_scrolling()
            ||(pointer_in_view&&(i.smooth_scroll_delta.y!=0.0||library_vertical_wheel_active(i))));
        let manual_tail=!bp.focus.moved&&old.as_ref().is_some_and(|old|old.manual_owner.is_some())
            &&{let sc=bp.scroller("page");(sc.pos-sc.target).abs()>0.5};
        let manual=reported_scroll||manual_tail;
        // A typed row may return at a different ordinal. Only recover its
        // original member identity; a new occupant is never an opener.
        let refill_candidate = if interactive {
            old.as_ref().and_then(|old| old.after_empty(bp.focus.current, bp.focus.by_pointer))
        } else { None };
        let empty_return = refill_candidate.filter(|_| !manual && quiet_grid_refill(bp, ui, input));
        let recover_member=|id| {
            if plan.index(id).is_some() { Some(id) }
            else { previous_order.as_ref().and_then(|order|plan.retained_focus(&order.ids,order.index,id)) }
        };
        if let Some(id)=empty_return {
            bp.focus.take_press();bp.focus.suppress_drawer_pointer();
            bp.focus.current=Some(recover_member(id).unwrap_or_else(||collection_back_id(collection,Some(scope))));
            bp.focus.by_pointer=false;bp.focus.moved=false;
        }
        let mut focused=bp.focus.current.and_then(|id|plan.index(id).map(|i|(id,i)));
        let removed_target = mixed_removed_focus(
            interactive, focused.is_some(), old.as_ref().and_then(|old| old.focused).map(|(id, _)| id),
            bp.focus.current, collection_back_id(collection, Some(scope)), recover_member,
        );
        let old_removed = removed_target.is_some();
        if let Some(target) = removed_target {
            bp.focus.take_press();
            bp.focus.suppress_drawer_pointer();
            bp.focus.current = Some(target);
            bp.focus.by_pointer = false;
            bp.focus.moved = false;
            focused = plan.index(target).map(|i| (target, i));
        }
        let paging=interactive&&input.lt!=input.rt&&!restored&&!returning&&empty_return.is_none()&&!old_removed;
        let jump=if paging {
            packed.jump(focused.map(|(_,i)|i),input.rt,(body.height()/stride).floor().max(1.0) as usize)
        }else{None};
        if refill_candidate.is_some() && empty_return.is_none() && jump.is_none()
            && bp.focus.current.is_none_or(|id| id == Id::unique("bp-steam-lib-empty-clear-filters"))
        {
            // Clear is absent on a nonempty paint. Keep focus on the same
            // collection's existing Back rather than allowing generic end-
            // of-frame reconciliation to silently select an unrelated card.
            bp.focus.take_press();
            bp.focus.current = Some(collection_back_id(collection, Some(scope)));
            bp.focus.by_pointer = false;
            bp.focus.moved = false;
        }
        let relative_restore = interactive && !manual && jump.is_none()
            && quiet_grid_refill(bp, ui, input)
            && previous_order.as_ref().and_then(|order| {
                let (id, index) = focused?;
                let placed = tile(index);
                let reordered = id == order.selected && old.as_ref().and_then(|o| o.focused)
                    .is_some_and(|(old_id, y)| old_id == id && (y - (placed.top() - top)).abs() > 0.5);
                let continuing = order.restoring_offset && id == order.selected;
                let reflowed = continuing && old.as_ref().and_then(|o| o.geometry)
                    .is_some_and(|(old_tile, old_body)| {
                        (old_tile.height() - placed.height()).abs() > 0.5
                            || (old_body.top() - body.top()).abs() > 0.5
                            || (old_body.bottom() - body.bottom()).abs() > 0.5
                    });
                let scroll = bp.scroller("page");
                let requested = if reordered || reflowed || returning || restored || empty_return.is_some() || old_removed {
                    mixed_bookmark_scroll(order.visible_offset?, placed.top(), placed.height(),
                        body.top(), body.height(), scroll.pos)
                } else { None };
                mixed_scroll_restore_step(requested, continuing, scroll.pos, scroll.target)
            }).is_some_and(|step| {
                if let MixedScrollStep::Retarget(target) = step {
                    bp.scroller("page").target = target;
                }
                bp.focus.take_press();
                bp.focus.suppress_drawer_pointer();
                ui.ctx().request_repaint();
                true
            });
        let (recovering,manual_owner)=if relative_restore {
            (focused.map(|(id, _)| id), None)
        } else if interactive {
            recover_repacked_game_focus(bp,ui,old.as_ref(),focused,tile,top,body,manual,jump.is_some(),returning||restored||empty_return.is_some()||old_removed)
        }else{(None,None)};
        if !model.search_open&&bp.focus.current.is_none(){bp.preferred=Some(plan.rows[0].focus);}
        let mut activation=LibraryCardActivation::begin(bp,ui,input,model,"typed-collection-mixed",paging);
        activation.active &= !ui.ctx().will_discard();
        let secondary = Secondary::read(ui);
        let (touch_event, touch_start) = ui.input(|input| {
            let events = &input.raw.events;
            (events.iter().any(|event| matches!(event, egui::Event::Touch { .. })),
                events.iter().find_map(|event| match event {
                    egui::Event::Touch { phase: egui::TouchPhase::Start, pos, .. } => Some(*pos),
                    _ => None,
                }))
        });
        let touch_active = touch_event || before_contact.is_some_and(|c| c.touch.is_some());
        let menu_allowed = interactive && activation.active && activation.resting && !manual
            && (!activation.pointer_busy || touch_active) && !secondary.invalid && !restored && !returning
            && empty_return.is_none() && !old_removed && recovering.is_none();
        let stamp = (ui.ctx().cumulative_frame_nr(), ui.ctx().cumulative_pass_nr());
        let menu_scope = activation.paint.current.epoch.map(|(_, scope)| scope);
        let before_contact = before_contact.filter(|c| menu_allowed && secondary.press.is_none()
            && c.touch.is_some() == touch_active
            && Some(c.scope) == menu_scope
            && (c.frame == stamp.0 || c.frame.checked_add(1) == Some(stamp.0)));
        let mut next_contact = None;
        let mut clicked_menu = None;
        let mut action=None;let mut visible=Vec::new();
        let ranges = packed.registration(top, body, focused.map(|(_, i)| i), jump);
        let near = ranges[0].clone();
        for i in sparse_library_indices(ranges) {
            let r=&plan.rows[i];let hit_rect=tile(i);
            let hit=bp.focus.item(ui,r.focus,hit_rect,body,Place::Page);
            let name=match r.source{Source::Steam(i)=>&model.games[i].title,Source::Shortcut(i)=>&model.shortcuts[i].name};
            if let Some(resp)=&hit.response {resp.widget_info(||egui::WidgetInfo::labeled(egui::Role::Button,ui.is_enabled(),name));}
            let qa=hit_rect.intersect(body);
            if qa.is_positive(){crate::bigpicture::qa_state::record_focus_label(r.focus,qa,name);}
            if recovering==Some(r.focus)&&manual&&hit.focused{bp.focus.moved=false;}
            let identity = r.focus.with((&r.key,r.return_route));
            let allowed=activation.allow(bp,ui,identity,hit_rect,body,&hit);
            let touch_secondary = touch_active && hit.response.as_ref().is_some_and(|r| r.secondary_clicked());
            if allowed&&!secondary.busy()&&!touch_secondary&&!restored&&!returning&&empty_return.is_none()&&!old_removed&&recovering!=Some(r.focus)&&action.is_none()&&r.key.valid(collection.owner()){
                action=Some(LibraryAction::OpenCollectionMember{collection:collection.clone(),member:r.key.clone()});
                if let Some(raw)=r.return_route {
                    ui.data_mut(|d|d.insert_temp(return_key,ReturnRoute{scope,collection:collection.clone(),typed:r.focus,member:r.key.clone(),raw}));
                }
            }
            // Only the secondary contact's actual row needs this lookup.
            // Keyboard/controller evidence is made once, from final focus below.
            let menu_card = if menu_allowed && (secondary.busy() || touch_active)
                && (secondary.press.is_some_and(|p| hit_rect.contains(p))
                    || touch_start.is_some_and(|p| hit_rect.contains(p))
                    || before_contact.is_some_and(|contact| contact.card.focus == r.focus))
                && r.key.valid(collection.owner())
            {
                model.typed_members.menu_target(r.focus, model).and_then(|target|
                    MenuCard::presented(r.focus, target, hit_rect, body, activation.paint.previous.complete.get(&identity).copied()))
            } else { None };
            if let (Some(card), Some(scope), Some(response)) = (menu_card, menu_scope, hit.response.as_ref()) {
                if touch_active && response.enabled() {
                    let prior = before_contact.and_then(|contact| contact.touch.map(|down| (contact.card, down)));
                    let (down, released) = ui.input(|input|
                        menu_touch_edges(card, prior, &input.raw.events));
                    if response.secondary_clicked() && (released || down.is_some()) {
                        clicked_menu = Some(card);
                    } else if let Some(down) = down {
                        next_contact = Some(MenuContact { frame: stamp.0, scope, card, touch: Some(down) });
                    }
                } else {
                    let fresh = response.enabled() && secondary.press.is_some_and(|pos| card.hit.contains(pos));
                    let continuous = before_contact.is_some_and(|contact| contact.card == card);
                    if (fresh || continuous) && response.enabled() {
                        if secondary.release.is_some_and(|pos| card.hit.contains(pos)) && response.secondary_clicked() {
                            clicked_menu = Some(card);
                        } else if secondary.down {
                            next_contact = Some(MenuContact { frame: stamp.0, scope, card, touch: None });
                        }
                    }
                }
            }
            if qa.is_positive(){visible.push((i,rect(i),hit));}
        }
        if action.is_none()&&let Some(i)=jump&&bp.focus.exists(plan.rows[i].focus){
            bp.focus.current=Some(plan.rows[i].focus);bp.focus.by_pointer=false;bp.focus.moved=true;
        }
        if action.is_none() && jump.is_none() && !bp.focus.moved
            && let Some(card)=clicked_menu {
            bp.focus.current=Some(card.focus);
            bp.focus.by_pointer=true;
        } else {
            clicked_menu=None;
        }
        if let Some(contact)=next_contact {
            ui.data_mut(|d|d.insert_temp(contact_key, contact));
        }
        let focus=bp.focus.current;
        let focus_index = focus.and_then(|id| plan.index(id));
        // A held/released pointer or scroll tail at the first nonempty paint
        // defers recovery, not the bookmark itself. A real new choice wins;
        // do not keep the old identity after a new card is focused or opened.
        let keep_waiting = empty_return.is_none() && action.is_none() && jump.is_none()
            && refill_candidate.is_some_and(|id| old.as_ref().and_then(|old|
                old.after_empty(focus, bp.focus.by_pointer)) == Some(id));
        if interactive && !keep_waiting {
            let index=focus_index;
            let bookmark=focus.zip(index).map(|(selected,index)| {
                let placed = tile(index);
                let visible_offset = if relative_restore {
                    previous_order.as_ref().and_then(|prior| prior.visible_offset)
                } else {
                    body.contains_rect(placed).then_some(placed.top() - body.top())
                };
                FocusOrder { scope, collection: collection.clone(), selected, index,
                    ids: plan.order.clone(), visible_offset, restoring_offset: relative_restore }
            });
            ui.data_mut(|d| {
                if let Some(bookmark)=bookmark {d.insert_temp(order_key,bookmark);}
                else {d.remove::<FocusOrder>(order_key);}
                d.insert_temp(observation_key,LibraryGridFocusObservation{
                scope:Some(scope),tab:model.active_tab,collection:Some(collection.clone()),
                focused:focus.zip(index.map(|i|tile(i).top()-top)),geometry:index.map(|i|(tile(i),body)),
                // Mixed rows restore their own FocusOrder, not the ordinary grid's reflow witness.
                reflow:None,
                anchor:index.and_then(|i|crate::bigpicture::screens::library_search::GridAnchor::at(i,plan.rows.len(),|n|plan.rows[n].focus)),
                // The exact bookmark owns its unfinished interpolation. Mark
                // only the generic reveal here, so a later manual takeover
                // cannot inherit that generic reveal from the old animation.
                revealing:recovering.filter(|id|!relative_restore&&Some(*id)==focus),
                manual_owner:manual_owner.filter(|id|Some(*id)==focus),
                opened_detail:action.is_some(),empty:false,parked_tab:None,
                });
            });
        }
        if let Some(i) = focus_index && !tile(i).intersect(body).is_positive() {
            bp.focus.hide_ring();
        }
        paint_focus_last(&mut visible, |(i, ..)| Some(*i) == focus_index);
        let menu_card = if menu_allowed && action.is_none() && !bp.focus.moved {
            if secondary.busy() || touch_active {
                clicked_menu
            } else {
                focus_index.and_then(|i| {
                    let r = &plan.rows[i];
                    if !r.key.valid(collection.owner()) { return None; }
                    let target = model.typed_members.menu_target(r.focus, model)?;
                    let identity = r.focus.with((&r.key, r.return_route));
                    MenuCard::presented(r.focus, target, tile(i), body,
                        activation.paint.previous.complete.get(&identity).copied())
                })
            }
        } else { None };
        activation.finish(ui);
        let warm_owner = library_warm_art_scope(Some(scope), input.game_art)
            .filter(|_| interactive && action.is_none() && !model.search_open && !ui.ctx().will_discard());
        let mut painted = std::collections::HashSet::new();
        let today=input.wall_unix.and_then(local_recent_context).map(|(day,_)|day);
        let current_sort = model.current_sort();
        let reduced_motion = paint::is_reduced_motion_ctx(ui.ctx());
        for(i,cover,mut hit)in visible{
            let r=&plan.rows[i];hit.focused=focus==Some(r.focus);
            if reduced_motion {hit.glow=if hit.focused{1.0}else{0.0};}
            let paint=ui.painter().with_clip_rect(body);
            let style=SpCapsuleStyle{glow_alpha:if hit.focused{0.35}else{0.0},sheen_e:0.0,ring_sample:None};
            let(name,shown)=match r.source{
                Source::Steam(i)=>{
                    let item=&model.games[i];
                    // A clipped cover can leave a real caption or hit target.
                    // Keep those, but do not touch the resident artwork route
                    // unless the cover or its conservative fringe can paint.
                    let shown = if library_cover_paint_intersects(cover, body, hit.glow, hit.focused,
                        reduced_motion, s, 0.0)
                    {
                        if warm_owner.is_some() { painted.insert(item.app_id); }
                        let shown=paint_shelf_or_capsule(None,None,input.game_art,ui,cover,cover,item,&hit,
                            LibraryPosterPaint{spread:0.0,quiet_portrait_edge:false},style,s,false,None);
                        let unit=input.view.width()/gallery_paint::RECENT_REFERENCE_WIDTH;
                        paint_mixed_member_decorations(&paint,shown,unit,hit.focused,r.source,
                            &model.games,input.family_state);
                        shown
                    } else {
                        primitives::sp_capsule_card_rect(cover, hit.glow, reduced_motion)
                    };
                    (&item.title,shown)
                },
                Source::Shortcut(i)=>{
                    let item=&model.shortcuts[i];
                    let resolved=resolve_shortcut_cover_url(item.cover_path.as_deref());
                    let urls:Vec<&str>=resolved.as_deref().into_iter().collect();
                    let shown=primitives::sp_capsule_card(ui,cover,&urls,&hit,style,s);
                    paint_mixed_member_decorations(&paint,shown,
                        input.view.width()/gallery_paint::RECENT_REFERENCE_WIDTH,hit.focused,r.source,
                        &model.games,input.family_state);
                    (&item.name,shown)
                }
            };
            let label_y=cover.bottom()+6.0*s;
            paint::line(&paint,pos2(cover.left(),label_y),Align2::LEFT_TOP,name,w::font_semibold(SpTypography::ACTIVITY_META*s),SpPalette::HIGH_EMPHASIS,cover.width());
            if current_sort==LibrarySortMode::Recent {
                let label=match r.rank{Rank::Recent(unix)=>format_recent_card_date(unix,today),_=>t!("Unknown").into()};
                paint::line(&paint,pos2(cover.left(),label_y+21.0*s),Align2::LEFT_TOP,label.as_ref(),w::font(SpTypography::ACTIVITY_META*s),SpPalette::LABEL_SUBTEXT,cover.width());
            }
            if hit.focused {
                bp.focus.ring_around_clipped(shown,SpMetrics::RADIUS_SM*s,body);
                if let Some(card) = menu_card.filter(|card| card.focus == r.focus && cover_was_painted(shown, body)) {
                    ui.data_mut(|d| d.insert_temp(menu_key, MenuPaint { stamp, card, secondary: clicked_menu == Some(card) }));
                }
            }
        }
        if let Some(owner) = warm_owner {
            let shift = { let scroll = bp.scroller("page"); scroll.pos - scroll.target };
            let incoming = if shift.is_finite() && shift.abs() >= 0.5 {
                packed.destination(top + shift, body, size.y + caption)
            } else { 0..0 };
            let pending = prioritized_cover_rows(focus_index, incoming, near, shift > 0.0);
            prewarm_library_covers(ui, bp.in_game(), Some(owner), input.game_art,
                pending.into_iter().filter_map(|i| {
                    let Source::Steam(index) = plan.rows.get(i)?.source else { return None; };
                    model.games.get(index).map(|item| (item, rect(i)))
                }), body, &painted, input.now);
        } else {
            let key = library_cover_warm_key(ui, bp.in_game());
            ui.data_mut(|d| d.remove::<LibraryCoverWarm>(key));
        }
        (bottom,action)
    }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) use native::MixedMembers;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) use native::{draw, painted_options_card};

#[cfg(test)]
mod tests{
    use super::*;

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn m50f_mixed_empty_collection_never_inherits_rail_park() {
        use super::super::{BigPicture, CollectionKey, LibraryGridFocusObservation,
            LibraryGridFocusScope, LibraryTab, Theme, collection_back_id, draw_inner};
        use super::super::tests::{base_draw_input, sample_model};
        use client::collections::local::Member;
        use egui::{Pos2, Rect, vec2};

        let group = CollectionKey::LocalGroup { owner: 7, id: 42 };
        let mut full = sample_model(LibraryTab::Collections);
        full.drilled_collection = Some((group.clone(), "synthetic".into()));
        full.shortcuts.clear();
        full.games.truncate(1);
        let member = Member::Steam(full.games[0].app_id);
        let card = Id::unique(("m50f-mixed", &member, &group));
        full.typed_members.insert(card, member.clone());
        full.typed_members.set_plan(vec![Candidate {
            key: member, source: Source::Steam(0), focus: card,
            return_route: None, sort_name: "synthetic".into(), rank: Rank::Title,
        }]);
        let mut empty = full.clone();
        empty.games.clear();
        empty.typed_members = Default::default();
        let mut state = client::state::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 4 });
        let scope = LibraryGridFocusScope { parent: full.filter_scope.unwrap(), login: 4 };
        let back = collection_back_id(&group, Some(scope));
        let tab = LibraryTab::Collections.id();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let theme = Theme::default();
        for case in ["same-back", "tab-owner", "other-group", "other-tab", "offline"] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            bp.focus.current = Some(card);
            let key = Id::unique(("bp-steam-library-repacked-focus", bp.in_game()));
            // Keep the alternate model alive through the final reused frame.
            let mut away;
            let frame = |bp: &mut BigPicture, model, press, state: &client::state::State| {
                let mut observed = (None, None);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(view), focused: true, ..Default::default()
                }, |ui| {
                    let mut page = ui.new_child(egui::UiBuilder::new().max_rect(view));
                    page.set_clip_rect(view);
                    bp.preferred = None;
                    bp.focus.begin(&page, None, press);
                    let mut input = base_draw_input(view, &theme);
                    input.family_state = Some(state);
                    let (_, action) = draw_inner(bp, &mut page, input, model);
                    observed = (action, bp.focus.current);
                    let first: Vec<_> = bp.preferred.into_iter().collect();
                    bp.focus.end(&first, tab);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                observed
            };

            assert_eq!(frame(&mut bp, &full, false, &state), (None, Some(card)), "{case}");
            let populated = ctx.data(|d| d.get_temp::<LibraryGridFocusObservation>(key)).unwrap();
            assert!(!populated.empty && populated.parked_tab.is_none(), "{case}");
            if case == "offline" {
                state.apply(&client::Event::Link(client::Link::Offline));
                let mut offline = empty.clone();
                offline.offline_library_empty = true;
                assert_eq!(frame(&mut bp, &offline, true, &state), (None, Some(back)));
                assert!(ctx.data(|d| d.get_temp::<LibraryGridFocusObservation>(key)).is_none());
                state.apply(&client::Event::Link(client::Link::Online));
                assert_eq!(frame(&mut bp, &full, true, &state), (None, Some(back)),
                    "the first refilled paint must not replay the old member or empty Back press");
                continue;
            }
            assert_eq!(frame(&mut bp, &empty, false, &state), (None, Some(back)), "{case}");
            let retained = ctx.data(|d| d.get_temp::<LibraryGridFocusObservation>(key)).unwrap();
            assert!(retained.empty && retained.parked_tab.is_none(), "{case}: Back is not a rail lease");
            assert_eq!(retained.after_empty(Some(back), false), Some(card));
            assert_eq!(retained.after_empty(Some(tab), false), None);

            if case != "same-back" {
                bp.focus.current = Some(tab);
                bp.focus.by_pointer = false;
                away = empty.clone();
                if case == "other-group" {
                    away.drilled_collection = Some((CollectionKey::LocalGroup { owner: 7, id: 43 }, "synthetic".into()));
                } else if case == "other-tab" {
                    away.drilled_collection = None;
                    away.active_tab = LibraryTab::AllGames;
                    away.filter_scope.as_mut().unwrap().visit += 1;
                    bp.focus.current = Some(away.active_tab.id());
                }
                assert_eq!(frame(&mut bp, &away, false, &state).0, None, "{case}");
                if case != "tab-owner" {
                    assert!(ctx.data(|d| d.get_temp::<LibraryGridFocusObservation>(key)).is_none(), "{case}: retired projection");
                    bp.focus.current = Some(tab);
                }
            } else {
                assert_eq!(frame(&mut bp, &empty, false, &state), (None, Some(back)));
            }
            let (action, focus) = frame(&mut bp, &full, false, &state);
            assert_eq!(action, None, "{case}: refill cannot open a member");
            assert_eq!(focus == Some(card), case == "same-back", "{case}");
        }
    }

    #[test]
    fn m47f_removed_mixed_selection_recovers_typed_neighbor_on_late_release() {
        use client::collections::member_identity::{Member, ShortcutSource};
        let card = |key: Member, source, rank| Candidate {
            focus: Id::unique(("m47f-mixed", &key)), key, source, return_route: None,
            sort_name: "Same title".into(), rank: Rank::SteamOrder(rank),
        };
        let shortcut = |n: u8| Member::Shortcut {
            owner: 7, app_id: 42, source: ShortcutSource::UserImport,
            entity: n.to_string().repeat(64),
        };
        let steam = card(Member::Steam(42), Source::Steam(0), 0);
        let removed = card(shortcut(1_u8), Source::Shortcut(0), 1);
        let survivor = card(shortcut(2_u8), Source::Shortcut(1), 2);
        let inserted = card(shortcut(3_u8), Source::Shortcut(2), 1);
        let before = Plan::build(vec![steam.clone(), removed.clone(), survivor.clone()]);
        assert_eq!(before.rows.len(), 3, "same label and AppId are distinct typed members");
        let after = Plan::build(vec![steam.clone(), inserted.clone(), survivor.clone()]);
        let back = Id::unique("m47f-real-collection-back");
        let recover = |id| after.retained_focus(&before.order, before.index(id)?, id);
        // A known selection disappeared while its release can still be in
        // input. The old ordinal is now an unrelated card with the same name.
        assert_eq!(after.rows[1].focus, inserted.focus);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(450.0, 320.0));
        let mut recovered = None;
        for pressed in [true, false] {
            let events = vec![egui::Event::PointerButton {
                pos: egui::pos2(20.0, 200.0), button: egui::PointerButton::Primary, pressed,
                modifiers: egui::Modifiers::NONE,
            }];
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events,
                ..Default::default() }, |ui| {
                if !pressed && ui.input(|input| input.pointer.any_released()) {
                    recovered = mixed_removed_focus(true, false,
                        Some(removed.focus), Some(removed.focus), back, recover);
                }
            });
            textures.finish(&mut output);
        }
        assert_eq!(recovered, Some(survivor.focus));
        assert_eq!(mixed_removed_focus(true, false, Some(removed.focus), Some(steam.focus), back, recover), None);
        assert_eq!(mixed_removed_focus(false, false, Some(removed.focus), Some(removed.focus), back, recover), None);
        assert_eq!(mixed_removed_focus(true, true, Some(removed.focus), Some(removed.focus), back, recover), None);
        assert_eq!(mixed_removed_focus(true, false, Some(removed.focus), Some(removed.focus), back, |_| None), Some(back));
    }

    fn row(source:Source,id:u32,title:&str,rank:Rank)->Candidate<(u8,u32)>{
        let key=(u8::from(matches!(source,Source::Shortcut(_))),id);
        Candidate{key,source,focus:Id::unique(key),return_route:None,sort_name:title.into(),rank}
    }
    #[test]
    fn w52_mixed_warm_destination_matches_visible_rows_of_large_split_grid() {
        let clip = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 800.0));
        for cols in [3, 4, 6, 8] {
            let grid = Packed::new(12_288, 8_001, cols, 240.0, 42.0);
            let split = -grid.top(8_008);
            for top in [0.0, split, split-43_000.0, split+180.0, split+100.0, 1000.0, -1_000_000.0] {
                let got: Vec<_> = grid.destination(top, clip, 220.0).collect();
                let expected: Vec<_> = (0..12_288).filter(|&i| {
                    let y = top + grid.top(i);
                    y < clip.bottom() && y + 220.0 > clip.top()
                }).collect();
                assert_eq!(got, expected);
                assert!(got.len() <= 5 * cols);
            }
        }
    }

    #[test]
    fn w52_mixed_focus_recovery_only_checks_old_neighbors_in_large_library() {
        let previous: Vec<_> = (0..12_288).collect();
        let mut looked = Vec::new();
        let neighbor = retained_mixed_neighbor(&previous, 6000, 6000, |id| {
            looked.push(id);
            id == 6002 || id == 5998
        });
        assert_eq!(neighbor, Some(6002));
        assert_eq!(looked, [6000, 6001, 5999, 6002]);
        assert_eq!(retained_mixed_neighbor(&previous, 6000, 6000, |id| id == 6000), Some(6000));
        assert_eq!(retained_mixed_neighbor(&previous, 6001, 6000, |_| panic!("stale ordinal")), None);
        assert_eq!(retained_mixed_neighbor(&previous, 6000, 6000, |id| id == 15_000), None);
    }

    #[test]
    fn w52_mixed_menu_requires_current_typed_focus_and_complete_stable_paint() {
        use egui::{Rect, pos2};
        let steam = Id::new(("Steam",42));
        let emulator = Id::new(("Emulator",42));
        let hit = Rect::from_min_max(pos2(60.0,200.0),pos2(160.0,350.0));
        let body = Rect::from_min_max(pos2(30.0,40.0),pos2(320.0,380.0));
        let card = MenuCard::presented(steam,MenuTarget::Steam(42),hit,body,Some(hit)).unwrap();
        assert!(MenuCard::presented(steam,MenuTarget::Steam(42),hit,body,None).is_none());
        assert!(MenuCard::presented(steam,MenuTarget::Steam(42),hit,body,Some(hit.translate(egui::vec2(0.0,-20.0)))).is_none());
        let clipped = Rect::from_min_max(body.min,pos2(body.right(),330.0));
        assert!(hit.intersect(clipped).is_positive());
        assert!(MenuCard::presented(steam,MenuTarget::Steam(42),hit,clipped,Some(hit)).is_none());
        let mut proof=MenuPaint { stamp:(12, 19), card, secondary:false };
        assert_eq!(proof.admit((12,19),Some(steam),Some(MenuTarget::Steam(42)),true),Some(MenuTarget::Steam(42)));
        assert_eq!(proof.admit((12,19),Some(steam),Some(MenuTarget::Steam(42)),false),None);
        assert_eq!(proof.admit((12,20),Some(steam),Some(MenuTarget::Steam(42)),true),None);
        assert_eq!(proof.admit((12,19),Some(emulator),Some(MenuTarget::Steam(42)),true),None);
        assert_eq!(proof.admit((12,19),Some(steam),Some(MenuTarget::Steam(14)),true),None);
        proof.secondary=true;
        assert_eq!(proof.admit((12,19),Some(steam),Some(MenuTarget::Steam(42)),false),Some(MenuTarget::Steam(42)));
        assert_eq!(proof.admit((13,20),Some(steam),Some(MenuTarget::Steam(42)),false),None);
    }

    #[test]
    fn m33i_mixed_steam_download_ring_is_live_and_never_follows_shortcut_identity() {
        use super::super::{LibraryCapsuleItem, CapsuleDeckBadge, gallery_paint, live_card_badges};
        use egui::{Color32, Pos2, Rect, pos2, vec2};
        use model::{DownloadPhase, DownloadStatus};
        let game = LibraryCapsuleItem {
            app_id: 42, focus_id: Id::new(("steam", 42)), title: "Same title".into(),
            installed: false, update_pending: false, running: false, soundtrack: false,
            last_played_unix: None, acquired_unix: None, size_fact: Default::default(),
            never_played: false, deck_badge: CapsuleDeckBadge::None, full_controller: false,
        };
        let games = [game];
        let plan = Plan::build(vec![
            row(Source::Steam(0), 42, "Same title", Rank::Title),
            row(Source::Shortcut(0), 42, "Same title", Rank::Title),
        ]);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let cover_color = Color32::from_rgb(21, 43, 67);
        let cover_texture = ctx.load_texture("synthetic mixed cover",
            egui::ColorImage::new([2, 2], vec![cover_color; 4]), egui::TextureOptions::NEAREST);
        let texture_id = cover_texture.id();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 480.0));
        let normal = Rect::from_min_size(pos2(640.0, 40.0), vec2(181.0, 272.0));
        let members: Vec<_> = plan.rows.iter().enumerate().map(|(i, member)|
            (member.source, Rect::from_min_size(pos2(40.0 + i as f32 * 260.0, 40.0), vec2(181.0, 272.0))))
            .collect();

        // Use actual State and the ordinary grid's actual decoration API as a
        // control, not a second implementation of the badge projection.
        for (phase, paused, queued, logged_in, expected_ring, expected_accent) in [
            (Some(DownloadPhase::Downloading), false, false, true, true, Some(Color32::from_rgb(23, 143, 230))),
            (Some(DownloadPhase::Downloading), true, false, true, true, Some(Color32::from_rgb(174, 182, 194))),
            (None, false, true, true, true, None),
            (Some(DownloadPhase::Done), false, false, true, false, None),
            (Some(DownloadPhase::Failed), false, false, true, false, None),
            (Some(DownloadPhase::Downloading), false, false, false, false, None),
        ] {
            let mut state = Box::new(client::state::State::default());
            if logged_in {
                state.apply(&client::Event::LoggedIn { steam_id: 7, account: "synthetic".into() });
                state.apply(&client::Event::Link(client::Link::Online));
            }
            if let Some(phase) = phase {
                state.downloads.insert(42, DownloadStatus {
                    app_id: 42, phase, paused, downloaded: 1, download_total: 4,
                    ..Default::default()
                });
            }
            if queued { state.download_queue.push(42); }
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter();
                let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
                for &(source, card) in &members {
                    p.image(texture_id, card, uv, Color32::WHITE);
                    // Production mixed row decoration, including the typed Shortcut no-op.
                    paint_mixed_member_decorations(p, card, 1.0, false, source, &games, Some(&state));
                }
                p.image(texture_id, normal, uv, Color32::WHITE);
                let badges = live_card_badges(Some(&state), &games[0]);
                gallery_paint::paint_library_card_decorations_with_download(p, normal, 1.0,
                    gallery_paint::RecentCardDecor { focused: false, rim: None, badges: badges.standard,
                        date: None, reserve_date_strip: false }, None, badges.demo, badges.download, false);
            });
            textures.with_frame(&mut out, |frame, output| {
                let image = frame.image(texture_id).expect("real cover texture uploaded");
                assert_eq!(image.pixels, vec![cover_color; 4]);
                let meshes = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                let check = |card: Rect, ring: bool, accent: Option<Color32>| {
                    let center = card.right_top() + vec2(-16.5, 16.0);
                    let ring_count = output.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Circle(c)
                        if c.center.distance(center) < 0.1 && (c.radius - 12.0).abs() < 0.1)).count();
                    assert_eq!(ring_count, usize::from(ring), "{phase:?} {paused} {queued} {logged_in}");
                    let arcs: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
                        egui::Shape::Path(path) if path.points.iter().all(|p| p.distance(center) <= 9.0)
                            && path.points.len() >= 5 => Some(path),
                        _ => None,
                    }).collect();
                    if let Some(accent) = accent {
                        let arc = arcs.iter().find(|path| path.stroke.color == egui::epaint::ColorMode::Solid(accent))
                            .expect("quarter download arc in expected active/paused ink");
                        assert!(arc.points[0].distance(center + vec2(0.0, -8.5)) < 0.1);
                        assert!(arc.points.last().unwrap().distance(center + vec2(8.5, 0.0)) < 0.1);
                    } else {
                        assert!(arcs.is_empty(), "no progress arc for queued or inactive card");
                    }
                    assert!(meshes.iter().any(|p| match &p.primitive {
                        egui::epaint::Primitive::Mesh(mesh) if mesh.texture_id == texture_id =>
                            mesh.vertices.iter().any(|v| v.pos.distance(card.min) < 0.1),
                        _ => false,
                    }), "the card's actual texture reaches tessellation");
                };
                for &(source, card) in &members {
                    let steam = matches!(source, Source::Steam(_));
                    check(card, steam && expected_ring, if steam { expected_accent } else { None });
                }
                check(normal, expected_ring, expected_accent);
            });
        }
        drop(cover_texture);
        let mut end = ctx.run_ui(egui::RawInput::default(), |_| {});
        textures.finish(&mut end);
        assert!(textures.image(texture_id).is_none(), "cover texture retires after the final frame");
    }

    #[test]
    fn m29p_mixed_shortcut_actions_and_membership_never_alias_steam() {
        let rect=egui::Rect::from_min_size(egui::pos2(12.0,12.0),egui::vec2(120.0,180.0));
        let body=rect.expand(10.0);
        let same_numeric=Id::new(42_u32);
        let shortcut=MenuTarget::Shortcut(same_numeric);
        let focus=Id::new(("typed-shortcut",42));
        let card=MenuCard::presented(focus,shortcut,rect,body,Some(rect)).unwrap();
        let proof=MenuPaint{stamp:(12,19),card,secondary:false};
        assert_eq!(proof.admit((12,19),Some(focus),Some(shortcut),true),Some(shortcut));
        assert_eq!(proof.admit((12,19),Some(focus),Some(MenuTarget::Steam(42)),true),None);
        assert_eq!(proof.admit((12,20),Some(focus),Some(shortcut),true),None);
        assert_eq!(proof.admit((12,19),Some(Id::new(("other-source",42))),Some(shortcut),true),None);
        assert!(MenuCard::presented(focus,shortcut,rect.translate(egui::vec2(0.0,1.0)),body,Some(rect)).is_none());
    }

    #[test]
    fn m24s_mixed_long_touch_does_not_transfer_after_reorder_or_scroll() {
        use egui::{Event, TouchDeviceId, TouchId, TouchPhase, pos2, vec2, Rect};
        let hit = Rect::from_min_size(pos2(20.0, 20.0), vec2(90.0, 140.0));
        let body = hit.expand(15.0);
        let card = MenuCard::presented(Id::new("steam-10"), MenuTarget::Steam(10), hit, body, Some(hit)).unwrap();
        let touch = |phase, pos| Event::Touch { device_id: TouchDeviceId(1), id: TouchId(1),
            phase, pos, force: None };
        let start = touch(TouchPhase::Start, hit.center());
        let end = touch(TouchPhase::End, hit.center());
        assert!(!menu_touch_edges(card, None, &[end.clone()]).1);
        let mouse = Event::PointerButton { pos: hit.center(), button: egui::PointerButton::Primary,
            pressed: true, modifiers: egui::Modifiers::NONE };
        assert!(menu_touch_edges(card, None, &[mouse]).0.is_none());
        let (down, released) = menu_touch_edges(card, None, &[start.clone()]);
        assert!(!released);
        let down = down.unwrap();
        assert!(menu_touch_edges(card, Some((card, down)), &[]).0.is_some());
        assert!(menu_touch_edges(card, Some((card, down)), &[end.clone()]).1);
        let other = MenuCard::presented(Id::new("steam-11"), MenuTarget::Steam(11), hit, body, Some(hit)).unwrap();
        assert!(!menu_touch_edges(other, Some((card, down)), &[end.clone()]).1);
        let moved = hit.translate(vec2(0.0, 2.0));
        let reordered = MenuCard::presented(card.focus, card.target, moved, body, Some(moved)).unwrap();
        assert!(!menu_touch_edges(reordered, Some((card, down)), &[end.clone()]).1);
        let (now, released) = menu_touch_edges(card, Some((card, down)),
            &[touch(TouchPhase::Move, hit.center() + vec2(0.0, 20.0))]);
        assert!(now.is_none() && !released);
        assert!(!menu_touch_edges(card, now.map(|down| (card, down)), &[end]).1);
    }

    #[test]
    fn w52_mixed_refresh_reorders_four_same_title_same_numeric_id_sources() {
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
        enum Kind { Steam, Shortcut, Emulator, Lepton }
        let kinds = [Kind::Steam,Kind::Shortcut,Kind::Emulator,Kind::Lepton];
        let rows = |refresh:bool| kinds.into_iter().enumerate().map(|(i, kind)| {
            let key=(kind,42u32);
            let slot=if refresh{8-i}else{i};
            Candidate { key, focus:Id::new(key), sort_name:"Same title".into(),
                source:if kind==Kind::Steam{Source::Steam(slot)}else{Source::Shortcut(slot)},
                return_route:(kind!=Kind::Steam).then(||Id::new(("raw",key))),
                rank:if refresh{Rank::Recent(i as u64)}else{Rank::Title} }
        }).collect::<Vec<_>>();
        let before=Plan::build(rows(false));
        let after=Plan::build(rows(true));
        assert_eq!(after.rows.iter().map(|row|row.key.0).collect::<Vec<_>>(),
            [Kind::Lepton,Kind::Emulator,Kind::Shortcut,Kind::Steam]);
        for (i, old) in before.rows.iter().enumerate() {
            let new=after.by_focus(old.focus).unwrap();
            assert_eq!((new.key,new.return_route),(old.key,old.return_route));
            assert_ne!(new.source,old.source);
            assert_eq!(after.index(new.focus),Some(3-i));
        }
        let packed=Packed::new(7,3,3,240.0,42.0);
        assert_eq!(packed.jump(Some(2),true,4),Some(6));
        assert_eq!(packed.jump(Some(6),true,1),None);
        assert_eq!(packed.jump(Some(6),false,1),Some(3));
        assert_eq!(packed.jump(Some(0),false,1),None);
    }

    #[test]
    fn w52_mixed_plan_common_sort_and_unranked_are_typed(){
        let p=Plan::build(vec![row(Source::Steam(0),1,"Z",Rank::Title),row(Source::Shortcut(0),1,"A",Rank::Title),row(Source::Steam(1),2,"B",Rank::Title)]);
        assert_eq!(p.rows.iter().map(|r|r.key).collect::<Vec<_>>(),[(1,1),(0,2),(0,1)]);
        assert_eq!(p.ranked,3);assert_ne!(p.rows[0].focus,p.rows[2].focus);
        let p=Plan::build(vec![row(Source::Steam(0),1,"Z",Rank::Recent(30)),row(Source::Shortcut(0),1,"A",Rank::Recent(40)),
            row(Source::Steam(1),2,"B",Rank::Recent(20)),row(Source::Shortcut(1),2,"A",Rank::Unknown)]);
        assert_eq!(p.rows.iter().map(|r|r.key).collect::<Vec<_>>(),[(1,1),(0,1),(0,2),(1,2)]);assert_eq!(p.ranked,3);
        let duplicate=row(Source::Shortcut(0),1,"A",Rank::Title);
        assert_eq!(Plan::build(vec![duplicate.clone(),duplicate]).rows.len(),0);

        let before=Plan::build(vec![row(Source::Steam(0),1,"Same",Rank::Title),
            row(Source::Shortcut(0),1,"Same",Rank::Title)]);
        let old=before.rows.iter().find(|r|r.key==(1,1)).unwrap();
        let mut moved=row(Source::Shortcut(2),1,"Same",Rank::Recent(90));
        moved.return_route=Some(Id::new("route"));
        let after=Plan::build(vec![moved,row(Source::Steam(0),1,"Same",Rank::Unknown)]);
        assert_eq!(after.by_focus(old.focus).map(|r|r.key),Some((1,1)));
        assert_eq!(after.by_focus(old.focus).unwrap().source,Source::Shortcut(2));
        assert!(Plan::build(vec![row(Source::Steam(0),1,"Same",Rank::Unknown)]).by_focus(old.focus).is_none());
        let mut same_source=row(Source::Shortcut(2),2,"Different entity",Rank::Title);
        same_source.return_route=Some(Id::new("route"));
        assert!(Plan::build(vec![after.rows[0].clone(),same_source]).rows.is_empty());
    }
    #[test]
    fn w52_mixed_focus_repack_uses_retained_typed_identity_not_name_or_ordinal() {
        let long="同じタイトル — Очень длинное имя — très longue";
        let before=Plan::build(vec![
            row(Source::Steam(0),1,long,Rank::Recent(30)),
            row(Source::Shortcut(0),1,long,Rank::Recent(20)),
            row(Source::Steam(1),2,long,Rank::Recent(10)),
            row(Source::Steam(2),3,long,Rank::Unknown),
        ]);
        let wanted=before.rows[1].focus;
        let after=Plan::build(vec![
            row(Source::Steam(0),99,long,Rank::SteamOrder(0)),
            row(Source::Steam(1),2,long,Rank::SteamOrder(1)),
            row(Source::Shortcut(0),1,long,Rank::Unknown),
            row(Source::Steam(2),1,long,Rank::Unknown),
        ]);
        assert_eq!(after.retained_focus(&before.order,before.index(wanted).unwrap(),wanted),Some(wanted));
        let after=Plan::build(vec![
            row(Source::Steam(0),99,long,Rank::SteamOrder(0)),
            row(Source::Steam(1),2,long,Rank::SteamOrder(1)),
            row(Source::Steam(2),1,long,Rank::Unknown),
        ]);
        assert_eq!(after.retained_focus(&before.order,before.index(wanted).unwrap(),wanted),Some(before.rows[2].focus));
        let unrelated=Plan::build(vec![row(Source::Steam(0),99,long,Rank::Title)]);
        assert_eq!(unrelated.retained_focus(&before.order,before.index(wanted).unwrap(),wanted),None);
        assert_eq!(Plan::<(u8,u32)>::default().retained_focus(&before.order,before.index(wanted).unwrap(),wanted),None);
    }
    #[test]
    fn w52_mixed_reorder_empty_refill_keeps_typed_anchor_and_view_offset() {
        let plan = |filter, reverse| {
            let direction = |ordinal| if reverse { 4 - ordinal } else { ordinal };
            let ranks = [
                row(Source::Steam(0), 42, "Same", Rank::SteamOrder(direction(1))),
                row(Source::Shortcut(0), 42, "Same", Rank::SteamOrder(direction(2))),
                row(Source::Steam(1), 24, "Other", Rank::SteamOrder(direction(3))),
            ];
            Plan::build(ranks.into_iter().enumerate().filter_map(|(i, row)|
                (filter & (1 << i) != 0).then_some(row)).collect())
        };
        let before = plan(0b111, false);
        let typed = before.rows[1].focus;
        let at = before.index(typed).unwrap();
        let empty = plan(0, true);
        let reversed = plan(0b111, true);
        assert!(empty.retained_focus(&before.order, at, typed).is_none());
        assert_eq!(reversed.retained_focus(&before.order, at, typed), Some(typed));
        let shifted = plan(0b011, true);
        assert_eq!(shifted.index(typed), Some(0));
        assert_eq!(shifted.retained_focus(&before.order, at, typed), Some(typed));
        let removed = plan(0b101, true);
        assert_eq!(removed.retained_focus(&before.order, at, typed), Some(before.rows[2].focus));
        assert_ne!(removed.rows[1].focus, typed);
        assert_eq!(mixed_bookmark_scroll(64.0, 404.0, 160.0, 40.0, 320.0, 100.0), Some(400.0));
        assert_eq!(mixed_bookmark_scroll(64.0, 404.0, 240.0, 40.0, 260.0, 100.0), Some(444.0));
        assert_eq!(mixed_bookmark_scroll(64.0, 10.0, 160.0, 40.0, 320.0, 0.0), Some(0.0));
        assert_eq!(mixed_bookmark_scroll(f32::NAN, 404.0, 160.0, 40.0, 320.0, 100.0), None);
    }

    #[test]
    fn w53_mixed_return_keeps_exact_typed_offset_through_scroll_interpolation() {
        use crate::bigpicture::focus::Scroller;

        // All three visible names and numeric IDs match. The refreshed
        // projection drops the ordinary shortcut and reindexes the emulator.
        let steam = (0, 42_u32);
        let shortcut = (1, 42);
        let emulator = (2, 42);
        let card = |key, source, rank| Candidate {
            key, source, focus: Id::new(key), sort_name: "Same title".into(),
            return_route: (key != steam).then(|| Id::new(("raw", key))),
            rank: Rank::SteamOrder(rank),
        };
        let before = Plan::build(vec![
            card(steam, Source::Steam(0), 0),
            card(shortcut, Source::Shortcut(0), 1),
            card(emulator, Source::Shortcut(1), 2),
        ]);
        let after = Plan::build(vec![
            card(emulator, Source::Shortcut(0), 1),
            card(steam, Source::Steam(0), 0),
        ]);
        let wanted = Id::new(emulator);
        let opener = after.retained_focus(&before.order, before.index(wanted).unwrap(), wanted);
        assert_eq!(opener.and_then(|id| after.by_focus(id)).unwrap().key, emulator);
        let index = opener.and_then(|id| after.index(id)).unwrap();
        assert_eq!(index, 1);
        assert!(after.by_focus(Id::new(shortcut)).is_none());

        // Back preserved the old visible relative offset (8), not the old
        // ordinal or absolute canvas position. Walk unsettled paint offsets.
        let packed = Packed::new(after.rows.len(), after.ranked, 1, 420.0, 0.0);
        let top = packed.top(index);
        let (viewport, height) = (320.0, 160.0);
        let requested = mixed_bookmark_scroll(8.0, top + 40.0, height, 40.0, viewport, 0.0);
        assert_eq!(requested, Some(412.0));
        let mut scroll = Scroller::default();
        let Some(MixedScrollStep::Retarget(target)) =
            mixed_scroll_restore_step(requested, false, scroll.pos, scroll.target)
        else { panic!("first return must set exact relative destination"); };
        scroll.target = target;
        for intermediate in [120.0, 200.0] {
            scroll.pos = intermediate;
            assert!(top + height - scroll.pos > viewport, "card still clipped at this paint");
            // This is the old second-paint fallback; it mutates the same
            // production Scroller method and loses the user's saved offset.
            let mut generic = scroll;
            generic.reveal(top, top + height, viewport, viewport * 0.2);
            assert_eq!(generic.target, 356.0);
            // Exact retarget is not reissued as the animation advances.
            assert_eq!(mixed_scroll_restore_step(None, true, scroll.pos, scroll.target),
                Some(MixedScrollStep::Hold));
        }
        scroll.pos = scroll.target;
        assert_eq!(top - scroll.pos, 8.0);
        assert_eq!(mixed_scroll_restore_step(None, true, scroll.pos, scroll.target), None);

        // A shorter legal content end wins without a retry loop. A real new
        // manual owner also interrupts the old bookmark.
        scroll.pos = 120.0;
        scroll.clamp(670.0, viewport);
        assert_eq!(scroll.target, 350.0);
        assert_eq!(mixed_scroll_restore_step(None, true, scroll.pos, scroll.target),
            Some(MixedScrollStep::Hold));
        assert_eq!(mixed_scroll_restore_step(None, false, scroll.pos, scroll.target), None);
        scroll.pos = 350.0;
        assert_eq!(mixed_scroll_restore_step(None, true, scroll.pos, scroll.target), None);
    }

    #[test]
    fn m53z_coverless_mixed_filter_repack_retires_the_old_touch_and_menu_proof() {
        use client::collections::member_identity::{Member, ShortcutSource};
        use egui::{Event, Rect, TouchDeviceId, TouchId, TouchPhase, pos2, vec2};

        let steam = Member::Steam(42);
        let ordinary = Member::Shortcut { owner: 7, app_id: 42, source: ShortcutSource::UserImport,
            entity: "1".repeat(64) };
        let lepton = Member::Shortcut { owner: 7, app_id: 42, source: ShortcutSource::Plugin,
            entity: "2".repeat(64) };
        let row = |key: &Member, source, rank| Candidate {
            key: key.clone(), source, rank, focus: Id::unique(("m53z-mixed", key)),
            sort_name: "同名 Same title".into(),
            return_route: matches!(source, Source::Shortcut(_)).then(|| Id::unique(("m53z-detail", key))),
        };
        let steam = row(&steam, Source::Steam(0), Rank::Recent(9));
        let ordinary = row(&ordinary, Source::Shortcut(0), Rank::Recent(3));
        let lepton_before = row(&lepton, Source::Shortcut(1), Rank::Unknown);
        let lepton_after = row(&lepton, Source::Shortcut(0), Rank::Recent(1));

        let before = Plan::build(vec![lepton_before.clone(), steam.clone(), ordinary.clone()]);
        let after = Plan::build(vec![lepton_after.clone(), steam.clone()]);
        let body = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 390.0));
        let rect = |plan: &Plan<Member>, focus| {
            let i = plan.index(focus).unwrap();
            let packed = Packed::new(plan.rows.len(), plan.ranked, 2, 160.0, 30.0);
            assert!(packed.registration(12.0, body, Some(i), None).iter().any(|range| range.contains(&i)));
            Rect::from_min_size(pos2(8.0 + packed.col(i) as f32 * 120.0, 12.0 + packed.top(i)),
                vec2(100.0, 130.0))
        };
        let old_hit = rect(&before, ordinary.focus);
        let new_hit = rect(&after, lepton_after.focus);
        assert_eq!(old_hit, new_hit, "filter + rank updates reuse the exact touched pixels");
        assert_ne!(rect(&before, lepton_before.focus), new_hit);
        assert_eq!(lepton_before.focus, lepton_after.focus);
        assert_eq!(lepton_before.return_route, lepton_after.return_route);
        assert_ne!(ordinary.return_route, lepton_after.return_route);
        assert_eq!(super::super::resolve_shortcut_cover_url(None), None);
        assert_eq!(super::super::resolve_shortcut_cover_url(Some(" \t ")), None);

        let old_target = MenuTarget::Shortcut(ordinary.return_route.unwrap());
        let new_target = MenuTarget::Shortcut(lepton_after.return_route.unwrap());
        let old_card = MenuCard::presented(ordinary.focus, old_target, old_hit, body, Some(old_hit)).unwrap();
        let new_card = MenuCard::presented(lepton_after.focus, new_target, new_hit, body, Some(new_hit)).unwrap();
        let touch = |phase, id| Event::Touch { device_id: TouchDeviceId(1), id: TouchId(id),
            phase, pos: old_hit.center(), force: None };
        let mut down = None;
        let mut old_paint = None;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for (step, event) in [
            touch(TouchPhase::Start, 1), touch(TouchPhase::End, 1),
            touch(TouchPhase::Start, 2), touch(TouchPhase::End, 2),
        ].into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(body), events: vec![event],
                ..Default::default() }, |ui| {
                let stamp = (ui.ctx().cumulative_frame_nr(), ui.ctx().cumulative_pass_nr());
                ui.input(|i| match step {
                    0 => {
                        let edge = menu_touch_edges(old_card, None, &i.raw.events);
                        assert!(!edge.1);
                        down = Some((old_card, edge.0.expect("old tile owns touch start")));
                        old_paint = Some(MenuPaint { stamp, card: old_card, secondary: false });
                    }
                    1 => {
                        assert!(after.by_focus(ordinary.focus).is_none());
                        let recover = |id| after.retained_focus(&before.order, before.index(id)?, id);
                        let recovered = mixed_removed_focus(true, false, Some(ordinary.focus), Some(ordinary.focus),
                            Id::unique("m53z-collection-back"), recover);
                        let selected = recovered.and_then(|id| after.by_focus(id)).unwrap();
                        assert_eq!(selected.key, lepton);
                        assert_eq!(selected.source, Source::Shortcut(0));
                        assert!(!menu_touch_edges(new_card, down.take(), &i.raw.events).1,
                            "a pending contact cannot transfer to the new owner of identical pixels");
                        let old = old_paint.unwrap();
                        assert_eq!(old.admit(stamp, Some(ordinary.focus), Some(old_target), true), None);
                        assert_eq!(old.admit(old.stamp, recovered, Some(new_target), true), None);
                    }
                    2 => {
                        let edge = menu_touch_edges(new_card, None, &i.raw.events);
                        assert!(!edge.1);
                        down = Some((new_card, edge.0.expect("fresh contact belongs to the survivor")));
                    }
                    _ => {
                        assert!(menu_touch_edges(new_card, down.take(), &i.raw.events).1);
                        let painted = MenuPaint { stamp, card: new_card, secondary: true };
                        assert_eq!(painted.admit(stamp, Some(lepton_after.focus), Some(MenuTarget::Steam(42)), false), None);
                        assert_eq!(painted.admit(stamp, Some(lepton_after.focus), Some(old_target), false), None);
                        assert_eq!(painted.admit(stamp, Some(lepton_after.focus), Some(new_target), false), Some(new_target));
                    }
                });
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_mixed_plan_sparse_pack_exact_last_row_and_unranked_heading(){
        let p=Plan::build((0..12288).map(|i|row(if i%2==0{Source::Steam(i)}else{Source::Shortcut(i)},i as u32,"Same",
            if i<8001{Rank::Recent(i as u64+1)}else{Rank::Unknown})).collect());
        for cols in [3,4,6,8]{
            let g=Packed::new(p.rows.len(),p.ranked,cols,240.0,40.0);
            assert_eq!(g.col(p.ranked),0);assert_eq!(g.start(g.row_of(p.ranked)),p.ranked);
            assert_eq!(g.end(g.rows()-1),p.rows.len());
            let clip=egui::Rect::from_min_size(egui::pos2(0.0,0.0),egui::vec2(1000.0,800.0));
            let ranges=g.registration(-12000.0,clip,Some(p.rows.len()-1),None);
            let hits:usize=ranges.iter().map(|r|r.len()).sum();
            assert!(hits<cols*20);assert!(ranges[2].contains(&(p.rows.len()-1)));
            assert!(g.jump(Some(0),true,3).unwrap()>0);
        }
    }

    #[test]
    fn m55z_hidden_set_narrow_reflow_retires_even_the_same_members_contact() {
        use client::collections::member_identity::{Member, ShortcutSource};
        use egui::{Event, Rect, TouchDeviceId, TouchId, TouchPhase, pos2, vec2};

        let steam = Member::Steam(42);
        let ordinary = Member::Shortcut {
            owner: 7, app_id: 42, source: ShortcutSource::UserImport, entity: "a".repeat(64),
        };
        let emulator = Member::Shortcut {
            owner: 7, app_id: 42, source: ShortcutSource::Plugin, entity: "b".repeat(64),
        };
        let make = |key: &Member, source, rank| Candidate {
            key: key.clone(), source, rank,
            focus: Id::unique(("m55z-member", key)),
            return_route: matches!(source, Source::Shortcut(_))
                .then(|| Id::unique(("m55z-route", key))),
            sort_name: "Synthetic title".into(),
        };
        let steam_row = make(&steam, Source::Steam(0), Rank::Recent(50));
        let ordinary_row = make(&ordinary, Source::Shortcut(0), Rank::Unknown);
        let emulator_row = make(&emulator, Source::Shortcut(1), Rank::Recent(80));
        // Admission (hidden/facets) is owned by the parent catalogue. These
        // are its synthetic snapshots, consumed by the real packed planner.
        let all = Plan::build(vec![ordinary_row.clone(), steam_row.clone(), emulator_row.clone()]);
        let hidden = Plan::build(vec![Candidate { source: Source::Shortcut(0), ..emulator_row.clone() }]);
        let steam_only = Plan::build(vec![steam_row.clone()]);
        let restored = Plan::build(vec![steam_row.clone(), emulator_row.clone(), ordinary_row.clone()]);
        assert_eq!(all.rows.iter().map(|r| &r.key).collect::<Vec<_>>(), [&emulator, &steam, &ordinary]);
        assert_eq!(hidden.rows.iter().map(|r| &r.key).collect::<Vec<_>>(), [&emulator]);
        assert_eq!(steam_only.rows.iter().map(|r| &r.key).collect::<Vec<_>>(), [&steam]);
        assert_eq!(restored.order, all.order);
        assert_eq!(restored.rows.len(), 3);
        assert_eq!(hidden.rows[0].return_route, all.rows[0].return_route);
        assert_ne!(ordinary_row.return_route, emulator_row.return_route);

        let pack = |plan: &Plan<Member>, cols| Packed::new(plan.rows.len(), plan.ranked, cols, 110.0, 24.0);
        let wide_grid = pack(&all, 2);
        let narrow_grid = pack(&restored, 1);
        assert_eq!((wide_grid.rows(), wide_grid.heading()), (2, Some(110.0)));
        assert_eq!((narrow_grid.rows(), narrow_grid.heading()), (3, Some(220.0)));
        assert_eq!(pack(&hidden, 1).heading(), None);
        assert_eq!(pack(&steam_only, 1).heading(), None);
        let active = emulator_row.focus;
        assert_eq!(hidden.retained_focus(&all.order, 0, active), Some(active));
        assert_eq!(steam_only.retained_focus(&restored.order, 0, active), Some(steam_row.focus));
        assert_eq!(narrow_grid.jump(Some(0), true, 1).map(|i| restored.rows[i].focus), Some(steam_row.focus));
        assert_eq!(narrow_grid.jump(Some(1), true, 1).map(|i| restored.rows[i].focus), Some(ordinary_row.focus));

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(260.0, 400.0));
        let narrow = Rect::from_min_max(screen.min, pos2(111.0, 400.0));
        let rect = |grid: Packed, i, left| Rect::from_min_size(
            pos2(left + grid.col(i) as f32 * 112.0, 10.0 + grid.top(i)), vec2(94.0, 96.0));
        let old_hit = rect(wide_grid, 0, 10.0);
        let new_hit = rect(pack(&hidden, 1), 0, 15.0);
        let touch_point = old_hit.center();
        assert!(new_hit.contains(touch_point), "the held finger is still inside the same member");
        assert_ne!(old_hit, new_hit);
        let target = MenuTarget::Shortcut(emulator_row.return_route.unwrap());
        let old = MenuCard::presented(active, target, old_hit, screen, Some(old_hit)).unwrap();
        assert!(MenuCard::presented(active, target, new_hit, narrow, Some(old_hit)).is_none(),
            "the moved tile must earn new presented geometry");
        let clipped = Rect::from_min_max(narrow.min, pos2(new_hit.right() - 1.0, narrow.bottom()));
        assert!(MenuCard::presented(active, target, new_hit, clipped, Some(new_hit)).is_none(),
            "even an unchanged proof is insufficient when the viewport clips the tile");
        let new = MenuCard::presented(active, target, new_hit, narrow, Some(new_hit)).unwrap();
        let geometry_same_but_clip_changed =
            MenuCard::presented(active, target, old_hit, narrow, Some(old_hit)).unwrap();
        let ctx = egui::Context::default();
        for (scenario, next) in [("same-member-moved", new), ("only-viewport-changed", geometry_same_but_clip_changed)] {
            let mut prior = None;
            let mut old_paint = None;
            for (i, phase) in [TouchPhase::Start, TouchPhase::End, TouchPhase::Start, TouchPhase::End]
                .into_iter().enumerate()
            {
                let event = Event::Touch { device_id: TouchDeviceId(3),
                    id: TouchId(1 + (i / 2) as u64), phase, pos: touch_point, force: None };
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(if i == 0 { screen } else { narrow }), events: vec![event],
                    focused: true, ..Default::default()
                }, |ui| {
                    let stamp = (ui.ctx().cumulative_frame_nr(), ui.ctx().cumulative_pass_nr());
                    let card = if i == 0 { old } else { next };
                    let (down, released) = ui.input(|input| menu_touch_edges(card, prior.take(), &input.raw.events));
                    assert_eq!(released, i == 3, "{scenario} frame {i}");
                    prior = down.map(|down| (card, down));
                    assert_eq!(prior.is_some(), i == 0 || i == 2, "{scenario} frame {i}");
                    if i == 0 { old_paint = Some(MenuPaint { stamp, card, secondary: false }); }
                    if i == 1 {
                        assert_eq!(old_paint.unwrap().admit(stamp, Some(active), Some(target), true), None);
                    }
                    if i == 3 {
                        let current = MenuPaint { stamp, card, secondary: released };
                        assert_eq!(current.admit(stamp, Some(active), Some(target), false), Some(target));
                        assert_eq!(current.admit(stamp, Some(steam_row.focus), Some(MenuTarget::Steam(42)), false), None);
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            }
        }
    }
}
