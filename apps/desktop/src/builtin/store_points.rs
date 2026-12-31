//! Store: the Points Shop (ported and adapted from upstream `madonchik123/SteamInRust`, PR #101).
//!
//! Browses Steam's catalog of profile items, avatars, frames, backgrounds,
//! stickers, chat effects, keyboards, and startup movies via `ILoyaltyRewardsService`.
//! Actual definition-keyed inline public details; explicit known Points Shop links only.

use super::{Load, Shared, Store, View};
use egui::{Align, Align2, CornerRadius, Layout, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use extensions::Ctx;
use i18n::t;
use model::{AppId, PointRewardReadback};
use store::points::{RewardItem, RewardKey, RewardPage, class};
use std::collections::{HashMap,HashSet};
use crate::bigpicture::{focus::Dir,input::Press};
#[path="point_reward_preview.rs"]
mod point_reward_preview;
use point_reward_preview::{Preview,Choice};
use ui::{Theme, icons, widgets as w};

const PAGE: u32 = 24;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub(super) enum Shelf {
    #[default]
    Featured,
    YourGames,
    Game(AppId),
    Kind(u32),
}

fn groups() -> Vec<(&'static str, Vec<(Shelf, &'static str)>)> {
    vec![
        (t!("Featured"), vec![(Shelf::Featured, t!("All items")), (Shelf::YourGames, t!("From your games"))]),
        (
            t!("Profile"),
            vec![
                (Shelf::Kind(class::AVATAR), t!("Animated avatars")),
                (Shelf::Kind(class::AVATAR_FRAME), t!("Avatar frames")),
                (Shelf::Kind(class::BACKGROUND), t!("Backgrounds")),
                (Shelf::Kind(class::MINI_BACKGROUND), t!("Mini-profile backgrounds")),
                (Shelf::Kind(class::PROFILE), t!("Game profiles")),
            ],
        ),
        (
            t!("Chat"),
            vec![
                (Shelf::Kind(class::STICKER), t!("Animated stickers")),
                (Shelf::Kind(class::CHAT_EFFECT), t!("Chat effects")),
                (Shelf::Kind(class::EMOTICON), t!("Emoticons")),
            ],
        ),
        (
            t!("Interface"),
            vec![(Shelf::Kind(class::KEYBOARD), t!("Keyboards")), (Shelf::Kind(class::STARTUP_MOVIE), t!("Startup movies"))],
        ),
    ]
}

fn kind_name(c: u32) -> &'static str {
    match c {
        class::AVATAR => t!("Animated avatar"),
        class::AVATAR_FRAME => t!("Avatar frame"),
        class::BACKGROUND => t!("Profile background"),
        class::MINI_BACKGROUND => t!("Mini-profile background"),
        class::PROFILE => t!("Game profile"),
        class::STICKER => t!("Animated sticker"),
        class::CHAT_EFFECT => t!("Chat effect"),
        class::EMOTICON => t!("Emoticon"),
        class::KEYBOARD => t!("Keyboard"),
        class::STARTUP_MOVIE => t!("Startup movie"),
        _ => t!("Item"),
    }
}

fn fmt_points(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn point_reward_readback(state: &client::State, item: &RewardItem) -> PointRewardReadback {
    // This guard validates the same existing authenticated owned-items RPC
    // and its actor-captured epoch, even when there were no startup movies.
    // Do not open the profile editor or ask for additional account data.
    if !state.profile_owned_items_current() {
        return PointRewardReadback::Unknown;
    }
    state.profile_edit.as_ref().and_then(|edit| edit.as_ref().ok())
        .zip(item.community_key())
        .map_or(PointRewardReadback::Unknown, |(edit, key)| edit.point_reward_readback(key))
}

fn card_ownership(state: &client::State, item: &RewardItem) -> Option<&'static str> {
    // The profile readback itself validates exact app/class/item type.
    // No artwork class allowlist, negative inference or redemption claim.
    match point_reward_readback(state, item) {
        PointRewardReadback::Owned => Some(t!("Owned")),
        PointRewardReadback::Equipped => Some(t!("Equipped")),
        PointRewardReadback::Unknown => None,
    }
}

fn canonical_apps(mut apps: Vec<AppId>) -> Vec<AppId> {
    apps.retain(|&id|id!=0);
    apps.sort_unstable();
    apps.dedup();
    apps.truncate(50);
    apps
}

type Page = Option<Result<std::sync::Arc<RewardPage>, String>>;

/// A single keyboard/controller footer handoff; the public request is
/// already bound to this catalog generation and page slot.
struct PageReveal {
    generation: u64,
    index: usize,
    cursor: String,
    prior: HashSet<RewardKey>,
}

#[derive(Debug, PartialEq, Eq)]
enum Footer<'a> {
    Loading,
    Done,
    More(&'a str),
    Retry(&'a str),
}

fn page_footer(pages: &[Page]) -> Footer<'_> {
    let (ready, retry) = match pages.split_last() {
        Some((None, _)) => return Footer::Loading,
        Some((Some(Err(_)), before)) => (before, true),
        _ => (pages, false),
    };
    let Some((Some(Ok(last)), earlier)) = ready.split_last() else { return Footer::Done };
    let Some(cursor) = last.next.as_deref().filter(|s| !s.trim().is_empty()) else { return Footer::Done };
    // Each preceding page's next cursor has already been consumed.
    if earlier.iter().any(|p| !matches!(p, Some(Ok(page)) if page.next.as_deref() != Some(cursor))) {
        return Footer::Done;
    }
    if retry { Footer::Retry(cursor) } else { Footer::More(cursor) }
}

#[derive(Clone,PartialEq,Eq)]
struct CatalogKey {
    shelf:Shelf, apps:Vec<AppId>, owner:model::SteamId, login:u64,
    connection:Option<u64>, country:String, language:String, online:bool, native_visit:Option<u64>,
}

#[derive(Clone,Copy,PartialEq,Eq,Hash,Debug)]
enum Target { Shelf(Shelf), Item(RewardKey), More }

#[derive(Clone)]
struct Cell { target:Target, rect:Rect, item:Option<RewardItem> }
#[derive(Clone)]
struct Painted { frame:u64, generation:u64, cells:Vec<Cell> }
#[derive(Clone,Copy)]
struct Contact { target:Target, rect:Rect, origin:egui::Pos2, frame:u64 }

#[derive(Clone,Copy)]
struct Pointer {
    pressed:Option<egui::Pos2>, pos:Option<egui::Pos2>, held:bool, released:bool,
}
impl Pointer {
    fn read(ui:&Ui)->Self {
        ui.input(|i|Self{
            pressed:i.events.iter().find_map(|e|match e {
                egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed:true,..}=>Some(*pos),
                _=>None,
            }),
            pos:i.pointer.interact_pos(),held:i.pointer.primary_down(),released:i.pointer.primary_released(),
        })
    }
}

#[derive(Clone,Copy,PartialEq,Eq)]
struct NativeScope { owner:model::SteamId, login:u64, visit:u64, viewport:egui::ViewportId }
#[derive(Clone,Copy)]
struct NativeFrame {
    scope:NativeScope,frame:u64,active:bool,restricted:bool,dir:Option<Dir>,confirm:bool,back:bool,
}
#[derive(Clone,Copy)]
struct NativePreviewPaint {scope:NativeScope,frame:u64,detail:bool}
fn native_input_key()->egui::Id {egui::Id::new("w49-points-native-input")}
fn native_preview_key()->egui::Id {egui::Id::new("w49-points-native-preview")}

// One explicit Settings entry, not a persisted Points preference or a
// new route argument. The native visit must stay continuous until the
// existing Points page really paints (the Store region may still load).
#[derive(Clone, Copy, PartialEq, Eq)]
struct NativeThemeEntry {
    scope: NativeScope,
    connection_floor: u64,
    shelf: Shelf,
    frame: u64,
}

fn theme_entry_key(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::new(("w52-native-theme-points-entry", viewport))
}

fn advance_theme_entry(
    entry: NativeThemeEntry, scope: NativeScope, frame: u64, allowed: bool,
) -> Option<NativeThemeEntry> {
    (allowed && entry.scope == scope
        && (entry.frame == frame || entry.frame.checked_add(1) == Some(frame)))
        .then_some(NativeThemeEntry { frame, ..entry })
}

fn take_theme_entry(
    ctx: &egui::Context, native: NativeFrame, session: Option<(model::SteamId, u64, u64)>,
) -> Option<Shelf> {
    let id = theme_entry_key(native.scope.viewport);
    let entry = ctx.data_mut(|d| {
        let entry = d.get_temp::<NativeThemeEntry>(id);
        d.remove::<NativeThemeEntry>(id);
        entry
    })?;
    (native.active && !native.restricted && !native.back
        && entry.scope == native.scope && entry.frame == native.frame
        && session == Some((entry.scope.owner, entry.scope.login, entry.connection_floor)))
        .then_some(entry.shelf)
}

fn native_frame(ctx:&egui::Context)->Option<NativeFrame>{
    let frame=ctx.cumulative_frame_nr();
    let vp=ctx.viewport_id();
    ctx.data(|d|d.get_temp::<NativeFrame>(native_input_key()))
        .filter(|n|n.frame==frame&&n.scope.viewport==vp)
}

/// Preserve true public catalog order, but never choose between contradictory
/// definitions from overlapping/stale pages. Identical overlap is one card.
fn current_items(pages:&[Page])->Vec<&RewardItem>{
    let mut first=HashMap::<u64,&RewardItem>::new();
    let mut conflicts=HashSet::new();
    let mut ordered=Vec::new();
    for item in pages.iter().filter_map(|p|p.as_ref()?.as_ref().ok()).flat_map(|p|p.items.iter()){
        let Some(key)=item.key() else{continue;};
        if let Some(old)=first.get(&key.defid){
            if **old!=*item{conflicts.insert(key.defid);}
        }else{first.insert(key.defid,item);ordered.push(item);}
    }
    ordered.retain(|item|!conflicts.contains(&item.defid));
    ordered
}

/// Only known category routes from local official UI, or the existing
/// nonzero game Points Shop page. This is never described as a reward URL.
fn shop_url(item:&RewardItem)->String {
    match item.class{
        class::EMOTICON=>"https://store.steampowered.com/points/shop/c/emoticons".into(),
        class::STICKER=>"https://store.steampowered.com/points/shop/c/stickers".into(),
        class::CHAT_EFFECT=>"https://store.steampowered.com/points/shop/c/chateffects".into(),
        _ if item.app_id!=0=>format!("https://store.steampowered.com/points/shop/app/{}",item.app_id),
        _=>"https://store.steampowered.com/points/shop".into(),
    }
}
fn target_id(ui:&Ui,generation:u64,target:Target)->egui::Id {
    egui::Id::new(("w49-points",ui.ctx().viewport_id(),generation,target))
}

fn move_target(current:Target,dir:Dir,keys:&[RewardKey],per:usize,shelf:Shelf,more:bool)->Option<Target>{
    let shelves=groups().into_iter().flat_map(|(_,list)|list.into_iter().map(|(s,_)|s)).collect::<Vec<_>>();
    match current{
        Target::Shelf(s)=>match dir{
            Dir::Right=>keys.first().copied().map(Target::Item).or_else(||more.then_some(Target::More)),
            Dir::Up|Dir::Down=>{
                let i=shelves.iter().position(|&x|x==s)?;
                let j=if dir==Dir::Up{i.checked_sub(1)?}else{i.checked_add(1)?};
                shelves.get(j).copied().map(Target::Shelf)
            }
            _=>None,
        },
        Target::Item(key)=>{
            let i=keys.iter().position(|&k|k==key)?;
            match dir{
                Dir::Left if i%per==0=>Some(Target::Shelf(shelf)),
                Dir::Left=>keys.get(i-1).copied().map(Target::Item),
                Dir::Right if i%per+1<per=>keys.get(i+1).copied().map(Target::Item),
                Dir::Down=>keys.get(i+per).copied().map(Target::Item).or_else(||more.then_some(Target::More)),
                Dir::Up=>i.checked_sub(per).and_then(|j|keys.get(j)).copied().map(Target::Item),
                _=>None,
            }
        }
        Target::More if dir==Dir::Up=>keys.last().copied().map(Target::Item),
        Target::More if dir==Dir::Left=>Some(Target::Shelf(shelf)),
        _=>None,
    }
}

/// Exact same card/control, quote and shape in consecutive actual frames.
/// A dragged or retargeted pointer cannot act on whichever item now occupies
/// an old row index; this is independent of egui's click heuristic.
fn stable_cell(previous:Option<&Painted>, current:&Painted,cell:&Cell)->bool {
    previous.is_some_and(|p|p.generation==current.generation&&p.frame.checked_add(1)==Some(current.frame)
        &&p.cells.iter().any(|old|old.target==cell.target&&old.rect==cell.rect&&old.item==cell.item))
}

struct Turn {
    active:bool, confirm:bool, dir:Option<Dir>, pointer:Pointer,
    old:Option<Painted>, next:Painted, spent:bool, restoring_preview:bool,
}
impl Turn {
    fn visit(&mut self,ui:&Ui,response:&egui::Response,target:Target,item:Option<&RewardItem>,
        focus:&mut Option<Target>,restore:&mut Option<Target>,contact:&mut Option<Contact>,generation:u64)->bool
    {
        if self.next.generation!=generation {return false;}
        let rect=response.rect;
        let visible=self.active && rect.is_positive() && ui.clip_rect().contains_rect(rect);
        let cell=Cell{target,rect,item:item.cloned()};
        let stable=visible&&stable_cell(self.old.as_ref(),&self.next,&cell);
        if visible{self.next.cells.push(cell);}
        if self.active && *restore==Some(target) {
            response.scroll_to_me(Some(Align::Center));
            response.request_focus();
            *focus=Some(target);
            if visible{*restore=None;}
            else{ui.ctx().request_repaint();}
        }else if self.active && !self.restoring_preview && response.has_focus() && !self.pointer.held && self.dir.is_none(){
            *focus=Some(target);
        }
        if let Some(pos)=self.pointer.pressed && !self.restoring_preview && stable && rect.contains(pos) && response.contains_pointer(){
            *contact=Some(Contact{target,rect,origin:pos,frame:self.next.frame});
        }
        let mut pointer_commit=false;
        if let Some(old)=contact.filter(|old|old.target==target) {
            let valid=stable&&old.rect==rect&&self.next.frame.saturating_sub(old.frame)<=1
                &&self.pointer.pos.is_some_and(|pos|rect.contains(pos)&&pos.distance(old.origin)<=6.0);
            if !valid || self.pointer.released || !self.pointer.held{
                *contact=None;
                pointer_commit=valid&&self.pointer.released&&response.clicked_by(egui::PointerButton::Primary);
            }else{*contact=Some(Contact{frame:self.next.frame,..old});}
        }
        let selected=*focus==Some(target) || response.has_focus();
        let allowed=stable && !self.spent && !self.restoring_preview && self.dir.is_none()
            && (pointer_commit || (self.confirm&&selected&&!self.pointer.held&&!self.pointer.released));
        if allowed{self.spent=true;*focus=Some(target);}
        allowed
    }
}

#[derive(Default)]
pub(super) struct Points {
    pub shelf: Shelf,
    pages: Vec<Shared<std::sync::Arc<RewardPage>>>,
    key: Option<CatalogKey>,
    generation:u64,
    balance_scope:Option<(model::SteamId,u64,Option<u64>)>,
    balance_asked: bool,
    preview:Option<Preview>,
    focus:Option<Target>,
    restore:Option<Target>,
    restoring_preview:bool,
    painted:Option<Painted>,
    contact:Option<Contact>,
    last_frame:Option<(egui::ViewportId,u64)>,
    // The last admitted native paint owns observation across locale-only
    // retirements. The second event of an ABA may arrive before another paint.
    native_market_scope: Option<NativeScope>,
    theme_visit: Option<(NativeScope, u64)>,
    page_reveal: Option<PageReveal>,
    page_restoring: bool,
    page_confirm_guard: bool,
}
impl Points {
    fn retire_view(&mut self){
        self.preview=None;self.focus=None;self.restore=None;self.painted=None;self.contact=None;
        self.restoring_preview=false;
        self.page_reveal=None;self.page_restoring=false;self.page_confirm_guard=false;
    }

    fn cancel_page_reveal(&mut self) {
        self.page_reveal=None;
        if self.page_restoring {self.restore=None;self.page_restoring=false;}
        self.page_confirm_guard=false;
    }

    fn finish_page_reveal(&mut self, pages:&[Page], keys:&[RewardKey], allowed:bool) {
        let Some(ticket)=self.page_reveal.as_ref() else {return;};
        if !allowed || self.focus!=Some(Target::More) || ticket.generation!=self.generation
            || ticket.index.checked_add(1)!=Some(pages.len())
            || ticket.index.checked_sub(1).and_then(|i|pages.get(i)).and_then(|p|p.as_ref())
                .and_then(|p|p.as_ref().ok()).and_then(|p|p.next.as_deref())!=Some(ticket.cursor.as_str()) {
            self.cancel_page_reveal();return;
        }
        let Some(result)=pages[ticket.index].as_ref() else {return;};
        let target = if result.is_ok() {
            keys.iter().copied().find(|key|!ticket.prior.contains(key)).map(Target::Item)
                .or_else(||matches!(page_footer(pages),Footer::More(_)).then_some(Target::More))
                .or_else(||keys.last().copied().map(Target::Item))
                .unwrap_or(Target::Shelf(self.shelf))
        } else {Target::More};
        self.page_reveal=None;
        self.page_restoring=true;self.page_confirm_guard=true;
        self.focus=Some(target);self.restore=Some(target);
        self.painted=None;self.contact=None;
    }

    fn return_from_preview(&mut self, opener: RewardKey, items: &[&RewardItem]) {
        if self.preview.take().is_none() {
            return;
        }
        // Never focus the tile at the old index if the exact opener is gone.
        let fallback = match self.shelf {
            Shelf::Game(_) => Shelf::Featured, // no Game row in the sidebar
            shelf => shelf,
        };
        let target = if items.iter().any(|item| item.key() == Some(opener)) {
            Target::Item(opener)
        } else {
            Target::Shelf(fallback)
        };
        self.restore = Some(target);
        self.focus = self.restore;
        self.restoring_preview = true;
        self.painted = None;
        self.contact = None;
    }
    // The actual Store market/transport transition can happen between
    // Points draws. Retire even if the next visible CatalogKey equals A
    // again after A -> B -> A. Workers own only weak old page slots.
    fn retire_context(&mut self,transport:bool){
        self.key=None;self.generation=self.generation.wrapping_add(1);
        self.pages.clear();self.retire_view();self.last_frame=None;
        if transport {
            self.native_market_scope=None;
            self.balance_scope=None;self.balance_asked=false;
            if self.theme_visit.take().is_some() {self.shelf=Shelf::Featured;}
        }
    }

    fn choose_theme_entry(&mut self, visit: Option<(NativeScope, u64)>, entry: Option<Shelf>) -> bool {
        if self.theme_visit.is_some() && self.theme_visit != visit {
            self.theme_visit = None;
            // Do not leak a former Settings category into the ordinary
            // native Points entry. An explicit desktop game shelf is distinct.
            if visit.is_some() || !matches!(self.shelf, Shelf::Game(_)) {
                self.shelf = Shelf::Featured;
            }
            self.key = None;
            self.retire_view();
        }
        if let (Some(scope), Some(shelf)) = (visit, entry) {
            if self.theme_visit == Some(scope) { return false; }
            self.theme_visit = Some(scope);
            self.shelf = shelf;
            self.key = None;
            self.retire_view();
            true
        } else { false }
    }

    fn reconcile(&mut self,key:CatalogKey)->bool{
        if self.key.as_ref()==Some(&key){return false;}
        self.key=Some(key);
        self.generation=self.generation.wrapping_add(1);
        self.pages.clear();self.retire_view();
        true
    }
}

impl Store {
    pub(super) fn open_points_game(&mut self, id: AppId) {
        if id==0{return;}
        self.points.shelf = Shelf::Game(id);
        self.points.key = None;
        self.open(View::Points);
    }

    fn points_more(&mut self, cursor: Option<String>) {
        let Some(key) = self.points.key.clone() else { return };
        let apps=key.apps;
        let classes: Vec<u32> = match key.shelf {
            Shelf::Kind(c) => vec![c],
            _ => Vec::new(),
        };
        let api = self.api.clone();
        let slot = self.fetch(async move { api.reward_items(&classes, &apps, cursor.as_deref(), PAGE).await.map(std::sync::Arc::new) });
        self.points.pages.push(slot);
    }

    /// Native owner routes only the exact points visit. No subpage Back
    /// marker means B remains with the original launcher stack.
    pub(crate) fn route_native_points_input(ctx:&egui::Context,owner:model::SteamId,login:u64,visit:u64,
        active:bool,restricted:bool,presses:&mut Vec<(Press,bool)>)
    {
        let scope=NativeScope{owner,login,visit,viewport:ctx.viewport_id()};
        let frame=ctx.cumulative_frame_nr();
        let old=ctx.data(|d|d.get_temp::<NativePreviewPaint>(native_preview_key()));
        let covered=presses.iter().any(|(p,_)|matches!(p,Press::Guide|Press::QuickAccess|Press::ToggleOsk|Press::Start));
        let active=active&&!covered&&!restricted;
        let back_edge=active&&presses.iter().any(|(p,_)|*p==Press::B);
        let back=back_edge&&old.is_some_and(|p|p.scope==scope&&p.frame.checked_add(1)==Some(frame)&&p.detail);
        let dir=if active&&!back_edge {presses.iter().rev().find_map(|(p,_)|match p{Press::Move(dir)=>Some(*dir),_=>None})}else{None};
        let confirm=active&&!back_edge&&dir.is_none()&&presses.iter().any(|(p,_)|*p==Press::A);
        if active{
            presses.retain(|(p,_)|!matches!(p,Press::Move(_)|Press::A)&&!(back&&*p==Press::B));
        }else if restricted&&!covered{
            // Restricted exact Points surface is passive. Keep B/Guide for
            // the existing launcher/PIN owner, not old activation/navigation.
            presses.retain(|(p,_)|!matches!(p,Press::Move(_)|Press::A));
        }
        let entry_id = theme_entry_key(scope.viewport);
        ctx.data_mut(|d| {
            d.insert_temp(native_input_key(),NativeFrame{scope,frame,active,restricted,dir,confirm,back});
            if let Some(entry) = d.get_temp::<NativeThemeEntry>(entry_id) {
                if let Some(next) = advance_theme_entry(entry, scope, frame, active && !back_edge) {
                    d.insert_temp(entry_id, next);
                } else {
                    d.remove::<NativeThemeEntry>(entry_id);
                }
            }
        });
    }

    /// Shared admission for the settings-origin ticket and its actual shelf
    /// paint. LoggedIn clears the pre-auth attempt; the floor is only an
    /// identity discriminator, never proof of authentication by itself.
    pub(crate) fn native_theme_points_session(state: &client::State)
        -> Option<(model::SteamId, u64, u64)>
    {
        let owner = crate::offline_ui::session_owner(state)?;
        let login = state.launch_epoch;
        (state.online() && state.connection_attempt.is_none() && login != 0
            && state.catalog_license_epoch == login)
            .then_some((owner, login, state.connection_attempt_floor))
    }

    /// Call only after the original Settings row successfully opens the
    /// exact existing native Points route through BigPicture::open.
    pub(crate) fn route_native_theme_points_entry(ctx: &egui::Context, owner: model::SteamId,
        login: u64, connection_floor: u64, visit: u64, startup_movie: bool)
    {
        if owner == 0 || login == 0 || visit == 0
            || ctx.viewport_id() != egui::ViewportId::ROOT
            || ctx.current_pass_index() != 0 || ctx.will_discard()
        { return; }
        // No source A/touch edge crosses into the destination.
        Self::route_native_points_input(ctx, owner, login, visit, true, false, &mut Vec::new());
        let scope = NativeScope { owner, login, visit, viewport: ctx.viewport_id() };
        let frame = ctx.cumulative_frame_nr();
        let shelf = Shelf::Kind(if startup_movie { class::STARTUP_MOVIE } else { class::KEYBOARD });
        let id = theme_entry_key(scope.viewport);
        ctx.data_mut(|d| d.insert_temp(id, NativeThemeEntry { scope, connection_floor, shelf, frame }));
    }

    pub(crate) fn native_points_present(ctx:&egui::Context)->bool{native_frame(ctx).is_some()}
    pub(crate) fn native_points_allowed(ctx:&egui::Context)->bool{native_frame(ctx).is_some_and(|n|n.active&&!n.restricted)}
    pub(crate) fn native_points_restricted(ctx:&egui::Context)->bool{native_frame(ctx).is_some_and(|n|n.restricted)}
    pub(crate) fn native_points_visit(ctx:&egui::Context)->Option<u64>{native_frame(ctx).map(|n|n.scope.visit)}
    pub(super) fn retire_points_visit(&mut self) {
        self.points.native_market_scope=None;
        self.points.retire_view();self.points.last_frame=None;
    }
    pub(super) fn retire_points_context(&mut self,transport:bool) {self.points.retire_context(transport);}

    pub(super) fn reconcile_native_points_market(&mut self, ctx: &Ctx) -> bool {
        let Some(scope) = self.points.native_market_scope else { return false; };
        if self.view != View::Points || !ctx.state.online()
            || crate::offline_ui::session_owner(ctx.state) != Some(scope.owner)
            || ctx.state.launch_epoch != scope.login
        {
            return false;
        }
        let input = native_input_key();
        if !self.egui.data(|d| d.get_temp::<NativeFrame>(input))
            .is_some_and(|n| n.scope == scope && n.active && !n.restricted)
        {
            return false;
        }
        let country = model::store_country(ctx.state.wallet.map(|w| w.1), ctx.state.country.trim());
        if country.as_deref().unwrap_or_default() == self.locale.0.as_str() {
            return false;
        }

        // Existing locale retirement drops old weak publishers and the
        // generation's focus, pointer and detail. No fetch in this observer.
        let _ = self.sync_locale(ctx);
        let preview = native_preview_key();
        self.egui.data_mut(|d| {
            if d.get_temp::<NativePreviewPaint>(preview).is_some_and(|p| p.scope == scope) {
                d.remove::<NativePreviewPaint>(preview);
            }
            if let Some(mut frame) = d.get_temp::<NativeFrame>(input).filter(|n| n.scope == scope) {
                // Keep the route marker (and access restrictions), only
                // revoke input previously routed to the retired generation.
                frame.dir = None;
                frame.confirm = false;
                frame.back = false;
                d.insert_temp(input, frame);
            }
        });
        self.egui.request_repaint_of(scope.viewport);
        true
    }

    pub(super) fn points_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let native=native_frame(ui.ctx());
        let vp=ui.ctx().viewport_id();
        let frame=ui.ctx().cumulative_frame_nr();
        let active=ui.is_enabled()&&ui.is_visible()&&!ui.ctx().will_discard()
            &&ui.ctx().current_pass_index()==0&&native.is_none_or(|n|n.active);
        if !self.points.last_frame.is_some_and(|(v,old)|v==vp&&(old==frame||old.checked_add(1)==Some(frame))){
            self.points.retire_view();
        }
        self.points.last_frame=Some((vp,frame));
        if native.is_some_and(|n|!n.active){
            self.points.native_market_scope=None;
            self.points.retire_view();return;
        }
        let owner=ctx.state.steam_id;let login=ctx.state.launch_epoch;
        let connection=ctx.state.connection_attempt;
        let session=Self::native_theme_points_session(ctx.state);
        let theme_visit=native.and_then(|n|session
            .filter(|&(owner,login,_)|n.scope.owner==owner && n.scope.login==login)
            .map(|(_,_,floor)|(n.scope,floor)));
        let id=theme_entry_key(vp);
        let pending_theme=ui.ctx().data(|d|d.get_temp::<NativeThemeEntry>(id)).is_some();
        if native.is_some_and(|n|n.scope.owner!=owner||n.scope.login!=login
            || owner == 0 || login == 0 || !ctx.state.online() || ctx.state.account == "demo")
            || (native.is_some() && (pending_theme || self.points.theme_visit.is_some()) && theme_visit.is_none())
        {
            ui.ctx().data_mut(|d| d.remove::<NativeThemeEntry>(id));
            self.points.retire_context(true);return;
        }
        let entry = if active { native.and_then(|n| take_theme_entry(ui.ctx(),n,session)) }
            else { None };
        // A rejected settings ticket cannot issue a catalog request in its
        // stale category, nor silently substitute a Featured fetch that frame.
        if active && native.is_some() && pending_theme && entry.is_none() {
            self.points.retire_context(true);return;
        }
        let selected_entry = if active {
            self.points.choose_theme_entry(theme_visit,entry)
        } else { false };
        // Keep ordinary Points reads on their existing connection model.
        // A retained settings shelf is explicitly keyed to the admitted floor
        // (including zero), so old async pages cannot reappear in its new lease.
        let catalog_connection=self.points.theme_visit
            .filter(|visit|Some(*visit)==theme_visit).map(|(_,floor)|floor).or(connection);
        let native = if selected_entry {
            native.map(|n| NativeFrame { dir:None, confirm:false, back:false, ..n })
        } else { native };
        self.points.native_market_scope = native.filter(|_| active).map(|n| n.scope);
        if self.points.balance_scope!=Some((owner,login,connection)){
            self.points.balance_scope=Some((owner,login,connection));self.points.balance_asked=false;
        }
        if !self.points.balance_asked && owner!=0 && login!=0 && ctx.state.online() {
            self.points.balance_asked=true;ctx.send(client::Command::LoadPointsBalance);
        }
        let catalog_key=|shelf:Shelf|{
            let apps=match shelf{
                Shelf::Game(id) if id!=0=>vec![id],
                Shelf::YourGames if self.owned.is_empty()&&owner!=0=>canonical_apps(ctx.state.apps.as_ref().map(|m|m.keys().copied().collect()).unwrap_or_default()),
                Shelf::YourGames=>canonical_apps(self.owned.iter().copied().collect()),
                _=>Vec::new(),
            };
            CatalogKey{shelf,apps,owner,login,connection:catalog_connection,country:self.locale.0.clone(),language:self.locale.1.clone(),online:ctx.state.online(),native_visit:native.map(|n|n.scope.visit)}
        };
        let key=catalog_key(self.points.shelf);
        let empty=matches!(key.shelf,Shelf::Game(0))||key.shelf==Shelf::YourGames&&key.apps.is_empty();
        if self.points.reconcile(key)&&!empty{self.points_more(None);}
        let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok().map(|d|d.as_secs());
        let pointer=Pointer::read(ui);
        let manual_scroll=ui.input(|i|i.smooth_scroll_delta.y!=0.0 ||
            i.pointer.primary_down()&&i.pointer.press_origin().zip(i.pointer.interact_pos())
                .is_some_and(|(from,to)|from.distance(to)>6.0));
        if manual_scroll{
            self.points.cancel_page_reveal();
            if !self.points.restoring_preview { self.points.restore=None; }
            self.points.contact=None;
        }
        let raw_confirm=ui.input(|i|i.raw.events.iter().any(|e|matches!(e,
            egui::Event::Key{key:egui::Key::Enter|egui::Key::Space,pressed:true,repeat:false,modifiers,..}
                if modifiers.is_none())));
        let desktop_card_focused=self.points.focus.is_some_and(|focus|ui.memory(|m|m.focused())
            ==Some(target_id(ui,self.points.generation,focus)));
        let desktop_dir=if native.is_none()&&desktop_card_focused&&self.points.preview.is_none(){
            ui.input_mut(|i|[(egui::Key::ArrowUp,Dir::Up),(egui::Key::ArrowDown,Dir::Down),
                (egui::Key::ArrowLeft,Dir::Left),(egui::Key::ArrowRight,Dir::Right)].into_iter()
                .find_map(|(key,dir)|i.consume_key(egui::Modifiers::NONE,key).then_some(dir)))
        }else{None};
        let dir=native.and_then(|n|n.dir).or(desktop_dir);
        let confirm=active&&native.map_or(raw_confirm&&desktop_card_focused,|n|n.confirm);
        if dir.is_some() || pointer.pressed.is_some() || !active || !ctx.state.online() {
            self.points.cancel_page_reveal();
        }
        let pages=self.points.pages.iter().map(|p|match &*p.lock().unwrap(){
            Load::Loading=>None,Load::Ready(r)=>Some(Ok(r.clone())),Load::Failed(e)=>Some(Err(e.clone()))
        }).collect::<Vec<Page>>();
        let items=current_items(&pages);
        if active && let Some(now)=now
            && let Some(next)=items.iter().filter_map(|i|i.next_window_boundary(now)).min() {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(next-now));
        }
        let retired = self.points.preview.as_ref()
            .filter(|p| !p.current(self.points.generation, &items)).map(Preview::key);
        if let Some(key) = retired {
            self.points.return_from_preview(key, &items);
            if active { ctx.toast(t!("Preview unavailable")); }
        }

        // The detail owns this view, not the catalog's buttons underneath.
        if let Some(preview)=self.points.preview.as_mut(){
            let back=native.is_some_and(|n|n.back)
                || (native.is_none()&&ui.input_mut(|i|i.consume_key(egui::Modifiers::NONE,egui::Key::Escape)));
            let horiz=dir.and_then(|d|match d {Dir::Left=>Some(-1),Dir::Right=>Some(1),_=>None});
            let horiz=if native.is_none(){
                ui.input_mut(|i|if i.consume_key(egui::Modifiers::NONE,egui::Key::ArrowLeft){Some(-1)}
                    else if i.consume_key(egui::Modifiers::NONE,egui::Key::ArrowRight){Some(1)}else{None})
            }else{horiz};
            let neutral=!pointer.held&&!pointer.released&&dir.is_none()&&!raw_confirm&&!confirm
                &&!ui.input(|i|i.key_down(egui::Key::Enter)||i.key_down(egui::Key::Space));
            let key=preview.key();
            let readback = point_reward_readback(ctx.state, &preview.item);
            let choice=point_reward_preview::show(ui,t,preview,back,confirm&&native.is_some(),horiz,active,neutral,readback,now);
            match choice{
                Choice::Back=>{
                    self.points.return_from_preview(key, &items);
                    ui.ctx().request_repaint();
                }
                Choice::OpenShop(url)=>{
                    if crate::links::external_browser_blocked_in_session(){
                        // Explicit choice only; keep native game mode intact.
                        ui.ctx().copy_text(url);ctx.toast(t!("Copy link"));
                    }else if !crate::links::open_http(&url){
                        ctx.toast(t!("Couldn't open the browser. Check your default browser and try again."));
                    }
                }
                Choice::Stay=>{}
            }
            if let Some(n)=native && active{
                let detail=self.points.preview.is_some();
                ui.ctx().data_mut(|d|d.insert_temp(native_preview_key(),NativePreviewPaint{scope:n.scope,frame,detail}));
            }
            return;
        }

        ui.horizontal(|ui|{
            ui.vertical(|ui|{
                ui.label(w::text_bold(t!("Points Shop"),22.0,t.text));
                ui.label(w::text(t!("Make your profile and chats your own with Points Shop items."),13.0,t.text_dim));
            });
            ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                if owner!=0&&login!=0&&ctx.state.online() && let Some(pts)=ctx.state.points_balance{
                    w::pill(ui,&format!("{}  {} {}",icons::SPARKLE,fmt_points(pts),t!("points")),t.accent,t.accent.gamma_multiply(0.15));
                }
            });
        });
        ui.add_space(12.0);
        let keys=items.iter().filter_map(|i|i.key()).collect::<Vec<_>>();
        if matches!(self.points.focus,Some(Target::Item(key)) if !keys.contains(&key)){
            self.points.focus=None;self.points.restore=None;self.points.contact=None;self.points.painted=None;
        }
        let footer=page_footer(&pages);
        let first_failed=matches!(pages.first(),Some(Some(Err(_))));
        let more=first_failed||matches!(footer,Footer::More(_)|Footer::Retry(_));
        self.points.finish_page_reveal(&pages,&keys,active&&!manual_scroll&&ctx.state.online());
        // A pointer request (or a cancelled keyboard handoff) never scrolls
        // to an arbitrary last item on completion. Up from More remains valid.
        let sidebar=210.0_f32.min((ui.available_width()*0.35).max(1.0));
        let column_gap=18.0_f32.min((ui.available_width()*0.04).max(0.0));
        let width=(ui.available_width()-sidebar-column_gap).max(1.0);
        let per=(((width+14.0)/224.0).floor() as usize).max(1);
        if self.points.focus.is_none()&&native.is_some(){
            self.points.restore=keys.first().copied().map(Target::Item)
                .or_else(||more.then_some(Target::More)).or(Some(Target::Shelf(self.points.shelf)));
            self.points.focus=self.points.restore;
        }
        if !self.points.restoring_preview && !self.points.page_restoring && let Some(focus)=self.points.focus && let Some(dir)=dir
            && let Some(target)=move_target(focus,dir,&keys,per,self.points.shelf,more){
            self.points.focus=Some(target);self.points.restore=Some(target);self.points.contact=None;
        }
        let generation=self.points.generation;
        let mut turn=Turn{active:active&&!manual_scroll,confirm,dir,pointer,old:self.points.painted.clone(),
            next:Painted{frame,generation,cells:Vec::new()},spent:false,
            restoring_preview:self.points.restoring_preview||self.points.page_restoring||self.points.page_confirm_guard};
        if !active||(!pointer.held&&!pointer.released&&pointer.pressed.is_none()){self.points.contact=None;}
        let mut shelf_pick=None;let mut detail_pick=None;let mut footer_pick=None;let mut retry_first=false;
        ui.horizontal_top(|ui|{
            ui.spacing_mut().item_spacing.x=column_gap;
            ui.allocate_ui_with_layout(vec2(sidebar,ui.available_height()),Layout::top_down(Align::Min),|ui|{
                w::panel(t).show(ui,|ui|{
                    ui.set_width(ui.available_width());
                    for (heading,entries) in groups(){
                        ui.label(w::caption_text(t,&heading.to_uppercase()));ui.add_space(4.0);
                        for (shelf,label) in entries{
                            let target=Target::Shelf(shelf);
                            let response=list_row(ui,t,label,self.points.shelf==shelf,target_id(ui,generation,target));
                            if turn.visit(ui,&response,target,None,&mut self.points.focus,&mut self.points.restore,&mut self.points.contact,generation){
                                shelf_pick=Some(shelf);
                            }
                        }
                        ui.add_space(10.0);
                    }
                });
            });
            ui.vertical(|ui|{
                if shelf_pick.is_some(){return;} // never activate old catalog on a shelf switch
                if empty{w::empty(ui,t,icons::GIFT,t!("No games found"),t!("Sign in to browse Points Shop items from games you own."));return;}
                if let Some(Some(Err(e)))=pages.first(){
                    w::empty(ui,t,icons::WARNING,t!("The Points Shop didn't load"),e);
                    let response=list_row(ui,t,t!("Try again"),self.points.focus==Some(Target::More),
                        target_id(ui,generation,Target::More));
                    retry_first=turn.visit(ui,&response,Target::More,None,&mut self.points.focus,&mut self.points.restore,&mut self.points.contact,generation);
                    return;
                }
                if items.is_empty()&&footer==Footer::Done{
                    w::empty(ui,t,icons::GIFT,t!("Nothing here yet"),t!("Steam has no items of this kind right now."));return;
                }
                let gap=14.0;
                let cw=((ui.available_width()-gap*(per as f32-1.0))/per as f32).floor().max(1.0);
                for row in items.chunks(per){
                    let forced=row.iter().any(|it|it.key().is_some_and(|key|self.points.restore==Some(Target::Item(key))));
                    if !forced&&w::skip_offscreen_row(ui,card_metrics(cw).2){ui.add_space(gap);continue;}
                    ui.horizontal_top(|ui|{
                        ui.spacing_mut().item_spacing.x=gap;
                        for item in row{
                            let Some(key)=item.key()else{continue;};let target=Target::Item(key);
                            let response=reward_card(ui,t,ctx.state,item,cw,target_id(ui,generation,target),self.points.focus==Some(target),now);
                            if turn.visit(ui,&response,target,Some(*item),&mut self.points.focus,&mut self.points.restore,&mut self.points.contact,generation)
                            {detail_pick=Some((**item).clone());}
                        }
                    });ui.add_space(gap);
                }
                match footer{
                    Footer::Loading=>w::loading(ui,t,t!("Loading…")),
                    Footer::More(cursor)|Footer::Retry(cursor)=>{
                        let retry=matches!(footer,Footer::Retry(_));
                        ui.vertical_centered(|ui|{
                            if retry{ui.label(w::text(t!("Couldn't load more items"),13.0,t.text));}
                            let label=if retry{t!("Try again")}else{t!("Show more")};
                            let r=list_row(ui,t,label,self.points.focus==Some(Target::More),
                                target_id(ui,generation,Target::More));
                            if turn.visit(ui,&r,Target::More,None,&mut self.points.focus,&mut self.points.restore,&mut self.points.contact,generation){
                                footer_pick=Some((cursor.to_owned(),retry));
                            }
                        });
                    }
                    Footer::Done=>{}
                }
            });
        });
        if self.points.restore.is_none() {
            self.points.restoring_preview=false;self.points.page_restoring=false;
            if !raw_confirm && !confirm && !pointer.held && !pointer.released && pointer.pressed.is_none()
                && !ui.input(|i|i.key_down(egui::Key::Enter)||i.key_down(egui::Key::Space)) {
                self.points.page_confirm_guard=false;
            }
        }
        if let Some(shelf)=shelf_pick{
            self.points.shelf=shelf;self.points.key=None;self.points.retire_view();ui.ctx().request_repaint();
        }else if retry_first{
            self.points.key=None;self.points.retire_view();ui.ctx().request_repaint();
        }else if let Some(item)=detail_pick{
            self.points.preview=Preview::new(&item,generation);
            self.points.contact=None;self.points.painted=None;ui.ctx().request_repaint();
        }else{
            if let Some((cursor,retry))=footer_pick{
                if retry{self.points.pages.pop();}
                if confirm && !pointer.held && !pointer.released && pointer.pressed.is_none()
                    && active && ctx.state.online() {
                    self.points.page_reveal=Some(PageReveal{generation,index:self.points.pages.len(),cursor:cursor.clone(),
                        prior:keys.iter().copied().collect()});
                }
                self.points_more(Some(cursor));
            }
            if pointer.released {self.points.contact=None;}
            if active{self.points.painted=Some(turn.next);}
        }
        if let Some(n)=native && active{
            let detail=self.points.preview.is_some();
            ui.ctx().data_mut(|d|d.insert_temp(native_preview_key(),NativePreviewPaint{scope:n.scope,frame,detail}));
        }
    }

}

fn list_row(ui: &mut Ui, t: &Theme, label: &str, selected: bool,id:egui::Id) -> egui::Response {
    let (_,rect)=ui.allocate_space(vec2(ui.available_width(),28.0));
    let resp=ui.interact(rect,id,Sense::click());
    if selected {
        ui.painter().rect_filled(rect, t.corner_small(), w::active_fill(t));
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, t.corner_small(), t.surface_hover);
    }
    let color = if selected { t.accent } else { t.text };
    ui.painter().text(pos2(rect.left() + 8.0, rect.center().y), Align2::LEFT_CENTER, label, w::font_medium(12.5), color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn card_metrics(width:f32)->(f32,f32,f32){
    let pad=10.0_f32.min(width*0.15);
    let img=(width-2.0*pad).max(1.0);
    (pad,img,pad*2.0+img+96.0)
}
fn reward_card(ui: &mut Ui, t: &Theme, state: &client::State, it: &RewardItem, width: f32,id:egui::Id,focused:bool,now:Option<u64>) -> egui::Response {
    let (pad,img,h)=card_metrics(width);
    let (_,rect)=ui.allocate_space(vec2(width,h));
    let resp=ui.interact(rect,id,Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let fill = if resp.hovered() { t.surface_hover } else { t.surface };
    ui.painter().rect_filled(rect, t.corner_small(), fill);
    ui.painter().rect_stroke(rect,t.corner_small(),Stroke::new(if focused||resp.has_focus(){2.0}else{1.0},
        if focused||resp.has_focus(){t.accent}else{t.border}),egui::StrokeKind::Inside);

    let pic = Rect::from_min_size(rect.min + vec2(pad, pad), vec2(img, img));
    point_reward_preview::paint_art(ui, t, pic, it, false, false);

    let body = Rect::from_min_max(pos2(pic.left(), pic.bottom() + 8.0), pos2(pic.right(), rect.bottom() - pad));
    let mut b = ui.new_child(UiBuilder::new().max_rect(body).layout(Layout::top_down(Align::Min)));
    b.spacing_mut().item_spacing.y = 4.0;
    b.add(egui::Label::new(w::text_semibold(&it.name, 13.5, t.text)).truncate().selectable(false));
    b.add(egui::Label::new(w::text(kind_name(it.class), 11.5, t.text_dim)).truncate().selectable(false));
    b.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        ui.label(w::text_bold(icons::SPARKLE, 12.5, t.accent));
        ui.label(w::text_semibold(point_reward_preview::price(it), 13.0, t.text));
    });

    if let Some(status)=point_reward_preview::sale_window_label(it,now) {
        b.add(egui::Label::new(w::text(status,11.5,t.text_dim)).truncate().selectable(false)).on_hover_text(status);
    }
    if let Some(status) = card_ownership(state, it) {
        b.add(egui::Label::new(w::text(status, 11.5, t.text_dim)).truncate().selectable(false));
    }

    let resp = if it.description.is_empty() { resp } else { resp.on_hover_text(&it.description) };
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::*;


    #[test]
    fn native_points_market_a_b_a_events_retire_preview() {
        use egui::{Color32, Shape, TextureId, epaint::Primitive};
        use extensions::Extension;
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        fn has_brush(shape: &Shape, id: TextureId) -> bool {
            match shape {
                Shape::Rect(rect) => rect.brush.as_ref().is_some_and(|brush| brush.fill_texture_id == id),
                Shape::Vec(shapes) => shapes.iter().any(|shape| has_brush(shape, id)),
                _ => false,
            }
        }

        let account = |country: &str| client::Event::AccountInfo {
            persona_name: "fixture".into(), country: country.into(),
        };
        let wallet = |currency| client::Event::Wallet { balance: 0, currency, pending: 0 };
        let url = "bytes://m33j-market-fixture.gif";
        let mut gif = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
            encoder.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
            for color in [[255, 0, 0, 255], [0, 0, 255, 255]] {
                let mut pixels = image::RgbaImage::from_pixel(16, 9, image::Rgba(color));
                pixels.put_pixel(15, 8, image::Rgba([0, 255, 0, 255]));
                encoder.encode_frame(image::Frame::from_parts(
                    pixels, 0, 0, image::Delay::from_numer_denom_ms(800, 1),
                )).unwrap();
            }
        }

        for (lang, dpr, via_wallet, away) in [
            (i18n::Lang::English, 1.0, false, "de"),
            (i18n::Lang::English, 1.42, false, ""),
            (i18n::Lang::SimplifiedChinese, 1.0, true, "de"),
            (i18n::Lang::SimplifiedChinese, 1.42, false, ""),
        ] {
            crate::builtin::with_language(lang, || {
                let gui = egui::Context::default();
                ui::install_fonts(&gui);
                gui.global_style_mut(|s| s.scroll_animation = egui::style::ScrollAnimation::none());
                gui.include_bytes(url, gif.clone());
                let requests = Arc::new(Mutex::new(Vec::new()));
                let repaint_log = Arc::clone(&requests);
                gui.set_repaint_observer(move |info| repaint_log.lock().unwrap().push(info.delay));

                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                // Never poll this runtime: a real catalog Loading slot is
                // published, but no fixture can perform HTTP or use an account.
                let mut store = Store::new(rt.handle().clone(), gui.clone());
                let mut state = theme_session_fixture(7, 9, 0);
                state.apply(&account("US"));
                if via_wallet { state.apply(&wallet(1)); }
                store.on_navigate("store", Some("points"));
                store.points.balance_scope = Some((7, 9, state.connection_attempt));
                store.points.balance_asked = true;

                let local = local::LocalState::default();
                let theme = Theme::default();
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                let client = client::Client::from_sender(tx);
                let update = |store: &mut Store, state: &mut client::State, event| {
                    state.apply(&event);
                    let mut registry = extensions::Registry::default();
                    let mut actions = Vec::new();
                    let mut cx = Ctx::new(state, &local, &theme, dpr, &client, &mut registry, &mut actions);
                    store.on_event(&event, &mut cx);
                    assert!(actions.is_empty());
                };
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut time = 0.0;
                let mut paint = |store: &mut Store, state: &client::State, input: &[Press]| {
                    requests.lock().unwrap().clear();
                    time += 0.08;
                    let mut raw = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 920.0))),
                        time: Some(time), ..Default::default()
                    };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                    let mut presses = Vec::new();
                    let mut out = gui.run_ui(raw, |ui| {
                        presses = input.iter().map(|&press| (press, false)).collect();
                        Store::route_native_points_input(ui.ctx(), 7, 9, 11, true, false, &mut presses);
                        let mut registry = extensions::Registry::default();
                        let mut actions = Vec::new();
                        let mut cx = Ctx::new(state, &local, &theme, dpr, &client, &mut registry, &mut actions);
                        store.page("store", ui, &mut cx);
                        assert!(actions.is_empty());
                    });
                    let art = textures.with_frame(&mut out, |frame, output| {
                        assert!((output.pixels_per_point - dpr).abs() < 0.001);
                        let mut seen = 0;
                        for p in gui.tessellate(output.shapes.clone(), output.pixels_per_point) {
                            if let Primitive::Mesh(mesh) = p.primitive
                                && let Some(image) = frame.image(mesh.texture_id)
                                && image.size == [16, 9] && image.pixels[143] == Color32::GREEN
                            {
                                assert!(output.shapes.iter().any(|s| has_brush(&s.shape, mesh.texture_id)));
                                seen |= match image.pixels[0] {
                                    Color32::RED => 1,
                                    Color32::BLUE => 2,
                                    other => panic!("unexpected synthetic GIF pixel: {other:?}"),
                                };
                            }
                        }
                        seen
                    });
                    let delays = requests.lock().unwrap();
                    let sale_delay = delays.iter().any(|d| (1000..=1200).contains(&d.as_secs()));
                    let animation_delay = delays.iter().any(|d| (650..=800).contains(&d.as_millis()));
                    (presses, art, sale_delay, animation_delay)
                };
                let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
                let old = RewardItem {
                    defid: 42, app_id: 440, class: class::BACKGROUND, name: "Old market quote".into(),
                    cost: Some(100), available_end: Some(u32::try_from(now + 1200).unwrap()),
                    animated: true, image: url.into(), ..Default::default()
                };
                let fresh = RewardItem {
                    name: "New market quote".into(), cost: Some(350), available_end: None,
                    animated: false, image: String::new(), ..old.clone()
                };
                let target = Target::Item(old.key().unwrap());
                let page = |item: &RewardItem| Load::Ready(Arc::new(RewardPage {
                    items: vec![item.clone()], total: 1, next: None,
                }));

                paint(&mut store, &state, &[]);
                assert_eq!(store.locale.0, "us");
                let old_key = store.points.key.clone().unwrap();
                let old_ready = Arc::downgrade(&store.points.pages[0]);
                *store.points.pages[0].lock().unwrap() = page(&old);
                store.points_more(Some("old-market-cursor".into()));
                let old_pending = Arc::downgrade(&store.points.pages[1]);
                paint(&mut store, &state, &[Press::Move(Dir::Right)]);
                for _ in 0..3 { paint(&mut store, &state, &[]); }
                assert_eq!(store.points.focus, Some(target));
                paint(&mut store, &state, &[Press::A]);
                assert_eq!(store.points.preview.as_ref().map(|p| &p.item), Some(&old));

                let mut old_art = 0;
                let mut animation_timer = false;
                for _ in 0..150 {
                    let (_, art, sale, animation) = paint(&mut store, &state, &[]);
                    assert!(sale, "the old visible catalog really schedules a sale-window repaint");
                    old_art |= art;
                    animation_timer |= animation && art != 0;
                    if old_art == 3 && animation_timer { break; }
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert_eq!(old_art, 3, "both frames of the real local GIF were painted");
                assert!(animation_timer);
                assert!(gui.data(|d| d.get_temp::<NativePreviewPaint>(native_preview_key())).unwrap().detail);
                assert!(store.wish_items.is_none() && store.full_search.is_none() && store.native_shelf.is_none());

                let original = store.points.generation;
                update(&mut store, &mut state, account(if via_wallet { "DE" } else { " us " }));
                assert_eq!(store.points.generation, original, "same effective market");
                // Preserve a pending native A witness, then deliver *both*
                // applied events before the next actual Store paint.
                Store::route_native_points_input(&gui, 7, 9, 11, true, false, &mut vec![(Press::A, false)]);
                assert!(native_frame(&gui).unwrap().confirm);
                update(&mut store, &mut state, if via_wallet { wallet(3) } else { account(away) });
                assert_eq!(store.locale.0, away);
                assert_eq!(store.points.generation, original.wrapping_add(1));
                assert!(store.points.key.is_none() && store.points.pages.is_empty() && store.points.preview.is_none()
                    && store.points.painted.is_none() && store.points.contact.is_none()
                    && store.points.focus.is_none() && store.points.restore.is_none());
                assert!(old_ready.upgrade().is_none() && old_pending.upgrade().is_none());
                assert!(gui.data(|d| d.get_temp::<NativePreviewPaint>(native_preview_key())).is_none());
                let routed = native_frame(&gui).unwrap();
                assert!(routed.active && !routed.restricted && !routed.confirm && !routed.back && routed.dir.is_none());

                update(&mut store, &mut state, if via_wallet { wallet(1) } else { account("US") });
                let returned = store.points.generation;
                assert_eq!(returned, original.wrapping_add(2), "return observed without a paint");
                update(&mut store, &mut state, if via_wallet { wallet(1) } else { account("uS") });
                assert_eq!(store.points.generation, returned);
                assert!(store.points.pages.is_empty(), "the event path must not load the catalog");
                assert!(matches!(gui.try_load_bytes(url),
                    Ok(egui::load::BytesPoll::Ready { bytes, .. }) if &bytes[..] == gif.as_slice()),
                    "shared public bytes were not flushed");

                // An old detail cannot consume B; A on a newly loading view
                // cannot activate any previous cell. The test retains the
                // route when B is forwarded to the launcher.
                let entry = if via_wallet { Press::B } else { Press::A };
                let (left, art, sale, animation) = paint(&mut store, &state, &[entry]);
                assert_eq!(left.contains(&(Press::B, false)), via_wallet);
                assert_eq!(art, 0);
                assert!(!sale && !animation);
                assert!(store.points.preview.is_none());
                assert!(store.points.key.as_ref() == Some(&old_key), "the market key can be identical");
                assert_ne!(store.points.generation, original);
                assert!(matches!(*store.points.pages[0].lock().unwrap(), Load::Loading));

                *store.points.pages[0].lock().unwrap() = page(&fresh);
                let (_, art, sale, animation) = paint(&mut store, &state, &[Press::Move(Dir::Right)]);
                assert_eq!(art, 0);
                assert!(!sale && !animation && store.points.preview.is_none());
                for _ in 0..3 { paint(&mut store, &state, &[]); }
                assert!(store.points.painted.as_ref().unwrap().cells.iter()
                    .any(|cell| cell.target == target && cell.item.as_ref() == Some(&fresh)));
                paint(&mut store, &state, &[Press::A]);
                let preview = store.points.preview.as_ref().unwrap();
                assert_eq!((&preview.item, preview.generation), (&fresh, store.points.generation));
                paint(&mut store, &state, &[]);
                let (left, art, sale, animation) = paint(&mut store, &state, &[Press::B]);
                assert!(left.is_empty() && store.points.preview.is_none());
                assert_eq!(store.points.restore, Some(target));
                assert_eq!(art, 0);
                assert!(!sale && !animation);
                paint(&mut store, &state, &[]);
                assert_eq!(store.points.focus, Some(target));
                assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
            });
        }
    }

    #[test]
    fn w52_points_preview_drops_old_account_epoch_and_failed_ownership_readback() {
        use model::{PointRewardCommunityKey, PointRewardInventoryEntry, ProfileEdit};
        let reward = RewardItem {
            defid: 81, app_id: 440, class: class::AVATAR_FRAME, community_item_type: 7,
            ..Default::default()
        };
        let receipt = |owner, epoch, equipped| client::Event::ProfileEdit(Ok(ProfileEdit {
            startup_movies_owner: owner, startup_movies_epoch: epoch,
            point_reward_inventory: vec![PointRewardInventoryEntry {
                key: PointRewardCommunityKey::new(440, class::AVATAR_FRAME, 7).unwrap(), equipped,
            }],
            ..Default::default()
        }));
        let login = |s: &mut client::State, owner, epoch| {
            s.apply(&client::Event::LoggedIn { steam_id: owner, account: "fixture".into() });
            s.apply(&client::Event::LaunchEpoch { owner, epoch });
            s.apply(&client::Event::Link(client::Link::Online));
        };
        let mut s = client::State::default();
        login(&mut s, 7, 31);
        s.apply(&receipt(7, 31, true));
        assert_eq!(point_reward_readback(&s, &reward), PointRewardReadback::Equipped);
        for different in [
            RewardItem { community_item_type: 81, ..reward.clone() },
            RewardItem { app_id: 441, ..reward.clone() },
            RewardItem { class: class::AVATAR, ..reward.clone() },
        ] {
            assert_eq!(point_reward_readback(&s, &different), PointRewardReadback::Unknown);
        }
        s.apply(&client::Event::Link(client::Link::Offline));
        s.apply(&client::Event::Link(client::Link::Online));
        s.apply(&receipt(7, 31, true));
        assert_eq!(point_reward_readback(&s, &reward), PointRewardReadback::Unknown);
        login(&mut s, 8, 32);
        s.apply(&receipt(7, 31, true));
        assert_eq!(point_reward_readback(&s, &reward), PointRewardReadback::Unknown);
        s.apply(&receipt(8, 32, false));
        assert_eq!(point_reward_readback(&s, &reward), PointRewardReadback::Owned);
        s.apply(&client::Event::ProfileEdit(Err("fixture read failed".into())));
        assert_eq!(point_reward_readback(&s, &reward), PointRewardReadback::Unknown);
    }

    #[test]
    fn m29yd_points_guard_requires_its_own_profile_receipt_not_movie_inventory() {
        use model::{PointRewardInventoryEntry, ProfileEdit, StartupMovieEntry,
            StartupMovieFailure, StartupMovieInventory, StartupMovieTicket};
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 31 });
        state.apply(&client::Event::Link(client::Link::Online));
        let item = RewardItem {
            defid: 81, app_id: 440, class: class::STARTUP_MOVIE,
            community_item_type: 7, ..Default::default()
        };
        let ticket = StartupMovieTicket { owner: 7, epoch: 31, generation: 1 };
        state.apply(&client::Event::StartupMoviesStarted { ticket });
        let entry = StartupMovieEntry::from_owned(model::ProfileItemChoice {
            id: 991, app_id: 440, ..Default::default()
        }, "items/440/clip.mp4", "").unwrap();
        state.apply(&client::Event::StartupMoviesFinished {
            ticket, result: Ok(StartupMovieInventory::from_entries(vec![entry], 1).unwrap()),
        });
        assert!(state.owned_startup_movies().is_some());
        assert!(!state.profile_owned_items_current());
        assert_eq!(point_reward_readback(&state, &item), PointRewardReadback::Unknown);
        state.apply(&client::Event::ProfileEdit(Ok(ProfileEdit {
            startup_movies_owner: 7, startup_movies_epoch: 31,
            point_reward_inventory: vec![PointRewardInventoryEntry {
                key: item.community_key().unwrap(), equipped: false,
            }],
            ..Default::default()
        })));
        let ticket = StartupMovieTicket { generation: 2, ..ticket };
        state.apply(&client::Event::StartupMoviesStarted { ticket });
        state.apply(&client::Event::StartupMoviesFinished {
            ticket, result: Err(StartupMovieFailure::Timeout),
        });
        assert!(state.owned_startup_movies().is_none());
        assert!(state.profile_owned_items_current());
        assert_eq!(point_reward_readback(&state, &item), PointRewardReadback::Owned);
        state.apply(&client::Event::ProfileEdit(Err("synthetic web failure".into())));
        assert!(!state.profile_owned_items_current());
        assert_eq!(point_reward_readback(&state, &item), PointRewardReadback::Unknown);
    }

    #[test]
    fn w53_customization_cards_read_current_positive_ownership_only() {
        use model::{PointRewardInventoryEntry, ProfileEdit};
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 31 });
        state.apply(&client::Event::Link(client::Link::Online));
        let items = [class::KEYBOARD, class::STARTUP_MOVIE, class::AVATAR, class::BACKGROUND, class::MINI_BACKGROUND, class::AVATAR_FRAME, class::PROFILE].map(|class| RewardItem {
            defid: 81, app_id: 440, class, community_item_type: 7, ..Default::default()
        });
        assert!(items.iter().all(|item| card_ownership(&state, item).is_none()));
        state.apply(&client::Event::ProfileEdit(Ok(ProfileEdit {
            startup_movies_owner: 7,
            startup_movies_epoch: 31,
            point_reward_inventory: items.iter().map(|item| PointRewardInventoryEntry {
                key: item.community_key().unwrap(),
                equipped: matches!(item.class,class::AVATAR|class::BACKGROUND|class::AVATAR_FRAME),
            }).collect(),
            ..Default::default()
        })));
        for item in &items {
            assert_eq!(card_ownership(&state,item),Some(if matches!(item.class,class::AVATAR|class::BACKGROUND|class::AVATAR_FRAME){t!("Equipped")}else{t!("Owned")}));
            assert_eq!(card_ownership(&state,&RewardItem{app_id:441,..(*item).clone()}),None);
            let other = RewardItem { community_item_type: 81, ..(*item).clone() };
            assert!(card_ownership(&state, &other).is_none(), "defid is not the community item type");
        }
        state.apply(&client::Event::Link(client::Link::Offline));
        state.apply(&client::Event::Link(client::Link::Online));
        assert!(items.iter().all(|item| card_ownership(&state, item).is_none()));
    }

    fn page(next: &str) -> Page {
        Some(Ok(std::sync::Arc::new(RewardPage { next: Some(next.into()), ..Default::default() })))
    }

    #[test]
    fn w50_points_market_and_transport_a_b_a_retire_catalog_and_old_input() {
        let mut points=Points::default();
        let key=CatalogKey{shelf:Shelf::Game(7),apps:vec![7],owner:9,login:11,connection:Some(12),
            country:"us".into(),language:"english".into(),online:true,native_visit:Some(3)};
        assert!(points.reconcile(key.clone()));
        points.shelf=key.shelf;
        let first=points.generation;
        let pending=std::sync::Arc::new(std::sync::Mutex::new(Load::Loading));
        let late=std::sync::Arc::downgrade(&pending);
        points.pages.push(pending);
        points.painted=Some(Painted{frame:8,generation:first,cells:vec![]});
        points.focus=Some(Target::More);
        points.contact=Some(Contact{target:Target::More,rect:Rect::from_min_size(egui::Pos2::ZERO,vec2(80.0,40.0)),
            origin:egui::Pos2::ZERO,frame:8});
        points.last_frame=Some((egui::ViewportId::ROOT,8));
        points.balance_scope=Some((9,11,Some(12)));points.balance_asked=true;
        // Locale can leave and return without rendering the Points surface.
        points.retire_context(false);points.retire_context(false);
        assert!(points.key.is_none()&&points.painted.is_none()&&points.focus.is_none()
            &&points.contact.is_none()&&points.last_frame.is_none()&&points.pages.is_empty());
        assert!(late.upgrade().is_none(),"old weak page worker cannot populate another market");
        assert!(points.balance_asked,"same-account market change is not a new points balance");
        assert_eq!(points.shelf,Shelf::Game(7));
        assert!(points.reconcile(key.clone()),"A must obtain new catalog even if its visible key matches");
        assert_ne!(points.generation,first);
        let reconnect=CatalogKey{connection:Some(13),..key.clone()};
        assert!(points.reconcile(reconnect));
        let generation=points.generation;
        // A Link Offline/Online cycle may be delivered before the next draw.
        points.retire_context(true);
        assert!(points.balance_scope.is_none()&&!points.balance_asked);
        assert!(points.reconcile(key));
        assert_ne!(points.generation,generation);
    }

    fn theme_session_fixture(owner:model::SteamId,epoch:u64,floor:u64)->client::State {
        let mut state=client::State::default();
        if floor==0 { state.apply(&client::Event::Connecting); }
        else { state.apply(&client::Event::ConnectingScoped{attempt:floor}); }
        state.apply(&client::Event::LoggedIn{steam_id:owner,account:"fixture".into()});
        assert_eq!(state.connection_attempt,None);
        state.apply(&client::Event::LaunchEpoch{owner,epoch});
        state.apply(&client::Event::Link(client::Link::Online));
        assert_eq!(Store::native_theme_points_session(&state),Some((owner,epoch,floor)));
        state
    }

    #[test]
    fn w52_theme_entry_exact_scope_connection_and_one_shot_shelf() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0,480.0));
        let mut points = Points::default();
        let legacy=theme_session_fixture(7,9,0);
        let scoped=theme_session_fixture(7,9,13);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(screen), ..Default::default() }, |ui| {
            let ctx=ui.ctx();
            Store::route_native_theme_points_entry(ctx,7,9,0,11,false);
            let native=native_frame(ctx).unwrap();
            assert!(!native.confirm && native.dir.is_none());
            let entry=take_theme_entry(ctx,native,Store::native_theme_points_session(&legacy));
            assert_eq!(entry,Some(Shelf::Kind(class::KEYBOARD)));
            assert!(points.choose_theme_entry(Some((native.scope,0)),entry));
            assert_eq!(points.shelf,Shelf::Kind(class::KEYBOARD));
            assert_eq!(take_theme_entry(ctx,native,Store::native_theme_points_session(&legacy)),None);
            points.shelf=Shelf::Kind(class::AVATAR);
            assert!(!points.choose_theme_entry(Some((native.scope,0)),None));
            assert_eq!(points.shelf,Shelf::Kind(class::AVATAR),"do not reselect the entry after user navigation");
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(screen), ..Default::default() }, |ui| {
            let ctx=ui.ctx();
            Store::route_native_points_input(ctx,7,9,12,true,false,&mut Vec::new());
            let ordinary=native_frame(ctx).unwrap();
            assert!(!points.choose_theme_entry(Some((ordinary.scope,0)),None));
            assert_eq!(points.shelf,Shelf::Featured,"ordinary Points visit does not inherit a Settings category");
            Store::route_native_theme_points_entry(ctx,7,9,13,14,true);
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(screen), ..Default::default() }, |ui| {
            let ctx=ui.ctx();
            Store::route_native_points_input(ctx,7,9,14,true,false,&mut Vec::new());
            let native=native_frame(ctx).unwrap();
            let entry=take_theme_entry(ctx,native,Store::native_theme_points_session(&scoped));
            assert_eq!(entry,Some(Shelf::Kind(class::STARTUP_MOVIE)));
            assert!(points.choose_theme_entry(Some((native.scope,13)),entry));
            assert!(!points.choose_theme_entry(Some((native.scope,14)),None));
            assert_eq!(points.shelf,Shelf::Featured,"same visit on new transport cannot retain entry");
            points.retire_context(true);
            assert_eq!(points.shelf,Shelf::Featured);
            assert!(points.theme_visit.is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_theme_entry_denial_reconnect_offline_back_and_generation_retire() {
        let state=theme_session_fixture(7,9,13);
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(640.0,480.0));
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let ctx=ui.ctx();
            Store::route_native_theme_points_entry(ctx,7,9,13,11,false);
            Store::route_native_points_input(ctx,7,9,11,true,true,&mut Vec::new());
            let blocked=native_frame(ctx).unwrap();
            assert!(blocked.restricted);
            assert_eq!(take_theme_entry(ctx,blocked,Store::native_theme_points_session(&state)),None);
            for (owner,login,visit) in [(8,9,11),(7,10,11),(7,9,12)] {
                Store::route_native_theme_points_entry(ctx,7,9,13,11,false);
                Store::route_native_points_input(ctx,owner,login,visit,true,false,&mut Vec::new());
                assert_eq!(take_theme_entry(ctx,native_frame(ctx).unwrap(),Store::native_theme_points_session(&state)),None);
            }
            Store::route_native_theme_points_entry(ctx,7,9,13,11,false);
            assert_eq!(take_theme_entry(ctx,native_frame(ctx).unwrap(),Some((7,9,14))),None);
            Store::route_native_theme_points_entry(ctx,7,9,13,11,false);
            assert_eq!(take_theme_entry(ctx,native_frame(ctx).unwrap(),None),None);
            Store::route_native_theme_points_entry(ctx,7,9,13,11,false);
            let mut back=vec![(Press::B,false)];
            Store::route_native_points_input(ctx,7,9,11,true,false,&mut back);
            assert_eq!(back,[(Press::B,false)]);
            assert_eq!(take_theme_entry(ctx,native_frame(ctx).unwrap(),Store::native_theme_points_session(&state)),None);
            let native=native_frame(ctx).unwrap();
            let entry=NativeThemeEntry{scope:native.scope,connection_floor:13,shelf:Shelf::Kind(class::KEYBOARD),frame:1};
            assert!(advance_theme_entry(entry,native.scope,3,true).is_none());
            assert!(advance_theme_entry(entry,native.scope,2,false).is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_theme_entry_real_reconnect_gap_and_late_shelf_reply_are_retired() {
        use client::Event;
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut state=theme_session_fixture(7,9,0);
        let mut points=Points::default();
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
            let ctx=ui.ctx();
            Store::route_native_theme_points_entry(ctx,7,9,0,11,false);
            let native=native_frame(ctx).unwrap();
            let entry=take_theme_entry(ctx,native,Store::native_theme_points_session(&state));
            assert!(points.choose_theme_entry(Some((native.scope,0)),entry));
            assert_eq!(points.shelf,Shelf::Kind(class::KEYBOARD));
            let first=CatalogKey{shelf:points.shelf,apps:vec![],owner:7,login:9,
                connection:Some(0),country:"XX".into(),language:"fixture".into(),online:true,native_visit:Some(11)};
            assert!(points.reconcile(first));
            let generation=points.generation;
            let old=std::sync::Arc::new(std::sync::Mutex::new(Load::Loading));
            let stale=std::sync::Arc::downgrade(&old);
            points.pages.push(old);
            // Begin another genuine command receipt but invalidate the
            // authenticated transport before it can paint or dispatch.
            Store::route_native_theme_points_entry(ctx,7,9,0,12,true);
            state.apply(&Event::LoggedIn{steam_id:7,account:"fixture".into()});
            assert_eq!(state.connection_attempt,None);
            assert!(Store::native_theme_points_session(&state).is_none());
            state.apply(&Event::LaunchEpoch{owner:7,epoch:9}); // late old reply
            state.apply(&Event::Link(client::Link::Online));
            assert!(Store::native_theme_points_session(&state).is_none());
            let native=native_frame(ctx).unwrap();
            assert_eq!(take_theme_entry(ctx,native,Store::native_theme_points_session(&state)),None);
            points.retire_context(true);
            assert!(stale.upgrade().is_none() && points.pages.is_empty());
            assert_ne!(points.generation,generation);
            assert_eq!(points.shelf,Shelf::Featured);
            state.apply(&Event::LaunchEpoch{owner:7,epoch:10});
            assert_eq!(Store::native_theme_points_session(&state),Some((7,10,0)));
            assert_eq!(take_theme_entry(ctx,native,Store::native_theme_points_session(&state)),None);
            Store::route_native_theme_points_entry(ctx,7,10,0,13,true);
            let current=native_frame(ctx).unwrap();
            assert!(!current.confirm && current.dir.is_none());
            let entry=take_theme_entry(ctx,current,Store::native_theme_points_session(&state));
            assert!(points.choose_theme_entry(Some((current.scope,0)),entry));
            assert_eq!(points.shelf,Shelf::Kind(class::STARTUP_MOVIE));
            state.apply(&Event::Link(client::Link::Offline));
            state.apply(&Event::Link(client::Link::Online));
            assert!(Store::native_theme_points_session(&state).is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w49_native_points_child_back_and_family_scope_do_not_replay() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen=egui::Rect::from_min_size(egui::Pos2::ZERO,vec2(640.0,480.0));
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let ctx=ui.ctx();let mut p=vec![(Press::A,false)];
            Store::route_native_points_input(ctx,7,9,11,true,false,&mut p);
            assert!(p.is_empty());
            let n=native_frame(ctx).unwrap();assert!(n.confirm&&!n.back);
            ctx.data_mut(|d|d.insert_temp(native_preview_key(),NativePreviewPaint{scope:n.scope,frame:n.frame,detail:true}));
        });
        textures.finish(&mut out);
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let ctx=ui.ctx();let mut p=vec![(Press::B,false),(Press::A,false),(Press::Move(Dir::Right),false)];
            Store::route_native_points_input(ctx,7,9,11,true,false,&mut p);
            let n=native_frame(ctx).unwrap();assert!(n.back&&!n.confirm&&n.dir.is_none());assert!(p.is_empty());
            ctx.data_mut(|d|d.insert_temp(native_preview_key(),NativePreviewPaint{scope:n.scope,frame:n.frame,detail:false}));
        });
        textures.finish(&mut out);
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let ctx=ui.ctx();let mut p=vec![(Press::B,false)];
            Store::route_native_points_input(ctx,7,9,11,true,false,&mut p);
            assert_eq!(p,[(Press::B,false)]);assert!(!native_frame(ctx).unwrap().back);
            let n=native_frame(ctx).unwrap();
            ctx.data_mut(|d|d.insert_temp(native_preview_key(),NativePreviewPaint{scope:n.scope,frame:n.frame,detail:true}));
        });
        textures.finish(&mut out);
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let ctx=ui.ctx();let mut p=vec![(Press::B,false),(Press::A,false)];
            Store::route_native_points_input(ctx,7,10,11,true,true,&mut p);
            assert_eq!(p,[(Press::B,false)]);
            assert!(Store::native_points_restricted(ctx)&&!Store::native_points_allowed(ctx));
            assert!(!native_frame(ctx).unwrap().back);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w49_catalog_identity_conflict_and_scroll_shape_fail_closed() {
        let item=RewardItem {defid:7,app_id:440,class:class::STARTUP_MOVIE,cost:Some(100),..Default::default()};
        let next=RewardItem {defid:8,..item.clone()};
        let mut changed=item.clone();changed.cost=Some(0);
        let pg=|items|Some(Ok(std::sync::Arc::new(RewardPage{items,..Default::default()})));
        let pages=vec![pg(vec![item.clone(),next.clone()]),pg(vec![item.clone()])];
        let keys=current_items(&pages).iter().filter_map(|i|i.key()).collect::<Vec<_>>();
        assert_eq!(keys,[item.key().unwrap(),next.key().unwrap()]);
        let conflicting=vec![pg(vec![item.clone(),next.clone()]),pg(vec![changed.clone()])];
        assert_eq!(current_items(&conflicting).iter().filter_map(|item|item.key()).collect::<Vec<_>>(),vec![next.key().unwrap()]);
        let first=Target::Item(keys[0]);let second=Target::Item(keys[1]);
        assert_eq!(move_target(first,Dir::Right,&keys,2,Shelf::Featured,true),Some(second));
        assert_eq!(move_target(second,Dir::Down,&keys,2,Shelf::Featured,true),Some(Target::More));
        assert_eq!(move_target(Target::More,Dir::Up,&keys,2,Shelf::Featured,true),Some(second));
        let rect=Rect::from_min_size(egui::Pos2::ZERO,vec2(100.0,120.0));
        let old=Painted{frame:7,generation:3,cells:vec![Cell{target:first,rect,item:Some(item.clone())}]};
        let current=Painted{frame:8,generation:3,cells:Vec::new()};
        assert!(stable_cell(Some(&old),&current,&Cell{target:first,rect,item:Some(item.clone())}));
        assert!(!stable_cell(Some(&old),&current,&Cell{target:first,rect:rect.translate(vec2(0.0,12.0)),item:Some(item.clone())}));
        assert!(!stable_cell(Some(&old),&current,&Cell{target:first,rect,item:Some(changed)}));
        let global=RewardItem{app_id:0,defid:99,..item.clone()};
        assert_eq!(shop_url(&global),"https://store.steampowered.com/points/shop");
        assert_eq!(shop_url(&item),"https://store.steampowered.com/points/shop/app/440");
        assert!(!shop_url(&next).contains("/reward/"));
    }

    #[test]
    fn w52_reward_return_restores_identity_and_retires_old_contact() {
        let mut points = Points::default();
        let a = RewardItem { defid: 41, class: class::STICKER, ..Default::default() };
        let mut a_requoted = a.clone();
        a_requoted.cost = Some(99);
        let b = RewardItem { defid: 42, ..a.clone() };
        let opener = a.key().unwrap();
        points.shelf = Shelf::Game(7);
        points.preview = Preview::new(&a, 0);
        points.contact = Some(Contact { target: Target::Item(opener), rect: Rect::NOTHING,
            origin: egui::Pos2::ZERO, frame: 8 });
        points.return_from_preview(opener, &[&b, &a_requoted]);
        assert!(points.preview.is_none() && points.contact.is_none() && points.restoring_preview);
        assert_eq!(points.focus, Some(Target::Item(opener)), "reordered/repriced opener retains its identity");
        assert_eq!(points.focus, points.restore);
        points.preview = Preview::new(&a, 0);
        points.return_from_preview(opener, &[&b]);
        assert_eq!(points.restore, Some(Target::Shelf(Shelf::Featured)), "missing opener must not target its replacement");
        points.retire_view();
        assert!(!points.restoring_preview && points.focus.is_none());
    }

    #[test]
    fn catalog_empty_page_can_continue_and_failed_page_retains_cursor() {
        let mut pages = vec![page("cursor-a")];
        assert_eq!(page_footer(&pages), Footer::More("cursor-a"));
        pages.push(None);
        assert_eq!(page_footer(&pages), Footer::Loading);
        pages[1] = Some(Err("sample".into()));
        assert_eq!(page_footer(&pages), Footer::Retry("cursor-a"));
        assert_eq!(pages.len(), 2);
        pages[1] = page("cursor-b");
        pages.push(page("cursor-a"));
        assert_eq!(page_footer(&pages), Footer::Done);
        assert_eq!(page_footer(&[page("  ")]), Footer::Done);
        assert_eq!(page_footer(&[Some(Err("first".into()))]), Footer::Done);
    }

    #[test]
    fn w53_more_handoff_reveals_first_new_card_once_and_requires_fresh_confirm() {
        let item=|defid|RewardItem{defid,app_id:440,class:class::BACKGROUND,
            name:format!("Synthetic long reward {defid} with a readable caption"),..Default::default()};
        let make_page=|items:Vec<RewardItem>, next:Option<&str>| Some(Ok(std::sync::Arc::new(
            RewardPage{items,next:next.map(str::to_owned),..Default::default()})));
        let first=(1..=24).map(item).collect::<Vec<_>>();
        let old_keys=first.iter().filter_map(RewardItem::key).collect::<HashSet<_>>();
        let start=|points:&mut Points,index,cursor:&str,prior:HashSet<RewardKey>| {
            points.focus=Some(Target::More);
            points.page_reveal=Some(PageReveal{generation:points.generation,index,cursor:cursor.into(),prior});
        };
        let mut points=Points::default(); points.generation=5;
        start(&mut points,1,"second",old_keys.clone());
        let mut pages=vec![make_page(first.clone(),Some("second")),None];
        points.finish_page_reveal(&pages,&first.iter().filter_map(RewardItem::key).collect::<Vec<_>>(),true);
        assert!(points.page_reveal.is_some()&&points.restore.is_none());
        pages[1]=make_page(vec![item(24),item(25),item(26)],Some("third"));
        let keys=current_items(&pages).iter().filter_map(|item|item.key()).collect::<Vec<_>>();
        points.finish_page_reveal(&pages,&keys,true);
        let new=item(25);
        let target=Target::Item(new.key().unwrap());
        assert_eq!(points.focus,Some(target));assert_eq!(points.restore,Some(target));
        assert!(points.page_reveal.is_none()&&points.page_confirm_guard&&points.page_restoring);
        points.finish_page_reveal(&pages,&keys,true);
        assert_eq!(points.restore,Some(target),"same receipt only hands off once");

        // Actual reward card, scroll request and stable painted-cell guard.
        let ctx=egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures=crate::test_textures::FrameTextures::default();
        let theme=Theme::default();
        let state=client::State::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(480.0,420.0));
        let mut neutral_painted=false;
        let mut fresh_open=false;
        for n in 0..40 {
            let old_confirm=n<2 || neutral_painted;
            let mut clicked=false;
            let mut visible=false;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(n as f64*0.2),..Default::default()},|ui|{
                let generation=points.generation;
                let mut turn=Turn{active:true,confirm:old_confirm,dir:None,pointer:Pointer{pressed:None,pos:None,held:false,released:false},
                    old:points.painted.clone(),next:Painted{frame:ui.ctx().cumulative_frame_nr(),generation,cells:vec![]},
                    spent:false,restoring_preview:points.page_restoring||points.page_confirm_guard};
                egui::ScrollArea::vertical().id_salt("w53-points-more").max_height(360.0).show(ui,|ui|{
                    ui.add_space(900.0);
                    let r=reward_card(ui,&theme,&state,&new,160.0,target_id(ui,generation,target),true,Some(200));
                    visible=ui.clip_rect().contains_rect(r.rect);
                    clicked=turn.visit(ui,&r,target,Some(&new),&mut points.focus,&mut points.restore,&mut points.contact,generation);
                });
                points.painted=Some(turn.next);
                if points.restore.is_none(){
                    points.page_restoring=false;
                    if !old_confirm{points.page_confirm_guard=false;}
                }
            });
            textures.finish(&mut out);
            if visible {
                fn label(s:&egui::Shape,text:&str)->bool { match s {
                    egui::Shape::Text(t)=>t.galley.text()==text,
                    egui::Shape::Vec(shapes)=>shapes.iter().any(|s|label(s,text)),
                    _=>false,
                }}
                assert!(out.shapes.iter().any(|s|s.clip_rect.intersect(screen).is_positive()&&label(&s.shape,&new.name)));
            }
            if !neutral_painted {
                assert!(!clicked,"old confirmation must not open even when new card appears");
                neutral_painted=visible&&!old_confirm;
            } else if clicked {fresh_open=true;break;}
        }
        assert!(neutral_painted&&fresh_open,"real reveal and later fresh press");

        // Overlap-only page: continue at new legal More, then retry same cursor.
        start(&mut points,2,"third",keys.iter().copied().collect());
        pages.push(make_page(vec![item(26)],Some("fourth")));
        points.finish_page_reveal(&pages,&keys,true);
        assert_eq!(points.restore,Some(Target::More));
        start(&mut points,3,"fourth",keys.iter().copied().collect());
        pages.push(Some(Err("synthetic page failure".into())));
        points.finish_page_reveal(&pages,&keys,true);
        assert_eq!(points.restore,Some(Target::More));
        assert_eq!(page_footer(&pages),Footer::Retry("fourth"));

        // Scroll/changed generation/wrong cursor: no asynchronous focus takeover.
        points.cancel_page_reveal();
        start(&mut points,3,"wrong",keys.iter().copied().collect());
        points.finish_page_reveal(&pages,&keys,true);
        assert!(points.page_reveal.is_none()&&points.restore.is_none());
        start(&mut points,3,"fourth",keys.iter().copied().collect());
        points.finish_page_reveal(&pages,&keys,false);
        assert!(points.page_reveal.is_none()&&points.restore.is_none());
        start(&mut points,3,"fourth",keys.iter().copied().collect());
        points.generation+=1;
        points.finish_page_reveal(&pages,&keys,true);
        assert!(points.page_reveal.is_none()&&points.restore.is_none());
    }

    #[test]
    fn catalog_game_filter_is_deterministic_before_truncation() {
        let ids = (1..=60).rev().chain([1, 2]).collect();
        assert_eq!(canonical_apps(ids), (1..=50).collect::<Vec<AppId>>());
    }
}
