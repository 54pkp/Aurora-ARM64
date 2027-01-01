//! Store: filtered browsing, wishlist (sort, filter, list/grid, drag & rank reorder),
//! cart (with gifting), and price history.
//! Enriched rows, Clear (n) filter header, skeleton placeholders, and wishlist
//! rank reordering adapted from upstream work by `madonchik123` (PR #68, #74, #108, #116).

use super::{Load, Shared, Store, View};
use client::Command;
use egui::{Align, Align2, Color32, Layout, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::Ctx;
use i18n::t;
use model::{AppId, SteamId};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use store::query::{Filters, QueryItem, Sort};
use ui::{Theme, icons, widgets as w};

/// Popular tags offered as quick filters (Steam tag ids).
const TAGS: &[u32] = &[19, 21, 122, 9, 597, 599, 492, 1664, 1667, 1774, 1695, 3810, 1662, 4182, 3859, 1685, 701, 699, 1742, 3964, 128, 3871];

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum WishSort {
    #[default]
    Rank,
    Discount,
    PriceLow,
    PriceHigh,
    Name,
    Released,
    Reviews,
}

impl WishSort {
    const ALL: [WishSort; 7] = [
        WishSort::Rank,
        WishSort::Discount,
        WishSort::PriceLow,
        WishSort::PriceHigh,
        WishSort::Name,
        WishSort::Released,
        WishSort::Reviews,
    ];

    fn label(self) -> String {
        match self {
            WishSort::Rank => {
                if i18n::language() == i18n::Lang::SimplifiedChinese {
                    "您的排序".to_string()
                } else {
                    i18n::tr_dyn("Your rank")
                }
            }
            WishSort::Discount => i18n::tr_dyn("Discount"),
            WishSort::PriceLow => i18n::tr_dyn("Price: low to high"),
            WishSort::PriceHigh => i18n::tr_dyn("Price: high to low"),
            WishSort::Name => i18n::tr_dyn("Name"),
            WishSort::Released => i18n::tr_dyn("Release date"),
            WishSort::Reviews => i18n::tr_dyn("Reviews"),
        }
    }
}

fn wishlist_platform_label(platform: u8) -> String {
    match platform {
        1 => i18n::tr_dyn("Windows"),
        2 => i18n::tr_dyn("macOS"),
        3 => i18n::tr_dyn("Linux"),
        0 | _ => {
            if i18n::language() == i18n::Lang::SimplifiedChinese {
                "不限平台".to_string()
            } else {
                i18n::tr_dyn("Any platform")
            }
        }
    }
}

#[derive(Default)]
pub struct WishView {
    pub sort: WishSort,
    pub grid: bool,
    pub query: String,
    /// 0 = Any, 1 = Windows, 2 = macOS, 3 = Linux.
    pub platform: u8,
    /// Max price in cents.
    pub max_price: Option<u64>,
    pub on_sale: bool,
    /// Rows can be dragged and renumbered (sorted by "Your rank", as a list).
    reorderable: bool,
    /// The game being dragged.
    drag: Option<AppId>,
    /// This frame's rows: (game, rank from 0, row rect) for drop targeting.
    rows: Vec<(AppId, usize, Rect)>,
    /// Inline rank editor: (game, text, just opened: autofocus once).
    rank_edit: Option<(AppId, String, bool)>,
    /// Optimistic order while Steam saves a move (and local order in `--demo`).
    pub pending: Option<Vec<AppId>>,
    /// A local heart click has been sent but Saving has not reached the UI yet.
    pub(super) heart_pending: bool,
}

impl WishView {
    pub(super) fn cancel_edit(&mut self) {
        self.heart_pending = false;
        self.cancel_ranking();
    }

    fn cancel_ranking(&mut self) {
        self.drag = None;
        self.rank_edit = None;
        self.rows.clear();
        self.reorderable = false;
    }
}

// Store::reset_locale_cache retires metadata workers, but a gift picker and
// its per-friend results may otherwise survive that reset.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CartRegion {
    owner: SteamId,
    launch_epoch: u64,
    country: String,
    currency: Option<i32>,
}

impl CartRegion {
    fn current(ctx: &Ctx, country: &str) -> Self {
        Self { owner: ctx.state.steam_id, launch_epoch: ctx.state.launch_epoch,
            country: country.to_owned(), currency: ctx.state.wallet.map(|w| w.1) }
    }
}

pub struct Gift {
    ticket: std::sync::Arc<()>,
    first_paint: bool,
    source: Option<egui::Id>,
    region: CartRegion,
    pub app: AppId,
    pub package: u32,
    pub name: String,
    pub to: Option<SteamId>,
    /// The cart line this picks a friend for (None: add a new gift copy).
    pub line: Option<u64>,
    /// Filter for the friend list.
    pub search: String,
    /// Region checks per friend ("can Steam deliver this gift to them?").
    pub checks: std::collections::HashMap<SteamId, Shared<store::gift::GiftCheck>>,
}

pub(super) fn snapshot<T: Clone>(slot: &Shared<T>) -> Option<Result<T, String>> {
    match &*slot.lock().unwrap() {
        Load::Loading => None,
        Load::Ready(v) => Some(Ok(v.clone())),
        Load::Failed(e) => Some(Err(e.clone())),
    }
}

/// Pre-confirmation boundary notice shown before handing off to an external
/// Steam checkout, wallet, or redeem page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExternalPurchaseNotice {
    pub region_currency: String,
    pub regional_restriction: &'static str,
    pub fee_and_browser_boundary: &'static str,
}

// MIT SteamInRust 80754ac6 + efe5e1d0 (2026 SteamInRust contributors).
// A local price scan has an opaque advancing offset, not a filtered total.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PageRest {
    pub(super) total: Option<u64>,
    pub(super) next_start: Option<u32>,
}

impl PageRest {
    pub(super) fn query_page(page: store::query::QueryPage) -> (Vec<QueryItem>, Self) {
        (page.items, Self { total: page.store_total, next_start: page.next_start })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct BrowsePriceScope {
    owner: model::SteamId,
    country: String,
    currency: i32,
}

impl BrowsePriceScope {
    pub(super) fn resolve(
        owner: model::SteamId, country: &str, market: &str, currency: Option<i32>,
    ) -> Option<Self> {
        let currency = currency?;
        let country = country.trim();
        if owner == 0 || country.is_empty() || !market.eq_ignore_ascii_case(country)
            || model::currency(currency).0.is_empty()
        {
            return None;
        }
        Some(Self { owner, country: country.to_ascii_lowercase(), currency })
    }

    fn code(&self) -> &'static str {
        model::currency(self.currency).0
    }
}

/// Only the four public, already-supported Steam query sections.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum NativeShelf { TopSellers, Specials, NewReleases, ComingSoon }

impl NativeShelf {
    pub(crate) const ALL: [Self;4] = [Self::TopSellers,Self::Specials,Self::NewReleases,Self::ComingSoon];
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::TopSellers=>"top_sellers", Self::Specials=>"specials",
            Self::NewReleases=>"new_releases", Self::ComingSoon=>"coming_soon",
        }
    }
    pub(crate) fn from_key(key:&str)->Option<Self> {
        Self::ALL.into_iter().find(|kind|kind.key()==key)
    }
    pub(crate) fn title(self)->String {
        i18n::tr_dyn(section_query(self.key()).expect("typed section").0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NativeShelfScope {
    owner: SteamId,
    login: u64,
    locale: (String,String),
    account_region: String,
    wallet_currency: Option<i32>,
    price: Option<BrowsePriceScope>,
    platform: u8,
    hidden: Vec<u32>,
    epoch: u64,
    access_generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NativeShelfStamp {
    scope: NativeShelfScope,
    kind: NativeShelf,
    visit: u64,
    request: u64,
    start: u32,
    limit: Option<u32>,
}

#[derive(Clone)]
pub(crate) struct NativeShelfPage {
    pub(crate) stamp: NativeShelfStamp,
    pub(crate) page: usize,
    pub(crate) limit: Option<u32>,
    pub(crate) currency: Option<&'static str>,
    pub(crate) previous: bool,
    pub(crate) next: bool,
    pub(crate) status: NativeShelfStatus,
}

#[derive(Clone)]
pub(crate) struct NativeShelfCard {
    pub(crate) item: store::Item,
    pub(crate) price_label: Option<String>,
    pub(crate) discount: Option<u8>,
}

#[derive(Clone)]
pub(crate) enum NativeShelfStatus {
    Loading,
    Failed,
    Ready {
        items: Vec<NativeShelfCard>,
        classification: NativeShelfClassification,
        total: Option<u64>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeShelfClassification {
    Complete,
    Checking,
    Unavailable { can_retry: bool },
}

#[derive(Clone, Copy)]
pub(crate) enum NativeShelfAction {
    Price(Option<u32>), Previous, Next, Retry, RetryRatings, Open(AppId),
}

const SHELF_RATINGS_RETRY_DELAY: Duration = Duration::from_millis(450);

pub(super) type NativeShelfRatingsWorker = (Shared<HashMap<AppId, Vec<u32>>>, tokio::task::AbortHandle);

/// Owned by this scope, visit, source query and cursor. The worker has a weak
/// destination and is aborted on retirement. Neither omissions nor errors are
/// descriptor evidence, and neither can trigger a new worker on paint.
#[derive(Default)]
struct NativeShelfRatings {
    worker: Option<NativeShelfRatingsWorker>,
    known: HashMap<AppId, Vec<u32>>,
    retry_at: Option<Instant>,
    fresh_retry: bool,
}

impl NativeShelfRatings {
    fn observe(&mut self, now: Instant) {
        let result = self.worker.as_ref().and_then(|(slot, _)| snapshot(slot));
        if let Some(result) = result {
            self.worker = None;
            if let Ok(received) = result {
                self.known.extend(received);
            }
            self.retry_at = Some(now + SHELF_RATINGS_RETRY_DELAY);
        }
    }
}

impl Drop for NativeShelfRatings {
    fn drop(&mut self) {
        if let Some((_, abort)) = self.worker.take() {
            abort.abort();
        }
    }
}

pub(super) struct NativeShelfRead {
    scope: NativeShelfScope,
    kind: NativeShelf,
    visit: u64,
    limit: Option<u32>,
    starts: Vec<u32>,
    page: usize,
    request: u64,
    slot: Option<(Shared<std::sync::Arc<(Vec<QueryItem>,PageRest)>>,tokio::task::AbortHandle)>,
    ratings: NativeShelfRatings,
}

impl Drop for NativeShelfRead {
    fn drop(&mut self) { self.retire_worker(); }
}

impl NativeShelfRead {
    fn new(scope:NativeShelfScope,kind:NativeShelf,visit:u64)->Self {
        Self {scope,kind,visit,limit:None,starts:vec![0],page:0,request:0,slot:None,
            ratings:NativeShelfRatings::default()}
    }
    fn start(&self)->u32 { self.starts[self.page] }
    fn stamp(&self)->NativeShelfStamp {
        NativeShelfStamp {scope:self.scope.clone(),kind:self.kind,visit:self.visit,
            request:self.request,start:self.start(),limit:self.limit}
    }
    fn retire_worker(&mut self) {
        if let Some((_,abort))=self.slot.take(){abort.abort();}
        self.request=0;
        self.ratings=NativeShelfRatings::default();
    }
    fn result(&self)->Option<Result<std::sync::Arc<(Vec<QueryItem>,PageRest)>,String>> {
        self.slot.as_ref().and_then(|(slot,_)|snapshot(slot))
    }
    fn next_cursor(&self)->Option<u32> {
        self.result()?.ok()?.1.next_start.filter(|next|*next>self.start())
    }
    fn replace_price(&mut self,limit:Option<u32>)->bool {
        if limit==self.limit || limit.is_some_and(|v| ![500,1000,2000,4000].contains(&v) || self.scope.price.is_none()) {return false;}
        self.limit=limit;
        self.starts=vec![0];
        self.page=0;
        self.retire_worker();
        true
    }
    fn advance(&mut self, next: u32)->bool {
        if next<=self.start(){return false;}
        self.starts.truncate(self.page+1);
        self.starts.push(next);
        self.page+=1;
        self.retire_worker();
        true
    }
    fn previous(&mut self)->bool {
        if self.page==0 {return false;}
        self.page-=1;
        self.retire_worker();
        true
    }
}

/// Native shelf and wishlist share one read-only query receipt. Keep the
/// provider's literal paid label (ambiguous currency symbols are not guessed),
/// never turn absent/contradictory pricing into Free or a detached promotion.
pub(crate) fn native_query_offer(it: &QueryItem) -> Option<(String, u8)> {
    native_query_offer_at(it, offer_clock())
}

fn offer_clock() -> Option<std::time::Duration> {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()
}

fn native_query_offer_at(it: &QueryItem, now: Option<std::time::Duration>) -> Option<(String, u8)> {
    let price = &it.price;
    // A lapsed quote cannot certify either the old net amount or a regular
    // price. Even a timed zero-price promotion becomes unknown, not Free.
    if it.discount_ends != 0 && now.is_none_or(|now| now.as_secs() >= it.discount_ends) {
        return None;
    }
    if it.coming_soon || price.discount > 100
        || price.final_.is_some_and(|n| i64::try_from(n).is_err()) { return None; }
    let formatted = it.formatted_price.as_deref().map(str::trim).filter(|text| !text.is_empty());
    let raw_free = formatted.is_some_and(|text| crate::builtin::free_price_key(text).is_some());
    if formatted.is_some_and(|text| !raw_free && !text.bytes().any(|byte| byte.is_ascii_digit())) {
        return None;
    }
    if price.final_ == Some(0) && formatted.is_some_and(|text|
        !raw_free && text.bytes().any(|byte| matches!(byte, b'1'..=b'9'))) {
        return None;
    }
    let currency_valid = price.currency.len() == 3
        && price.currency.bytes().all(|byte| byte.is_ascii_uppercase());
    let package = it.package_id.is_some_and(|id| id != 0);
    if it.is_free {
        return (price.discount == 0 && price.final_.is_none_or(|n| n == 0))
            .then(|| (t!("Free").to_owned(), 0));
    }
    if raw_free && price.final_.is_some_and(|n| n > 0) { return None; }
    if (price.final_ == Some(0) && (package || raw_free || currency_valid
        || formatted.is_some_and(|text| text.bytes().any(|byte| byte.is_ascii_digit()))))
        || (raw_free && price.final_.is_none())
    {
        return (price.discount == 0 || price.discount == 100)
            .then(|| (t!("Free").to_owned(), price.discount));
    }
    if price.discount == 100 { return None; }
    let label = match formatted {
        // Non-price captions such as "Unavailable" must not certify a sale.
        Some(label) if label.bytes().any(|byte| byte.is_ascii_digit()) => label.to_owned(),
        Some(_) => return None,
        None if currency_valid => store::Price::format(price.final_.filter(|n| *n > 0)?, &price.currency),
        None => return None,
    };
    Some((label, price.discount))
}

// Even a source-side surprise must not show a non-discounted "Special" or
// a paid price that doesn't prove the current currency and ceiling.
fn native_shelf_item_allowed(item:&QueryItem,kind:NativeShelf,limit:Option<u32>,
    currency:Option<&str>,offer:Option<&(String,u8)>)->bool {
    if item.app_id==0 || (kind==NativeShelf::Specials
        && !offer.is_some_and(|(_, discount)| *discount > 0))
        || (kind==NativeShelf::ComingSoon && !item.coming_soon) {return false;}
    let Some(max)=limit else {return true;};
    if offer.is_none() {return false;}
    let Some(code)=currency else {return false;};
    if item.coming_soon {return false;}
    if item.is_free {return item.price.final_.is_none_or(|n|n==0);}
    let purchase_evidence=item.package_id.is_some_and(|id|id!=0) || item.formatted_price.as_deref().is_some_and(|s|!s.trim().is_empty());
    let iso=if item.price.currency.is_empty(){
        item.formatted_price.as_deref().and_then(super::infer_currency)
    }else{Some(item.price.currency.as_str())};
    purchase_evidence && iso.is_some_and(|iso|iso.eq_ignore_ascii_case(code))
        && item.price.final_.is_some_and(|n|n<=u64::from(max))
}

impl Store {
    pub(crate) fn native_shelf_scope(&mut self,ctx:&Ctx)->Option<NativeShelfScope> {
        let state=ctx.state;
        if !state.online() || state.phase!=client::state::Phase::LoggedIn
            || state.steam_id==0 || state.launch_epoch==0 || state.account=="demo" {
            self.close_native_shelf();
            return None;
        }
        if !self.sync_locale(ctx) { self.close_native_shelf(); return None; }
        let mut hidden=self.hidden.iter().copied().collect::<Vec<_>>();
        hidden.sort_unstable();
        Some(NativeShelfScope {owner:state.steam_id,login:state.launch_epoch,
            locale:self.locale.clone(), account_region:state.country.trim().to_ascii_lowercase(),
            wallet_currency:state.wallet.map(|w|w.1),price:self.browse_price_scope.clone(),
            platform:self.api.selection.mask(),hidden,
            epoch:self.fetch_epoch.load(std::sync::atomic::Ordering::Acquire),
            access_generation:self.native_shelf_access_generation})
    }
    pub(super) fn reconcile_native_shelf_market(&mut self,ctx:&Ctx) {
        if self.native_shelf.is_none(){return;}
        let current=self.native_shelf_scope(ctx);
        if self.native_shelf.as_ref().is_some_and(|read|current.as_ref()!=Some(&read.scope)) {
            self.invalidate_native_shelf();
        }
    }
    pub(crate) fn close_native_shelf(&mut self) { self.native_shelf=None; }
    pub(super) fn invalidate_native_shelf(&mut self) {
        self.close_native_shelf();
        self.native_shelf_access_generation=self.native_shelf_access_generation.wrapping_add(1);
    }
    fn native_shelf_rating_visibility(&self, read: &NativeShelfRead, id: AppId) -> Option<bool> {
        if self.allowed.contains(&id) || self.hidden.is_empty() {
            return Some(true);
        }
        let cached = self.cached_rating_visibility(id);
        let scoped = read.ratings.known.get(&id).map(|ids| self.rating_allows(ids));
        match (cached, scoped) {
            // A denial in either current projection still fences the card.
            (Some(false), _) | (_, Some(false)) => Some(false),
            _ => cached.or(scoped),
        }
    }

    pub(crate) fn native_shelf_page(&mut self,ctx:&Ctx,kind:NativeShelf,visit:u64,allow_start:bool)->Option<NativeShelfPage> {
        self.native_shelf_page_at(ctx, kind, visit, allow_start, Instant::now(), Self::fetch_shelf_ratings)
    }

    fn native_shelf_page_at(
        &mut self, ctx: &Ctx, kind: NativeShelf, visit: u64, allow_start: bool,
        rating_now: Instant,
        start_ratings: impl FnOnce(&Self, Vec<AppId>, bool) -> NativeShelfRatingsWorker,
    ) -> Option<NativeShelfPage> {
        let scope=self.native_shelf_scope(ctx)?;
        if self.native_shelf.as_ref().is_none_or(|read|read.scope!=scope || read.kind!=kind || read.visit!=visit) {
            self.native_shelf=Some(NativeShelfRead::new(scope,kind,visit));
        }
        // Capture exactly the source cursor, filters and price scope. The
        // existing PlatformCatalog still owns platform filtering and transport.
        let read=self.native_shelf.as_ref()?;
        if read.slot.is_none() && allow_start {
            let mut filters=section_query(kind.key())?.1;
            filters.hidden_descriptors=read.scope.hidden.clone();
            filters.max_price=read.limit;
            let start=read.start();
            let api=self.api.clone();
            let worker=self.fetch_abortable(async move {
                let result=if filters.max_price.is_some(){
                    let (items,next)=api.query_under(&filters,start,48).await?;
                    (items,PageRest{total:None,next_start:next.filter(|n|*n>start)})
                }else{
                    PageRest::query_page(api.query_page(&filters,start,48).await?)
                };
                Ok(std::sync::Arc::new(result))
            });
            self.native_shelf_request_sequence=self.native_shelf_request_sequence.wrapping_add(1).max(1);
            let read=self.native_shelf.as_mut()?;
            read.request=self.native_shelf_request_sequence;
            read.slot=Some(worker);
        }
        self.native_shelf.as_mut()?.ratings.observe(rating_now);
        let read=self.native_shelf.as_ref()?;
        let stamp=read.stamp();
        let page=read.page;
        let limit=read.limit;
        let currency=read.scope.price.as_ref().map(BrowsePriceScope::code);
        let previous=page>0;
        let next=read.next_cursor().is_some();
        let result=read.result();
        let now=offer_clock();
        let mut next_expiry: Option<std::time::Duration>=None;
        let status=match result {
            None=>NativeShelfStatus::Loading,
            Some(Err(_))=>NativeShelfStatus::Failed,
            Some(Ok(result))=>{
                let mut unknown=Vec::new();
                let mut seen=std::collections::HashSet::new();
                let mut items=Vec::new();
                for item in &result.0 {
                    let offer=native_query_offer_at(item,now);
                    if !native_shelf_item_allowed(item,kind,limit,currency,offer.as_ref())
                        || !seen.insert(item.app_id) {continue;}
                    let visibility=self.native_shelf_rating_visibility(read,item.app_id);
                    match visibility {
                        Some(true)=>{
                            let card=super::query_card(item.clone());
                            if offer.is_some() && item.discount_ends != 0
                                && let Some(delay)=now.and_then(|now|
                                    std::time::Duration::from_secs(item.discount_ends).checked_sub(now))
                            {
                                next_expiry=Some(next_expiry.map_or(delay,|old|old.min(delay)));
                            }
                            let (price_label, discount) = offer.map_or_else(
                                || (item.coming_soon.then(|| t!("Coming soon").to_owned()), None),
                                |(label, discount)| (Some(label), Some(discount)));
                            items.push(NativeShelfCard {item:card,price_label,discount});
                        },
                        None=>unknown.push(item.app_id),
                        Some(false)=>{},
                    }
                }
                let classification = if unknown.is_empty() {
                    NativeShelfClassification::Complete
                } else if let Some(retry_at) = read.ratings.retry_at {
                    let remaining = retry_at.saturating_duration_since(rating_now);
                    if allow_start && !remaining.is_zero() {
                        self.egui.request_repaint_after(remaining);
                    }
                    NativeShelfClassification::Unavailable { can_retry: remaining.is_zero() }
                } else {
                    if allow_start && read.ratings.worker.is_none() {
                        let worker = start_ratings(self, unknown, read.ratings.fresh_retry);
                        self.native_shelf.as_mut()?.ratings.worker = Some(worker);
                    }
                    NativeShelfClassification::Checking
                };
                NativeShelfStatus::Ready{items,classification,total:result.1.total}
            }
        };
        if allow_start && let Some(delay)=next_expiry {
            // Refresh paint only; the original slot and cursor continue to
            // own the query. Bound very distant source times for the UI clock.
            self.egui.request_repaint_after(delay.min(std::time::Duration::from_secs(86_400)));
        }
        Some(NativeShelfPage {stamp,page,limit,currency,previous,next,status})
    }

    /// Never use a visible page as purchase permission. Every accepted edge
    /// must refer to the same live request and recheck current content access.
    pub(crate) fn native_shelf_action(&mut self,ctx:&Ctx,stamp:&NativeShelfStamp,action:NativeShelfAction)->bool {
        self.native_shelf_action_at(ctx, stamp, action, Instant::now())
    }

    fn native_shelf_action_at(
        &mut self, ctx: &Ctx, stamp: &NativeShelfStamp, action: NativeShelfAction, rating_now: Instant,
    ) -> bool {
        let Some(scope)=self.native_shelf_scope(ctx) else{return false;};
        let Some(read)=self.native_shelf.as_ref() else{return false;};
        if scope!=stamp.scope || read.stamp()!=*stamp || stamp.request==0 {return false;}
        if let NativeShelfAction::Open(id)=action {
            let currency=read.scope.price.as_ref().map(BrowsePriceScope::code);
            let now=offer_clock();
            let accepted=read.result().and_then(Result::ok).is_some_and(|r|
                r.0.iter().filter(|item|item.app_id==id).any(|item|
                    native_shelf_item_allowed(item,read.kind,read.limit,currency,
                        native_query_offer_at(item,now).as_ref())));
            return accepted && self.native_shelf_rating_visibility(read,id)==Some(true);
        }
        if matches!(action, NativeShelfAction::RetryRatings) {
            let currency=read.scope.price.as_ref().map(BrowsePriceScope::code);
            let now=offer_clock();
            if !read.ratings.retry_at.is_some_and(|at| rating_now >= at)
                || !read.result().and_then(Result::ok).is_some_and(|r| r.0.iter().any(|item|
                    native_shelf_item_allowed(item,read.kind,read.limit,currency,
                        native_query_offer_at(item,now).as_ref())
                    && self.native_shelf_rating_visibility(read,item.app_id).is_none()))
            {
                return false;
            }
            // Keep the page and previous positive/negative evidence. Only
            // still-unclassified apps may join the next request.
            let ratings = &mut self.native_shelf.as_mut().expect("validated native shelf").ratings;
            ratings.retry_at = None;
            ratings.fresh_retry = true;
            return true;
        }
        let read=self.native_shelf.as_mut().expect("validated native shelf");
        match action {
            NativeShelfAction::Price(limit)=>read.replace_price(limit),
            NativeShelfAction::Previous=>read.previous(),
            NativeShelfAction::Next=>read.next_cursor().is_some_and(|next|read.advance(next)),
            NativeShelfAction::Retry=>{
                if !matches!(read.result(),Some(Err(_))){return false;}
                read.retire_worker(); true
            },
            NativeShelfAction::Open(_) | NativeShelfAction::RetryRatings => false,
        }
    }
}

#[cfg(test)]
impl Store {
    /// Install one synthetic provider reply without starting real transport.
    /// Preserve the real cursor history and stamp transitions between replies.
    pub(crate) fn fixture_seed_native_shelf_cursor(
        &mut self, ctx: &Ctx, kind: NativeShelf, visit: u64, next_start: Option<u32>,
    ) -> Option<NativeShelfStamp> {
        let scope = self.native_shelf_scope(ctx)?;
        if self.native_shelf.as_ref().is_none_or(|read|
            read.scope != scope || read.kind != kind || read.visit != visit
        ) {
            self.native_shelf = Some(NativeShelfRead::new(scope, kind, visit));
        }
        let read = self.native_shelf.as_mut()?;
        if next_start.is_some_and(|next| next <= read.start()) {
            return None;
        }
        use std::sync::{Arc, Mutex};
        let result = Arc::new(Mutex::new(Load::Ready(Arc::new((
            Vec::new(), PageRest { total: None, next_start },
        )))));
        let abort = self.rt.spawn(std::future::pending::<()>()).abort_handle();
        self.native_shelf_request_sequence = self.native_shelf_request_sequence.wrapping_add(1).max(1);
        read.retire_worker();
        read.request = self.native_shelf_request_sequence;
        read.slot = Some((result, abort));
        Some(read.stamp())
    }

    pub(crate) fn fixture_native_shelf_cursor_state(&self) -> Option<(usize, u32, u64, u64)> {
        // Current page, provider offset, live request (zero after a transition),
        // and total requests in this fixture including injected ready replies.
        let read = self.native_shelf.as_ref()?;
        Some((read.page, read.start(), read.request, self.native_shelf_request_sequence))
    }
}

pub(super) fn section_query(id: &str) -> Option<(&'static str, Filters)> {
    let (title, sort) = match id {
        "top_sellers" => ("Top Sellers", Sort::TopSellers),
        "specials" => ("Specials", Sort::TopSellers),
        "new_releases" => ("New Releases", Sort::NewAndTrending),
        "coming_soon" => ("Coming Soon", Sort::Popular),
        _ => return None,
    };
    Some((title, Filters { sort, only_discounted: id == "specials", coming_soon: id == "coming_soon", ..Default::default() }))
}

#[test]
fn w10_section_and_cursor_contract() {
    assert_eq!(section_query("top_sellers").unwrap().1.sort, Sort::TopSellers);
    assert!(section_query("specials").unwrap().1.only_discounted);
    assert_eq!(section_query("new_releases").unwrap().1.sort, Sort::NewAndTrending);
    assert!(section_query("coming_soon").unwrap().1.coming_soon);
    assert!(section_query("you-friends").is_none());
    assert!(next_page_allowed(0, PageRest { total: Some(49), next_start: Some(48) }));
    assert!(!next_page_allowed(1, PageRest { total: Some(49), next_start: None }));
    assert!(next_page_allowed(3, PageRest { total: None, next_start: Some(711) }));
    assert!(!next_page_allowed(3, PageRest { total: None, next_start: None }));
    assert!(!next_page_allowed(u32::MAX, PageRest { total: None, next_start: Some(711) }));
    assert!(!scoped_limit_label(500, None).contains('$'));
}

fn next_page_allowed(page: u32, rest: PageRest) -> bool {
    page < u32::MAX && rest.next_start.is_some()
}

pub(super) fn pager(ui: &mut Ui, t: &Theme, page: u32, rest: PageRest) -> u32 {
    let label = match rest.total {
        Some(total) => t!("Page {page} of {pages}", page = u64::from(page) + 1, pages = total.div_ceil(48).max(1)),
        None => t!("Page {page}", page = u64::from(page) + 1),
    };
    let mut next = page;
    ui.horizontal(|ui| {
        ui.add_enabled_ui(page > 0, |ui| {
            if w::button(ui, t, Some(icons::BACK), t!("Previous"), w::Kind::Secondary, w::Size::Sm).clicked() {
                next = page.saturating_sub(1);
            }
        });
        ui.label(w::text(label, 13.0, t.text_dim));
        ui.add_enabled_ui(next_page_allowed(page, rest), |ui| {
            if w::button(ui, t, Some(icons::CARET_RIGHT), t!("Next"), w::Kind::Secondary, w::Size::Sm).clicked() {
                next = page.saturating_add(1);
            }
        });
    });
    next
}

fn scoped_limit_label(max: u32, currency: Option<&str>) -> String {
    if let Some(code) = currency.filter(|v| !v.is_empty()) {
        t!("Under {price}", price = store::Price::format(u64::from(max), code))
    } else {
        // No authoritative currency code: don't present a fabricated dollar
        // sign. The filter is explicitly in the public Store's minor units.
        t!("Under {amount} minor units", amount = max)
    }
}

impl Store {
    pub(crate) fn external_purchase_notice(country: &str, currency_code: Option<i32>) -> ExternalPurchaseNotice {
        let region = country.trim();
        let region_label = if region.is_empty() { t!("Unknown") } else { region };
        let currency_label = currency_code
            .map(model::currency)
            .map(|(code, _, _)| code)
            .filter(|code| !code.is_empty())
            .unwrap_or_else(|| t!("Unknown"));
        ExternalPurchaseNotice {
            region_currency: t!(
                "Store region: {region} · Wallet currency: {currency}",
                region = region_label,
                currency = currency_label
            ),
            regional_restriction: t!(
                "Regional restrictions apply: availability, gift eligibility, and key redemption depend on your Steam store region."
            ),
            fee_and_browser_boundary: t!(
                "Opens in your browser. Final currency, taxes, and payment fees are confirmed on Steam; Aurora never completes a purchase automatically."
            ),
        }
    }

    // ---------- browse ----------

    pub(super) fn browse_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let currency = self.browse_price_scope.as_ref().map(BrowsePriceScope::code);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 24.0;
            ui.vertical(|ui| {
                ui.set_width(250.0);
                self.filter_panel(ui, t, currency);
            });
            ui.vertical(|ui| {
                let mut f = self.filters.clone();
                f.hidden_descriptors = self.hidden.iter().copied().collect();
                f.hidden_descriptors.sort_unstable();
                if self.page_filters.as_ref() != Some(&f) {
                    self.browse_page = 0;
                    self.page_starts = vec![0];
                    self.page_filters = Some(f.clone());
                }
                if f.max_price.is_some() && self.page_starts.get(self.browse_page as usize).is_none() {
                    self.browse_page = 0;
                    self.page_starts = vec![0];
                }
                if self.query_view.as_ref() != Some(&View::Browse)
                    || self.query.as_ref().is_none_or(|(key, page, _)| *key != f || *page != self.browse_page)
                {
                    let (api, ff, page) = (self.api.clone(), f.clone(), self.browse_page);
                    let (ordinary, count) = store::query::page_window(page, 48);
                    // Never synthesize a cursor from the displayed page number
                    // when the source list has been locally filtered.
                    let start = if ff.max_price.is_some() { self.page_starts[page as usize] } else { ordinary };
                    let slot = self.fetch(async move {
                        let (items, rest) = if ff.max_price.is_some() {
                            let (items, next) = api.query_under(&ff, start, count).await?;
                            (items, PageRest { total: None, next_start: next.filter(|n| *n > start) })
                        } else {
                            PageRest::query_page(api.query_page(&ff, start, count).await?)
                        };
                        Ok(std::sync::Arc::new((items, rest)))
                    });
                    self.query = Some((f.clone(), self.browse_page, slot));
                    self.query_view = Some(View::Browse);
                }
                let Some((_, _, slot)) = &self.query else { return };
                match snapshot(slot) {
                    None => w::loading(ui, t, t!("Searching…")),
                    Some(Err(e)) => w::empty(ui, t, icons::WARNING, t!("Search failed"), &e),
                    Some(Ok(result)) => {
                        let (items, rest) = result.as_ref();
                        if f.max_price.is_some() {
                            self.page_starts.truncate(self.browse_page as usize + 1);
                            if let Some(next) = rest.next_start { self.page_starts.push(next); }
                        }
                        let page_has_rows = !items.is_empty();
                        let owned = |id: &AppId| self.owned.contains(id);
                        let items: Vec<_> = items.iter().filter(|i| !self.hide_owned || !owned(&i.app_id)).collect();
                        if let Some(total) = rest.total {
                            ui.label(w::text(t!("{n} results", n = total), 13.5, t.text_dim));
                            ui.add_space(8.0);
                        }
                        let mut safe = Vec::new();
                        let mut checking = false;
                        for item in items {
                            match self.safe(item.app_id) {
                                Some(true) => safe.push(item),
                                None => checking = true,
                                Some(false) => {}
                            }
                        }
                        if safe.is_empty() {
                            if checking { w::loading(ui, t, t!("Searching…")); }
                            else {
                                let message = if self.hide_owned && page_has_rows {
                                    t!("No results on this page.")
                                } else if rest.total == Some(0) {
                                    t!("Try changing or clearing your filters.")
                                } else {
                                    t!("No results on this page.")
                                };
                                ui.add(egui::Label::new(w::text(message, 14.0, t.text_dim)).wrap());
                            }
                            ui.add_space(8.0);
                        }
                        for it in &safe {
                            let key = ("browse-item", ctx.state.steam_id, it.app_id, it.package_id);
                            if ui.push_id(key, |ui| self.result_row(ui, t, ctx, it, None, ResultRowQuote::Browse)).inner {
                                self.open(View::App(it.app_id));
                            }
                            ui.add_space(6.0);
                        }
                        ui.add_space(8.0);
                        self.browse_page = pager(ui, t, self.browse_page, *rest);
                    }
                }
            });
        });
    }

    fn filter_panel(&mut self, ui: &mut Ui, t: &Theme, currency: Option<&str>) {
        let before = self.filters.clone();
        let active = browse_filter_count(&self.filters, self.hide_owned);
        let mut hide_owned = self.hide_owned;
        let reset = filter_column(ui, t, active, |ui| {
            let f = &mut self.filters;
            ui.label(w::caption_text(t, t!("SORT BY")));
            egui::ComboBox::from_id_salt("browse-sort").selected_text(i18n::tr_dyn(f.sort.label())).width(200.0).show_ui(ui, |ui| {
                for s in Sort::ALL {
                    ui.selectable_value(&mut f.sort, s, i18n::tr_dyn(s.label()));
                }
            });
            ui.add_space(10.0);
            ui.label(w::caption_text(t, t!("PRICE")));
            let options: [(Option<u32>, bool); 6] = [
                (None, false), (None, true), (Some(500), false),
                (Some(1000), false), (Some(2000), false), (Some(4000), false),
            ];
            for (max, free) in options {
                let label = match max {
                    Some(max) => scoped_limit_label(max, currency),
                    None if free => t!("Free").to_string(),
                    None => t!("Any price").to_string(),
                };
                let on = f.max_price == max && f.only_free == free;
                let clicked = ui.add_enabled_ui(max.is_none() || currency.is_some(),
                    |ui| w::radio(ui, t, on, &label).clicked()).inner;
                if clicked {
                    f.max_price = max;
                    f.only_free = free;
                }
            }
            if currency.is_none() {
                ui.label(w::text(t!("Wallet currency is unknown."), 13.0, t.text_dim));
            }
            w::check(ui, t, &mut f.only_discounted, t!("Special offers only"));
            ui.add_space(10.0);
            ui.label(w::caption_text(t, t!("REVIEWS")));
            for (min, label) in [(None, "Any reviews"), (Some(7), "Mostly positive and up"), (Some(8), "Very positive and up")] {
                if w::radio(ui, t, f.min_review_score == min, i18n::tr_dyn(label)).clicked() {
                    f.min_review_score = min;
                }
            }
            ui.add_space(10.0);
            ui.label(w::caption_text(t, t!("TYPE")));
            w::check(ui, t, &mut f.games, t!("Games"));
            w::check(ui, t, &mut f.dlc, t!("DLC"));
            w::check(ui, t, &mut f.software, t!("Software"));
            w::check(ui, t, &mut f.demos, t!("Demos"));
            w::check(ui, t, &mut f.soundtracks, t!("Soundtracks"));
            w::check(ui, t, &mut f.coming_soon, t!("Coming soon only"));
            ui.add_space(8.0);
            w::check(ui, t, &mut hide_owned, t!("Hide games I own"));
        });
        self.hide_owned = hide_owned;
        ui.add_space(10.0);
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(w::caption_text(t, t!("TAGS")));
            // Any of Steam's tags, by name.
            let width = ui.available_width();
            w::search(ui, t, &mut self.tag_query, t!("Find a tag…"), width);
            let query = self.tag_query.trim().to_string();
            if query.chars().count() >= 2 {
                let found: Vec<(u32, String)> = self.find_tags(&query).into_iter().filter(|(id, _)| !TAGS.contains(id) && !self.filters.tags.contains(id)).take(12).collect();
                ui.add_space(6.0);
                if found.is_empty() {
                    ui.label(w::text(t!("No tags match."), 12.5, t.text_faint));
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for (id, name) in found {
                        if w::chip(ui, t, &format!("{}  {name}", icons::PLUS), false).clicked() {
                            self.filters.tags.push(id);
                            self.tag_query.clear();
                        }
                    }
                });
            }
            ui.add_space(8.0);
            // Active tags not in the quick list stay visible first (waiting for names as skeletons, never `#19`).
            let extra: Vec<u32> = self.filters.tags.iter().copied().filter(|tag| !TAGS.contains(tag)).collect();
            if !extra.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for tag in extra {
                        let Some(name) = self.tag_name(tag) else {
                            let (r, _) = ui.allocate_exact_size(vec2(72.0, 26.0), Sense::hover());
                            w::skeleton(ui, t, r, t.corner_small());
                            continue;
                        };
                        if w::chip(ui, t, &format!("{name}  {}", icons::X), true).on_hover_text(t!("Remove this tag")).clicked() {
                            self.filters.tags.retain(|x| *x != tag);
                        }
                    }
                });
                ui.add_space(6.0);
            }
            if !self.tag_names_ready() {
                for _ in 0..6 {
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                    w::skeleton(ui, t, r.shrink2(vec2(0.0, 3.0)), t.corner_small());
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for tag in TAGS {
                        let Some(name) = self.tag_name(*tag) else { continue };
                        let on = self.filters.tags.contains(tag);
                        if w::chip(ui, t, &name, on).clicked() {
                            if on {
                                self.filters.tags.retain(|x| x != tag);
                            } else {
                                self.filters.tags.push(*tag);
                            }
                        }
                    }
                });
            }
            if !self.filters.tags.is_empty() && ui.link(w::text(t!("Clear tags"), 12.5, t.text_dim)).clicked() {
                self.filters.tags.clear();
            }
        });
        if reset {
            self.filters = store::query::Filters { sort: self.filters.sort, ..Default::default() };
            self.hide_owned = false;
            self.tag_query.clear();
        }
        if self.filters != before || reset {
            self.browse_page = 0;
            self.page_starts = vec![0];
            self.page_filters = None;
        }
    }

    /// One game in a list (Browse or Wishlist): rank column when reorderable,
    /// header art, title, clickable tags, platforms/release date, review bar,
    /// price/discount expiry, Add to Cart, and Wishlist heart. Returns true when clicked.
    fn result_row(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, it: &QueryItem, rank: Option<(usize, usize)>, quote: ResultRowQuote<'_, '_>) -> bool {
        let h = 144.0;
        let reorder = rank.is_some() && self.wish.reorderable;
        let sense = if reorder { Sense::click_and_drag() } else { Sense::click() };
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), sense);
        if let (true, Some((n, _))) = (reorder, rank) {
            self.wish.rows.push((it.app_id, n, rect));
            if resp.drag_started() {
                self.wish.drag = Some(it.app_id);
                self.wish.rank_edit = None;
            }
        }
        if !ui.is_rect_visible(rect) {
            return false;
        }
        let dragging = self.wish.drag == Some(it.app_id);
        let hover = if dragging { 0.0 } else { ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1) };
        ui.painter().rect_filled(rect, t.corner_small(), w::mix(t.surface, t.surface_hover, hover));
        if dragging {
            ui.painter().rect_filled(rect, t.corner_small(), Color32::from_black_alpha(120));
        }
        let mut x_left = rect.left() + 8.0;
        if let Some((pos, total)) = rank {
            if reorder {
                let rank_rect = Rect::from_min_size(rect.min + vec2(4.0, 0.0), vec2(44.0, h));
                self.rank_column(ui, t, ctx, it.app_id, pos, total, rank_rect);
                x_left = rank_rect.right() + 4.0;
            }
        }
        let img = Rect::from_min_size(pos2(x_left, rect.top() + 8.0), vec2((116.0_f32 * 460.0 / 215.0).round(), 116.0));
        w::image_or_skeleton(ui, t, img, &it.header, t.corner_small());
        let owned = self.owned.contains(&it.app_id);
        let wished = self.is_wishlisted(ctx, it.app_id);
        let right_w = (rect.width() * 0.28).clamp(170.0, 290.0);
        let mid = Rect::from_min_max(pos2(img.right() + 14.0, rect.top() + 8.0), pos2((rect.right() - right_w - 8.0).max(img.right() + 120.0), rect.bottom() - 4.0));
        let opened = resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(mid).layout(Layout::top_down(Align::Min)));
        c.set_clip_rect(mid.intersect(ui.clip_rect()));
        c.spacing_mut().item_spacing.y = 3.0;
        c.add(egui::Label::new(w::text_semibold(&it.name, 16.0, t.text)).truncate().selectable(false));
        let mut open_tag = None;
        let names: Vec<(u32, String)> = it.tags.iter().filter_map(|tag| Some((*tag, self.tag_name(*tag)?))).collect();
        if !names.is_empty() || it.demo.is_some() {
            c.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                for (tag, name) in names.iter().take(4) {
                    if small_tag(ui, t, name).on_hover_text(t!("Browse games with this tag")).clicked() {
                        open_tag = Some(*tag);
                    }
                }
                if names.len() > 4 {
                    let more = small_tag(ui, t, &format!("+{}", names.len() - 4)).on_hover_text(t!("More tags"));
                    egui::Popup::from_toggle_button_response(&more).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).width(320.0).show(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                            for (tag, name) in names.iter().skip(4) {
                                if small_tag(ui, t, name).on_hover_text(t!("Browse games with this tag")).clicked() {
                                    open_tag = Some(*tag);
                                }
                            }
                        });
                    });
                }
                if it.demo.is_some() {
                    w::pill(ui, t!("Demo available"), t.accent, t.accent.gamma_multiply(0.15));
                }
            });
        }
        if let Some(tag) = open_tag {
            self.open_tag(tag);
        }
        c.horizontal(|ui| {
            let (win, mac, lin) = it.platforms;
            let systems: String = [(win, icons::WINDOWS), (mac, icons::APPLE), (lin, icons::LINUX)].iter().filter(|x| x.0).map(|x| x.1).collect::<Vec<_>>().join("  ");
            ui.label(w::text(systems, 13.5, t.text_faint));
            if it.coming_soon {
                ui.label(w::text(format!("{}  {}", icons::CALENDAR, i18n::tr_dyn(&it.release_text)), 12.5, t.accent));
            } else if it.released > 0 {
                ui.label(w::text(ui::date(it.released), 12.5, t.text_faint));
            }
            if owned {
                w::pill(ui, t!("In library"), t.play, t.play.gamma_multiply(0.15));
            }
        });
        if it.review_count > 0 {
            rating_bar(&mut c, t, it.review_percent, it.review_count, 130.0);
        }

        let side = Rect::from_min_max(pos2(rect.right() - right_w, rect.top() + 8.0), rect.max - vec2(10.0, 8.0));
        let mut r = ui.new_child(egui::UiBuilder::new().max_rect(side).layout(Layout::right_to_left(Align::Min)));
        r.set_clip_rect(side.intersect(ui.clip_rect()));
        let heart = if wished { t!("Remove from wishlist") } else { t!("Add to wishlist") };
        if self.wishlist_editable(ctx) && w::heart_button(&mut r, t, wished, heart).clicked() {
            self.toggle_wishlist(ctx, it.app_id, wished);
        }
        let (price, ends) = match quote {
            ResultRowQuote::Browse => (result_row_price(it), discount_ends_text(it.discount_ends)),
            ResultRowQuote::Wishlist { offer, now } => (
                offer.map(|offer| offer.price.clone()),
                offer.filter(|offer| offer.price.2 > 0)
                    .and_then(|_| now)
                    .and_then(|now| discount_ends_at(it.discount_ends, now.as_secs())),
            ),
        };
        if let Some(ends) = ends {
            let ends_rect = Rect::from_min_max(pos2(side.left(), side.bottom() - 48.0), pos2(side.right(), side.bottom() - 32.0));
            let mut e = ui.new_child(egui::UiBuilder::new().max_rect(ends_rect).layout(Layout::right_to_left(Align::Center)));
            e.set_clip_rect(ends_rect.intersect(ui.clip_rect()));
            e.add(egui::Label::new(w::text(ends, 11.5, t.text_dim)).truncate().selectable(false));
        }
        let mut b = ui.new_child(egui::UiBuilder::new().max_rect(side).layout(Layout::right_to_left(Align::Max)));
        b.set_clip_rect(side.intersect(ui.clip_rect()));
        if !owned && !it.coming_soon && self.cart_editable(ctx) {
            if let Some(pkg) = it.package_id {
                let in_cart = ctx.state.cart.as_ref().is_some_and(|c| c.iter().any(|l| l.package_id == pkg));
                let label = if in_cart { t!("In cart") } else { t!("Add to cart") };
                let clicked = if side.width() < 215.0 {
                    w::icon_button(&mut b, t, icons::CART, label, false, 0).clicked()
                } else {
                    w::button(&mut b, t, Some(icons::CART), label, w::Kind::Primary, w::Size::Sm).clicked()
                };
                if clicked {
                    let price = price.as_ref().map(|(p, orig, disc)| (p.clone(), orig.map(str::to_owned), *disc));
                    self.add_to_cart(ctx, it.app_id, pkg, &it.name, price, owned);
                }
            }
        }
        if it.coming_soon {
            b.label(w::text_semibold(t!("Coming soon"), 14.0, t.text_dim));
        } else if let Some((label, original, discount)) = price {
            b.horizontal(|ui| {
                w::price_tag(ui, t, &label, original, discount);
            });
        }
        opened
    }

    /// Drag handle + editable place number for reordering a wishlist row.
    #[allow(clippy::too_many_arguments)]
    fn rank_column(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: AppId, pos: usize, total: usize, col: Rect) {
        let grip = Rect::from_min_size(pos2(col.left(), col.center().y - 26.0), vec2(col.width(), 24.0));
        let g = ui.interact(grip, ui.scope_id().with(("wish-grip", id)), Sense::drag());
        let drag_color = if g.hovered() || self.wish.drag == Some(id) { t.text } else { t.text_faint };
        ui.painter().text(grip.center(), Align2::CENTER_CENTER, icons::LIST, w::font(15.0), drag_color);
        let g = g.on_hover_text(t!("Drag to change its place in your wishlist")).on_hover_cursor(egui::CursorIcon::Grab);
        if g.drag_started() {
            self.wish.drag = Some(id);
            self.wish.rank_edit = None;
        }
        let num = Rect::from_min_size(pos2(col.left() + 4.0, col.center().y + 2.0), vec2(col.width() - 8.0, 24.0));
        let editing = self.wish.rank_edit.as_ref().is_some_and(|(a, _, _)| *a == id);
        if editing {
            let mut move_to = None;
            let mut close = false;
            if let Some((_, text, fresh)) = &mut self.wish.rank_edit {
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(num));
                let te = child.add(
                    egui::TextEdit::singleline(text)
                        .font(w::font_semibold(12.5))
                        .align(Align2::CENTER_CENTER)
                        .desired_width(num.width()),
                );
                w::autofocus(&te, *fresh);
                *fresh = false;
                if te.ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                } else if te.lost_focus() && te.ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
                    if let Ok(n) = text.trim().parse::<usize>() {
                        move_to = Some(n.saturating_sub(1).min(total.saturating_sub(1)));
                    }
                    close = true;
                } else if te.lost_focus() {
                    close = true;
                }
            }
            if close {
                self.wish.rank_edit = None;
            }
            if let Some(to) = move_to {
                self.wish_move(ctx, id, to);
            }
        } else {
            let nr = ui.interact(num, ui.scope_id().with(("wish-num", id)), Sense::click());
            let hover = ui.ctx().animate_bool_with_time(nr.id, nr.hovered(), 0.1);
            if hover > 0.0 {
                ui.painter().rect_filled(num, t.corner_small(), t.surface_hover.gamma_multiply(hover));
            }
            ui.painter().text(num.center(), Align2::CENTER_CENTER, format!("{}", pos + 1), w::font_semibold(13.0), if nr.hovered() { t.text } else { t.text_dim });
            if nr.on_hover_text(t!("Type a number to move it to that place")).on_hover_cursor(egui::CursorIcon::Text).clicked() {
                self.wish.rank_edit = Some((id, (pos + 1).to_string(), true));
            }
        }
    }

    // ---------- wishlist ----------

    pub(super) fn wishlist_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        w::page_title(ui, t, t!("Your wishlist"), None);
        if !ctx.state.online() && ctx.state.account != "demo" {
            w::empty(ui, t, icons::HEART, t!("You're offline"), "");
            return;
        }
        if ctx.state.wishlist_load(true).is_some() && ctx.state.wishlist.as_ref().is_none_or(Vec::is_empty) {
            // The store-level retry remains accessible even without a country.
            return;
        }
        if matches!(ctx.state.wishlist_status, client::WishlistStatus::Loading) && ctx.state.wishlist.is_some() {
            w::loading(ui, t, t!("Loading…"));
            return;
        }
        if matches!(ctx.state.wishlist_status, client::WishlistStatus::Saving) {
            ui.label(w::text(t!("Saving…"), 13.5, t.text_dim));
        }
        let Some(list) = self.wishlist_entries(ctx) else {
            w::loading(ui, t, t!("Loading…"));
            return;
        };
        if list.is_empty() {
            w::empty(ui, t, icons::HEART, t!("Your wishlist is empty"), t!("Add games from their store pages and you'll be told when they go on sale."));
            return;
        }
        // Order by pending drag result, else Steam's wishlist rank order.
        let mut order: Vec<AppId> = if let Some(pending) = &self.wish.pending {
            let mut v = pending.clone();
            for &(id, _) in &list {
                if !v.contains(&id) {
                    v.push(id);
                }
            }
            v.retain(|id| list.iter().any(|(a, _)| a == id));
            v
        } else {
            list.iter().map(|(id, _)| *id).collect()
        };
        if order.is_empty() {
            order = list.iter().map(|(id, _)| *id).collect();
        }
        let batch = self.wishlist_items_progressive(&order);
        if batch.done && batch.items.is_empty() && batch.error.is_some() {
            w::empty(ui, t, icons::WARNING, t!("Couldn't load the games on your wishlist."), "");
            if w::button(ui, t, Some(icons::REFRESH), t!("Try again"), w::Kind::Secondary, w::Size::Md).clicked() {
                self.wish_items = None;
            }
            return;
        }
        if !batch.done && batch.items.is_empty() {
            w::loading(ui, t, t!("Loading…"));
            return;
        }
        let rank_of: std::collections::HashMap<AppId, usize> = order.iter().enumerate().map(|(i, id)| (*id, i)).collect();
        let total_ranked = order.len();
        let items = wishlist_catalog(&rank_of, &batch.items);
        if !batch.done {
            ui.label(w::text(
                format!("{} ({} / {})", t!("Loading…"), items.len().min(batch.total_requested), batch.total_requested),
                13.5,
                t.text_dim,
            ));
        } else if items.len() < rank_of.len() {
            let missing = rank_of.len() - items.len();
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::Label::new(w::text(t!("Store details unavailable for {n} wishlist entries.", n = missing), 13.5, t.text_dim)).wrap());
                if w::button(ui, t, Some(icons::REFRESH), t!("Try again"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    self.wish_items = None;
                }
            });
            if items.is_empty() {
                self.wish.cancel_ranking();
                return;
            }
        }
        let quote_now = offer_clock();
        let offers = wishlist_offers(&items, quote_now);
        let on_sale = wishlist_sale_count(&offers);
        if let Some(now) = quote_now
            && let Some(next) = items.iter()
                .filter(|it| it.discount_ends != 0 && offers.contains_key(&it.app_id))
                .filter_map(|it| Duration::from_secs(it.discount_ends).checked_sub(now))
                .min()
        {
            ui.ctx().request_repaint_after(next);
        }

        let side_w = 240.0;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(10.0, 8.0);
            ui.label(w::text(t!("{n} games · {sale} on sale now", n = items.len(), sale = on_sale), 13.5, t.text_dim));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                egui::ComboBox::from_id_salt("wish-sort")
                    .selected_text(self.wish.sort.label())
                    .show_ui(ui, |ui| {
                        for s in WishSort::ALL {
                            ui.selectable_value(&mut self.wish.sort, s, s.label());
                        }
                    });
                ui.label(w::text(t!("Sort by"), 12.5, t.text_dim));
                ui.add_space(6.0);
                if w::icon_button(ui, t, icons::GRID, t!("Grid"), self.wish.grid, 0).clicked() {
                    self.wish.grid = true;
                    self.wish.drag = None;
                    self.wish.rank_edit = None;
                }
                if w::icon_button(ui, t, icons::LIST, t!("List"), !self.wish.grid, 0).clicked() {
                    self.wish.grid = false;
                }
                ui.label(w::text(t!("View|layout"), 12.5, t.text_dim));
            });
        });
        ui.add_space(10.0);

        let shown = wishlist_shown(&items, &offers, &rank_of, &self.wish);

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 24.0;
            ui.vertical(|ui| {
                ui.set_width(side_w);
                let active = wishlist_filter_count(&self.wish);
                let v = &mut self.wish;
                let reset = filter_column(ui, t, active, |ui| {
                    let width = ui.available_width();
                    w::search(ui, t, &mut v.query, t!("Search by name"), width);
                    ui.add_space(10.0);
                    w::check(ui, t, &mut v.on_sale, t!("Special offers only"));
                    ui.add_space(10.0);
                    ui.label(w::caption_text(t, t!("PLATFORM")));
                    for p in 0u8..=3 {
                        if w::radio(ui, t, v.platform == p, wishlist_platform_label(p)).clicked() {
                            v.platform = p;
                        }
                    }
                    ui.add_space(10.0);
                    ui.label(w::caption_text(t, t!("PRICE")));
                    for (max, label) in [(None, "Any price"), (Some(0), "Free"), (Some(500), "Under $5"), (Some(1000), "Under $10"), (Some(2000), "Under $20"), (Some(4000), "Under $40")] {
                        if w::radio(ui, t, v.max_price == max, i18n::tr_dyn(label)).clicked() {
                            v.max_price = max;
                        }
                    }
                });
                if reset {
                    v.query.clear();
                    v.platform = 0;
                    v.max_price = None;
                    v.on_sale = false;
                }
            });
            ui.vertical(|ui| {
                if shown.is_empty() {
                    self.wish.cancel_ranking();
                    w::empty(ui, t, icons::SEARCH, t!("No results"), t!("Try changing or clearing your filters."));
                    return;
                }
                self.wish.rows.clear();
                self.wish.reorderable = batch.done && self.wish.sort == WishSort::Rank && !self.wish.grid && self.wishlist_editable(ctx);
                if self.wish.grid {
                    let gap = 16.0;
                    let per = (((ui.available_width() + gap) / (250.0 + gap)).floor() as usize).max(1);
                    let cw = (ui.available_width() - gap * (per as f32 - 1.0)) / per as f32;
                    for row in shown.chunks(per) {
                        if w::skip_offscreen_row(ui, cw * 215.0 / 460.0 + 64.0) {
                            ui.add_space(gap);
                            continue;
                        }
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for &it in row {
                                let item = super::query_card(it.clone());
                                let owned = self.owned.contains(&it.app_id);
                                let price = offers.get(&it.app_id).map(|offer| {
                                    let (label, original, discount) = &offer.price;
                                    (label.clone(), original.map(str::to_owned), *discount)
                                });
                                if self.store_card_price(ui, t, &item, cw, owned, price).clicked() {
                                    self.open(View::App(it.app_id));
                                }
                            }
                        });
                        ui.add_space(gap);
                    }
                } else {
                    for it in &shown {
                        let rank = if self.wish.reorderable { rank_of.get(&it.app_id).map(|&pos| (pos, total_ranked)) } else { None };
                        let key = ("wish-item", ctx.state.steam_id, it.app_id, it.package_id);
                        let quote = ResultRowQuote::Wishlist { offer: offers.get(&it.app_id), now: quote_now };
                        if ui.push_id(key, |ui| self.result_row(ui, t, ctx, it, rank, quote)).inner {
                            self.open(View::App(it.app_id));
                        }
                        ui.add_space(6.0);
                    }
                    self.wish_drag(ui, t, ctx, &order, &shown);
                }
            });
        });
    }

    fn wish_drag(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, order: &[AppId], shown: &[&QueryItem]) {
        let Some(dragged) = self.wish.drag else { return };
        // Losing the pointer (or returning after the release) is not a drop.
        let valid = ui.input(|i| (i.pointer.primary_down() || i.pointer.primary_released())
            && !i.key_pressed(egui::Key::Escape) && i.viewport().focused.unwrap_or(i.raw.focused)
            && i.viewport().minimized != Some(true)
            && !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))));
        if !valid || !self.wish.reorderable {
            self.wish.drag = None;
            return;
        }
        let Some(pos) = ui.ctx().pointer_latest_pos() else {
            if !ui.input(|i| i.pointer.primary_down()) {
                self.wish.drag = None;
            }
            return;
        };
        let rows = &self.wish.rows;
        let Some(&(_, _, first_rect)) = rows.first() else {
            self.wish.drag = None;
            return;
        };
        let Some(from_rank) = rows.iter().find(|(id, _, _)| *id == dragged).map(|(_, rank, _)| *rank) else {
            self.wish.drag = None;
            return;
        };
        // Pick insertion index and indicator Y from pointer Y vs row midpoints.
        let mut target = rows.last().map(|(_, r, _)| r + 1).unwrap_or(order.len());
        let mut line_y = rows.last().map(|(_, _, r)| r.bottom() + 3.0).unwrap_or(first_rect.top());
        for (i, (_, rank, rect)) in rows.iter().enumerate() {
            if pos.y < rect.center().y {
                target = *rank;
                line_y = if i == 0 { rect.top() - 3.0 } else { (rows[i - 1].2.bottom() + rect.top()) / 2.0 };
                break;
            }
        }
        let final_to = if target > from_rank { target.saturating_sub(1) } else { target };

        // Draw accent drop line across the row column.
        let p = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("wish-drop-line")));
        let x0 = first_rect.left();
        let x1 = first_rect.right();
        p.line_segment([pos2(x0, line_y), pos2(x1, line_y)], Stroke::new(2.0, t.accent));
        p.circle_filled(pos2(x0, line_y), 4.0, t.accent);
        p.circle_filled(pos2(x1, line_y), 4.0, t.accent);

        if let Some(it) = shown.iter().find(|i| i.app_id == dragged) {
            let label = format!("#{}  {}", final_to + 1, it.name);
            let galley = p.layout_no_wrap(label, w::font_semibold(12.5), t.on_accent);
            let pill = Rect::from_min_size(pos + vec2(14.0, 12.0), galley.size() + vec2(16.0, 8.0));
            p.rect_filled(pill, t.corner_small(), t.accent);
            p.galley(pill.min + vec2(8.0, 4.0), galley, t.on_accent);
        }

        // Scroll gently if dragging near the top or bottom of the viewport.
        let clip = ui.clip_rect();
        if pos.y < clip.top() + 48.0 {
            ui.scroll_with_delta(vec2(0.0, 10.0));
            ui.ctx().request_repaint();
        } else if pos.y > clip.bottom() - 48.0 {
            ui.scroll_with_delta(vec2(0.0, -10.0));
            ui.ctx().request_repaint();
        }

        if !ui.input(|i| i.pointer.primary_down()) {
            self.wish.drag = None;
            self.wish_move(ctx, dragged, final_to);
        }
    }

    fn wish_move(&mut self, ctx: &mut Ctx, app_id: AppId, to: usize) {
        if !self.wishlist_editable(ctx) {
            return;
        }
        let mut order: Vec<AppId> = if let Some(pending) = &self.wish.pending {
            pending.clone()
        } else if let Some(list) = self.wishlist_entries(ctx) {
            list.into_iter().map(|(id, _)| id).collect()
        } else {
            return;
        };
        let Some(from) = order.iter().position(|id| *id == app_id) else { return };
        let to = to.min(order.len().saturating_sub(1));
        if from == to {
            return;
        }
        order.remove(from);
        order.insert(to, app_id);
        self.wish.pending = Some(order);
        if let Some(ticket) = ctx.state.wishlist_ticket() {
            ctx.send(Command::WishlistMove { app_id, to, ticket });
        }
    }

    // ---------- cart ----------

    pub(crate) fn cart_count_label(state: &client::State) -> String {
        match &state.cart {
            Some(lines) => format!("{} ({})", t!("Cart"), lines.len()),
            None => t!("Cart").to_string(),
        }
    }

    pub(crate) fn cart_note(state: &client::State) -> &'static str {
        use client::CartStatus::*;
        if !state.online() {
            return if state.cart.is_some() {
                t!("Offline. Showing the last cart for this account. Prices may have changed.")
            } else {
                t!("Offline. No cart is available for this account.")
            };
        }
        match state.cart_status {
            Failed(_) => t!("Couldn't load your cart."),
            Unconfirmed(_) => t!("Your cart change hasn't been confirmed. Reload to check it."),
            Loading => t!("Loading…"),
            Updating => t!("Saving…"),
            Ready(_) => t!("Read only. Prices are from when each item was added."),
            Initial(_) if state.cart.is_some() => t!("This cart may be out of date. Reload to check it."),
            Initial(_) => t!("Load your cart to see what's in it."),
            Unavailable if state.account == "demo" && state.cart.is_some() => t!("Read only. Prices are from when each item was added."),
            Unavailable => t!("Cart unavailable."),
        }
    }

    // Use only already loaded public titles allowed by the store filters.
    pub(crate) fn cart_titles_cached(&self) -> std::sync::Arc<std::collections::HashMap<u32, String>> {
        let key = (
            self.cart_titles_rev.load(std::sync::atomic::Ordering::Acquire),
            self.cart_names.as_ref().map_or(0, |(_, slot)| std::sync::Arc::as_ptr(slot) as usize),
            self.details.len(),
            self.hidden.len(),
            self.allowed.len(),
        );
        {
            let cache = self.cart_titles_cache.lock().unwrap();
            if cache.0 == key {
                return cache.1.clone();
            }
        }
        let mut titles = std::collections::HashMap::new();
        if let Some((_, slot)) = &self.cart_names
            && let Load::Ready(items) = &*slot.lock().unwrap()
        {
            for (pkg, name, _, id) in items {
                if self.hidden.is_empty() || self.allowed.contains(id) {
                    titles.insert(*pkg, name.clone());
                }
            }
        }
        for (id, slot) in &self.details {
            if let Load::Ready(details) = &*slot.lock().unwrap()
                && let Some(pkg) = details.package_id
                && (self.allowed.contains(id) || !details.content_descriptors.iter().any(|d| self.hidden.contains(d)))
            {
                titles.insert(pkg, details.name.clone());
            }
        }
        let cached = std::sync::Arc::new(titles);
        let mut cache = self.cart_titles_cache.lock().unwrap();
        *cache = (key, cached.clone());
        cached
    }

    // Use only already loaded public titles allowed by the store filters.
    pub(crate) fn cart_titles(&self) -> std::collections::HashMap<u32, String> {
        (*self.cart_titles_cached()).clone()
    }

    pub(crate) fn cart_label(line: &model::CartLine, titles: &std::collections::HashMap<u32, String>) -> String {
        let name = package_title(line.package_id, titles.get(&line.package_id).map(String::as_str));
        if line.is_gift { format!("{name} · {}", t!("This is a gift")) } else { name }
    }

    fn cart_editable(&self, ctx: &Ctx) -> bool {
        !self.cart_pending && ctx.state.cart_ticket().is_some()
    }

    fn begin_cart_edit(&mut self, ctx: &Ctx) -> Option<std::sync::Arc<()>> {
        if self.cart_pending {
            return None;
        }
        let ticket = ctx.state.cart_ticket()?;
        self.cart_pending = true;
        self.cart_browser = None;
        Some(ticket)
    }

    pub(super) fn cart_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        w::page_title(ui, t, t!("Your cart"), None);
        if !self.cart_editable(ctx) {
            if self.cart_browser.take().is_some()
                && let Some((_, source, _)) = ui.data(|d| d.get_temp::<(StoreLink, egui::Id, u64)>(ui.make_persistent_id("cart-link-source"))) {
                ui.memory_mut(|m| m.request_focus(source));
            }
            if !matches!(ctx.state.cart_status, client::CartStatus::Failed(_) | client::CartStatus::Unconfirmed(_)) {
                let note = if self.cart_pending { t!("Loading…") } else { Self::cart_note(ctx.state) };
                ui.label(w::text(note, 14.0, t.text_dim));
            }
            let titles = self.cart_titles_cached();
            if let Some(lines) = &ctx.state.cart {
                if lines.is_empty() && ctx.state.account == "demo" {
                    ui.label(w::text(t!("Your cart is empty"), 15.0, t.text));
                }
                for line in lines {
                    let name = Self::cart_label(line, &titles);
                    ui.label(w::text(format!("{name}   {}", cart_price(&line.price)), 15.0, t.text));
                }
            }
            return;
        }
        // The website can change even an empty cart. Re-read only on request,
        // invalidating any review of the previous snapshot before dispatch.
        if self.gift.is_none() && self.cart_popup.is_none()
            && let Some(read) = ctx.state.cart_load(true)
            && w::button(ui, t, Some(icons::REFRESH), t!("Reload cart"), w::Kind::Secondary, w::Size::Md).clicked() {
            self.cart_browser = None;
            self.cart_pending = true;
            ctx.send(read);
            return;
        }
        let Some(lines) = ctx.state.cart.clone() else { return };
        if lines.is_empty() {
            w::empty(ui, t, icons::CART, t!("Your cart is empty"), t!("Add games from the store; it's the same cart as on Steam's website."));
            self.store_browser_review(ui, t, ctx, false);
            return;
        }
        ui.label(w::text(t!("Cart prices are from when each copy was added."), 13.0, t.text_dim));
        let pkgs: Vec<u32> = lines.iter().map(|l| l.package_id).collect();
        if self.cart_names.as_ref().is_none_or(|(k, _)| *k != pkgs) {
            let (api, p2) = (self.api.clone(), pkgs.clone());
            let slot = self.fetch(async move { api.packages(&p2).await });
            self.cart_names = Some((pkgs.clone(), slot));
            self.bump_cart_titles();
        }
        let names = self.cart_names.as_ref().and_then(|(_, s)| snapshot(s)).and_then(|r| r.ok()).unwrap_or_default();
        let mut acts = Vec::new();
        for l in &lines {
            let (name, art, app) = names.iter().find(|n| n.0 == l.package_id).map(|n| (n.1.clone(), n.2.clone(), n.3)).unwrap_or_else(|| (String::new(), String::new(), 0));
            let name = package_title(l.package_id, Some(&name));
            let owned = app != 0 && self.owned.contains(&app);
            let same: Vec<model::CartLine> = lines.iter().filter(|x| x.package_id == l.package_id).cloned().collect();
            if let Some(a) = cart_row(ui, t, ctx, l, &same, &name, &art, owned) {
                acts.push((a, app, l.package_id, name.clone()));
            }
            ui.add_space(6.0);
        }
        for (a, app, pkg, name) in acts {
            self.cart_act(ctx, a, app, pkg, &name);
        }
        if !self.cart_editable(ctx) || self.gift.is_some() || self.cart_popup.is_some() {
            self.cart_browser = None;
            return;
        }
        ui.add_space(10.0);
        self.store_browser_review(ui, t, ctx, true);
    }

    fn store_browser_review(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, nonempty: bool) {
        let region_id = ui.make_persistent_id("cart-browser-region");
        let link_id = ui.make_persistent_id("cart-link-source");
        let frame = ui.ctx().cumulative_frame_nr();
        let region = CartRegion::current(ctx, &ctx.state.country);
        for link in [StoreLink::Checkout, StoreLink::Refund] {
            if link == StoreLink::Checkout && !nonempty { continue; }
            let source = ui.push_id(link as u8, |ui| w::button(ui, t, None, link.title(), w::Kind::Secondary, w::Size::Md)).inner;
            if source.clicked() && self.cart_browser.is_none() {
                ui.data_mut(|d| {
                    d.insert_temp(region_id, region.clone());
                    d.insert_temp(link_id, (link, source.id, frame));
                });
                self.cart_browser = ctx.state.cart_ticket();
            }
        }
        if self.cart_browser.is_none() { return; }
        let Some((link, source, opened)) = ui.data(|d| d.get_temp::<(StoreLink, egui::Id, u64)>(link_id)) else {
            self.cart_browser = None;
            return;
        };
        let live = ctx.state.cart_ticket();
        if ui.data(|d| d.get_temp::<CartRegion>(region_id)) != Some(region)
            || !self.cart_browser.as_ref().zip(live.as_ref()).is_some_and(|(a,b)| std::sync::Arc::ptr_eq(a,b))
            || (link == StoreLink::Checkout && !nonempty) {
            self.cart_browser = None;
            ui.memory_mut(|m| m.request_focus(source));
            ctx.toast(t!("Store region or currency changed. Review your cart again."));
            return;
        }
        let notice = Self::external_purchase_notice(&ctx.state.country, ctx.state.wallet.map(|w| w.1));
        let modal = w::modal(ui.ctx(), link_id.with("review")).show(ui.ctx(), |ui| {
            ui.heading(link.title());
            ui.label(link.url());
            ui.label(notice.region_currency.as_str());
            ui.label(notice.regional_restriction);
            ui.label(notice.fee_and_browser_boundary);
            let cancel = w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md);
            let focus_key = link_id.with(("focus", opened));
            if !ui.data(|d| d.get_temp::<bool>(focus_key)).unwrap_or(false) {
                cancel.request_focus();
                ui.data_mut(|d| d.insert_temp(focus_key, true));
            }
            let open = w::button(ui, t, None, t!("Open in browser"), w::Kind::Primary, w::Size::Md);
            (cancel.clicked(), open.clicked())
        });
        let cancel = modal.inner.0 || modal.should_close() || purchase_review_interrupted(ui);
        if confirm_cart_browser(&mut self.cart_browser, live, modal.inner.1 && frame > opened, cancel)
            && !crate::links::open_http(link.url()) {
            ctx.toast(t!("Couldn't open the browser. Check your default browser and try again."));
        }
        if self.cart_browser.is_none() { ui.memory_mut(|m| m.request_focus(source)); }
    }

    // ---------- purchase box helpers ----------

    /// The buy box's buttons, like Steam's: a wishlist heart and one
    /// "Add to Cart" (or "In Cart") button. Gifts are chosen in the cart.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn purchase_actions(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: AppId, package: Option<u32>, name: &str, price: Option<(String, Option<String>, u8)>, owned: bool) {
        if self.view != View::App(id) { return; }
        let wished = self.is_wishlisted(ctx, id);
        if !owned && self.wishlist_editable(ctx) && w::heart_button(ui, t, wished, if wished { t!("On wishlist") } else { t!("Add to wishlist") }).clicked() {
            self.toggle_wishlist(ctx, id, wished);
        }
        if !self.cart_editable(ctx) { return; }
        let Some(pkg) = package else { return };
        let Some(generation) = self.detail_action_generation(id) else { return };
        let copies = ctx.state.cart.as_deref().map_or(0, |c| c.iter().filter(|l| l.package_id == pkg).count());
        ui.add_space(6.0);
        let label = if copies > 1 {
            t!("In cart ({n})", n = copies).to_string()
        } else if copies == 1 {
            t!("In cart").to_string()
        } else if owned {
            t!("Add gift to cart").to_string()
        } else {
            t!("Add to cart").to_string()
        };
        let kind = if copies == 0 { w::Kind::Primary } else { w::Kind::Play };
        let response = ui.push_id(("store-detail-cart", id, pkg, generation, owned), |ui| {
            w::button(ui, t, Some(icons::CART), &label, kind, w::Size::Lg)
        }).inner;
        let response = if copies != 0 {
            response.on_hover_text(t!("Add another copy, or make one a gift"))
        } else { response };
        if !response.clicked() || purchase_review_interrupted(ui) { return; }
        let origin = Some(CartPopupOrigin { focus: response.id, generation });
        if copies != 0 {
            self.cart_popup = Some(CartPopup { region: CartRegion::current(ctx, &ctx.state.country),
                app: id, package: pkg, name: name.to_string(), price, owned, origin });
        } else {
            self.add_to_cart_open_popup(ctx, id, pkg, name, price, owned, origin);
        }
    }

    /// A repeated click on an existing item only shows its copies.
    pub(super) fn add_to_cart(&mut self, ctx: &mut Ctx, app: AppId, package: u32, name: &str, price: Option<(String, Option<String>, u8)>, owned: bool) {
        self.add_to_cart_open_popup(ctx, app, package, name, price, owned, None);
    }

    #[allow(clippy::too_many_arguments)]
    fn add_to_cart_open_popup(&mut self, ctx: &mut Ctx, app: AppId, package: u32, name: &str,
        price: Option<(String, Option<String>, u8)>, owned: bool, origin: Option<CartPopupOrigin>) {
        if !self.cart_editable(ctx) { return; }
        if !ctx.state.cart.as_ref().is_some_and(|c| c.iter().any(|l| l.package_id == package)) {
            let Some(ticket) = self.begin_cart_edit(ctx) else { return };
            ctx.send(Command::CartAdd { package_id: package, gift: owned, gift_to: None, ticket });
        }
        self.cart_popup = Some(CartPopup { region: CartRegion::current(ctx, &ctx.state.country),
            app, package, name: name.to_string(), price, owned, origin });
    }

    /// Steam's "Added to your cart!" window: every copy of this game in the
    /// cart, each for the account or a gift, with Add and Remove.
    pub(super) fn cart_popup_ui(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let Some(pop) = self.cart_popup.clone() else { return };
        if self.gift.is_some() { return; }
        if pop.region != CartRegion::current(ctx, &ctx.state.country) {
            self.cart_popup = None;
            ctx.toast(t!("Store region or currency changed. Review your cart again."));
            return;
        }
        let return_focus = pop.origin.and_then(|origin| {
            if super::desktop_detail_owned(ctx, pop.app) != pop.owned { return None; }
            let details = self.cached_details(pop.app)?;
            let current_package = self.detail_cart_package(ctx, pop.app, &details).map(|p| p.0);
            origin.current(&self.view, pop.app, self.detail_action_generation(pop.app),
                current_package, pop.package)
        });
        if pop.origin.is_some() && return_focus.is_none() {
            // Replacement detail, route change or invalid regional terms.
            self.cart_popup = None;
            return;
        }
        let cancel = purchase_review_interrupted(ui);
        if cancel {
            self.cart_popup = None;
            if let Some(source) = return_focus {
                ui.memory_mut(|m| m.request_focus(source));
            }
            return;
        }
        if !self.cart_editable(ctx) { return; }
        let all = ctx.state.cart.clone().unwrap_or_default();
        let lines: Vec<model::CartLine> = all.iter().filter(|l| l.package_id == pop.package).cloned().collect();
        if lines.is_empty() {
            self.cart_popup = None;
            if let Some(source) = return_focus {
                ui.memory_mut(|m| m.request_focus(source));
            }
            return;
        }
        let mut close = false;
        let mut view_cart = false;
        let mut acts = Vec::new();
        let modal = ui::widgets::modal(ui.ctx(), egui::Id::unique(("cart-popup", ctx.state.steam_id, pop.package))).show(ui.ctx(), |ui| {
            ui.set_width(620.0);
            ui.horizontal(|ui| {
                ui.label(w::text_bold(t!("In cart"), 20.0, t.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if w::icon_button(ui, t, icons::X, t!("Close"), false, 0).clicked() {
                        close = true;
                    }
                });
            });
            ui.add_space(8.0);
            if let Some((label, original, discount)) = &pop.price {
                ui.horizontal_wrapped(|ui| {
                    ui.label(w::text(t!("Store page price"), 13.0, t.text_dim));
                    w::price_tag(ui, t, &crate::builtin::localized_price_label(label), original.as_deref(), *discount);
                });
            }
            ui.label(w::text(t!("Cart prices are from when each copy was added."), 13.0, t.text_dim));
            egui::ScrollArea::vertical().max_height(340.0).auto_shrink([false, true]).show(ui, |ui| {
                for l in &lines {
                    let art = model::art::header(pop.app);
                    if let Some(a) = cart_row(ui, t, ctx, l, &lines, &pop.name, &art, pop.owned) {
                        acts.push(a);
                    }
                    ui.add_space(6.0);
                }
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if w::button(ui, t, None, t!("Continue shopping"), w::Kind::Secondary, w::Size::Md).clicked() {
                    close = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if w::button(ui, t, Some(icons::CART), &t!("View my cart ({n})", n = all.len()), w::Kind::Primary, w::Size::Md).clicked() {
                        view_cart = true;
                    }
                });
            });
        });
        if close || modal.should_close() {
            self.cart_popup = None;
            if let Some(source) = return_focus {
                ui.memory_mut(|m| m.request_focus(source));
            }
        } else if view_cart {
            self.open(View::Cart);
        } else if let Some(a) = acts.into_iter().next() {
            self.cart_act(ctx, a, pop.app, pop.package, &pop.name);
        }
    }

    /// Carry out what a cart row asked for.
    pub(super) fn cart_act(&mut self, ctx: &mut Ctx, act: CartAct, app: AppId, package: u32, name: &str) {
        if self.cart_pending { return; }
        let Some(ticket) = ctx.state.cart_ticket() else { return };
        self.cart_browser = None;
        self.cart_pending = !matches!(&act, CartAct::ChooseFriend(_));
        match act {
            CartAct::SetGift(line, gift) => ctx.send(Command::CartModify { line_item_id: line, gift, gift_to: None, ticket }),
            CartAct::AddCopy => ctx.send(Command::CartAdd { package_id: package, gift: true, gift_to: None, ticket }),
            CartAct::Remove(line) => ctx.send(Command::CartRemove { line_item_id: line, ticket }),
            CartAct::ChooseFriend(line) => {
                // Viewing the picker must not start a region check for the previous recipient.
                self.gift = Some(Gift { ticket, first_paint: true, source: None, region: CartRegion::current(ctx, &ctx.state.country), app, package, name: name.to_string(), to: None, line: Some(line), search: String::new(), checks: Default::default() });
            }
        }
    }

    pub(super) fn gift_dialog(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        if self.gift.as_ref().is_some_and(|g| !self.cart_editable(ctx)
            || !ctx.state.cart_ticket().is_some_and(|t| std::sync::Arc::ptr_eq(&g.ticket, &t))
            || g.region != CartRegion::current(ctx, &ctx.state.country)) {
            if let Some(source) = self.gift.take().and_then(|g| g.source) {
                ui.memory_mut(|m| m.request_focus(source));
            }
            self.cart_popup = None;
            ctx.toast(t!("Store region or currency changed. Review your cart again."));
            return;
        }
        // Revoke before region lookups as well as before a cart mutation.
        if self.gift.is_some() && purchase_review_interrupted(ui) {
            if let Some(source) = self.gift.take().and_then(|g| g.source) {
                ui.memory_mut(|m| m.request_focus(source));
            }
            return;
        }
        // A relationship change can arrive without a cart or link event.
        if let Some(g) = &mut self.gift
            && let Some(id) = g.to
            && !current_gift_friend(ctx.state.steam_id, id, ctx.state.friends.get(&id))
        {
            g.to = None;
            g.checks.remove(&id);
            ctx.toast(t!("This friend is no longer available. Choose another recipient."));
        }
        // Start the region check for the picked friend (once per friend).
        let pending = self.gift.as_ref().filter(|g| g.app != 0)
            .and_then(|g| g.to.filter(|to| !g.checks.contains_key(to)).map(|to| (g.app, to)));
        if let Some((app, to)) = pending {
            let (api, cc) = (self.api.clone(), self.locale.0.clone());
            let slot = self.fetch(async move { api.gift_check(app, &cc, to).await });
            if let Some(g) = &mut self.gift {
                g.checks.insert(to, slot);
            }
        }
        let Some(g) = &mut self.gift else { return };
        let first = std::mem::take(&mut g.first_paint);
        if first {
            g.source = ui.data(|d| d.get_temp::<egui::Id>(egui::Id::unique(("gift-source", g.line))))
                .or_else(|| ui.memory(|m| m.focused()));
        }
        let notice = Self::external_purchase_notice(&ctx.state.country, ctx.state.wallet.map(|w| w.1));
        let mut close = false;
        let mut send = None;
        let modal = ui::widgets::modal(ui.ctx(), egui::Id::unique(("gift", ctx.state.steam_id, g.package, g.line))).show(ui.ctx(), |ui| {
            ui.set_width(440.0);
            ui.label(w::text_bold(t!("Buy {name} as a gift", name = g.name), 19.0, t.text));
            ui.label(w::text(t!("Pick a friend. The gift goes into your cart and is delivered after checkout."), 13.0, t.text_dim));
            ui.add_space(8.0);
            ui.label(w::text(&notice.region_currency, 13.0, t.text_dim));
            ui.label(w::text(notice.regional_restriction, 13.0, t.text_dim));
            w::search(ui, t, &mut g.search, &t!("Search friends"), ui.available_width());
            ui.add_space(6.0);
            // Online friends first, then by name; avatar and status on each row.
            let q = g.search.trim().to_lowercase();
            let mut friends: Vec<_> = ctx.state.friend_list().into_iter()
                .filter(|p| p.steam_id != 0 && p.steam_id != ctx.state.steam_id)
                .filter(|p| q.is_empty() || p.name.to_lowercase().contains(&q) || p.steam_id.to_string() == q)
                .collect();
            friends.sort_by_key(|p| (p.state == model::PersonaState::Offline, !p.in_game()));
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for p in &friends {
                    let sel = g.to == Some(p.steam_id);
                    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::hover());
                    let r = ui.interact(rect, ui.make_persistent_id(("gift-friend", p.steam_id)), Sense::click());
                    let hover = ui.ctx().animate_bool_with_time(r.id, r.hovered(), 0.1);
                    let fill = if sel { t.accent.gamma_multiply(0.22) } else { t.surface_hover.gamma_multiply(hover) };
                    ui.painter().rect_filled(rect, t.corner_small(), fill);
                    if sel {
                        ui.painter().rect_stroke(rect, t.corner_small(), Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
                    }
                    let mut row = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(8.0, 5.0))).layout(Layout::left_to_right(Align::Center)));
                    w::avatar(&mut row, t, &model::art::avatar(p.avatar_hash.as_deref()), 34.0, Some(crate::shell::status_color(t, p)));
                    row.add_space(4.0);
                    row.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        // A friend Steam hasn't sent a name for yet shows their SteamID.
                        let unnamed = p.name.is_empty() || p.name.chars().all(|c| c.is_ascii_digit());
                        let name = gift_recipient(p.steam_id, &p.name);
                        ui.add(egui::Label::new(w::text_medium(name, 14.0, if unnamed { t.text_dim } else { t.text })).truncate());
                        ui.add(egui::Label::new(w::text(crate::shell::status_text(ctx.state, p), 12.0, crate::shell::status_color(t, p))).truncate());
                    });
                    if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        g.to = Some(p.steam_id);
                    }
                }
                if friends.is_empty() {
                    ui.label(w::text(t!("No friends match."), 13.0, t.text_faint));
                }
            });
            ui.add_space(8.0);
            // Can Steam deliver it to them? (Regional price rule.)
            if let Some(to) = g.to {
                let name = gift_recipient(to, &ctx.state.persona(to).name);
                let line = match g.checks.get(&to).and_then(snapshot) {
                    None if g.app == 0 => (icons::INFO, t!("Can't compare prices for {name}'s region. Steam decides at checkout.", name = name), t.text_dim),
                    None => (icons::CLOCK, t!("Checking whether Steam allows this gift in {name}'s region…", name = name), t.text_dim),
                    Some(Err(_)) => (icons::INFO, t!("Couldn't check {name}'s region. Steam decides at checkout.", name = name), t.text_dim),
                    Some(Ok(c)) => gift_line(t, &c, &name),
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(w::text(line.0, 15.0, line.2));
                    ui.add(egui::Label::new(w::text(line.1, 13.0, line.2)).wrap());
                });
                ui.label(w::text(t!("Steam blocks gifts when the game is more than about 10% cheaper in the friend's region (base prices, converted)."), 11.5, t.text_faint));
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let ok = if g.line.is_some() { t!("Save recipient in cart") } else { t!("Add gift to cart") };
                let cancel = w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md);
                if first { cancel.request_focus(); }
                close |= cancel.clicked();
                if ui.add_enabled_ui(g.to.is_some(), |ui| w::button(ui, t, Some(icons::CART), ok, w::Kind::Primary, w::Size::Md)).inner.clicked() && !first {
                    send = g.to.map(|to| (g.package, to));
                }
            });
        });
        // Dismissing the top modal wins over any row action from this frame.
        close |= modal.should_close() || purchase_review_interrupted(ui);
        let mut pending = Some(g.ticket.clone());
        let accepted = confirm_cart_browser(&mut pending, ctx.state.cart_ticket(), send.is_some(), close);
        if accepted && let Some((package, to)) = send && let Some(ticket) = self.begin_cart_edit(ctx) {
            match self.gift.as_ref().and_then(|g| g.line) {
                Some(line) => ctx.send(Command::CartModify { line_item_id: line, gift: true, gift_to: Some(to), ticket }),
                None => ctx.send(Command::CartAdd { package_id: package, gift: true, gift_to: Some(to), ticket }),
            }
            close = true;
        }
        if close && let Some(source) = self.gift.take().and_then(|g| g.source) {
            ui.memory_mut(|m| m.request_focus(source));
        }
    }

    // ---------- price history ----------

    /// Remember the prices we see, so there's a history even without IsThereAnyDeal.
    pub(super) fn log_price(&mut self, id: AppId, cents: u64) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let entry = self.price_log.entry(id).or_default();
        if entry.last().is_none_or(|(_, c)| *c != cents) {
            entry.push((now, cents));
            self.price_log_dirty = true;
        }
    }

    pub(super) fn price_history(&mut self, ui: &mut Ui, t: &Theme, id: AppId) {
        w::section(ui, t, t!("Price history"), None);
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if self.itad_key.trim().is_empty() {
                let local = self.price_log.get(&id).map(Vec::as_slice).unwrap_or_default();
                if local.len() >= 2 {
                    let pts: Vec<(u64, f64)> = local.iter().map(|(t, c)| (*t, *c as f64 / 100.0)).collect();
                    chart(ui, t, pts, "");
                    ui.label(w::text(t!("Prices you've seen in Aurora."), 12.0, t.text_faint));
                } else {
                    ui.label(w::text(t!("Add a free IsThereAnyDeal API key in Settings → Store preferences to see this game's full price history and all-time low."), 13.0, t.text_dim));
                }
                return;
            }
            if !self.history.contains_key(&id) {
                let (api, key) = (self.api.clone(), self.itad_key.clone());
                let slot = self.fetch(async move { api.price_history(&key, id).await });
                self.history.insert(id, slot);
            }
            match snapshot(&self.history[&id]) {
                None => {
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 160.0), Sense::hover());
                    w::skeleton(ui, t, r, t.corner_small());
                }
                Some(Err(e)) => {
                    ui.label(w::text(t!("Price history isn't available: {error}", error = e), 13.0, t.text_faint));
                }
                Some(Ok(h)) => {
                    if let Some((low, when)) = h.low {
                        ui.label(w::text_semibold(t!("All-time low on Steam: {price} ({date})", price = format!("{low:.2} {}", h.currency), date = ui::date(when)), 14.0, t.play));
                    }
                    let pts: Vec<(u64, f64)> = h.points.iter().map(|p| (p.time, p.price)).collect();
                    if pts.len() >= 2 {
                        chart(ui, t, pts, &h.currency);
                    }
                    ui.horizontal(|ui| {
                        ui.label(w::text(t!("Price data:"), 12.0, t.text_faint));
                        if ui.link(w::text("IsThereAnyDeal", 12.0, t.accent)).clicked() {
                            crate::links::open_http(h.url.as_deref().unwrap_or("https://isthereanydeal.com"));
                        }
                    });
                }
            }
        });
        ui.add_space(16.0);
    }
}

// Wall-clock adjustments can put a saved observation before its predecessor.
// Only normalize the chart copy. Never rewrite the recorded history.
fn chart_bounds(pts: &mut Vec<(u64, f64)>, now: u64) -> Option<(u64, u64)> {
    pts.retain(|(_, price)| price.is_finite() && *price >= 0.0 && (*price * 1.1).is_finite());
    if pts.len() < 2 {
        return None;
    }
    if !pts.is_sorted_by_key(|p| p.0) {
        pts.sort_by_key(|p| p.0);
    }
    let start = pts.first()?.0;
    let end = now.max(pts.last()?.0.saturating_add(1));
    (start < end).then_some((start, end))
}

fn chart_hover_time(start: u64, end: u64, fraction: f32) -> u64 {
    let offset = (fraction.clamp(0.0, 1.0) as f64 * (end - start) as f64).round() as u64;
    start.saturating_add(offset).min(end)
}

#[test]
fn store_chart_handles_clock_rollback_and_clamps_hover() {
    let mut points = vec![(50, 1.0), (10, 2.0), (8, f64::NAN)];
    assert_eq!(chart_bounds(&mut points, 20), Some((10, 51)));
    assert_eq!(points, [(10, 2.0), (50, 1.0)]);
    assert_eq!(chart_hover_time(10, 51, -0.5), 10);
    assert_eq!(chart_hover_time(10, 51, 1.5), 51);
    let mut same = vec![(u64::MAX, 2.0); 2];
    assert_eq!(chart_bounds(&mut same, 0), None);
}

/// A step chart of price over time.
fn chart(ui: &mut Ui, t: &Theme, mut pts: Vec<(u64, f64)>, currency: &str) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let Some((t0, t1)) = chart_bounds(&mut pts, now) else { return };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 170.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, t.corner_small(), t.raised);
    let area = rect.shrink2(vec2(44.0, 16.0));
    if !area.is_positive() { return; }
    let max = pts.iter().map(|x| x.1).fold(0.0, f64::max).max(0.01) * 1.1;
    let x = |time: u64| area.left() + area.width() * ((time - t0) as f32 / (t1 - t0) as f32);
    let y = |v: f64| area.bottom() - area.height() * (v / max) as f32;
    for i in 0..=3 {
        let v = max * (i as f64 / 3.0);
        p.hline(area.x_range(), y(v), Stroke::new(1.0, t.border));
        p.text(pos2(rect.left() + 6.0, y(v)), Align2::LEFT_CENTER, format!("{v:.0}"), w::font(10.5), t.text_faint);
    }
    let mut line: Vec<Pos2> = Vec::new();
    for (i, (time, v)) in pts.iter().enumerate() {
        let next_t = pts.get(i + 1).map(|n| n.0).unwrap_or(t1);
        line.push(pos2(x(*time), y(*v)));
        line.push(pos2(x(next_t), y(*v)));
    }
    p.add(egui::Shape::line(line, Stroke::new(2.0, t.accent)));
    if let Some(hover) = resp.hover_pos() {
        let time = chart_hover_time(t0, t1, (hover.x - area.left()) / area.width());
        if let Some((_, v)) = pts.iter().rev().find(|(pt, _)| *pt <= time) {
            p.vline(hover.x, area.y_range(), Stroke::new(1.0, t.text_faint));
            p.text(pos2(hover.x + 6.0, area.top()), Align2::LEFT_TOP, format!("{v:.2} {currency}  ·  {}", ui::date(time)), w::font_semibold(12.0), t.text);
        }
    }
    let _ = Color32::TRANSPARENT;
}

fn current_gift_friend(owner: SteamId, id: SteamId, relation: Option<&model::Relationship>) -> bool {
    id != 0 && id != owner && relation == Some(&model::Relationship::Friend)
}

// The persona can be absent or share a display name with another friend.
fn gift_recipient(id: SteamId, name: &str) -> String {
    let name = name.trim();
    if name.is_empty() || name == id.to_string() {
        t!("Friend {id}", id = id)
    } else {
        format!("{name} (#{id})")
    }
}

/// The region check, in words: (icon, text, color).
fn gift_line(t: &Theme, c: &store::gift::GiftCheck, name: &str) -> (&'static str, String, egui::Color32) {
    use store::gift::Verdict;
    let price = |p: &Option<(u64, String)>| p.as_ref().map(|(cents, cur)| store::Price::format(*cents, cur)).unwrap_or_default();
    match &c.verdict {
        Verdict::Ok => {
            let diff = c.difference.map(|d| format!("{d:+.0}%")).unwrap_or_default();
            (icons::CHECK, t!("Estimated prices for {name}: {theirs} there vs {yours} for you ({diff}). Steam checks eligibility at checkout.", name = name, theirs = price(&c.theirs), yours = price(&c.yours), diff = diff), t.play)
        }
        Verdict::Blocked => {
            let diff = c.difference.map(|d| format!("{:.0}%", -d)).unwrap_or_default();
            (icons::WARNING, t!("Steam will most likely refuse: it's {diff} cheaper in {name}'s region ({theirs} vs {yours}). A Steam gift card works instead.", diff = diff, name = name, theirs = price(&c.theirs), yours = price(&c.yours)), t.danger)
        }
        Verdict::Unknown(why) if why == "no country" => (icons::INFO, t!("Couldn't determine the region for {name}. Steam checks eligibility at checkout.", name = name), t.text_dim),
        Verdict::Unknown(_) => (icons::INFO, t!("Can't compare prices for {name}'s region. Steam decides at checkout.", name = name), t.text_dim),
    }
}

/// The "Added to your cart!" popup for one game.
#[derive(Clone)]
pub struct CartPopup {
    region: CartRegion,
    origin: Option<CartPopupOrigin>,
    pub app: AppId,
    pub package: u32,
    pub name: String,
    /// (price, original price, discount %) as shown on the game page.
    pub price: Option<(String, Option<String>, u8)>,
    pub owned: bool,
}

#[derive(Clone, Copy)]
struct CartPopupOrigin {
    focus: egui::Id,
    generation: u64,
}

impl CartPopupOrigin {
    fn current(self, view: &View, app: AppId, generation: Option<u64>, package: Option<u32>,
        expected_package: u32) -> Option<egui::Id> {
        (*view == View::App(app) && generation == Some(self.generation)
            && package == Some(expected_package)).then_some(self.focus)
    }
}

/// Price display for a Browse / Wishlist row: `(label, original, discount)`.
/// Localizes free/0-cent items while keeping paid prices and discounts intact.
/// Returns `None` for coming-soon or unpriced/unavailable items.
pub(super) fn result_row_price(it: &QueryItem) -> Option<(String, Option<&str>, u8)> {
    if it.coming_soon {
        return None;
    }
    match it.formatted_price.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => {
            let label = if it.is_free || it.price.final_ == Some(0) {
                t!("Free").to_string()
            } else {
                crate::builtin::localized_price_label(p)
            };
            Some((label, it.formatted_original.as_deref(), it.price.discount))
        }
        None if it.is_free || (it.package_id.is_some() && it.price.final_ == Some(0)) => {
            Some((t!("Free").to_string(), it.formatted_original.as_deref(), it.price.discount))
        }
        None => None,
    }
}

// The cart carries a separate price_when_added for each copy.
fn cart_price(raw: &str) -> String {
    let price = raw.trim();
    if price.is_empty() {
        t!("Unknown").to_string()
    } else {
        crate::builtin::localized_price_label(price)
    }
}

fn package_title(id: u32, title: Option<&str>) -> String {
    match title.map(str::trim) {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ if id != 0 => t!("Package {id}", id = id),
        _ => t!("Cart item").to_owned(),
    }
}

// A second explicit press must refer to the same live cart. A cancel,
// replacement or loss of focus invalidates even a simultaneous press.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StoreLink { Checkout, Refund }

impl StoreLink {
    fn title(self) -> &'static str {
        match self { Self::Checkout => t!("Continue to checkout"), Self::Refund => t!("Request a refund") }
    }
    fn url(self) -> &'static str {
        match self {
            Self::Checkout => "https://store.steampowered.com/cart",
            Self::Refund => "https://help.steampowered.com/en/wizard/HelpWithPurchase",
        }
    }
}

// Treat focus loss as cancellation even if focus returned in the same frame.
pub(super) fn purchase_review_interrupted(ui: &Ui) -> bool {
    ui.input(|i| review_interrupted(i.key_pressed(egui::Key::Escape), i.raw.focused,
        i.viewport().focused, i.viewport().minimized,
        i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)))))
}

fn review_interrupted(escape: bool, focused: bool, viewport: Option<bool>, minimized: Option<bool>, lost: bool) -> bool {
    escape || !focused || viewport == Some(false) || minimized == Some(true) || lost
}

fn confirm_cart_browser(
    pending: &mut Option<std::sync::Arc<()>>, live: Option<std::sync::Arc<()>>, confirm: bool, cancel: bool,
) -> bool {
    if cancel || !pending.as_ref().zip(live.as_ref()).is_some_and(|(a, b)| std::sync::Arc::ptr_eq(a, b)) {
        *pending = None;
        return false;
    }
    confirm && pending.take().is_some()
}

#[cfg(test)]
mod cart_review_tests {
    use super::{Store, confirm_cart_browser};
    use std::sync::Arc;

    #[test]
    fn m28v_cancel_focus_follows_only_the_same_product_generation_and_package() {
        let id = egui::Id::new("synthetic-package-opener");
        let origin = super::CartPopupOrigin { focus: id, generation: 7 };
        let here = super::View::App(42);
        assert_eq!(origin.current(&here, 42, Some(7), Some(10), 10), Some(id));
        for (generation, package) in [(None, Some(10)), (Some(8), Some(10)),
            (Some(7), None), (Some(7), Some(20))] {
            assert_eq!(origin.current(&here, 42, generation, package, 10), None);
        }
        assert_eq!(origin.current(&super::View::App(43), 42, Some(7), Some(10), 10), None);
        assert_eq!(origin.current(&super::View::Cart, 42, Some(7), Some(10), 10), None);
    }

    #[test]
    fn n02_store_more_gift_and_refund_cancel_leaves_cart_and_session_unmutated() {
        let mut state = client::State::default();
        state.account = "test-owner".into();
        state.steam_id = 17;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.cart = Some(Vec::new());
        let ticket = Arc::new(());
        state.cart_status = client::CartStatus::Ready(ticket.clone());
        // Both gift mutation and refund browser handoff require a positive
        // result from this side-effect-free gate; dismiss wins over submit.
        let mut pending = Some(ticket.clone());
        assert!(!confirm_cart_browser(&mut pending, state.cart_ticket(), true, true));
        assert!(pending.is_none());
        assert_eq!(state.cart.as_ref().unwrap().len(), 0);
        assert!(Arc::ptr_eq(&ticket, &state.cart_ticket().unwrap()));
        assert_eq!(super::StoreLink::Refund.url(), "https://help.steampowered.com/en/wizard/HelpWithPurchase");
    }

    #[test]
    fn purchase_gift_refund_interruption_revokes_simultaneous_confirmation() {
        use super::review_interrupted;
        let live = Arc::new(());
        for interrupted in [
            review_interrupted(true, true, None, None, false),
            review_interrupted(false, false, Some(true), None, false),
            review_interrupted(false, true, Some(false), None, false),
            review_interrupted(false, true, None, Some(true), false),
            review_interrupted(false, true, Some(true), Some(false), true),
        ] {
            let mut pending = Some(live.clone());
            assert!(interrupted);
            assert!(!confirm_cart_browser(&mut pending, Some(live.clone()), true, interrupted));
            assert!(!confirm_cart_browser(&mut pending, Some(live.clone()), true, false));
        }
        assert!(!review_interrupted(false, true, None, None, false));
    }

    #[test]
    fn browser_review_is_explicit_current_cancelable_and_single_use() {
        let live = Arc::new(());
        let mut pending = Some(live.clone());
        assert!(!confirm_cart_browser(&mut pending, Some(live.clone()), false, false));
        assert!(confirm_cart_browser(&mut pending, Some(live.clone()), true, false));
        assert!(!confirm_cart_browser(&mut pending, Some(live.clone()), true, false));
        for (now, cancel) in [(None, false), (Some(Arc::new(())), false), (Some(live.clone()), true)] {
            let mut request = Some(live.clone());
            assert!(!confirm_cart_browser(&mut request, now, true, cancel));
            assert!(request.is_none());
        }
    }

    #[test]
    fn external_purchase_notice_localizes_region_currency_and_no_auto_purchase_in_zh_cn() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let cn = Store::external_purchase_notice("CN", Some(23));
            assert!(cn.region_currency.contains("CN"), "got: {}", cn.region_currency);
            assert!(cn.region_currency.contains("CNY"), "got: {}", cn.region_currency);
            assert!(cn.regional_restriction.contains("地区"), "got: {}", cn.regional_restriction);
            assert!(cn.fee_and_browser_boundary.contains("浏览器"), "got: {}", cn.fee_and_browser_boundary);
            assert!(cn.fee_and_browser_boundary.contains("不会自动"), "got: {}", cn.fee_and_browser_boundary);

            let unknown = Store::external_purchase_notice("", None);
            assert!(unknown.region_currency.contains("未知"), "got: {}", unknown.region_currency);
        });
    }
}

/// What a cart row's controls asked for.
pub enum CartAct {
    /// "For my account" (false) or "This is a gift" (true).
    SetGift(u64, bool),
    /// Another copy of the same game.
    AddCopy,
    Remove(u64),
    /// Pick (or change) the friend a gift line is for.
    ChooseFriend(u64),
}

/// One cart line like Steam's: art, name, "For my account" / "This is a
/// gift", price, and Add | Remove. `same` = every line of this package.
#[allow(clippy::too_many_arguments)]
fn cart_row(ui: &mut Ui, t: &Theme, ctx: &Ctx, l: &model::CartLine, same: &[model::CartLine], name: &str, art: &str, owned: bool) -> Option<CartAct> {
    let mut act = None;
    // One copy per account: "For my account" only while no other copy is
    // for the account, and not for a game already owned.
    let mine_elsewhere = same.iter().any(|x| x.line_item_id != l.line_item_id && !x.is_gift);
    let can_be_mine = !owned && !mine_elsewhere;
    w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(170.0, 80.0), Sense::hover());
            w::image_or_skeleton(ui, t, r, art, t.corner_small());
            ui.add_space(6.0);
            ui.vertical(|ui| {
                if name.is_empty() {
                    let (r, _) = ui.allocate_exact_size(vec2(220.0, 20.0), Sense::hover());
                    w::skeleton(ui, t, r.shrink2(vec2(0.0, 3.0)), t.corner_small());
                } else {
                    ui.add(egui::Label::new(w::text_semibold(name, 15.0, t.text)).truncate());
                }
                ui.add_space(4.0);
                let current = if l.is_gift { t!("This is a gift") } else { t!("For my account") };
                egui::ComboBox::from_id_salt(("cart-line", l.line_item_id)).selected_text(current).width(170.0).show_ui(ui, |ui| {
                    let mine = ui.add_enabled(can_be_mine || !l.is_gift, egui::Button::selectable(!l.is_gift, t!("For my account")));
                    let mine = if owned { mine.on_disabled_hover_text(t!("You already own this game")) } else { mine.on_disabled_hover_text(t!("Another copy is already for your account")) };
                    if mine.clicked() && l.is_gift {
                        act = Some(CartAct::SetGift(l.line_item_id, false));
                    }
                    if ui.add(egui::Button::selectable(l.is_gift, t!("This is a gift"))).clicked() && !l.is_gift {
                        act = Some(CartAct::SetGift(l.line_item_id, true));
                    }
                });
                if l.is_gift {
                    let base = ctx.state.steam_id & 0xFFFF_FFFF_0000_0000;
                    let to = l.gift_to.map(|acc| base | acc as u64);
                    ui.horizontal(|ui| {
                        match to {
                            Some(id) => {
                                let name = gift_recipient(id, &ctx.state.persona(id).name);
                                ui.add(egui::Label::new(w::text(format!("{}  {}", icons::USER, t!("For {name}", name = name)), 12.5, t.accent)).wrap());
                                let source = ui.link(w::text(t!("Change"), 12.5, t.text_dim));
                                if source.clicked() {
                                    ui.data_mut(|d| d.insert_temp(egui::Id::unique(("gift-source", Some(l.line_item_id))), source.id));
                                    act = Some(CartAct::ChooseFriend(l.line_item_id));
                                }
                            }
                            None => {
                                let source = ui.link(w::text(format!("{}  {}", icons::USER, t!("Choose a friend…")), 12.5, t.accent)).on_hover_text(t!("Or pick who gets it on Steam's checkout page"));
                                if source.clicked() {
                                    ui.data_mut(|d| d.insert_temp(egui::Id::unique(("gift-source", Some(l.line_item_id))), source.id));
                                    act = Some(CartAct::ChooseFriend(l.line_item_id));
                                }
                            }
                        }
                    });
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                ui.vertical(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        ui.label(w::text_semibold(cart_price(&l.price), 15.0, t.text));
                    });
                    ui.add_space(10.0);
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        if ui.link(w::text(t!("Remove"), 12.5, t.text_dim)).clicked() {
                            act = Some(CartAct::Remove(l.line_item_id));
                        }
                        ui.label(w::text("|", 12.5, t.text_faint));
                        if ui.link(w::text(t!("Add gift to cart"), 12.5, t.text_dim)).on_hover_text(t!("Another copy, as a gift")).clicked() {
                            act = Some(CartAct::AddCopy);
                        }
                    });
                });
            });
        });
    });
    act
}

/// Filter card wrapper with "FILTERS" heading and a "Clear (n)" button.
fn filter_column(ui: &mut Ui, t: &Theme, active: usize, add: impl FnOnce(&mut Ui)) -> bool {
    let mut reset = false;
    w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(w::caption_text(t, &t!("Filters").to_uppercase()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if active > 0 { t!("Clear ({n})", n = active) } else { t!("Clear").to_string() };
                let r = ui
                    .add_enabled_ui(active > 0, |ui| w::button(ui, t, Some(icons::X), &label, w::Kind::Ghost, w::Size::Sm))
                    .inner
                    .on_hover_text(t!("Turn every filter off"))
                    .on_disabled_hover_text(t!("No filters are on"));
                reset = r.clicked();
            });
        });
        ui.add_space(8.0);
        add(ui);
    });
    reset
}

fn browse_filter_count(f: &store::query::Filters, hide_owned: bool) -> usize {
    f.tags.len()
        + usize::from(f.max_price.is_some() || f.only_free)
        + usize::from(f.only_discounted)
        + usize::from(f.coming_soon)
        + usize::from(f.min_review_score.is_some())
        + [(f.games, true), (f.dlc, false), (f.software, false), (f.demos, false), (f.soundtracks, false)]
            .iter()
            .filter(|(on, d)| on != d)
            .count()
        + usize::from(hide_owned)
}

// GetItems may omit unavailable titles; never use its row count as the size
// of the account wishlist or display unrelated/duplicate catalog records.
fn wishlist_catalog<'a>(rank: &std::collections::HashMap<AppId, usize>, rows: &'a [QueryItem]) -> Vec<&'a QueryItem> {
    let mut seen = std::collections::HashSet::with_capacity(rows.len());
    rows.iter().filter(|it| rank.contains_key(&it.app_id) && seen.insert(it.app_id)).collect()
}


// One validated price snapshot feeds summary, filters, sort, list, and grid.
// Unknown offers do not affect membership, even when a sale filter hides them.
struct WishlistOffer<'a> {
    price: (String, Option<&'a str>, u8),
    amount: Option<u64>,
}

enum ResultRowQuote<'quote, 'item> {
    Browse,
    Wishlist { offer: Option<&'quote WishlistOffer<'item>>, now: Option<Duration> },
}

fn wishlist_offers<'a>(
    items: &[&'a QueryItem], now: Option<Duration>,
) -> HashMap<AppId, WishlistOffer<'a>> {
    items.iter().filter_map(|&it| {
        let (label, quote_discount) = native_query_offer_at(it, now)?;
        // A displayable amount without a numeric net price cannot independently
        // substantiate a discount. An explicitly free title is still zero.
        let discount = if it.price.final_.is_some() { quote_discount } else { 0 };
        let amount = it.price.final_.or_else(|| {
            (it.is_free || it.formatted_price.as_deref()
                .is_some_and(|text| crate::builtin::free_price_key(text.trim()).is_some()))
                .then_some(0)
        });
        let original = (discount > 0).then_some(it.formatted_original.as_deref()).flatten();
        Some((it.app_id, WishlistOffer { price: (label, original, discount), amount }))
    }).collect()
}

fn wishlist_sale_count(offers: &HashMap<AppId, WishlistOffer<'_>>) -> usize {
    offers.values().filter(|offer| offer.price.2 > 0).count()
}

fn wishlist_shown<'a>(
    items: &[&'a QueryItem],
    offers: &HashMap<AppId, WishlistOffer<'_>>,
    rank_of: &HashMap<AppId, usize>,
    wish: &WishView,
) -> Vec<&'a QueryItem> {
    use std::cmp::Reverse;
    let q = wish.query.trim().to_lowercase();
    let offer = |it: &QueryItem| offers.get(&it.app_id);
    let amount = |it: &QueryItem| offer(it).and_then(|offer| offer.amount);
    let discount = |it: &QueryItem| offer(it).map_or(0, |offer| offer.price.2);
    let rank = |it: &QueryItem| rank_of.get(&it.app_id).copied().unwrap_or(usize::MAX);
    let mut shown: Vec<_> = items.iter().copied()
        .filter(|i| model::contains_ignore_case(&i.name, &q))
        .filter(|i| match wish.platform {
            1 => i.platforms.0,
            2 => i.platforms.1,
            3 => i.platforms.2,
            _ => true,
        })
        .filter(|i| !wish.on_sale || discount(i) > 0)
        .filter(|i| wish.max_price.is_none_or(|max| amount(i).is_some_and(|p| p <= max)))
        .collect();
    shown.sort_by(|a, b| {
        let by_name = || model::cmp_ignore_case(&a.name, &b.name);
        let primary = match wish.sort {
            WishSort::Rank => rank(a).cmp(&rank(b)),
            WishSort::Discount => Reverse(discount(a)).cmp(&Reverse(discount(b))).then_with(by_name),
            WishSort::PriceLow => (amount(a).is_none(), amount(a))
                .cmp(&(amount(b).is_none(), amount(b))).then_with(by_name),
            WishSort::PriceHigh => (amount(a).is_none(), Reverse(amount(a)))
                .cmp(&(amount(b).is_none(), Reverse(amount(b)))).then_with(by_name),
            WishSort::Name => by_name(),
            WishSort::Released => Reverse(a.released).cmp(&Reverse(b.released)).then_with(by_name),
            WishSort::Reviews => (Reverse(a.review_percent), Reverse(a.review_count))
                .cmp(&(Reverse(b.review_percent), Reverse(b.review_count))),
        };
        primary.then_with(|| rank(a).cmp(&rank(b))).then_with(|| a.app_id.cmp(&b.app_id))
    });
    shown
}

fn wishlist_filter_count(v: &WishView) -> usize {
    usize::from(v.platform != 0) + usize::from(v.max_price.is_some()) + usize::from(v.on_sale) + usize::from(!v.query.trim().is_empty())
}

/// Compact clickable tag pill for Browse / Wishlist rows.
fn small_tag(ui: &mut Ui, t: &Theme, text: &str) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), w::font_semibold(11.0), t.text_dim);
    let (r, resp) = ui.allocate_exact_size(galley.size() + vec2(14.0, 6.0), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    ui.painter().rect_filled(r, egui::CornerRadius::same(4), w::mix(t.raised, t.accent.gamma_multiply(0.35), hover));
    let color = w::mix(t.text_dim, t.text, hover);
    ui.painter().galley(r.center() - galley.size() / 2.0, galley, color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Compact positive/negative split bar + review total for list rows.
fn rating_bar(ui: &mut Ui, t: &Theme, positive: u32, count: u64, width: f32) {
    let positive = positive.min(100);
    let color = if positive >= 70 { t.accent } else if positive >= 40 { t.away } else { t.danger };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let bar_w = width.clamp(56.0, 88.0);
        let (rect, _) = ui.allocate_exact_size(vec2(bar_w, 6.0), Sense::hover());
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            let r = egui::CornerRadius::same(3);
            p.rect_filled(rect, r, t.raised);
            if positive > 0 {
                let fill_w = (rect.width() * positive as f32 / 100.0).max(4.0);
                p.rect_filled(Rect::from_min_size(rect.min, vec2(fill_w, rect.height())), r, color);
            }
        }
        ui.add(
            egui::Label::new(w::text(
                format!("{positive}% · {}", t!("{count} user reviews", count = super::thousands(count))),
                11.5,
                t.text_dim,
            ))
            .truncate()
            .selectable(false),
        );
    });
}

/// Text telling when a sale ends (hours under 48h, short date beyond).
pub(super) fn discount_ends_text(ends: u64) -> Option<String> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    discount_ends_at(ends, now)
}

fn discount_ends_at(ends: u64, now: u64) -> Option<String> {
    discount_ends_at_with_clock(ends, now, crate::bigpicture::BigPicture::launcher_clock_uses_24h())
}

fn discount_ends_at_with_clock(ends: u64, now: u64, use_24h: bool) -> Option<String> {
    if ends <= now {
        return None;
    }
    let left = ends - now;
    if left < 48 * 3600 {
        let hours = left.div_ceil(3600).max(1);
        Some(t!("Ends in {n} hours", n = hours))
    } else {
        Some(t!("Offer ends {date}", date = ui::date_time_with_clock(ends, use_24h)))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        QueryItem, WishSort, WishView, browse_filter_count, cart_price, discount_ends_at,
        result_row_price, wishlist_filter_count, wishlist_platform_label,
    };

    #[test]
    fn m29l_sale_end_uses_launcher_hour_cycle_only_for_absolute_end_dates() {
        use super::discount_ends_at_with_clock;

        let ends = 1_791_400_643;
        let far = ends - 49 * 3600;
        let near = ends - 47 * 3600;
        let h12 = discount_ends_at_with_clock(ends, far, false).unwrap();
        let h24 = discount_ends_at_with_clock(ends, far, true).unwrap();
        assert!(h12.contains("7:17") && !h12.contains("19:17"));
        assert!(h24.contains("19:17"));
        assert_eq!(
            discount_ends_at_with_clock(ends, near, false),
            discount_ends_at_with_clock(ends, near, true),
        );
        assert_eq!(discount_ends_at_with_clock(ends, ends, true), None);
    }

    fn sample_query_item() -> QueryItem {
        QueryItem {
            app_id: 570,
            name: "Dota 2".into(),
            header: String::new(),
            capsule: None,
            price: store::Price::default(),
            formatted_price: None,
            formatted_original: None,
            package_id: None,
            giftable: false,
            review_label: None,
            review_percent: 0,
            review_score: 0,
            review_count: 0,
            platforms: (true, false, false),
            released: 0,
            tags: Vec::new(),
            coming_soon: false,
            release_text: String::new(),
            is_free: false,
            demo: None,
            discount_ends: 0,
        }
    }


    #[test]
    fn m46v_wishlist_ties_follow_rank_not_catalog_arrival() {
        let mut first = sample_query_item();
        first.app_id = 91;
        first.name = "Same Name".into();
        first.price.final_ = Some(800);
        first.price.discount = 20;
        first.formatted_price = Some("$8.00".into());
        let mut second = first.clone();
        second.app_id = 17;
        second.name = "same name".into();
        let rank = [(91, 0), (17, 1)].into_iter().collect();
        for items in [[&first, &second], [&second, &first]] {
            let offers = super::wishlist_offers(&items, Some(std::time::Duration::from_secs(1)));
            for sort in [WishSort::Name, WishSort::Discount] {
                let wish = WishView { sort, on_sale: true, ..Default::default() };
                let shown = super::wishlist_shown(&items, &offers, &rank, &wish);
                assert_eq!(shown.iter().map(|it| it.app_id).collect::<Vec<_>>(), [91, 17]);
            }
        }
    }

    #[test]
    fn m46v_wishlist_uses_same_fresh_offer_for_sale_and_numeric_price() {
        let mut paid = sample_query_item();
        paid.app_id = 7;
        paid.price.final_ = Some(800);
        paid.price.discount = 20;
        paid.formatted_price = Some("$8.00".into());
        paid.formatted_original = Some("$10.00".into());
        let mut expired = paid.clone();
        expired.app_id = 8;
        expired.discount_ends = 42;
        let mut absent = paid.clone();
        absent.app_id = 9;
        absent.formatted_price = None;
        let mut label_only = paid.clone();
        label_only.app_id = 10;
        label_only.price.final_ = None;
        let mut free = sample_query_item();
        free.app_id = 11;
        free.is_free = true;
        let rank = [(8, 0), (9, 1), (10, 2), (11, 3), (7, 4)].into_iter().collect();
        let items = [&expired, &absent, &label_only, &free, &paid];
        let now = Some(std::time::Duration::from_secs(42));
        assert_eq!(super::wishlist_sale_count(&super::wishlist_offers(
            &items, Some(std::time::Duration::from_secs(41))
        )), 2);
        let offers = super::wishlist_offers(&items, now);
        assert_eq!(super::wishlist_sale_count(&offers), 1);
        assert!(!offers.contains_key(&8) && !offers.contains_key(&9));
        assert_eq!(offers[&10].price.2, 0);
        assert_eq!(offers[&7].price, ("$8.00".into(), Some("$10.00"), 20));
        let ids = |wish| {
            super::wishlist_shown(&items, &offers, &rank, &wish)
                .iter().map(|it| it.app_id).collect::<Vec<_>>()
        };
        assert_eq!(ids(WishView { on_sale: true, ..Default::default() }), [7]);
        assert_eq!(ids(WishView { max_price: Some(0), ..Default::default() }), [11]);
        assert_eq!(ids(WishView { sort: WishSort::PriceHigh, ..Default::default() }), [7, 11, 8, 9, 10]);
        assert_eq!(ids(WishView { sort: WishSort::PriceLow, ..Default::default() }), [11, 7, 8, 9, 10]);
        assert_eq!(ids(WishView::default()), [8, 9, 10, 11, 7]);
    }

    #[test]
    fn w52_m25h_native_offer_keeps_source_currency_free_bundle_and_unknown_atomic() {
        let mut it=sample_query_item();
        assert!(super::native_query_offer(&it).is_none());
        it.price.discount=75;
        assert!(super::native_query_offer(&it).is_none());
        it.formatted_price=Some("Unavailable".into());
        assert!(super::native_query_offer(&it).is_none());
        it.price.final_=Some(0);
        assert!(super::native_query_offer(&it).is_none(), "unavailable text is not a zero receipt");
        it.package_id=Some(91);
        it.price.discount=100;
        assert!(super::native_query_offer(&it).is_none(), "region unavailable dominates the package id");
        it.formatted_price=Some("$10.00".into());
        assert!(super::native_query_offer(&it).is_none(), "contradictory positive label is not Free");
        it.formatted_price=None;
        assert_eq!(super::native_query_offer(&it),Some((i18n::t!("Free").to_owned(),100)));
        it.price.final_=Some(499);
        it.price.discount=20;
        it.package_id=None; // a bundle may lack a single package ID
        for label in ["$4.99","CDN$ 4.99","4,99€","¥ 598.00","4 480₸"] {
            it.formatted_price=Some(label.to_owned());
            assert_eq!(super::native_query_offer(&it),Some((label.to_owned(),20)));
        }
        it.formatted_price=Some("Free".into());
        assert!(super::native_query_offer(&it).is_none());
        it.formatted_price=None;
        it.price.currency="EUR".into();
        assert_eq!(super::native_query_offer(&it),Some((store::Price::format(499,"EUR"),20)));
        it.coming_soon=true;
        assert!(super::native_query_offer(&it).is_none());
        assert!(!super::native_shelf_item_allowed(&it,super::NativeShelf::Specials,None,None,
            super::native_query_offer(&it).as_ref()));
        it.coming_soon=false;
        assert!(!super::native_shelf_item_allowed(&it,super::NativeShelf::Specials,Some(500),Some("USD"),
            super::native_query_offer(&it).as_ref()));
        it.package_id=Some(91);
        assert!(super::native_shelf_item_allowed(&it,super::NativeShelf::Specials,Some(500),Some("EUR"),
            super::native_query_offer(&it).as_ref()));
        it.is_free=true;it.price.final_=None;it.price.discount=0;
        assert_eq!(super::native_query_offer(&it),Some((i18n::t!("Free").to_owned(),0)));
    }

    #[test]
    fn store_query_sale_deadline_retires_amount_discount_and_specials_together() {
        use super::{NativeShelf,native_query_offer_at,native_shelf_item_allowed};
        use std::time::Duration;

        for (net, discount) in [(499, 50), (0, 100)] {
            let mut item=sample_query_item();
            item.price=store::Price {initial:Some(999),final_:Some(net),discount,currency:"USD".into()};
            item.package_id=Some(42);
            item.discount_ends=120;
            for (now, eligible) in [(None,false),
                (Some(Duration::from_millis(119_999)),true),
                (Some(Duration::from_secs(120)),false),
                (Some(Duration::from_secs(121)),false)]
            {
                let offer=native_query_offer_at(&item,now);
                assert_eq!(offer.as_ref().map(|(_, d)|*d),eligible.then_some(discount));
                assert_eq!(native_shelf_item_allowed(&item,NativeShelf::Specials,None,None,offer.as_ref()),eligible);
                assert_eq!(native_shelf_item_allowed(&item,NativeShelf::TopSellers,Some(500),Some("USD"),offer.as_ref()),eligible);
                assert!(native_shelf_item_allowed(&item,NativeShelf::TopSellers,None,None,offer.as_ref()),
                    "an unpriced catalog item still has an ordinary detail route");
            }
            item.discount_ends=0;
            assert_eq!(native_query_offer_at(&item,None).map(|(_,d)|d),Some(discount),
                "an omitted deadline does not invent one");
        }
    }

    use super::{NativeShelf, NativeShelfRead, NativeShelfAction, NativeShelfStatus, PageRest, Load, Store};
    use std::sync::{Arc, Mutex};

    fn with_shelf_ctx<R>(state:&client::State, f:impl FnOnce(&extensions::Ctx)->R)->R {
        let local=local::LocalState::default();
        let theme=ui::Theme::default();
        let (tx,_rx)=tokio::sync::mpsc::unbounded_channel();
        let client=client::Client::from_sender(tx);
        let mut registry=extensions::Registry::default();
        let mut actions=Vec::new();
        let ctx=extensions::Ctx::new(state,&local,&theme,1.0,&client,&mut registry,&mut actions);
        f(&ctx)
    }
    fn shelf_paid(id:u32,discount:u8,amount:u64,code:&str)->QueryItem {
        let mut item=sample_query_item();
        item.app_id=id;item.name=format!("Synthetic {id}");
        item.price=store::Price {initial:Some(amount+100), final_:Some(amount), discount, currency:code.into()};
        item.package_id=Some(id+1000);
        item
    }
    fn seed_shelf(store:&mut Store,ctx:&extensions::Ctx,kind:NativeShelf,visit:u64,
        reply:Result<(Vec<QueryItem>,PageRest),String>)->super::NativeShelfStamp {
        let scope=store.native_shelf_scope(ctx).unwrap();
        if store.native_shelf.as_ref().is_none_or(|r|r.scope!=scope || r.kind!=kind || r.visit!=visit) {
            store.native_shelf=Some(NativeShelfRead::new(scope,kind,visit));
        }
        store.native_shelf_request_sequence+=1;
        let generation=store.native_shelf_request_sequence;
        let slot=Arc::new(Mutex::new(match reply {
            Ok(r)=>Load::Ready(Arc::new(r)),Err(e)=>Load::Failed(e),
        }));
        let abort=store.rt.spawn(std::future::pending::<()>()).abort_handle();
        let read=store.native_shelf.as_mut().unwrap();
        read.retire_worker();read.request=generation;read.slot=Some((slot,abort));
        read.stamp()
    }

    #[test]
    fn w52_native_shelf_49th_cursor_specials_ceiling_retry_and_market_aba() {
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut store=Store::new(rt.handle().clone(),egui::Context::default());
        store.hidden.clear(); // explicit synthetic fixture, no descriptor IPC
        let mut state=client::State::default();
        state.apply(&client::Event::LoggedIn{steam_id:7,account:"fixture".into()});
        state.apply(&client::Event::LaunchEpoch{owner:7,epoch:12});
        state.apply(&client::Event::Link(client::Link::Online));
        state.country="US".into();
        state.apply(&client::Event::Wallet{balance:0,currency:1,pending:0});
        let kind=NativeShelf::Specials;
        let visit=22;
        let first=with_shelf_ctx(&state,|ctx| {
            let stamp=seed_shelf(&mut store,ctx,kind,visit,Ok(((1..=48).map(|id|shelf_paid(id,20,499,"USD")).collect(),
                PageRest{total:Some(49),next_start:Some(48)})));
            let page=store.native_shelf_page(ctx,kind,visit,true).unwrap();
            let NativeShelfStatus::Ready{items,..}=page.status else {panic!("synthetic receipt missing")};
            assert_eq!(items.len(),48);assert!(page.next && !page.previous);
            assert!(store.native_shelf_action(ctx,&stamp,NativeShelfAction::Next));
            assert!(!store.native_shelf_action(ctx,&stamp,NativeShelfAction::Next));
            stamp
        });
        with_shelf_ctx(&state,|ctx|{
            let read=store.native_shelf.as_ref().unwrap();assert_eq!(read.start(),48);
            let second=seed_shelf(&mut store,ctx,kind,visit,Ok((vec![shelf_paid(49,20,500,"USD")],
                PageRest{total:Some(49),next_start:None})));
            let page=store.native_shelf_page(ctx,kind,visit,true).unwrap();
            let NativeShelfStatus::Ready{items,..}=page.status else {panic!("second receipt missing")};
            assert_eq!(items[0].item.app_id,49);assert!(!page.next && page.previous);
            assert!(store.native_shelf_action(ctx,&second,NativeShelfAction::Open(49)));
            assert!(!store.native_shelf_action(ctx,&first,NativeShelfAction::Open(49)));
            assert!(store.native_shelf_action(ctx,&second,NativeShelfAction::Price(Some(500))));
            assert_eq!(store.native_shelf.as_ref().unwrap().start(),0);
            let filter=seed_shelf(&mut store,ctx,kind,visit,Ok((vec![shelf_paid(1,0,10,"USD"),shelf_paid(2,20,501,"USD"),shelf_paid(3,20,400,"EUR")],
                PageRest{total:None,next_start:Some(117)})));
            let page=store.native_shelf_page(ctx,kind,visit,true).unwrap();
            let NativeShelfStatus::Ready{items,..}=page.status else {panic!("filter receipt missing")};
            assert!(items.is_empty() && page.next,"empty visible page still advances real source cursor");
            assert!(!store.native_shelf_action(ctx,&filter,NativeShelfAction::Open(1)));
            assert!(store.native_shelf_action(ctx,&filter,NativeShelfAction::Next));
            assert_eq!(store.native_shelf.as_ref().unwrap().start(),117);
            let failed=seed_shelf(&mut store,ctx,kind,visit,Err("synthetic failure".into()));
            assert!(matches!(store.native_shelf_page(ctx,kind,visit,true).unwrap().status,NativeShelfStatus::Failed));
            assert!(store.native_shelf_action(ctx,&failed,NativeShelfAction::Retry));
            assert!(!store.native_shelf_action(ctx,&failed,NativeShelfAction::Retry));
        });
        let old=with_shelf_ctx(&state,|ctx|seed_shelf(&mut store,ctx,kind,visit,Ok((vec![shelf_paid(49,20,500,"USD")],
            PageRest{total:None,next_start:None}))));
        for country in ["CN","US"] {
            let event=client::Event::AccountInfo{persona_name:"fixture".into(),country:country.into()};
            state.apply(&event);
            // Pure fixture: event's exact native market reconciliation, no
            // actual network future is ever driven.
            with_shelf_ctx(&state,|ctx|store.reconcile_native_shelf_market(ctx));
        }
        with_shelf_ctx(&state,|ctx|{
            assert!(store.native_shelf.is_none());
            assert!(!store.native_shelf_action(ctx,&old,NativeShelfAction::Open(49)));
            let new=seed_shelf(&mut store,ctx,kind,visit,Ok((vec![shelf_paid(49,20,500,"USD")],PageRest{total:Some(1),next_start:None})));
            assert_ne!(old,new);
            let new_read=store.native_shelf.as_ref().unwrap();
            assert_eq!(new_read.limit,None);assert_eq!(new_read.start(),0);
            assert!(store.native_shelf_action(ctx,&new,NativeShelfAction::Open(49)));
            store.bp_toggle_descriptor(3);
            store.ratings.lock().unwrap().insert(49,vec![3]);
            assert!(!store.native_shelf_action(ctx,&new,NativeShelfAction::Open(49)));
            let denied=seed_shelf(&mut store,ctx,kind,visit,Ok((vec![shelf_paid(49,20,500,"USD")],PageRest{total:Some(1),next_start:None})));
            let page=store.native_shelf_page(ctx,kind,visit,true).unwrap();
            assert!(matches!(page.status,NativeShelfStatus::Ready{items,..} if items.is_empty()));
            assert!(!store.native_shelf_action(ctx,&denied,NativeShelfAction::Open(49)));
            store.close_native_shelf();
            assert!(!store.native_shelf_action(ctx,&denied,NativeShelfAction::Open(49)));
        });
    }

    #[test]
    fn w53_shelf_omitted_descriptor_stops_repaint_fetch_loop() {
        use super::{NativeShelfClassification as Class, NativeShelfRatingsWorker, SHELF_RATINGS_RETRY_DELAY};
        use std::collections::HashMap;
        use std::time::{Duration, Instant};

        #[derive(Default)]
        struct Provider {
            ids: Vec<Vec<u32>>,
            fresh: Vec<bool>,
            outputs: Vec<super::Shared<HashMap<u32, Vec<u32>>>>,
        }
        impl Provider {
            fn start(&mut self, store: &Store, ids: Vec<u32>, fresh: bool) -> NativeShelfRatingsWorker {
                self.ids.push(ids);
                self.fresh.push(fresh);
                let slot = Arc::new(Mutex::new(Load::Loading));
                self.outputs.push(slot.clone());
                (slot, store.rt.spawn(std::future::pending::<()>()).abort_handle())
            }
            fn reply(&self, result: Result<[(u32, Vec<u32>); 1], &str>) {
                *self.outputs.last().unwrap().lock().unwrap() = match result {
                    Ok(rows) => Load::Ready(HashMap::from(rows)),
                    Err(err) => Load::Failed(err.into()),
                };
            }
        }
        fn read(
            store: &mut Store, cx: &extensions::Ctx, provider: &mut Provider, allow: bool, now: Instant,
        ) -> (super::NativeShelfStamp, Vec<u32>, Class, bool) {
            let page = store.native_shelf_page_at(cx, NativeShelf::Specials, 3, allow, now,
                |s, ids, fresh| provider.start(s, ids, fresh)).unwrap();
            let NativeShelfStatus::Ready { items, classification, .. } = page.status else {
                panic!("fixture must stay on its live catalog receipt");
            };
            (page.stamp, items.into_iter().map(|card| card.item.app_id).collect(), classification, page.next)
        }

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut store = Store::new(rt.handle().clone(), egui::Context::default());
        store.hidden.clear();
        store.hidden.insert(3);
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn{steam_id:7,account:"shelf fixture".into()});
        state.apply(&client::Event::LaunchEpoch{owner:7,epoch:12});
        state.apply(&client::Event::Link(client::Link::Online));
        state.country = "US".into();
        state.apply(&client::Event::Wallet{balance:0,currency:1,pending:0});
        let mut provider = Provider::default();
        let now = Instant::now();
        let retry = now + SHELF_RATINGS_RETRY_DELAY;
        let old = with_shelf_ctx(&state, |cx| {
            let first = seed_shelf(&mut store, cx, NativeShelf::Specials, 3, Ok((
                vec![shelf_paid(42,20,499,"USD"), shelf_paid(43,20,499,"USD")],
                PageRest{total:Some(49),next_start:Some(48)},
            )));
            assert_eq!(read(&mut store,cx,&mut provider,false,now),
                (first.clone(),vec![],Class::Checking,true));
            assert!(provider.ids.is_empty(), "paint only must not start classification");
            for _ in 0..8 {
                assert_eq!(read(&mut store,cx,&mut provider,true,now),
                    (first.clone(),vec![],Class::Checking,true));
            }
            assert_eq!(provider.ids, [vec![42,43]]);
            // Partial success supplies real evidence for 43 only.
            provider.reply(Ok([(43, vec![])]));
            assert_eq!(read(&mut store,cx,&mut provider,true,now),
                (first.clone(),vec![43],Class::Unavailable{can_retry:false},true));
            assert!(store.native_shelf_action_at(cx,&first,NativeShelfAction::Open(43), now));
            assert!(!store.native_shelf_action_at(cx,&first,NativeShelfAction::Open(42), now));
            assert!(!store.native_shelf_action_at(cx,&first,NativeShelfAction::RetryRatings,now));
            for i in 0..8 {
                let tick = retry + Duration::from_millis(i);
                assert_eq!(read(&mut store,cx,&mut provider,true,tick),
                    (first.clone(),vec![43],Class::Unavailable{can_retry:true},true));
            }
            assert_eq!(provider.ids.len(),1, "repaints never resend a completed omission");
            assert!(store.ratings_pending.is_empty(), "shelf must not reenlist in the generic reader");
            assert!(store.native_shelf_action_at(cx,&first,NativeShelfAction::RetryRatings,retry));
            assert!(!store.native_shelf_action_at(cx,&first,NativeShelfAction::RetryRatings,retry));
            assert_eq!(read(&mut store,cx,&mut provider,true,retry),
                (first.clone(),vec![43],Class::Checking,true));
            provider.reply(Ok([(42,vec![])]));
            assert_eq!(read(&mut store,cx,&mut provider,true,retry),
                (first.clone(),vec![42,43],Class::Complete,true));
            assert_eq!(provider.ids, [vec![42,43],vec![42]]);
            assert!(store.native_shelf_action_at(cx,&first,NativeShelfAction::Next,retry));
            assert_eq!(store.native_shelf.as_ref().unwrap().start(),48);
            let next = seed_shelf(&mut store,cx,NativeShelf::Specials,3,Ok((
                vec![shelf_paid(44,20,499,"USD")],PageRest{total:Some(49),next_start:None},
            )));
            assert_eq!(read(&mut store,cx,&mut provider,true,retry),
                (next.clone(),vec![],Class::Checking,false));
            provider.reply(Err("synthetic provider error"));
            assert_eq!(read(&mut store,cx,&mut provider,true,retry),
                (next.clone(),vec![],Class::Unavailable{can_retry:false},false));
            let second_retry=retry+SHELF_RATINGS_RETRY_DELAY;
            assert_eq!(read(&mut store,cx,&mut provider,true,second_retry),
                (next.clone(),vec![],Class::Unavailable{can_retry:true},false));
            assert_eq!(provider.ids.len(),3,"provider errors must also settle");
            assert!(store.native_shelf_action_at(cx,&next,NativeShelfAction::RetryRatings,second_retry));
            assert_eq!(read(&mut store,cx,&mut provider,true,second_retry),
                (next.clone(),vec![],Class::Checking,false));
            assert_eq!(provider.ids, [vec![42,43],vec![42],vec![44],vec![44]]);
            next
        });
        let obsolete = Arc::clone(provider.outputs.last().unwrap());
        for country in ["CN","US"] {
            state.apply(&client::Event::AccountInfo{persona_name:"fixture".into(),country:country.into()});
            with_shelf_ctx(&state, |cx| store.reconcile_native_shelf_market(cx));
        }
        with_shelf_ctx(&state, |cx| {
            let fresh = seed_shelf(&mut store,cx,NativeShelf::Specials,3,Ok((
                vec![shelf_paid(44,20,499,"USD")],PageRest{total:Some(1),next_start:None},
            )));
            assert_eq!(read(&mut store,cx,&mut provider,true,retry),
                (fresh.clone(),vec![],Class::Checking,false));
            *obsolete.lock().unwrap() = Load::Ready(HashMap::from([(44, vec![])]));
            assert_eq!(read(&mut store,cx,&mut provider,true,retry),
                (fresh.clone(),vec![],Class::Checking,false));
            assert!(!store.native_shelf_action_at(cx,&old,NativeShelfAction::Open(44),retry));
            assert!(!store.native_shelf_action_at(cx,&old,NativeShelfAction::RetryRatings,retry));
            provider.reply(Ok([(44,vec![3])]));
            assert_eq!(read(&mut store,cx,&mut provider,true,retry),
                (fresh.clone(),vec![],Class::Complete,false));
            assert!(!store.native_shelf_action_at(cx,&fresh,NativeShelfAction::Open(44),retry));
            assert!(!store.native_shelf_action_at(cx,&fresh,NativeShelfAction::RetryRatings,retry));
            assert_eq!(provider.ids, [vec![42,43],vec![42],vec![44],vec![44],vec![44]]);
            assert_eq!(provider.fresh, [false,true,false,true,false],
                "only explicit retries bypass reusable data, never first paint or a new market");
        });
    }

    #[test]
    fn counts_browse_and_wishlist_filters_accurately() {
        let mut f = store::query::Filters::default();
        assert_eq!(browse_filter_count(&f, false), 0);
        f.only_discounted = true;
        f.coming_soon = true;
        f.tags.push(19);
        assert_eq!(browse_filter_count(&f, true), 4);

        let mut w = WishView::default();
        assert_eq!(wishlist_filter_count(&w), 0);
        w.on_sale = true;
        w.platform = 3;
        w.max_price = Some(500);
        w.query = "hades".into();
        assert_eq!(wishlist_filter_count(&w), 4);
    }

    #[test]
    fn formats_discount_expiry_windows() {
        let now = 1_700_000_000;
        assert_eq!(discount_ends_at(0, now), None);
        assert_eq!(discount_ends_at(now, now), None);
        assert!(discount_ends_at(now + 7_200, now).is_some_and(|s| s.contains('2')));
        assert!(discount_ends_at(now + 86_400 * 5, now).is_some_and(|s| s.contains("2023")));
    }

    #[test]
    fn result_row_and_cart_prices_localize_free_and_zero_cent_items_in_chinese() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            // Free / Free to Play formatted labels -> "免费"
            let mut free_text = sample_query_item();
            free_text.formatted_price = Some("Free".into());
            assert_eq!(result_row_price(&free_text), Some(("免费".into(), None, 0)));

            let mut f2p_text = sample_query_item();
            f2p_text.formatted_price = Some("Free to Play".into());
            assert_eq!(result_row_price(&f2p_text), Some(("免费".into(), None, 0)));

            // 0-cent item even with formatted "$0.00" -> "免费"
            let mut zero_cent = sample_query_item();
            zero_cent.price.final_ = Some(0);
            zero_cent.formatted_price = Some("$0.00".into());
            assert_eq!(result_row_price(&zero_cent), Some(("免费".into(), None, 0)));

            // 100%-off 0-cent giveaway preserves original price and discount badge
            let mut giveaway = sample_query_item();
            giveaway.price.initial = Some(6800);
            giveaway.price.final_ = Some(0);
            giveaway.price.discount = 100;
            giveaway.formatted_price = Some("¥ 0.00".into());
            giveaway.formatted_original = Some("¥ 68.00".into());
            assert_eq!(
                result_row_price(&giveaway),
                Some(("免费".into(), Some("¥ 68.00"), 100))
            );

            // is_free or 0-cent package with omitted formatted_price -> "免费"
            let mut free_flag = sample_query_item();
            free_flag.is_free = true;
            assert_eq!(result_row_price(&free_flag), Some(("免费".into(), None, 0)));

            let mut zero_pkg = sample_query_item();
            zero_pkg.package_id = Some(42);
            zero_pkg.price.final_ = Some(0);
            assert_eq!(result_row_price(&zero_pkg), Some(("免费".into(), None, 0)));

            // Unpriced/unavailable item (no bpo, not free) and coming-soon stay None
            let mut unavailable = sample_query_item();
            unavailable.price.final_ = Some(0);
            assert_eq!(result_row_price(&unavailable), None);

            let mut coming = sample_query_item();
            coming.coming_soon = true;
            coming.is_free = true;
            coming.formatted_price = Some("Free".into());
            assert_eq!(result_row_price(&coming), None);

            // Paid discounted item stays untouched
            let mut paid = sample_query_item();
            paid.price.initial = Some(6800);
            paid.price.final_ = Some(3400);
            paid.price.discount = 50;
            paid.formatted_price = Some("¥ 34.00".into());
            paid.formatted_original = Some("¥ 68.00".into());
            assert_eq!(
                result_row_price(&paid),
                Some(("¥ 34.00".into(), Some("¥ 68.00"), 50))
            );

            // Cart price localizes free labels, keeps paid currency, and handles empty
            assert_eq!(cart_price("Free"), "免费");
            assert_eq!(cart_price("Free to Play"), "免费");
            assert_eq!(cart_price("¥ 68.00"), "¥ 68.00");
            assert_eq!(cart_price("$19.99"), "$19.99");
            assert_eq!(cart_price("   "), i18n::tr("Unknown"));
        });
    }

    #[test]
    fn wishlist_rank_and_platform_labels_localize_en_and_zh() {
        crate::builtin::with_language(i18n::Lang::English, || {
            assert_eq!(WishSort::Rank.label(), "Your rank");
            assert_eq!(wishlist_platform_label(0), "Any platform");
            assert_eq!(wishlist_platform_label(1), "Windows");
            assert_eq!(wishlist_platform_label(2), "macOS");
            assert_eq!(wishlist_platform_label(3), "Linux");
            assert_eq!(wishlist_platform_label(99), "Any platform");
        });
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            assert_eq!(WishSort::Rank.label(), "您的排序");
            assert_eq!(wishlist_platform_label(0), "不限平台");
            assert_eq!(wishlist_platform_label(1), "Windows");
            assert_eq!(wishlist_platform_label(2), "macOS");
            assert_eq!(wishlist_platform_label(3), "Linux");
            assert_eq!(wishlist_platform_label(99), "不限平台");
        });
    }
}
