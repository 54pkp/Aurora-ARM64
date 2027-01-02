//! Steam inventory, native (Econ.GetInventoryItemsWithDescriptions over the
//! Steam connection). Works for your own inventory and for public ones.
//! Open with `ctx.navigate("inventory", Some("<steamid>"))` or
//! `"<steamid>/<appid>[/<assetid>]"` to select a game or one exact item.

use client::{Command, Event};
use egui::{Align, Align2, Color32, CornerRadius, Layout, Margin, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::{Ctx, Extension, Manifest, PageSpec};
use i18n::t;
use model::{AppId, InventoryItem, Relationship, SteamId, art};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};
use ui::{Theme, icons, widgets as w};

/// Bound modal lifetime only. A timeout never proves a write failed.
const IN_FLIGHT_TIMEOUT: Duration = Duration::from_secs(25);
const LISTINGS_REFRESH_COOLDOWN: Duration = Duration::from_secs(2);

#[path = "inventory_market.rs"]
mod market;
pub(crate) use market::{StripSale, StripSaleKind};
#[path = "inventory_trade.rs"]
mod trade;

/// Games with community inventories: (app, context, name). 753/6 is Steam's
/// own inventory (trading cards, backgrounds, emoticons, boosters).
const KNOWN: &[(AppId, u64, &str)] = &[
    (753, 6, "Steam"),
    (730, 2, "Counter-Strike 2"),
    (570, 2, "Dota 2"),
    (440, 2, "Team Fortress 2"),
    (252490, 2, "Rust"),
    (578080, 2, "PUBG: BATTLEGROUNDS"),
    (218620, 2, "PAYDAY 2"),
    (304930, 2, "Unturned"),
    (232090, 2, "Killing Floor 2"),
    (322330, 1, "Don't Starve Together"),
    (2923300, 2, "Banana"),
];

/// A tab is scoped to one inventory context; labels are never identity.
pub(crate) type InventoryTab = (AppId, u64, String, Option<u32>);

// image_chip sizes itself to a single unwrapped line. Reserve its icon,
// padding and count before fitting just the user-supplied title.
fn inventory_tab_label(ui: &Ui, title: &str, count: &str, width: f32) -> String {
    let font = w::font_medium(13.5);
    let suffix = format!("  {count}");
    let count_width = ui.painter().layout_no_wrap(suffix.clone(), font.clone(), Color32::PLACEHOLDER).size().x;
    let mut job = egui::text::LayoutJob::single_section(
        title.replace(['\n', '\r'], " "), egui::TextFormat::simple(font, Color32::PLACEHOLDER),
    );
    job.wrap.max_width = (width - (5.0 + 28.0 + 10.0 + 14.0) - count_width - 2.0).max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    let mut label = galley.rows.first().map(|row| row.text()).unwrap_or_default();
    label.push_str(&suffix);
    label
}

pub(crate) fn inventory_tabs(state: &client::State, owner: SteamId) -> Vec<InventoryTab> {
    if owner == 0 || (!state.online() && owner != state.steam_id) { return Vec::new(); }
    if let Some(Ok(apps)) = state.inventory_apps.get(&owner) {
        return apps
            .iter()
            .flat_map(|a| {
                let sections: Vec<_> = a.contexts.iter().filter(|c| c.2 > 0).collect();
                let sections = if sections.is_empty() { a.contexts.iter().take(1).collect() } else { sections };
                let multi = sections.len() > 1;
                sections.into_iter().map(move |c| {
                    let title = if multi && !c.1.is_empty() { format!("{} · {}", a.name, c.1) } else { a.name.clone() };
                    (a.app_id, c.0, title, Some(c.2))
                })
            })
            .collect();
    }
    // A failed or still-pending app directory is not a failed inventory.
    // Prioritize positive evidence and verify both the cache key and payload.
    let mut loaded: Vec<_> = state.inventories.iter().filter_map(|(&(who, app, cx), inv)| {
        (who == owner && app != 0 && cx != 0 &&
            (inv.steam_id, inv.app_id, inv.context_id) == (owner, app, cx) &&
            inv.error.is_none() && !inv.items.is_empty()).then_some((app, cx, inv.items.len()))
    }).collect();
    loaded.sort_unstable_by_key(|&(a, c, n)| (std::cmp::Reverse(n), a, c));
    let mut tabs = Vec::new();
    for (app, cx, _) in loaded {
        let title = state.app_name(app).map(str::to_owned)
            .or_else(|| KNOWN.iter().find(|k| k.0 == app).map(|k| k.2.to_owned()))
            .unwrap_or_else(|| app.to_string());
        tabs.push((app, cx, title, None));
    }
    for &(app, cx, name) in KNOWN {
        let plausible = matches!(app, 440 | 570 | 730 | 753) || if owner == state.steam_id {
            state.apps.as_ref().is_none_or(|owned| owned.contains_key(&app))
        } else {
            !matches!(state.player_games.get(&owner), Some(Ok(games)) if !games.iter().any(|g| g.app_id == app))
        };
        if plausible && !tabs.iter().any(|(a, c, _, _)| (*a, *c) == (app, cx)) {
            tabs.push((app, cx, state.app_name(app).unwrap_or(name).to_owned(), None));
        }
    }
    tabs
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Sort {
    #[default]
    Newest,
    Name,
    Kind,
    Price,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum View {
    #[default]
    Items,
    Listings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingCancel {
    Listing(u64),
    BuyOrder(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ExternalHandoff {
    id: u64,
    owner: SteamId,
    asset_id: Option<u64>,
    location: Option<(AppId, u64)>,
    view: View,
    label: String,
    url: String,
}

const COMMUNITY_MARKET: &str = "https://steamcommunity.com/market/";
#[derive(Debug, PartialEq, Eq)]
enum InventoryLink {
    Market,
    Copy(String),
    Browser(String),
}

/// The genuine market root is always native. Item links still require the
/// owner-bound dialog. Copy never opens a URL, even on desktop.
fn inventory_link(raw: &str, copy: bool, odin_session: Option<&str>) -> Option<InventoryLink> {
    let url = validate_external_url(raw)?;
    if copy { return Some(InventoryLink::Copy(url)); }
    if url.trim_end_matches('/') == COMMUNITY_MARKET.trim_end_matches('/') {
        return Some(InventoryLink::Market);
    }
    (odin_session != Some("1")).then_some(InventoryLink::Browser(url))
}

fn activate_inventory_link(ui: &Ui, ctx: &mut Ctx, raw: &str, copy: bool) {
    let session = std::env::var("AURORA_ODIN_SESSION").ok();
    match inventory_link(raw, copy, session.as_deref()) {
        Some(InventoryLink::Market) => ctx.navigate("market", None),
        Some(InventoryLink::Copy(url)) => ui.ctx().copy_text(url),
        Some(InventoryLink::Browser(url)) => { crate::links::open_http(&url); }
        None => {}
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ItemSnapshot {
    asset_id: u64,
    context_id: u64,
    amount: u64,
    tradable: bool,
    marketable: bool,
}

impl ItemSnapshot {
    fn from_item(item: &InventoryItem) -> Self {
        Self {
            asset_id: item.asset_id,
            context_id: item.context_id,
            amount: item.amount,
            tradable: item.tradable,
            marketable: item.marketable,
        }
    }
}

/// Validate that a browser handoff target is a well-formed http(s) URL
/// without control/bidi characters, embedded whitespace, backslashes,
/// userinfo spoofing, or malformed host/port.
fn validate_external_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('\\')
        || trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f)
        || trimmed.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        })
    {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return None;
    }
    if let Some(p) = port {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.parse::<u16>().is_err() {
            return None;
        }
    }
    Some(trimmed.to_string())
}

// TextEdit keeps undo history outside our draft strings. Reopening the
// same asset or changing partners must not revive old text via Undo.
fn draft_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

// A local transport interruption is not a new navigation. Retain only the
// numeric read intent, never a painted row, operation, or private snapshot.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ReadVisit {
    #[default]
    Active,
    WaitingLogin,
    Unverified,
    // The old Embedded route may still exist but belongs to no current viewer.
    Retired,
}

#[derive(Default)]
pub struct Inventory {
    read_visit: ReadVisit,
    input_epoch: u64,
    owner: Option<SteamId>,
    active_account: SteamId,
    access: Option<std::sync::Arc<()>>,
    rendered_owner: SteamId,
    app: Option<(AppId, u64)>,
    // Ordinary tab selection follows the directory; explicit route scopes do not.
    directory_tab: bool,
    selected: Option<u64>,
    search: String,
    tradable_only: bool,
    marketable_only: bool,
    sort: Sort,
    requested: HashSet<(SteamId, AppId, u64)>,
    games_requested: HashSet<SteamId>,
    apps_requested: HashSet<SteamId>,
    /// Game asked for by a link, resolved once the list of games is known.
    want_app: Option<AppId>,
    /// Explicit deep-link selection. Keep the intent while a list loads or a
    /// filter hides the tile; never substitute a different item in the detail.
    /// User selection, account/owner changes and subsequent navigation release it.
    want_asset: Option<u64>,
    view: View,
    /// Tag filters: category -> chosen values (any value in a category,
    /// every category must match), like Steam's advanced filters.
    tags: BTreeMap<String, HashSet<String>>,
    group: bool,
    show_prices: bool,
    price_queue: VecDeque<(AppId, String)>,
    price_asked: HashSet<(AppId, String)>,
    full_asked: HashSet<(AppId, String)>,
    full_in_flight: HashSet<(AppId, String)>,
    next_price_at: f64,
    last_currency: Option<i32>,
    /// Explicit quote refresh waiting for a *verified* wallet currency. Bound
    /// to signed-in user, inventory owner, app, context and asset. Read only.
    wallet_quote_retry: Option<(SteamId, SteamId, AppId, u64, u64)>,
    sell: Option<market::SellDialog>,
    pending_sell: Option<(AppId, u64, u64, Instant)>,
    /// The trade offer being put together.
    trade: Option<trade::TradeDialog>,
    pending_trade: Option<(SteamId, Instant)>,
    receipt_unknown: bool,
    cancel_frame: u64,
    confirm_cancel: Option<PendingCancel>,
    cancelling_listing: Option<(u64, Instant)>,
    cancelling_buy_order: Option<(u64, Instant)>,
    external_handoff: Option<ExternalHandoff>,
    listings_requested: bool,
    last_listings_refresh: Option<Instant>,
}

pub(crate) fn inventory_location(
    arg: Option<&str>,
) -> (Option<SteamId>, Option<AppId>, Option<u64>, Option<u64>) {
    let nonzero = |s: &str| s.parse::<u64>().ok().filter(|&v| v != 0);
    let mut parts = arg.unwrap_or_default().split('/');
    let owner = parts.next().and_then(nonzero);
    let app = parts.next().and_then(|s| s.parse::<AppId>().ok()).filter(|&v| v != 0);
    if owner.is_none() || app.is_none() {
        return (owner, app, None, None);
    }
    let next = parts.next();
    if let Some(context) = next.and_then(|s| s.strip_prefix('@')) {
        let context = nonzero(context);
        let asset = parts.next().and_then(nonzero);
        if parts.next().is_none() && context.is_some() {
            return (owner, app, context, asset);
        }
        return (owner, None, None, None);
    }
    let asset = next.and_then(nonzero).filter(|_| parts.next().is_none());
    (owner, app, None, asset)
}

fn inventory_price(state: &client::State, app: AppId, item: &InventoryItem, currency: Option<i32>) -> Option<u64> {
    let quote = state.market_prices.get(&(app, item.market_hash_name.clone()))?.as_ref().ok()?;
    if Some(quote.currency) != currency { return None; }
    quote.lowest_sell.or_else(|| quote.lowest.as_deref().and_then(model::parse_money))
}

/// A cache hit is not usable if its payload does not describe the exact tab.
fn scoped_inventory(
    state: &client::State, owner: SteamId, app: AppId, cx: u64,
) -> Option<&model::Inventory> {
    state.inventories.get(&(owner, app, cx))
        .filter(|i| (i.steam_id, i.app_id, i.context_id) == (owner, app, cx))
}

/// Refreshing and a successful empty result are distinct even when an older
/// successful snapshot for the same key is still cached.
fn visible_inventory(state: &client::State, owner: SteamId, app: AppId, cx: u64) -> Option<&model::Inventory> {
    if state.inventory_refreshing(owner, app, cx) { return None; }
    scoped_inventory(state, owner, app, cx)
}

/// A read-only navigation intent is never proof that an item still exists,
/// belongs to the owner, or is the currently visible app/context.
fn linked_inventory_item(
    inv: &model::Inventory, owner: SteamId, app: AppId, cx: u64, asset: u64,
) -> Option<&InventoryItem> {
    if asset == 0 || inv.error.is_some() || (inv.steam_id, inv.app_id, inv.context_id) != (owner, app, cx) {
        return None;
    }
    inv.items.iter().find(|i| i.asset_id == asset && i.context_id == cx)
}

fn in_inventory_context(item: &InventoryItem, cx: u64) -> bool {
    item.asset_id != 0 && item.context_id == cx
}

// First matching row wins before search, tag filters or grouping. Two assets
// with the same name still count separately; a repeated page never counts twice.
fn exact_inventory_rows(inv: &model::Inventory, cx: u64) -> Vec<&InventoryItem> {
    let mut assets = HashSet::new();
    inv.items.iter().filter(|i| in_inventory_context(i, cx) && assets.insert(i.asset_id)).collect()
}

fn linked_item_missing_message(inv: &model::Inventory, cx: u64, rows: &[&InventoryItem]) -> &'static str {
    // A failed load, missing rows or mismatched context cannot prove absence.
    if inv.error.is_none() && rows.len() == inv.total as usize
        && inv.items.iter().all(|i| in_inventory_context(i, cx))
    {
        t!("The linked item is not in this inventory.")
    } else {
        t!("The loaded inventory does not yet confirm the linked item.")
    }
}

type TagCounts<'a> = BTreeMap<&'a str, BTreeMap<&'a str, (usize, Option<&'a str>)>>;

fn tag_counts<'a>(rows: &[&'a InventoryItem]) -> TagCounts<'a> {
    let mut cats = TagCounts::new();
    for &item in rows {
        let mut seen = HashSet::new();
        for (c, v, color) in &item.tags {
            let (c, v) = (c.as_str(), v.as_str());
            if !c.is_empty() && !v.is_empty() && seen.insert((c, v)) {
                cats.entry(c).or_default().entry(v).or_insert((0, color.as_deref())).0 += 1;
            }
        }
    }
    cats
}

/// Action labels are presented to the user, but links may contain asset IDs.
#[derive(Clone, Copy)]
struct StackActionLabels<'a>(&'a [(String, String)]);

impl PartialEq for StackActionLabels<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0.iter().map(|(label, _)| label).eq(other.0.iter().map(|(label, _)| label))
    }
}
impl Eq for StackActionLabels<'_> {}

impl Hash for StackActionLabels<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.len().hash(state);
        for (label, _) in self.0 {
            label.hash(state);
        }
    }
}

/// Similar class IDs do not prove equal presentation or per-asset restrictions.
/// Borrow and compare the visible values, not the representative's action URLs.
#[derive(PartialEq, Eq, Hash)]
struct StackKey<'a> {
    market: (u64, &'a str, &'a str, bool, bool, bool, u32, u32, &'a [String], Option<u64>),
    art: (&'a str, Option<&'a str>, Option<&'a str>, Option<&'a str>),
    kind: &'a str,
    description: &'a [(String, Option<String>)],
    tags: &'a [(String, String, Option<String>)],
    card_set: Option<(AppId, bool)>,
    action_labels: StackActionLabels<'a>,
}

fn stack_key(item: &InventoryItem) -> StackKey<'_> {
    StackKey {
        market: (item.class_id, &item.name, &item.market_hash_name, item.tradable, item.marketable,
            item.commodity, item.trade_hold_days, item.market_hold_days, &item.owner_notes,
            item.market_fee.map(f64::to_bits)),
        art: (&item.icon, item.icon_large.as_deref(), item.name_color.as_deref(), item.background.as_deref()),
        kind: &item.kind,
        description: &item.description,
        tags: &item.tags,
        card_set: item.card_set,
        action_labels: StackActionLabels(&item.actions),
    }
}

impl Extension for Inventory {
    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn manifest(&self) -> Manifest {
        Manifest { id: "inventory", name: "Inventory", author: "Aurora", description: "Steam inventory", core: true, ..Manifest::DEFAULT }
    }

    fn pages(&self) -> Vec<PageSpec> {
        vec![PageSpec::new("inventory", "Inventory", icons::BACKPACK).hidden().order(960)]
    }

    fn on_navigate(&mut self, _page: &str, arg: Option<&str>) {
        let waiting_login = self.read_visit == ReadVisit::WaitingLogin;
        if self.read_visit != ReadVisit::Active {
            // A real route change (including Back or an ordinary own-inventory
            // open) supersedes the interrupted foreign visit in its entirety.
            self.read_visit = ReadVisit::Active;
            self.owner = None;
            self.app = None;
            self.want_app = None;
            self.selected = None;
            self.rendered_owner = 0;
        }
        self.clear_drafts();
        self.want_asset = None;
        if arg == Some("listings") {
            self.owner = None;
            self.app = None;
            self.want_app = None;
            self.selected = None;
            self.search.clear();
            self.tags.clear();
            self.price_queue.clear();
            self.clear_drafts();
            self.listings_requested = false;
            self.view = View::Listings;
            return;
        }
        let (owner, app, context, asset) = inventory_location(arg);
        let same_owner = self.owner == owner || (self.active_account != 0
            && self.resolved_owner(self.active_account) == owner.unwrap_or(self.active_account));
        self.owner = owner;
        if !same_owner {
            self.app = None;
            self.want_app = None;
            self.selected = None;
            self.search.clear();
            self.tags.clear();
            self.price_queue.clear();
            self.clear_drafts();
            self.view = View::Items;
        } else if self.view == View::Listings {
            self.view = View::Items;
            self.clear_drafts();
        }
        if let Some(app) = app {
            self.view = View::Items;
            if let Some(cx) = context {
                if self.app != Some((app, cx)) {
                    self.select_tab(app, cx);
                } else {
                    self.want_app = None;
                }
                if asset.is_some() { self.select_item(None); }
            } else if same_owner && self.app.is_some_and(|(current, _)| current == app) {
                // A legacy route keeps its chosen context, but the asset ID
                // does not become selected until the exact snapshot proves it.
                if asset.is_some() { self.select_item(None); }
                self.want_app = None;
            } else {
                self.tags.clear();
                self.price_queue.clear();
                self.want_app = Some(app);
                self.app = None;
                self.select_item(None);
            }
            self.want_asset = asset;
            self.directory_tab = false;
        }
        if waiting_login && self.foreign_items(self.active_account) {
            self.read_visit = ReadVisit::WaitingLogin;
        }
    }

    fn page(&mut self, _page: &str, ui: &mut Ui, ctx: &mut Ctx) {
        // An extension can miss broadcasts while disabled. Also compare the
        // exact connection on first paint, including a same-account relogin.
        self.sync_access(ctx.state.inventory_access.as_ref(), ctx.state.steam_id);
        self.sync_account(ctx.state.steam_id);
        if !ctx.state.online() && self.foreign_items(ctx.state.steam_id) && self.read_visit != ReadVisit::WaitingLogin {
            self.interrupt_read(ctx.state.steam_id, ReadVisit::WaitingLogin);
        }
        if self.input_epoch == 0 {
            self.draw_inventory(ui, ctx);
        } else {
            // A release from a now-retired transport cannot hit a row (or a
            // tab) in the next interactive view, even when all numeric IDs match.
            ui.push_id(("inventory-read-visit", self.input_epoch), |ui| self.draw_inventory(ui, ctx));
        }
    }

    fn on_event(&mut self, event: &Event, ctx: &mut Ctx) {
        self.handle_event(event, ctx);
    }
}

impl Inventory {
    fn draw_inventory(&mut self, ui: &mut Ui, ctx: &mut Ctx) {
        let t = ctx.theme.clone();
        self.expire_stale_in_flight(Instant::now());
        if self.receipt_unknown {
            ui.horizontal_wrapped(|ui| {
                ui.label(w::text(t!("The result is unknown. Check My listings or trade offers before trying again."), 13.0, t.away));
                if w::button(ui, &t, None, t!("I checked the result"), w::Kind::Ghost, w::Size::Sm).clicked() {
                    // Acknowledgement only: no replay and no retained draft.
                    self.receipt_unknown = false;
                }
            });
        } else if self.pending_write() && self.sell.is_none() && self.trade.is_none() {
            ui.label(w::text(t!("Waiting for Steam to report the result. Do not submit again."), 13.0, t.text_dim));
        }
        if self.read_visit != ReadVisit::Active {
            let reason = if !ctx.state.online() {
                t!("Offline")
            } else if self.read_visit == ReadVisit::Unverified && self.want_asset.is_some() {
                t!("The loaded inventory does not yet confirm the linked item.")
            } else {
                t!("Inventory unavailable")
            };
            w::empty(ui, &t, icons::BACKPACK, t!("Inventory"), reason);
            return;
        }
        let owner = self.resolved_owner(ctx.state.steam_id);
        let mine = owner == ctx.state.steam_id && ctx.state.steam_id != 0;
        if owner == 0 {
            self.clear_drafts();
            w::empty(ui, &t, icons::BACKPACK, t!("Sign in to see your inventory"), "");
            return;
        }
        self.sync_owner(owner, mine);
        let currency = wallet_currency(ctx);
        if self.sync_currency(currency) {
            ctx.toast(t!("Sale details changed. Review the item and price again."));
        }
        if currency.is_none() {
            ui.label(w::text(t!("Wallet currency unavailable. Prices and selling are disabled."), 13.0, t.away));
        }
        let lang = i18n::language().steam_name().to_string();
        if !mine && ctx.state.online() && self.games_requested.insert(owner) {
            ctx.send(Command::LoadPlayerGames { steam_id: owner, language: lang.clone() });
        }

        let directory_refreshing = ctx.state.inventory_apps_refreshing(owner);
        let directory_sent = ctx.state.online() && self.apps_requested.insert(owner) && !directory_refreshing;
        if directory_sent {
            ctx.send(Command::LoadInventoryApps { steam_id: owner });
        }
        // One tab per inventory section, from Steam's own list of games with
        // items. Only if that list can't be read, probe well-known games.
        let listed = ctx.state.inventory_apps.get(&owner);
        let fallback = !matches!(listed, Some(Ok(_)));
        let tabs = inventory_tabs(ctx.state, owner);
        let exact_category = self.want_asset.is_some() && self.app.is_some();
        // Explicit asset routes already know the category. Only speculative
        // probing has to await the directory.
        if !exact_category && (listed.is_none() || (directory_refreshing || directory_sent) && tabs.is_empty())
            && !tabs.iter().any(|(a, c, _, _)| {
                visible_inventory(ctx.state, owner, *a, *c).is_some_and(|i| i.error.is_none() && !i.items.is_empty())
            })
        {
            self.select_item(None);
            egui::Frame::new().inner_margin(Margin::symmetric(28, 22)).show(ui, |ui| {
                self.header(ui, &t, ctx, owner, mine, &[]);
                if mine && self.view == View::Listings {
                    self.listings_tab_chip(ui, &t, ctx);
                    if !self.listings_requested {
                        self.listings_requested = true;
                        ctx.send(Command::LoadMyListings);
                    }
                    ui.add_space(12.0);
                    self.listings_page(ui, &t, ctx);
                } else {
                    skeleton_grid(ui, &t);
                }
            });
            self.sell_dialog(ui, &t, ctx);
            self.trade_dialog(ui, &t, ctx);
            self.external_handoff_dialog(ui, &t, owner, ctx);
            return;
        }
        if ctx.state.online() && !directory_refreshing && !directory_sent && matches!(listed, Some(Err(_))) {
            for (app, cx, _, _) in &tabs {
                if !ctx.state.inventory_refreshing(owner, *app, *cx)
                    && scoped_inventory(ctx.state, owner, *app, *cx).is_none()
                    && self.requested.insert((owner, *app, *cx))
                {
                    ctx.send(Command::LoadInventory { steam_id: owner, app_id: *app, context_id: *cx, language: lang.clone() });
                }
            }
        }
        // A game asked for by link, then the biggest inventory first.
        if let Some(want) = self.want_app.take() {
            if let Some(tab) = tabs.iter().find(|x| x.0 == want) {
                self.app = Some((tab.0, tab.1));
            } else {
                self.app = Some((want, KNOWN.iter().find(|k| k.0 == want).map(|k| k.1).unwrap_or(2)));
            }
        }
        if !fallback && !directory_refreshing && !directory_sent && self.view == View::Items {
            self.reconcile_directory_tab(&tabs);
        }
        if self.app.is_none() {
            if !fallback {
                self.app = tabs.first().map(|x| (x.0, x.1));
            } else if let Some((a, c, _, _)) = tabs.first().filter(|(a, c, _, _)| {
                visible_inventory(ctx.state, owner, *a, *c).is_some_and(|i| i.error.is_none() && !i.items.is_empty())
            }) {
                self.app = Some((*a, *c));
            } else if tabs.iter().all(|(a, c, _, _)| visible_inventory(ctx.state, owner, *a, *c).is_some()) {
                self.app = Some((753, 6));
            }
            self.directory_tab = self.app.is_some();
        }
        if tabs.is_empty() && !fallback && !exact_category {
            self.select_item(None);
            egui::Frame::new().inner_margin(Margin::symmetric(28, 22)).show(ui, |ui| {
                self.header(ui, &t, ctx, owner, mine, &tabs);
                if mine {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                        self.listings_tab_chip(ui, &t, ctx);
                    });
                    if !self.listings_requested {
                        self.listings_requested = true;
                        ctx.send(Command::LoadMyListings);
                    }
                    if self.view == View::Listings {
                        ui.add_space(12.0);
                        self.listings_page(ui, &t, ctx);
                        return;
                    }
                    ui.add_space(18.0);
                }
                w::empty(ui, &t, icons::BACKPACK, t!("No items here"), t!("This inventory is empty."));
            });
            self.sell_dialog(ui, &t, ctx);
            self.trade_dialog(ui, &t, ctx);
            self.external_handoff_dialog(ui, &t, owner, ctx);
            return;
        }
        let (app, cx) = self.app.unwrap_or((753, 6));
        let inventory = scoped_inventory(ctx.state, owner, app, cx);
        let refreshing = ctx.state.inventory_refreshing(owner, app, cx);
        if !refreshing && inventory.is_some_and(|i| i.error.is_none()) {
            self.requested.remove(&(owner, app, cx));
        } else if ctx.state.online() && !refreshing && inventory.is_none() && self.requested.insert((owner, app, cx)) {
            ctx.send(Command::LoadInventory { steam_id: owner, app_id: app, context_id: cx, language: lang.clone() });
        }

        egui::Frame::new().inner_margin(Margin::symmetric(28, 22)).show(ui, |ui| {
            self.header(ui, &t, ctx, owner, mine, &tabs);
            // Game tabs with counts.
            let available = ui.available_width();
            let columns = ((available + 8.0) / 224.0).floor().max(1.0);
            let tab_width = ((available + 8.0) / columns - 8.0).floor();
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                for (a, c, title, listed) in &tabs {
                    let inv = scoped_inventory(ctx.state, owner, *a, *c);
                    let count = if ctx.state.inventory_refreshing(owner, *a, *c) {
                        "…".to_string()
                    } else {
                        match (listed, inv) {
                            (Some(n), _) => n.to_string(),
                            (None, Some(i)) if i.error.is_some() => "—".to_string(),
                            (None, Some(i)) => i.total.to_string(),
                            (None, None) => "…".to_string(),
                        }
                    };
                    // Steam's own icon for the game, else its header art.
                    let icon = match ctx.state.inventory_apps.get(&owner) {
                        Some(Ok(list)) => list.iter().find(|x| x.app_id == *a).and_then(|x| x.icon.clone()),
                        _ => None,
                    }
                    .unwrap_or_else(|| art::header(*a));
                    let label = inventory_tab_label(ui, title, &count, tab_width);
                    let chip = w::image_chip(ui, &t, Some(&icon), &label,
                        self.view == View::Items && (*a, *c) == (app, cx));
                    if chip.on_hover_text(title).clicked() {
                        self.select_tab(*a, *c);
                    }
                }
                if mine {
                    self.listings_tab_chip(ui, &t, ctx);
                }
            });
            if mine && !self.listings_requested {
                self.listings_requested = true;
                ctx.send(Command::LoadMyListings);
            }
            if self.view == View::Listings {
                ui.add_space(12.0);
                self.listings_page(ui, &t, ctx);
                return;
            }
            // Tab chips run before the old snapshot is painted. If a chip
            // switched tabs, defer that body entirely, including its selection
            // and actions, rather than stamp an old asset into the new tab.
            if !self.items_pass_is_current(ctx.state.steam_id, owner, app, cx) {
                ui.ctx().request_repaint();
                return;
            }
            ui.add_space(18.0);

            let Some(inv) = visible_inventory(ctx.state, owner, app, cx).cloned() else {
                self.select_item(None);
                if self.want_asset.is_some() {
                    ui.label(w::text(t!("Loading items…"), 13.5, t.text_faint));
                }
                skeleton_grid(ui, &t);
                return;
            };
            if let Some(err) = &inv.error {
                self.select_item(None);
                if err == "private" {
                    w::empty(ui, &t, icons::LOCK_SIMPLE, t!("This inventory is private"), t!("Its owner has chosen not to show it."));
                } else {
                    w::empty(ui, &t, icons::WARNING, t!("Couldn't load this inventory"), err);
                    let retrying = self.requested.contains(&(owner, app, cx));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!retrying, |ui| {
                            if w::button(ui, &t, Some(icons::REFRESH), t!("Try again"), w::Kind::Secondary, w::Size::Sm).clicked()
                                && self.requested.insert((owner, app, cx))
                            {
                                ctx.send(Command::LoadInventory { steam_id: owner, app_id: app, context_id: cx, language: lang.clone() });
                            }
                        });
                    });
                }
                return;
            }
            let rows = exact_inventory_rows(&inv, cx);
            if rows.is_empty() {
                self.select_item(None);
                if self.want_asset.is_some() {
                    ui.label(w::text(linked_item_missing_message(&inv, cx, &rows), 13.5, t.text_faint).strong());
                } else if inv.total == 0 && inv.items.is_empty() {
                    w::empty(ui, &t, icons::BACKPACK, t!("No items here"), t!("Items from this game will show up here."));
                } else {
                    // A positive count or out-of-scope rows do not prove an
                    // empty category. Keep exact-item intent for late data.
                    w::empty(ui, &t, icons::WARNING, t!("Couldn't load this inventory"), "");
                }
                return;
            }

            // Toolbar in its own panel (apart from the game buttons above):
            // search | quick filters | tags and prices | sort.
            let divider = |ui: &mut Ui| {
                let (r, _) = ui.allocate_exact_size(vec2(1.0, 22.0), Sense::hover());
                ui.painter().vline(r.center().x, r.y_range(), egui::Stroke::new(1.0, t.surface_hover));
            };
            egui::Frame::new().fill(t.surface).corner_radius(t.corner()).inner_margin(Margin::symmetric(12, 10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                w::search(ui, &t, &mut self.search, &t!("Search items"), 240.0);
                divider(ui);
                w::toggle_chip(ui, &t, t!("Tradable"), &mut self.tradable_only);
                w::toggle_chip(ui, &t, t!("Marketable"), &mut self.marketable_only);
                w::toggle_chip(ui, &t, t!("Group duplicates"), &mut self.group);
                divider(ui);
                let active: usize = self.tags.values().map(|v| v.len()).sum();
                let label = if active > 0 { format!("{}  {} ({active})", icons::FUNNEL, t!("Filters")) } else { format!("{}  {}", icons::FUNNEL, t!("Filters")) };
                let r = w::chip(ui, &t, &label, active > 0).on_hover_text(t!("Filter by this game's own item tags"));
                egui::Popup::from_toggle_button_response(&r)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .width(520.0)
                    .show(|ui| self.tag_filters(ui, &t, &rows));
                if w::chip(ui, &t, &format!("{}  {}", icons::COINS, t!("Show prices")), self.show_prices).on_hover_text(t!("Look up each item's market price (a few per second, so Steam doesn't block it)")).clicked() {
                    self.show_prices = !self.show_prices;
                }
                divider(ui);
                ui.label(w::text(t!("Sort"), 13.0, t.text_faint));
                w::segmented(ui, &t, &mut self.sort, &[(Sort::Newest, &t!("Newest")), (Sort::Name, &t!("Name")), (Sort::Kind, &t!("Type")), (Sort::Price, &t!("Price"))]);
            });
            });
            if self.sort == Sort::Price {
                self.show_prices = true;
            }
            ui.add_space(16.0);

            let state = ctx.state;
            let prices = &state.market_prices;
            let price_of = |i: &InventoryItem| inventory_price(state, app, i, currency);
            let items = self.visible_tiles_from_rows(&rows, self.want_asset.or(self.selected), &price_of);
            let linked = self.want_asset.and_then(|id| linked_inventory_item(&inv, owner, app, cx, id));
            if self.want_asset.is_some() {
                self.select_item(linked.map(|i| i.asset_id));
            } else if self.selected.is_none_or(|s| !items.iter().any(|(i, _)| i.asset_id == s)) {
                self.select_item(items.first().map(|(i, _)| i.asset_id));
            }

            // Price lookups, throttled: Steam blocks fast repeated requests.
            if self.show_prices && let Some(currency) = currency {
                for (i, _) in &items {
                    let key = (app, i.market_hash_name.clone());
                    let needs_price = match prices.get(&key) {
                        None => true,
                        Some(Ok(p)) => p.currency != currency,
                        Some(Err(_)) => false,
                    };
                    if i.marketable && !i.market_hash_name.trim().is_empty() && needs_price && self.price_asked.insert(key.clone()) {
                        self.price_queue.push_back(key);
                    }
                }
                self.price_queue.retain(|(a, _)| *a == app);
                let now = ui.input(|i| i.time);
                if now >= self.next_price_at {
                    if let Some((a, h)) = self.price_queue.pop_front() {
                        ctx.send(Command::MarketPrice { app_id: a, hash_name: h, currency, country: ctx.state.country.clone(), full: false, retry_web: false });
                        self.next_price_at = now + 3.2;
                    }
                }
                if !self.price_queue.is_empty() {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
                }
                let (mut total, mut priced, mut marketable) = (0u64, 0usize, 0usize);
                for (i, n) in &items {
                    if i.marketable {
                        marketable += 1;
                        if let Some(p) = price_of(i) {
                            total = total.saturating_add(p.saturating_mul(*n));
                            priced += 1;
                        }
                    }
                }
                ui.label(w::text(
                    t!("Estimated value: {value} (priced {done} of {all})", value = model::format_money(total.min(i64::MAX as u64) as i64, currency), done = priced, all = marketable),
                    13.0,
                    t.text_dim,
                ));
                ui.add_space(6.0);
            }

            let side = 360.0_f32.min(ui.available_width() * 0.42);
            let grid_w = (ui.available_width() - side - 18.0).max(0.0);
            let height = ui.available_height();
            let tile_scope = inventory_tile_scope(ui, state.steam_id, owner, app, cx);
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(vec2(grid_w, height), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(grid_w);
                    if items.is_empty() {
                        ui.label(w::text(t!("No items match your filters."), 13.5, t.text_faint));
                        return;
                    }
                    // Few, large tiles: 6 per row (5 when narrower).
                    let gap = 12.0;
                    let cols = if grid_w >= 900.0 { 6 } else if grid_w >= 520.0 { 5 } else { 3 };
                    let tile = ((grid_w - gap * (cols - 1) as f32) / cols as f32).floor();
                    let rows = items.len().div_ceil(cols);
                    egui::ScrollArea::vertical().id_salt(("inv", state.steam_id, owner, app, cx)).auto_shrink([false, false]).show_rows(ui, tile + gap, rows, |ui, range| {
                        for row in range {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = gap;
                                for (item, count) in items.iter().skip(row * cols).take(cols) {
                                    let price = if self.show_prices && let Some(currency) = currency { price_of(item).map(|p| model::format_money(p.min(i64::MAX as u64) as i64, currency)) } else { None };
                                    if item_tile(ui, &t, item, *count, price, tile, tile_scope.with(item.asset_id),
                                        self.selected == Some(item.asset_id)).clicked() {
                                        self.want_asset = None;
                                        self.select_item(Some(item.asset_id));
                                    }
                                }
                            });
                            ui.add_space(gap - ui.spacing().item_spacing.y);
                        }
                    });
                });
                ui.add_space(18.0);
                ui.allocate_ui_with_layout(vec2(side, height), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(side);
                    let detail = if self.want_asset.is_some() {
                        linked.map(|item| (item, item.amount))
                    } else {
                        items.iter().find(|(i, _)| Some(i.asset_id) == self.selected).copied()
                    };
                    if let Some((item, count)) = detail {
                        let item = item.clone();
                        egui::ScrollArea::vertical().id_salt(("inv-detail", ctx.state.steam_id, owner, app, cx, item.asset_id))
                            .auto_shrink([false, false]).show(ui, |ui| self.detail(ui, &t, ctx, &item, count, app, mine));
                    } else if self.want_asset.is_some() {
                        ui.label(w::text(linked_item_missing_message(&inv, cx, &rows), 13.5, t.text_faint).strong());
                    }
                });
            });
        });
        self.sell_dialog(ui, &t, ctx);
        self.trade_dialog(ui, &t, ctx);
        self.external_handoff_dialog(ui, &t, owner, ctx);
    }

    fn handle_event(&mut self, event: &Event, ctx: &mut Ctx) {
        match event {
            Event::LoggedIn { steam_id, .. } => {
                if matches!(self.read_visit, ReadVisit::WaitingLogin | ReadVisit::Unverified) && self.foreign_items(*steam_id)
                    && ctx.state.steam_id == *steam_id && ctx.state.online() {
                    // Inventory events carry no transport/request ticket. A
                    // same-key cache or later untagged event is not proof of
                    // this read. Leave selection unconfirmed; explicit new
                    // navigation works through the ordinary read path.
                    self.read_visit = ReadVisit::Unverified;
                } else {
                    self.end_read_session(*steam_id);
                }
            }
            Event::LoginCancelled | Event::LoginFailed(_) | Event::LoggedOut { .. }
            | Event::ConnectionError { .. } => self.end_read_session(0),
            Event::Link(link) if *link != client::Link::Online => {
                self.interrupt_read(ctx.state.steam_id, ReadVisit::WaitingLogin);
            }
            Event::Link(client::Link::Online) => self.on_reconnect(ctx.state.steam_id),
            Event::InventoryAccess { .. } => {
                self.on_access_event(ctx.state.steam_id, ctx.state.inventory_access.as_ref());
            }
            Event::Wallet { .. } => {
                if self.sync_currency(wallet_currency(ctx)) {
                    ctx.toast(t!("Sale details changed. Review the item and price again."));
                }
            }
            Event::Inventory(inv) => {
                self.requested.remove(&(inv.steam_id, inv.app_id, inv.context_id));
            }
            Event::MarketPrice { app_id, hash_name, full: true, .. } => {
                self.full_in_flight.remove(&(*app_id, hash_name.clone()));
            }
            Event::TradeOfferSent { partner, result } if self.pending_trade.is_some_and(|(p, _)| p == *partner) => self.trade_sent(ctx, *partner, result),
            Event::ItemListed { app_id, context_id, asset_id, result } => {
                if self.take_sale_receipt(*app_id, *context_id, *asset_id) {
                    self.item_listed(ctx, *app_id, *context_id, result);
                }
            }
            Event::ListingCancelled { result, listing_id } if self.cancelling_listing.is_some_and(|(id, _)| id == *listing_id) => {
                self.cancelling_listing = None;
                match result {
                    Ok(()) => ctx.toast(t!("Removal submitted. Check its status in My listings.")),
                    Err(_) => self.unknown_result(),
                }
                ctx.send(Command::LoadMyListings);
            }
            Event::BuyOrderCancelled { result, order_id } if self.cancelling_buy_order.is_some_and(|(id, _)| id == *order_id) => {
                self.cancelling_buy_order = None;
                match result {
                    Ok(()) => ctx.toast(t!("Buy order cancelled")),
                    Err(_) => self.unknown_result(),
                }
                ctx.send(Command::LoadMyListings);
            }
            _ => {}
        }
    }
}

fn wallet_currency(ctx: &Ctx) -> Option<i32> {
    ctx.state.market_currency().filter(|&code| !model::currency(code).0.is_empty())
}

impl Inventory {
    fn take_sale_receipt(&mut self, app: AppId, cx: u64, asset: u64) -> bool {
        if self.pending_sell.is_some_and(|(a, c, id, _)| (a, c, id) == (app, cx, asset)) {
            self.pending_sell = None;
            self.sell = None;
            return true;
        }
        false
    }

    fn pending_write(&self) -> bool {
        self.pending_sell.is_some() || self.pending_trade.is_some()
            || self.cancelling_listing.is_some() || self.cancelling_buy_order.is_some()
    }

    fn writes_locked(&self) -> bool {
        self.receipt_unknown || self.pending_write()
    }

    fn unknown_result(&mut self) {
        self.clear_drafts();
        self.receipt_unknown = true;
    }

    fn foreign_items(&self, viewer: SteamId) -> bool {
        viewer != 0 && self.active_account == viewer && self.view == View::Items
            && self.owner.is_some_and(|owner| owner != 0 && owner != viewer)
    }

    fn end_read_session(&mut self, viewer: SteamId) {
        let retired = self.read_visit != ReadVisit::Active || self.owner.is_some_and(|id| id != 0 && id != self.active_account);
        self.reset_connection(viewer);
        self.active_account = viewer;
        if retired {
            self.read_visit = ReadVisit::Retired;
            self.input_epoch = draft_id();
        }
    }

    fn interrupt_read(&mut self, viewer: SteamId, phase: ReadVisit) {
        if !self.foreign_items(viewer) {
            self.end_read_session(viewer);
            return;
        }
        if self.read_visit == phase { return; }
        let (owner, tab, app, asset) = (self.owner, self.app, self.want_app, self.want_asset.or(self.selected));
        self.reset_connection(viewer); // includes uncertain write receipts and all drafts
        self.active_account = viewer;
        self.owner = owner;
        self.app = tab;
        self.want_app = app;
        self.want_asset = asset;
        self.read_visit = phase;
        self.input_epoch = draft_id();
    }

    fn reset_connection(&mut self, owner: SteamId) {
        let interrupted = owner != 0 && self.active_account == owner && self.writes_locked();
        *self = Self { receipt_unknown: interrupted, ..Default::default() };
        if interrupted {
            self.active_account = owner;
        }
    }

    fn items_pass_is_current(&self, viewer: SteamId, owner: SteamId, app: AppId, cx: u64) -> bool {
        self.active_account == viewer && self.rendered_owner == owner && self.resolved_owner(viewer) == owner
            && self.view == View::Items && self.app.unwrap_or((753, 6)) == (app, cx)
    }

    fn directory_tab_removed(&self, tabs: &[InventoryTab]) -> bool {
        self.directory_tab && self.want_asset.is_none() && self.app.is_some_and(|active|
            !tabs.iter().any(|(app, cx, _, _)| (*app, *cx) == active))
    }

    fn reconcile_directory_tab(&mut self, tabs: &[InventoryTab]) {
        if !self.directory_tab_removed(tabs) { return; }
        if let Some(&(app, cx, _, _)) = tabs.first() {
            self.select_tab(app, cx);
        } else {
            // Confirmed empty directory, not a failed or pending response.
            self.app = None;
            self.directory_tab = false;
            self.tags.clear();
            self.price_queue.clear();
            self.clear_drafts();
            self.select_item(None);
        }
    }

    fn item_visible(&self, i: &InventoryItem, q: &str) -> bool {
        (!self.tradable_only || i.tradable)
            && (!self.marketable_only || i.marketable)
            && (q.is_empty() || i.name.to_lowercase().contains(q) || i.kind.to_lowercase().contains(q))
            && self.tags.iter().all(|(cat, vals)| vals.is_empty() ||
                i.tags.iter().any(|(c, v, _)| c == cat && vals.contains(v)))
    }

    /// This exact tile list drives both the embedded grid and its controller strip.
    fn visible_tiles<'a>(&self, inv: &'a model::Inventory, cx: u64, preferred: Option<u64>,
        price_of: impl Fn(&InventoryItem) -> Option<u64>) -> Vec<(&'a InventoryItem, u64)> {
        if inv.error.is_some() {
            return Vec::new();
        }
        self.visible_tiles_from_rows(&exact_inventory_rows(inv, cx), preferred, price_of)
    }

    fn visible_tiles_from_rows<'a>(&self, rows: &[&'a InventoryItem], preferred: Option<u64>,
        price_of: impl Fn(&InventoryItem) -> Option<u64>) -> Vec<(&'a InventoryItem, u64)> {
        let q = self.search.trim().to_lowercase();
        let filtered = rows.iter().copied().filter(|i| self.item_visible(i, &q));
        let mut items: Vec<(&InventoryItem, u64)> = Vec::new();
        if self.group {
            let mut index: std::collections::HashMap<StackKey<'_>, usize> = Default::default();
            for i in filtered {
                let key = stack_key(i);
                match index.get(&key) {
                    Some(&k) => {
                        let (representative, count) = &mut items[k];
                        *count = count.saturating_add(i.amount);
                        // Only an exact, already loaded and visible member of
                        // this stack can carry the current selection.
                        if preferred == Some(i.asset_id) {
                            *representative = i;
                        }
                    }
                    None => {
                        index.insert(key, items.len());
                        items.push((i, i.amount));
                    }
                }
            }
        } else {
            items = filtered.map(|i| (i, i.amount)).collect();
        }
        match self.sort {
            Sort::Newest => {}
            Sort::Name => items.sort_by(|a, b| model::cmp_ignore_case(&a.0.name, &b.0.name)),
            Sort::Kind => items.sort_by(|a, b| a.0.kind.cmp(&b.0.kind).then_with(|| a.0.name.cmp(&b.0.name))),
            Sort::Price => items.sort_by_key(|(i, n)| std::cmp::Reverse(price_of(i).map(|p| p.saturating_mul(*n)))),
        }

        items
    }

    pub(crate) fn strip_tiles<'a>(&self, state: &'a client::State, owner: SteamId,
        app: AppId, cx: u64) -> Vec<(&'a InventoryItem, u64)> {
        if self.read_visit != ReadVisit::Active || (!state.online() && owner != state.steam_id) {
            return Vec::new();
        }
        if self.directory_tab && self.app == Some((app, cx))
            && matches!(state.inventory_apps.get(&owner), Some(Ok(_)))
            && !state.inventory_apps_refreshing(owner)
            && self.directory_tab_removed(&inventory_tabs(state, owner))
        {
            // The controller strip may run before the page reconciles the tab.
            return Vec::new();
        }
        let Some(inv) = visible_inventory(state, owner, app, cx).filter(|i| i.error.is_none()) else { return Vec::new(); };
        if self.want_asset.is_some() && self.app != Some((app, cx)) {
            // Do not emit a page of items from the strip's guessed category
            // while the requested category is unresolved.
            return Vec::new();
        }
        let currency = state.market_currency();
        let preferred = self.strip_selection(state.steam_id, owner)
            .filter(|(location, _)| *location == (app, cx))
            .and_then(|(_, selected)| self.want_asset.or(selected));
        self.visible_tiles(inv, cx, preferred, |item| inventory_price(state, app, item, currency))
    }

    pub(crate) fn strip_select_tab(&mut self, state: &client::State, owner: SteamId, app: AppId, cx: u64) {
        if self.read_visit == ReadVisit::Active && owner != 0 && self.resolved_owner(state.steam_id) == owner
            && inventory_tabs(state, owner).iter().any(|(a, c, _, _)| (*a, *c) == (app, cx)) {
            self.select_tab(app, cx);
        }
    }

    pub(crate) fn strip_listings(&self, me: SteamId, owner: SteamId) -> Option<bool> {
        (me != 0 && self.active_account == me && self.rendered_owner == owner && self.resolved_owner(me) == owner)
            .then_some(self.view == View::Listings)
    }

    pub(crate) fn strip_selection(&self, viewer: SteamId, owner: SteamId) -> Option<((AppId, u64), Option<u64>)> {
        if self.read_visit != ReadVisit::Active || viewer == 0 || self.active_account != viewer || self.view != View::Items
            || self.resolved_owner(viewer) != owner || self.rendered_owner != owner {
            return None;
        }
        self.app.map(|location| (location, self.selected))
    }

    /// Controller item controls require the exact selected tile in the same
    /// projection as the rendered strip, not just an asset in the raw cache.
    fn strip_selected_tile<'a>(&self, state: &'a client::State, owner: SteamId)
        -> Option<(AppId, u64, &'a InventoryItem)> {
        let ((app, cx), asset) = self.strip_selection(state.steam_id, owner)?;
        let asset = asset?;
        self.strip_tiles(state, owner, app, cx).into_iter()
            .find(|(item, _)| item.asset_id == asset)
            .map(|(item, _)| (app, cx, item))
    }

    fn resolved_owner(&self, me: SteamId) -> SteamId {
        if self.read_visit == ReadVisit::Retired { return 0; }
        self.owner.filter(|o| *o != 0).unwrap_or(me)
    }

    fn clear_drafts(&mut self) {
        self.wallet_quote_retry = None;
        self.sell = None;
        self.trade = None;
        self.confirm_cancel = None;
        self.external_handoff = None;
    }

    fn invalidate_quotes(&mut self) {
        self.price_queue.clear();
        self.price_asked.clear();
        self.full_asked.clear();
        self.full_in_flight.clear();
        self.next_price_at = 0.0;
        self.last_currency = None;
    }

    fn sync_access(&mut self, access: Option<&std::sync::Arc<()>>, steam_id: SteamId) {
        let changed = match (&self.access, access) {
            (Some(old), Some(cur)) => !std::sync::Arc::ptr_eq(old, cur),
            (Some(_), None) => true,
            (None, Some(_)) => {
                self.clear_drafts();
                self.invalidate_quotes();
                false
            }
            (None, None) => false,
        };
        if changed && self.read_visit == ReadVisit::Active {
            self.interrupt_read(steam_id, ReadVisit::Unverified);
        }
        self.access = access.cloned();
    }

    fn on_reconnect(&mut self, steam_id: SteamId) {
        if self.read_visit != ReadVisit::Active {
            self.sync_account(steam_id);
            return;
        }
        if self.foreign_items(steam_id) {
            // If a Link(Online) arrives without a preceding loss, don't
            // reinterpret an explicit read-only visit as this viewer's own.
            if self.pending_write() { self.interrupt_read(steam_id, ReadVisit::Unverified); }
            self.clear_drafts();
            self.invalidate_quotes();
            return;
        }
        if self.want_asset.take().is_some() { self.select_item(None); }
        if self.pending_write() {
            self.reset_connection(steam_id);
            return;
        }
        self.sync_account(steam_id);
        self.clear_drafts();
        self.invalidate_quotes();
    }

    fn on_access_event(&mut self, steam_id: SteamId, access: Option<&std::sync::Arc<()>>) {
        if self.read_visit != ReadVisit::Active {
            self.sync_account(steam_id);
            self.access = access.cloned();
            return;
        }
        if self.foreign_items(steam_id) && self.pending_write() {
            self.interrupt_read(steam_id, ReadVisit::Unverified);
            self.access = access.cloned();
            return;
        }
        if self.access.as_ref().is_some_and(|old| access.is_none_or(|cur| !std::sync::Arc::ptr_eq(old, cur)))
            && self.want_asset.take().is_some() {
            self.select_item(None);
        }
        if self.pending_write() {
            // A retired ticket was queued before the wallet or connection changed.
            self.reset_connection(steam_id);
        } else {
            self.sync_account(steam_id);
            self.clear_drafts();
            self.invalidate_quotes();
        }
        self.access = access.cloned();
    }

    pub(super) fn cancel_sell_draft(&mut self) {
        if self.sell.as_ref().is_some_and(|s| !s.is_sending()) {
            self.sell = None;
        }
        self.external_handoff = None;
    }

    pub(super) fn cancel_trade_draft(&mut self) {
        if self.trade.as_ref().is_some_and(|d| !d.is_sending()) {
            self.trade = None;
        }
        self.external_handoff = None;
    }

    fn listings_tab_chip(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let n = match &ctx.state.my_listings {
            Some(Ok(l)) => format!("  {}", l.listings.len().saturating_add(l.buy_orders.len())),
            _ => String::new(),
        };
        if w::chip(ui, t, &format!("{}  {}{n}", icons::STOREFRONT, t!("My listings")), self.view == View::Listings).clicked() {
            self.select_listings();
            if self.request_listings_refresh(Instant::now()) {
                ctx.send(Command::LoadMyListings);
            }
        }
    }

    fn expire_stale_in_flight(&mut self, now: Instant) {
        if self.pending_sell.is_some_and(|(_, _, _, at)| now.saturating_duration_since(at) >= IN_FLIGHT_TIMEOUT) {
            self.sell = None;
        }
        if self.pending_trade.is_some_and(|(_, at)| now.saturating_duration_since(at) >= IN_FLIGHT_TIMEOUT) {
            self.trade = None;
        }
    }

    pub(super) fn request_listings_refresh(&mut self, now: Instant) -> bool {
        if self.last_listings_refresh.is_some_and(|at| now.saturating_duration_since(at) < LISTINGS_REFRESH_COOLDOWN) {
            return false;
        }
        self.last_listings_refresh = Some(now);
        true
    }

    /// Reset session-bound drafts, selections, and request caches whenever the
    /// signed-in account switches or signs out.
    fn sync_account(&mut self, me: SteamId) {
        if self.active_account == me {
            return;
        }
        let prev = self.active_account;
        if prev != 0 && self.foreign_items(prev) {
            self.owner = None;
            self.read_visit = ReadVisit::Retired;
            self.input_epoch = draft_id();
        }
        self.active_account = me;
        self.receipt_unknown = false;
        if prev == 0 {
            self.clear_drafts();
            self.invalidate_quotes();
            self.pending_sell = None;
            self.pending_trade = None;
            self.cancelling_listing = None;
            self.cancelling_buy_order = None;
            self.requested.clear();
            self.games_requested.clear();
            self.apps_requested.clear();
            self.listings_requested = false;
            self.last_listings_refresh = None;
            return;
        }
        if self.owner == Some(prev) {
            self.owner = None;
        }
        self.rendered_owner = 0;
        self.want_asset = None;
        self.app = None;
        self.want_app = None;
        self.selected = None;
        self.search.clear();
        self.tags.clear();
        self.requested.clear();
        self.games_requested.clear();
        self.apps_requested.clear();
        self.invalidate_quotes();
        self.listings_requested = false;
        self.last_listings_refresh = None;
        self.pending_sell = None;
        self.pending_trade = None;
        self.cancelling_listing = None;
        self.cancelling_buy_order = None;
        self.view = View::Items;
        self.clear_drafts();
    }

    /// Detect an owner change and clear drafts, filters, selections, and queued price lookups.
    fn sync_owner(&mut self, owner: SteamId, mine: bool) {
        if self.rendered_owner != 0 && self.rendered_owner != owner {
            // An explicit navigation already retires old scope in
            // on_navigate. Keep the exact destination it just installed.
            if self.owner != Some(owner) { self.app = None; }
            self.selected = None;
            self.search.clear();
            self.tags.clear();
            self.price_queue.clear();
            self.clear_drafts();
            if !mine {
                self.view = View::Items;
            }
        }
        if !mine && self.view == View::Listings {
            self.view = View::Items;
            self.confirm_cancel = None;
        }
        self.rendered_owner = owner;
    }

    /// Reset cached price queues and stale sell drafts when the wallet currency changes.
    fn sync_currency(&mut self, currency: Option<i32>) -> bool {
        if self.last_currency == currency {
            return false;
        }
        self.last_currency = currency;
        self.price_queue.clear();
        self.price_asked.clear();
        self.full_asked.clear();
        self.full_in_flight.clear();
        self.confirm_cancel = None;
        // Retain the receipt lock even if an in-flight dialog must disappear.
        self.sell.take().is_some_and(|s| !s.is_sending())
    }

    fn select_tab(&mut self, app: AppId, cx: u64) {
        self.want_app = None;
        self.want_asset = None;
        if self.app != Some((app, cx)) {
            self.tags.clear();
            self.price_queue.clear();
            self.clear_drafts();
        } else if self.view != View::Items {
            self.clear_drafts();
        }
        self.app = Some((app, cx));
        self.directory_tab = true;
        self.selected = None;
        self.view = View::Items;
    }

    fn select_listings(&mut self) {
        self.want_app = None;
        self.want_asset = None;
        if self.view != View::Listings {
            self.clear_drafts();
        }
        self.view = View::Listings;
        self.selected = None;
    }

    fn select_item(&mut self, asset_id: Option<u64>) {
        if self.selected != asset_id {
            self.wallet_quote_retry = None;
            self.selected = asset_id;
            if self.trade.as_ref().is_some_and(|d| !d.is_sending()) {
                self.trade = None;
            }
            if self.external_handoff.as_ref().is_some_and(|h| h.asset_id.is_some()) {
                self.external_handoff = None;
            }
            if self.sell.as_ref().is_some_and(|s| !s.is_sending() && Some(s.asset()) != asset_id) {
                self.sell = None;
            }
        }
    }

    fn request_external_handoff(&mut self, owner: SteamId, asset_id: Option<u64>, label: impl Into<String>, url: &str) -> bool {
        if self.sell.is_some() || self.trade.is_some() {
            return false;
        }
        let Some(valid) = validate_external_url(url) else {
            return false;
        };
        self.confirm_cancel = None;
        self.external_handoff = Some(ExternalHandoff { id: draft_id(), owner, asset_id, location: self.app, view: self.view, label: label.into(), url: valid });
        true
    }

    fn confirm_external_handoff(&mut self, current_owner: SteamId) -> Option<String> {
        let handoff = self.external_handoff.take()?;
        let valid = self.sell.is_none()
            && self.trade.is_none()
            && handoff.owner == current_owner
            && handoff.location == self.app
            && handoff.view == self.view
            && handoff.asset_id.is_none_or(|id| self.selected == Some(id));
        valid.then_some(handoff.url)
    }

    fn cancel_external_handoff(&mut self) {
        self.external_handoff = None;
    }

    fn arm_cancel(&mut self, target: PendingCancel, frame: u64) -> bool {
        if self.writes_locked() || matches!(target, PendingCancel::Listing(0) | PendingCancel::BuyOrder(0)) {
            return false;
        }
        self.external_handoff = None;
        self.confirm_cancel = Some(target);
        self.cancel_frame = frame;
        true
    }

    fn disarm_cancel(&mut self) {
        self.confirm_cancel = None;
    }

    fn confirm_armed_cancel(&mut self, target: PendingCancel, frame: u64, now: Instant) -> bool {
        if self.writes_locked() || self.confirm_cancel != Some(target) || frame <= self.cancel_frame {
            return false;
        }
        self.confirm_cancel = None;
        match target {
            PendingCancel::Listing(id) if self.cancelling_listing.is_none() => {
                self.cancelling_listing = Some((id, now));
                true
            }
            PendingCancel::BuyOrder(id) if self.cancelling_buy_order.is_none() => {
                self.cancelling_buy_order = Some((id, now));
                true
            }
            _ => false,
        }
    }

    fn external_handoff_dialog(&mut self, ui: &mut Ui, t: &Theme, owner: SteamId, ctx: &mut Ctx) {
        let Some(handoff) = self.external_handoff.clone() else { return };
        if self.sell.is_some()
            || self.trade.is_some()
            || handoff.owner != owner
            || handoff.location != self.app
            || handoff.view != self.view
            || handoff.asset_id.is_some_and(|id| self.selected != Some(id))
        {
            self.external_handoff = None;
            return;
        }
        let odin = std::env::var("AURORA_ODIN_SESSION").ok().as_deref() == Some("1");
        let mut open = false;
        let mut copy = false;
        let mut close = false;
        let modal = w::modal(ui.ctx(), egui::Id::unique(("open-browser", handoff.id))).show(ui.ctx(), |ui| {
            ui.set_width(420.0);
            ui.label(w::text_bold(if odin { t!("Copy link") } else { t!("Open in browser") }, 18.0, t.text));
            ui.add_space(6.0);
            if !handoff.label.is_empty() {
                ui.label(w::text_semibold(&handoff.label, 14.0, t.text));
            }
            if !odin { ui.label(w::text(t!("This link will open in your external browser:"), 13.0, t.text_dim)); }
            ui.add_space(4.0);
            egui::Frame::new().fill(t.raised).corner_radius(t.corner_small()).inner_margin(Margin::same(10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(w::text(&handoff.url, 12.0, t.text_dim)).wrap());
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if !odin && w::button(ui, t, Some(icons::EXTERNAL), t!("Open in browser"), w::Kind::Primary, w::Size::Md).clicked() {
                    open = true;
                }
                if w::button(ui, t, Some(icons::COPY), t!("Copy link"), w::Kind::Secondary, w::Size::Md).clicked() {
                    copy = true;
                }
                if w::button(ui, t, None, t!("Close"), w::Kind::Ghost, w::Size::Md).clicked() {
                    close = true;
                }
            });
        });
        if close || modal.should_close() || market::review_interrupted(ui) {
            self.cancel_external_handoff();
        } else if (copy || open) && let Some(url) = self.confirm_external_handoff(owner) {
            activate_inventory_link(ui, ctx, &url, copy);
        }
    }

    /// Filters built from the tags this game puts on its items (hero, rarity,
    /// exterior, card set, ...), so every game gets its own.
    fn tag_filters(&mut self, ui: &mut Ui, t: &Theme, rows: &[&InventoryItem]) {
        let cats = tag_counts(rows);
        egui::Frame::new().inner_margin(Margin::same(6)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(w::text_bold(t!("Filters for this game"), 14.0, t.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !self.tags.is_empty() && ui.link(w::text(t!("Clear all"), 12.5, t.accent)).clicked() {
                        self.tags.clear();
                    }
                });
            });
            if cats.is_empty() {
                ui.label(w::text(t!("This game doesn't tag its items."), 13.0, t.text_faint));
                return;
            }
            // Categories with a single value don't filter anything.
            for (cat, values) in cats.iter().filter(|(_, v)| v.len() > 1) {
                let chosen = self.tags.get(*cat).map(|s| s.len()).unwrap_or(0);
                let title = if chosen > 0 { format!("{cat} ({chosen})") } else { cat.to_string() };
                egui::CollapsingHeader::new(w::text_semibold(title, 13.0, t.text_dim)).id_salt(("tagcat", *cat)).default_open(values.len() <= 12).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        let mut list: Vec<_> = values.iter().collect();
                        list.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(b.0)));
                        for (value, (n, color)) in list {
                            let on = self.tags.get(*cat).is_some_and(|s| s.contains(*value));
                            // Steam colors some tags (rarity, quality, card border); keep them.
                            if w::tinted_chip(ui, t, &format!("{value}  {n}"), hex(*color), on).clicked() {
                                let set = self.tags.entry(cat.to_string()).or_default();
                                if on {
                                    set.remove(*value);
                                } else {
                                    set.insert(value.to_string());
                                }
                                if set.is_empty() {
                                    self.tags.remove(*cat);
                                }
                            }
                        }
                    });
                });
            }
        });
    }

    fn header(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, owner: SteamId, mine: bool, tabs: &[(AppId, u64, String, Option<u32>)]) {
        let t = t.clone();
        let persona = ctx.state.persona(owner);
        let name = if mine && !ctx.state.persona_name.is_empty() { ctx.state.persona_name.clone() } else { persona.name.clone() };
        ui.horizontal(|ui| {
            let (r, resp) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::click());
            if !w::paint_cover(ui, r, &art::avatar_full(persona.avatar_hash.as_deref()), CornerRadius::same(6)) {
                w::skeleton(ui, &t, r, CornerRadius::same(6));
            }
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                ctx.navigate("profile", Some(owner.to_string()));
            }
            ui.add_space(6.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(w::text_bold(if mine { t!("Your inventory").to_string() } else { t!("{name}'s inventory", name = name) }, 22.0, t.text));
                let total: u64 = tabs
                    .iter()
                    .map(|(a, c, _, n)| {
                        n.map(u64::from)
                            .or_else(|| ctx.state.inventories.get(&(owner, *a, *c)).filter(|i| i.error.is_none()).map(|i| i.total as u64))
                            .unwrap_or(0)
                    })
                    .fold(0u64, u64::saturating_add);
                let games = tabs.iter().map(|x| x.0).collect::<HashSet<_>>().len();
                ui.label(w::text(t!("{n} items in {games} games", n = total, games = games), 13.0, t.text_dim));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if w::button(ui, &t, Some(icons::STOREFRONT), t!("Community Market"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    activate_inventory_link(ui, ctx, COMMUNITY_MARKET, false);
                }
                if mine {
                    if w::button(ui, &t, Some(icons::SWAP), t!("Trade offers"), w::Kind::Secondary, w::Size::Sm).on_hover_text(t!("Opens in your browser")).clicked() {
                        let url = format!("https://steamcommunity.com/profiles/{owner}/tradeoffers/");
                        self.request_external_handoff(owner, None, t!("Trade offers"), &url);
                    }
                } else if ctx.state.friends.get(&owner) == Some(&Relationship::Friend)
                    && w::button(ui, &t, Some(icons::SWAP), t!("Offer a trade"), w::Kind::Secondary, w::Size::Sm).on_hover_text(t!("Opens in your browser")).clicked()
                {
                    let account = owner & 0xFFFF_FFFF;
                    let url = format!("https://steamcommunity.com/tradeoffer/new/?partner={account}");
                    self.request_external_handoff(owner, None, t!("Offer a trade"), &url);
                }
                if !mine && w::button(ui, &t, Some(icons::USER_CIRCLE), t!("Profile"), w::Kind::Ghost, w::Size::Sm).clicked() {
                    ctx.navigate("profile", Some(owner.to_string()));
                }
            });
        });
        ui.add_space(14.0);
    }
}

/// The item's rarity color, like Steam's colored tile edges: the most vivid
/// of its name color and tag colors (games put rarity in different places).
pub(crate) fn rarity_color(item: &InventoryItem) -> Option<Color32> {
    let vivid = |c: &Color32| {
        let (r, g, b) = (c.r() as i32, c.g() as i32, c.b() as i32);
        r.max(g).max(b) - r.min(g).min(b)
    };
    std::iter::once(item.name_color.as_deref())
        .chain(item.tags.iter().map(|t| t.2.as_deref()))
        .filter_map(hex)
        .max_by_key(vivid)
        .filter(|c| vivid(c) > 40)
        .or_else(|| hex(item.name_color.as_deref()))
}

pub(crate) fn hex(c: Option<&str>) -> Option<Color32> {
    let c = c?;
    let v = u32::from_str_radix(c.get(..6)?, 16).ok()?;
    Some(Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

/// A recognizable, stable fallback while an item image loads or if the URL
/// or texture is missing. The rarity stripe uses only the item's own data.
fn item_art(ui: &Ui, t: &Theme, item: &InventoryItem, icon: &str, size: u32, rect: Rect) -> bool {
    let url = art::econ(icon, size);
    if !url.is_empty() && w::paint_contain(ui, rect, &url, Align2::CENTER_CENTER) { return true; }
    let color = rarity_color(item).unwrap_or(t.text_dim);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, icons::BACKPACK,
        w::font((rect.height().min(rect.width()) * 0.42).clamp(12.0, 48.0)), color);
    if rect.width() >= 16.0 && rect.height() >= 16.0 {
        let y = rect.bottom() - 4.0;
        ui.painter().line_segment([pos2(rect.left() + 5.0, y), pos2(rect.right() - 5.0, y)], Stroke::new(2.0, color));
    }
    false
}

fn inventory_tile_scope(ui: &Ui, viewer: SteamId, owner: SteamId, app: AppId, cx: u64) -> egui::Id {
    ui.make_persistent_id(("inventory-asset-tile", viewer, owner, app, cx))
}

fn item_tile(ui: &mut Ui, t: &Theme, item: &InventoryItem, count: u64, price: Option<String>, size: f32, id: egui::Id, selected: bool) -> egui::Response {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    // Keep the same focus/release identity when a selected asset moves to the
    // first position of its stack; a different member cannot inherit its ID.
    let resp = ui.interact(rect, id, Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    let p = ui.painter();
    let base = hex(item.background.as_deref()).map(|c| w::mix(t.surface, c, 0.35)).unwrap_or(t.surface);
    let base = if selected { w::mix(base, t.accent, 0.12) } else { base };
    p.rect_filled(rect, t.corner_small(), w::mix(base, t.surface_hover, hover * 0.6));
    // The picture fills the tile (above the rarity bar), sharp on high-DPI screens.
    let img = Rect::from_min_max(rect.min + vec2(5.0, 5.0), rect.max - vec2(5.0, 10.0));
    let loaded = item_art(ui, t, item, &item.icon, 192, img);
    let p = ui.painter();
    if loaded && let Some(c) = rarity_color(item) {
        // Inside the border, so the selection outline stays unbroken.
        let bar = Rect::from_min_max(pos2(rect.left() + 8.0, rect.bottom() - 6.0), pos2(rect.right() - 8.0, rect.bottom() - 3.5));
        p.rect_filled(bar, CornerRadius::same(2), c);
    }
    let badge = |text: String, top: bool| {
        let g = p.layout_no_wrap(text, w::font_bold(10.5), t.text);
        let pos = if top { pos2(rect.right() - g.size().x - 10.0, rect.top() + 4.0) } else { pos2(rect.left() + 4.0, rect.bottom() - g.size().y - 8.0) };
        let r = Rect::from_min_size(pos, g.size() + vec2(6.0, 2.0));
        p.rect_filled(r, CornerRadius::same(3), Color32::from_black_alpha(170));
        p.galley(r.min + vec2(3.0, 1.0), g, t.text);
    };
    if count > 1 {
        badge(format!("×{count}"), true);
    }
    if let Some(price) = price {
        badge(price, false);
    }
    if !item.tradable {
        p.text(pos2(rect.left() + 8.0, rect.top() + 10.0), Align2::LEFT_CENTER, icons::LOCK_SIMPLE, w::font(11.0), t.text_faint);
    }
    let stroke = if selected { Stroke::new(2.0, t.accent) } else { Stroke::new(1.0, w::mix(t.border, t.text_faint, hover)) };
    p.rect_stroke(rect, t.corner_small(), stroke, egui::StrokeKind::Inside);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(&item.name)
}

fn skeleton_grid(ui: &mut Ui, t: &Theme) {
    // Same layout as the real grid: 6 large tiles per row.
    let (gap, cols) = (12.0, 6usize);
    let tile = ((ui.available_width() * 0.75 - gap * (cols - 1) as f32) / cols as f32).floor().max(60.0);
    for _ in 0..2 {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for _ in 0..cols {
                let (r, _) = ui.allocate_exact_size(vec2(tile, tile), Sense::hover());
                w::skeleton(ui, t, r, t.corner_small());
            }
        });
        ui.add_space(4.0);
    }
}

#[cfg(test)]
mod inventory_write_tests {
    use super::*;

    #[test]
    fn inventory_category_labels_reserve_the_count_and_leave_the_detail_column_in_view() {
        let ctx = egui::Context::default();
        ui::theme::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        for width in [180.0, 224.0, 320.0] {
            let mut labels = Vec::new();
            let mut frame = ctx.run_ui(Default::default(), |ui| {
                labels.clear();
                for title in ["Steam".to_owned(), "Категория ".repeat(32),
                    "很长的库存分类".repeat(32), "Category 2\nwith a long name ".repeat(16)] {
                    let label = inventory_tab_label(ui, &title, "13", width);
                    let galley = ui.painter().layout_no_wrap(label.clone(), w::font_medium(13.5), Color32::PLACEHOLDER);
                    labels.push((label, galley.size().x + 57.0, galley.rows.len()));
                }
            });
            textures.finish(&mut frame);
            assert_eq!(labels.len(), 4);
            assert_eq!(labels[0].0, "Steam  13");
            for (label, used, rows) in labels {
                assert_eq!(rows, 1);
                assert!(label.ends_with("  13") && used <= width, "{label} uses {used} of {width}");
            }
        }
    }

    #[test]
    fn w41a_registry_exposes_the_navigated_inventory() {
        let mut registry = extensions::Registry::default();
        registry.register(Inventory::default());
        registry.navigate("inventory", Some("90/440/17"));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let env = extensions::Env { state: &Default::default(), local: &Default::default(),
            theme: &Theme::default(), zoom: 1.0, client: &client, actions: &mut Vec::new() };
        assert_eq!(registry.with_ext::<Inventory, _>("inventory", env, |inv, _|
            (inv.owner, inv.want_app, inv.want_asset)), Some((Some(90), Some(440), Some(17))));
    }

    #[test]
    fn inventory_market_is_native_and_odin_only_copies_item_links() {
        let url = "https://steamcommunity.com/market/listings/7/test";
        assert_eq!(inventory_link(COMMUNITY_MARKET, false, Some("1")), Some(InventoryLink::Market));
        assert_eq!(inventory_link(COMMUNITY_MARKET, false, None), Some(InventoryLink::Market));
        assert_eq!(inventory_link(url, false, Some("1")), None);
        assert_eq!(inventory_link(url, true, Some("1")), Some(InventoryLink::Copy(url.into())));
        assert_eq!(inventory_link(url, false, Some("0")), Some(InventoryLink::Browser(url.into())));
        assert_eq!(inventory_link("file:///private", true, Some("1")), None);
    }

    #[test]
    fn w38_asset_route_preserves_tab_filters_and_quotes() {
        assert_eq!(inventory_location(Some("90/730/15")), (Some(90), Some(730), None, Some(15)));
        for arg in ["90/730/0", "90/730/-4", "0/730/7", "90/0/7", "90/730/7/junk"] {
            assert_eq!(inventory_location(Some(arg)).3, None);
        }
        let mut ui = Inventory { active_account: 90, rendered_owner: 90, app: Some((730, 4)), ..Default::default() };
        ui.tags.entry("kind".into()).or_default().insert("a".into());
        ui.price_queue.push_back((730, "Existing quote".into()));
        ui.on_navigate("inventory", Some("90/730/15"));
        assert_eq!(ui.strip_selection(90, 90), Some(((730, 4), None)));
        assert_eq!(ui.want_asset, Some(15));
        assert_eq!((ui.tags.len(), ui.price_queue.len()), (1, 1));
        assert!(ui.strip_selection(91, 90).is_none());
        assert!(ui.strip_selection(90, 91).is_none());
        ui.on_navigate("inventory", Some("91/753/16"));
        assert_eq!((ui.want_app, ui.want_asset, ui.selected), (Some(753), Some(16), None));
        assert!(ui.tags.is_empty() && ui.price_queue.is_empty());
        ui.sync_account(92);
        assert_eq!(ui.want_asset, None);
    }

    #[test]
    fn w38_pending_asset_requires_exact_loaded_owner_app_context() {
        let mut ui = Inventory::default();
        ui.on_navigate("inventory", Some("90/730/16"));
        let mut inv = model::Inventory {
            steam_id: 90, app_id: 730, context_id: 2, ..Default::default()
        };
        let id = ui.want_asset.unwrap();
        assert_eq!(linked_inventory_item(&inv, 90, 730, 2, id).map(|i| i.asset_id), None);
        inv.items = vec![sample_item(15), sample_item(16)];
        assert_eq!(linked_inventory_item(&inv, 90, 730, 2, id).map(|i| i.asset_id), Some(16));
        assert!(linked_inventory_item(&inv, 91, 730, 2, id).is_none());
        assert!(linked_inventory_item(&inv, 90, 753, 2, id).is_none());
        assert!(linked_inventory_item(&inv, 90, 730, 3, id).is_none());
        inv.error = Some("private".into());
        assert!(linked_inventory_item(&inv, 90, 730, 2, id).is_none());
        ui.select_tab(730, 2);
        assert_eq!(ui.want_asset, None);
    }

    #[test]
    fn m38x_foreign_inventory_reconnect_never_rebinds_to_viewer_or_replays_old_hit() {
        const A: SteamId = 90;
        const B: SteamId = 91;
        let theme = Theme::default();
        let local = Default::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut registry = extensions::Registry::default();
        registry.register(Inventory::default());
        let mut state = client::State::default();
        let gui = egui::Context::default();
        ui::theme::install_fonts(&gui);
        theme.apply(&gui);
        let mut textures = crate::test_textures::FrameTextures::default();
        macro_rules! env {
            () => { extensions::Env { state: &state, local: &local, theme: &theme,
                zoom: 1.0, client: &client, actions: &mut Vec::new() } };
        }
        macro_rules! event {
            ($e:expr) => {{
                let event = $e;
                state.apply(&event);
                registry.broadcast(&event, env!());
            }};
        }
        let mut last_group_center: Option<egui::Pos2> = None;
        macro_rules! frame {
            () => { frame!(Vec::new()) };
            ($events:expr) => {{
                let mut out = gui.run_ui(egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0))),
                    events: $events, ..Default::default()
                }, |ui| { registry.show_page("inventory", ui, env!()); });
                textures.finish(&mut out);
                let mut text = Vec::new();
                let mut shapes: Vec<_> = out.shapes.iter().map(|s| &s.shape).collect();
                while let Some(shape) = shapes.pop() {
                    match shape {
                        egui::Shape::Text(t) => {
                            if t.galley.job.text == t!("Group duplicates") {
                                last_group_center = Some(t.pos + 0.5 * t.galley.size());
                            }
                            text.push(t.galley.job.text.clone());
                        }
                        egui::Shape::Vec(v) => shapes.extend(v),
                        _ => {}
                    }
                }
                text
            }};
        }
        macro_rules! snapshot {
            () => { registry.with_ext::<Inventory, _>("inventory", env!(), |page, c| (
                page.resolved_owner(c.state.steam_id), page.app, page.want_asset,
                page.strip_selected_tile(c.state, B).map(|(_, _, item)| (item.asset_id, item.name.clone())),
                page.strip_tiles(c.state, B, 730, 2).len(), page.group,
            )).unwrap() };
        }
        let dir = |owner, title: &str| Event::InventoryApps { steam_id: owner,
            result: Ok(vec![model::InventoryApp { app_id: 730, name: title.into(),
                contexts: vec![(2, "Fixture category".into(), 2)], icon: None }]) };
        let items = |owner, label: &str| Event::Inventory(model::Inventory {
            steam_id: owner, app_id: 730, context_id: 2, total: 2,
            items: [42, 43].into_iter().map(|asset_id| InventoryItem {
                name: format!("{label} {asset_id}"), tradable: false, marketable: false,
                market_hash_name: String::new(), ..sample_item(asset_id)
            }).collect(), ..Default::default()
        });
        let login = |viewer| Event::LoggedIn { steam_id: viewer, account: "fixture".into() };
        event!(login(A));
        event!(dir(A, "Viewer directory"));
        event!(dir(B, "Subject directory"));
        event!(items(A, "Viewer")); event!(items(B, "Subject"));
        registry.navigate("inventory", Some("91/730/@2/42"));
        let labels = frame!();
        assert!(labels.iter().any(|t| t == "Subject 42"));
        assert!(!labels.iter().any(|t| t == "Viewer 42"));
        let (_, _, _, selected, _, initial_group) = snapshot!();
        assert_eq!(selected, Some((42, "Subject 42".into())));
        let hit = last_group_center.expect("group chip is on screen");
        let click = |pos, pressed| vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }];
        let _ = frame!(click(hit, true)); // Retire this down before its eventual release.
        assert_eq!(snapshot!().5, initial_group);
        let mut directories = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let Command::LoadInventoryApps { steam_id } = cmd { directories.push(steam_id); }
        }
        assert_eq!(directories, vec![B]);

        event!(Event::Link(client::Link::Reconnecting { attempt: 1, retry_in: 0 }));
        macro_rules! parked {
            () => {{
                let labels = frame!();
                let (owner, tab, intent, selection, rows, _) = snapshot!();
                assert_eq!((owner, tab, intent, selection, rows), (B, Some((730, 2)), Some(42), None, 0));
                assert!(!labels.iter().any(|t| t.starts_with("Viewer ") || t.starts_with("Subject ")));
                assert!(rx.try_recv().is_err(), "a suspended visit must not dispatch any command");
            }};
        }
        parked!();
        assert!(inventory_tabs(&state, B).is_empty());
        event!(Event::Link(client::Link::Online)); parked!();
        event!(login(A)); parked!();
        event!(login(A)); parked!();
        // Same numeric IDs, wrong-owner and same-owner untagged late answers
        // cannot prove this transport's exact read or resurrect a tab click.
        event!(dir(B, "Subject late dir")); event!(items(A, "Viewer late"));
        event!(items(B, "Subject late"));
        registry.with_ext::<Inventory, _>("inventory", env!(), |p, c|
            p.strip_select_tab(c.state, B, 730, 2)).unwrap();
        parked!();

        // Now a separate explicit visit selects a different item, not a
        // rebind of 42. No snapshot reauthenticates the interrupted visit.
        registry.navigate("inventory", Some("91/730/@2/43"));
        event!(items(B, "New selection"));
        assert!(frame!().iter().any(|s| s == "New selection 43"));
        assert!(last_group_center.unwrap().distance(hit) <= 1.0);
        let _ = frame!(click(hit, false));
        assert_eq!(snapshot!().5, initial_group, "an old press must not toggle the new visit");
        let _ = frame!(click(hit, true)); let _ = frame!(click(hit, false));
        assert_ne!(snapshot!().5, initial_group, "a fresh click at that same position still works");
        assert_eq!(snapshot!().3, Some((43, "New selection 43".into())));
        event!(items(B, "Subject fresh"));
        let _ = frame!();
        assert_eq!(snapshot!().3, Some((43, "Subject fresh 43".into())));
        // New physical navigation supersedes the suspended intent. A true
        // sign-out/account replacement must not leave an embedded fallback to A.
        event!(Event::Link(client::Link::Offline)); event!(Event::LoggedOut { reason: "test".into() });
        event!(Event::Link(client::Link::Online)); event!(login(92));
        event!(items(92, "New viewer")); let _ = frame!();
        assert_eq!((snapshot!().0, snapshot!().2, snapshot!().3), (0, None, None));
        registry.navigate("inventory", None); let _ = frame!();
        assert_eq!((snapshot!().0, snapshot!().2), (92, None));
        registry.navigate("inventory", Some("91/730/@2/43"));
        event!(items(B, "Explicit subject")); let _ = frame!();
        assert_eq!(snapshot!().3, Some((43, "Explicit subject 43".into())));
        event!(login(93)); // direct replacement, without a prior LoggedOut
        let _ = frame!();
        assert_eq!((snapshot!().0, snapshot!().2, snapshot!().3), (0, None, None));
    }

    fn sample_item(asset_id: u64) -> InventoryItem {
        InventoryItem {
            asset_id,
            context_id: 2,
            name: "Item".into(),
            market_hash_name: "Item".into(),
            amount: 2,
            tradable: true,
            marketable: true,
            ..Default::default()
        }
    }

    #[test]
    fn inventory_tag_counts_use_the_same_exact_rows_as_tiles() {
        let tags = |values: &[&str]| values.iter().map(|&v| ("Rarity".into(), v.into(), None)).collect();
        let mut first = sample_item(41);
        first.tags = tags(&["Rare", "Rare"]);
        let mut replay = first.clone();
        replay.tags = tags(&["Replayed"]);
        let mut sibling = sample_item(42);
        sibling.tags = tags(&["Rare", "Common"]);
        let mut other_context = sample_item(41);
        other_context.context_id = 4;
        other_context.tags = tags(&["Other context"]);
        let mut zero = sample_item(0);
        zero.tags = tags(&["Invalid"]);
        let snapshot = model::Inventory { items: vec![other_context, first, replay, sibling, zero], ..Default::default() };
        let rows = exact_inventory_rows(&snapshot, 2);
        let page = Inventory { group: false, ..Default::default() };
        let projected = page.visible_tiles_from_rows(&rows, None, |_| None);
        assert_eq!(projected.iter().map(|(i, n)| (i.asset_id, *n)).collect::<Vec<_>>(), vec![(41, 2), (42, 2)]);
        let cats = tag_counts(&rows);
        assert_eq!(cats["Rarity"], BTreeMap::from([("Common", (1, None)), ("Rare", (2, None))]));
    }

    #[test]
    fn inventory_exact_preview_reports_absent_without_replacing_asset() {
        const KEY: (SteamId, AppId, u64) = (90, 730, 2);
        let mut sibling = sample_item(41);
        sibling.kind = "Sibling detail in fixture".into();
        let mut exact = sample_item(42);
        exact.kind = "Exact detail in fixture".into();
        let mut wrong_item_context = exact.clone();
        wrong_item_context.context_id = 4;

        for (lang, absent, partial) in [
            (i18n::Lang::English,
                "The linked item is not in this inventory.",
                "The loaded inventory does not yet confirm the linked item."),
            (i18n::Lang::SimplifiedChinese,
                "此库存中没有此链接对应的物品。",
                "已加载的库存数据尚无法确认此链接对应的物品。"),
        ] {
            for zoom in [1.0, 1.25] {
                crate::builtin::with_language(lang, || {
                    let gui = egui::Context::default();
                    gui.set_zoom_factor(zoom);
                    ui::theme::install_fonts(&gui);
                    let theme = Theme::default();
                    theme.apply(&gui);
                    let local = Default::default();
                    let (tx, _unread_commands) = tokio::sync::mpsc::unbounded_channel();
                    let client = client::Client::from_sender(tx);
                    let mut registry = extensions::Registry::default();
                    registry.register(Inventory::default());
                    registry.navigate("inventory", Some("90/730/@2/42"));
                    let mut state = client::State::default();
                    state.steam_id = 91;
                    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 500.0));
                    // One renderer-side cache for this context across all pages.
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let mut frame = |state: &client::State, registry: &mut extensions::Registry,
                                     wanted: u64, selected: Option<u64>| {
                        let mut out = gui.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                            let env = extensions::Env { state, local: &local, theme: &theme, zoom, client: &client, actions: &mut Vec::new() };
                            assert!(registry.show_page("inventory", ui, env));
                        });
                        let texts = textures.with_frame(&mut out, |frame, output| {
                            let mut texts = Vec::new();
                            let mut pending: Vec<_> = output.shapes.iter().map(|s| &s.shape).collect();
                            while let Some(shape) = pending.pop() {
                                match shape {
                                    egui::Shape::Text(text) => texts.push(text.galley.job.text.clone()),
                                    egui::Shape::Vec(shapes) => pending.extend(shapes),
                                    _ => {}
                                }
                            }
                            let meshes = gui.tessellate(output.shapes.clone(), output.pixels_per_point);
                            let painted_atlas = meshes.iter().any(|m| matches!(&m.primitive, egui::epaint::Primitive::Mesh(mesh)
                                if !mesh.indices.is_empty() && mesh.texture_id == egui::TextureId::Managed(0)
                                    && frame.image(mesh.texture_id).is_some_and(|image| image.pixels.iter().any(|p| p.a() != 0))));
                            assert_eq!(output.pixels_per_point, zoom);
                            assert!(painted_atlas);
                            texts
                        });
                        let env = extensions::Env { state, local: &local, theme: &theme, zoom, client: &client, actions: &mut Vec::new() };
                        assert_eq!(registry.with_ext::<Inventory, _>("inventory", env, |page, _|
                            (page.want_asset, page.selected)), Some((Some(wanted), selected)));
                        assert!(!texts.iter().any(|t| t == "Sibling detail in fixture"));
                        texts
                    };
                    let has = |texts: Vec<String>, expected: &str| {
                        assert!(texts.iter().any(|s| s == expected), "Missing {expected:?} at {lang:?}/{zoom}: {texts:?}");
                    };
                    has(frame(&state, &mut registry, 42, None), t!("Loading items…"));

                    // An empty directory does not veto a fully scoped asset link.
                    state.inventory_apps.insert(KEY.0, Ok(Vec::new()));
                    for (steam_id, app_id, context_id) in [(92, 730, 2), (90, 440, 2), (90, 730, 4)] {
                        state.inventories.insert(KEY, model::Inventory {
                            steam_id, app_id, context_id, items: vec![exact.clone()], total: 1, error: None,
                        });
                        has(frame(&state, &mut registry, 42, None), t!("Loading items…"));
                    }
                    let snapshot = |total, items, error| model::Inventory {
                        steam_id: KEY.0, app_id: KEY.1, context_id: KEY.2, total, items, error,
                    };
                    state.inventories.insert(KEY, snapshot(3, vec![sibling.clone(), sibling.clone(), wrong_item_context.clone()], None));
                    let labels = frame(&state, &mut registry, 42, None);
                    assert!(!labels.iter().any(|s| s == absent));
                    has(labels, partial);

                    state.inventories.insert(KEY, snapshot(1, vec![exact.clone()], Some("private".into())));
                    let labels = frame(&state, &mut registry, 42, None);
                    assert!(!labels.iter().any(|s| s == absent || s == partial));
                    has(labels, t!("This inventory is private"));

                    state.inventories.insert(KEY, snapshot(1, vec![exact.clone()], Some("Synthetic page fetch failure".into())));
                    let labels = frame(&state, &mut registry, 42, None);
                    assert!(!labels.iter().any(|s| s == absent || s == partial));
                    has(labels, t!("Couldn't load this inventory"));

                    state.inventories.insert(KEY, snapshot(3, vec![], None));
                    has(frame(&state, &mut registry, 42, None), partial);
                    state.inventories.insert(KEY, snapshot(0, vec![], None));
                    has(frame(&state, &mut registry, 42, None), absent);

                    state.inventories.insert(KEY, snapshot(1, vec![sibling.clone(), sibling.clone()], None));
                    has(frame(&state, &mut registry, 42, None), absent);

                    state.inventories.insert(KEY, snapshot(2, vec![sibling.clone(), exact.clone()], None));
                    let labels = frame(&state, &mut registry, 42, Some(42));
                    assert!(!labels.iter().any(|s| s == absent || s == partial));
                    has(labels, "Exact detail in fixture");

                    registry.navigate("inventory", Some("90/730/@2/43"));
                    has(frame(&state, &mut registry, 43, None), absent);
                    registry.navigate("inventory", Some("90/730/@2/42"));
                    has(frame(&state, &mut registry, 42, Some(42)), "Exact detail in fixture");
                });
            }
        }
    }

    #[test]
    fn m44g_inventory_visible_refresh_is_not_empty_with_unavailable_wallet() {
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 90, account: "fixture".into() });
        let item_read = |context_id| Event::InventoryReadStarted { steam_id: 90, app_id: 730, context_id };
        let empty = |app_id, context_id| Event::Inventory(model::Inventory {
            steam_id: 90, app_id, context_id, ..Default::default()
        });
        let app_read = Event::InventoryAppsReadStarted { steam_id: 90 };
        let directory = Event::InventoryApps { steam_id: 90, result: Ok(Vec::new()) };
        for event in [empty(730, 2), empty(730, 6), empty(440, 2), directory.clone()] {
            state.apply(&event);
        }
        state.apply(&item_read(2));
        state.apply(&app_read);
        assert!(state.inventory_apps_refreshing(90));
        assert!(!state.inventory_apps_refreshing(91));
        assert!(state.inventory_apps.get(&90).unwrap().as_ref().unwrap().is_empty());
        assert!(scoped_inventory(&state, 90, 730, 2).unwrap().items.is_empty());
        assert!(visible_inventory(&state, 90, 730, 2).is_none());

        // Changing currency cannot complete, cancel or synthesize item reads.
        for currency in [1, 0, 9999] {
            state.apply(&Event::Wallet { balance: 0, currency, pending: 0 });
            assert!(visible_inventory(&state, 90, 730, 2).is_none());
            assert!(visible_inventory(&state, 90, 730, 6).unwrap().items.is_empty());
            assert!(visible_inventory(&state, 90, 440, 2).unwrap().items.is_empty());
            assert!(state.inventory_apps_refreshing(90));
        }
        assert!(state.market_currency().is_none());
        state.apply(&empty(730, 6)); // The sibling must not settle the selected context.
        assert!(visible_inventory(&state, 90, 730, 2).is_none());
        state.apply(&directory);
        assert!(!state.inventory_apps_refreshing(90));
        assert!(visible_inventory(&state, 90, 730, 2).is_none());
        state.apply(&empty(730, 2));
        assert!(visible_inventory(&state, 90, 730, 2).unwrap().items.is_empty());

        state.apply(&app_read);
        state.apply(&item_read(2));
        state.apply(&Event::Link(client::Link::Offline));
        assert!(!state.inventory_apps_refreshing(90));
        assert!(!state.inventory_refreshing(90, 730, 2));
        state.apply(&Event::Link(client::Link::Online));
        state.apply(&app_read);
        state.apply(&item_read(2));
        state.apply(&Event::LoggedIn { steam_id: 91, account: "next".into() });
        assert!(!state.inventory_apps_refreshing(90));
        assert!(!state.inventory_refreshing(90, 730, 2));
        assert!(visible_inventory(&state, 90, 730, 2).is_none());
        assert!(state.inventory_apps.get(&90).is_none());
    }

    #[test]
    fn tab_chip_transition_rejects_the_previous_items_pass() {
        let mut page = Inventory {
            active_account: 90, rendered_owner: 91, owner: Some(91), app: Some((730, 2)),
            selected: Some(17), ..Default::default()
        };
        assert!(page.items_pass_is_current(90, 91, 730, 2));
        page.select_tab(730, 6);
        assert!(!page.items_pass_is_current(90, 91, 730, 2));
        assert_eq!(page.strip_selection(90, 91), Some(((730, 6), None)));
        assert!(page.items_pass_is_current(90, 91, 730, 6));
        page.select_tab(440, 6);
        assert!(!page.items_pass_is_current(90, 91, 730, 6));
        assert!(page.items_pass_is_current(90, 91, 440, 6));
        assert!(!page.items_pass_is_current(92, 91, 440, 6));
        assert!(!page.items_pass_is_current(90, 92, 440, 6));
        page.select_listings();
        assert!(!page.items_pass_is_current(90, 91, 440, 6));
    }

    #[test]
    fn inventory_duplicate_assets_do_not_multiply_stacks_or_replace_first_rows() {
        let mut page = Inventory::default();
        let mut wrong_context = sample_item(41);
        wrong_context.context_id = 9;
        let mut repeated = sample_item(41);
        repeated.amount = 100;
        repeated.kind = "other".into();
        let snapshot = model::Inventory {
            steam_id: 90, app_id: 730, context_id: 2,
            items: vec![wrong_context, sample_item(41), repeated, sample_item(42)],
            ..Default::default()
        };
        let read = |ui: &Inventory| ui.visible_tiles(&snapshot, 2, ui.want_asset.or(ui.selected), |_| None).into_iter()
            .map(|(i, n)| (i.asset_id, n)).collect::<Vec<_>>();
        assert_eq!(read(&page), vec![(41, 2), (42, 2)]);
        page.search = "other".into();
        assert!(read(&page).is_empty());
        page.search.clear();
        page.group = true;
        assert_eq!(read(&page), vec![(41, 4)]);
        page.want_asset = Some(42);
        assert_eq!(read(&page), vec![(42, 4)]);

        // Every visible field can disagree independently; repeated pages
        // of the same exact asset still cannot replace the first row.
        let a = sample_item(41);
        let variants: [fn(&mut InventoryItem); 8] = [
            |i| i.icon = "different tile".into(),
            |i| i.icon_large = Some("different detail".into()),
            |i| i.kind = "different kind".into(),
            |i| i.name_color = Some("0088ff".into()),
            |i| i.background = Some("aa1100".into()),
            |i| i.description.push(("different description".into(), None)),
            |i| i.tags.push(("Rarity".into(), "Rare".into(), Some("ff0000".into()))),
            |i| i.actions.push(("different action".into(), "fixture/42".into())),
        ];
        for variant in variants {
            let mut b = sample_item(42);
            variant(&mut b);
            let rows = [ &a, &b ];
            let tiles = page.visible_tiles_from_rows(&rows, Some(42), |_| None);
            assert_eq!(tiles.iter().map(|(i, n)| (i.asset_id, *n)).collect::<Vec<_>>(),
                vec![(41, 2), (42, 2)]);
        }
        let mut a = a;
        let mut b = sample_item(42);
        a.actions.push(("Inspect".into(), "fixture/41".into()));
        b.actions.push(("Inspect".into(), "fixture/42".into()));
        let tiles = page.visible_tiles_from_rows(&[&a, &b], Some(42), |_| None);
        assert_eq!(tiles.iter().map(|(i, n)| (i.asset_id, *n)).collect::<Vec<_>>(), vec![(42, 4)]);
        assert_eq!(tiles[0].0.actions[0].1, "fixture/42");
    }

    #[test]
    fn w53_inventory_group_keeps_exact_visible_member_and_matching_art() {
        use egui::load::{LoadError, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};

        struct Art([SizedTexture; 3]);
        impl TextureLoader for Art {
            fn id(&self) -> &str { "w53-inventory-art" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: egui::load::SizeHint)
                -> TextureLoadResult {
                ["w53-inv-distinct", "w53-inv-shared", "w53-inv-other"].iter()
                    .position(|&token| uri.contains(token))
                    .map(|index| TexturePoll::Ready { texture: self.0[index] })
                    .ok_or(LoadError::NotSupported)
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        const KEY: (SteamId, AppId, u64) = (90, 730, 2);
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            for zoom in [1.0, 1.5] {
                crate::builtin::with_language(lang, || {
                    let ctx = egui::Context::default();
                    ctx.set_zoom_factor(zoom);
                    ui::theme::install_fonts(&ctx);
                    let theme = Theme::default();
                    theme.apply(&ctx);
                    let colors = [Color32::BLUE, Color32::RED, Color32::GREEN];
                    let handles = colors.map(|color| ctx.load_texture(
                        "synthetic inventory artwork", egui::ColorImage::filled([8, 8], color),
                        egui::TextureOptions::NEAREST));
                    let ids = handles.each_ref().map(|handle| handle.id());
                    ctx.add_texture_loader(std::sync::Arc::new(Art(handles.each_ref().map(SizedTexture::from_handle))));
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let local = Default::default();
                    let (sender, _unread_commands) = tokio::sync::mpsc::unbounded_channel();
                    let client = client::Client::from_sender(sender);
                    let mut registry = extensions::Registry::default();
                    registry.register(Inventory::default());
                    registry.navigate("inventory", Some("90/730/@2"));
                    let mut state = client::State::default();
                    state.steam_id = KEY.0;
                    state.inventory_apps.insert(KEY.0, Ok(vec![model::InventoryApp {
                        app_id: KEY.1, name: "Synthetic Game".into(), icon: None,
                        contexts: vec![(KEY.2, "Synthetic items".into(), 3)],
                    }]));
                    let mut c = sample_item(40);
                    c.name = "Only other".into();
                    c.icon = "w53-inv-other".into();
                    c.tradable = false;
                    c.marketable = false;
                    let mut a = sample_item(41);
                    a.icon = "w53-inv-shared".into();
                    a.tradable = false;
                    a.marketable = false;
                    a.description.push(("Shared fixture description".into(), None));
                    let mut b = sample_item(42);
                    b.amount = 3;
                    b.icon = "w53-inv-distinct".into();
                    b.tradable = false;
                    b.marketable = false;
                    b.description.push(("Distinct B fixture description".into(), None));
                    let mut duplicate = b.clone();
                    duplicate.amount = 999;
                    state.inventories.insert(KEY, model::Inventory {
                        steam_id: KEY.0, app_id: KEY.1, context_id: KEY.2, total: 3,
                        items: vec![c, a.clone(), b, duplicate], ..Default::default()
                    });

                    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1160.0, 720.0));
                    let mut render = |state: &client::State, registry: &mut extensions::Registry, events| {
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                            let env = extensions::Env { state, local: &local, theme: &theme, zoom, client: &client, actions: &mut Vec::new() };
                            assert!(registry.show_page("inventory", ui, env));
                        });
                        let evidence = textures.with_frame(&mut out, |resident, output| {
                            let labels = t!("Group duplicates");
                            let mut chip = None;
                            let mut art = Vec::new();
                            let mut selected = Vec::new();
                            let mut text = Vec::new();
                            let mut pending: Vec<_> = output.shapes.iter().map(|s| &s.shape).collect();
                            while let Some(shape) = pending.pop() {
                                match shape {
                                    egui::Shape::Text(s) => {
                                        let label = &s.galley.job.text;
                                        if label.ends_with(labels) {
                                            chip = Some(s.pos + s.galley.size() * 0.5);
                                        }
                                        text.push((label.clone(), s.pos));
                                    }
                                    egui::Shape::Rect(r) => {
                                        if let Some(brush) = &r.brush
                                            && let Some(index) = ids.iter().position(|&id| id == brush.fill_texture_id) {
                                            art.push((index, r.rect));
                                        }
                                        if r.stroke.color == theme.accent && r.stroke.width == 2.0 {
                                            selected.push(r.rect);
                                        }
                                    }
                                    egui::Shape::Vec(v) => pending.extend(v),
                                    _ => {}
                                }
                            }
                            let meshes = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                            for &(index, _) in &art {
                                assert!(meshes.iter().any(|p| matches!(&p.primitive,
                                    egui::epaint::Primitive::Mesh(m)
                                        if m.texture_id == ids[index] && !m.indices.is_empty())));
                                assert!(resident.image(ids[index]).unwrap().pixels.iter().all(|&p| p == colors[index]));
                            }
                            (chip.unwrap(), art, selected, text)
                        });
                        let env = extensions::Env { state, local: &local, theme: &theme, zoom, client: &client, actions: &mut Vec::new() };
                        let projection = registry.with_ext::<Inventory, _>("inventory", env, |page, _| (
                            page.group, page.want_asset, page.selected,
                            page.strip_tiles(state, KEY.0, KEY.1, KEY.2).into_iter()
                                .map(|(i, n)| (i.asset_id, n)).collect::<Vec<_>>(),
                            page.strip_selected_tile(state, KEY.0).map(|(_, _, item)| item.asset_id),
                            page.external_handoff.is_some(),
                        )).unwrap();
                        (evidence, projection)
                    };
                    let click = |pos, pressed| vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                        pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                    }];
                    // Warm both the actual page layout and its texture renderer.
                    render(&state, &mut registry, Vec::new());
                    let (before, snapshot) = render(&state, &mut registry, Vec::new());
                    assert_eq!(snapshot.3, vec![(40, 2), (41, 2), (42, 3)]);
                    let b_pos = before.1.iter().find(|(index, _)| *index == 0).unwrap().1.center();
                    render(&state, &mut registry, click(b_pos, true));
                    let (_, snapshot) = render(&state, &mut registry, click(b_pos, false));
                    assert_eq!((snapshot.1, snapshot.2, snapshot.4), (None, Some(42), Some(42)));
                    // The click changes selection after its tile has painted.
                    let (picked, _) = render(&state, &mut registry, Vec::new());
                    assert!(picked.2.iter().any(|r| r.contains(b_pos)));
                    assert!(picked.3.iter().any(|(s, _)| s == "Distinct B fixture description"));
                    let chip = picked.0;
                    render(&state, &mut registry, click(chip, true));
                    let (grouped, snapshot) = render(&state, &mut registry, click(chip, false));
                    assert!(snapshot.0);
                    assert_eq!(snapshot.3, vec![(40, 2), (41, 2), (42, 3)]);
                    assert_eq!(snapshot.4, Some(42));
                    assert!(grouped.1.iter().any(|(index, _)| *index == 0));
                    assert!(grouped.1.iter().any(|(index, _)| *index == 1));
                    assert!(grouped.3.iter().any(|(s, _)| s == "Distinct B fixture description"));

                    // Turn grouping off, refresh B to an appearance identical
                    // to A, then perform an ordinary click and re-enable it.
                    render(&state, &mut registry, click(chip, true));
                    let (_, snapshot) = render(&state, &mut registry, click(chip, false));
                    assert!(!snapshot.0);
                    let mut equivalent = a;
                    equivalent.asset_id = 42;
                    equivalent.amount = 3;
                    state.inventories.get_mut(&KEY).unwrap().items[2] = equivalent;
                    let (ordinary, snapshot) = render(&state, &mut registry, Vec::new());
                    assert_eq!(snapshot.2, Some(42));
                    let b_pos = ordinary.2.iter().find(|r| ordinary.1.iter()
                        .any(|(index, image)| *index == 1 && r.contains(image.center()))).unwrap().center();
                    render(&state, &mut registry, click(b_pos, true));
                    let (ordinary, snapshot) = render(&state, &mut registry, click(b_pos, false));
                    assert_eq!((snapshot.1, snapshot.2, snapshot.4), (None, Some(42), Some(42)));
                    render(&state, &mut registry, click(ordinary.0, true));
                    let (stacked, snapshot) = render(&state, &mut registry, click(ordinary.0, false));
                    assert!(snapshot.0);
                    assert_eq!(snapshot.3, vec![(40, 2), (42, 5)]);
                    assert_eq!((snapshot.1, snapshot.2, snapshot.4), (None, Some(42), Some(42)));
                    let selected = stacked.2.iter().find(|r| stacked.1.iter()
                        .any(|(index, image)| *index == 1 && r.contains(image.center()))).unwrap();
                    assert!(stacked.3.iter().any(|(text, pos)| text == "×5" && selected.contains(*pos)));

                    // A hidden B cannot continue a B-bound review or regain
                    // its previous role just because the filter clears.
                    let env = extensions::Env { state: &state, local: &local, theme: &theme, zoom, client: &client, actions: &mut Vec::new() };
                    registry.with_ext::<Inventory, _>("inventory", env, |page, _| {
                        assert!(page.request_external_handoff(KEY.0, Some(42), "fixture", "https://example.invalid/item/42"));
                        page.search = "only other".into();
                        assert!(page.strip_selected_tile(&state, KEY.0).is_none());
                    }).unwrap();
                    let (_, snapshot) = render(&state, &mut registry, Vec::new());
                    assert_eq!(snapshot.3, vec![(40, 2)]);
                    assert_eq!((snapshot.2, snapshot.4, snapshot.5), (Some(40), Some(40), false));
                    let env = extensions::Env { state: &state, local: &local, theme: &theme, zoom, client: &client, actions: &mut Vec::new() };
                    registry.with_ext::<Inventory, _>("inventory", env, |page, _| page.search.clear()).unwrap();
                    let (_, snapshot) = render(&state, &mut registry, Vec::new());
                    assert_eq!(snapshot.3, vec![(40, 2), (41, 5)]);
                    assert_eq!((snapshot.2, snapshot.4, snapshot.5), (Some(40), Some(40), false));
                });
            }
        }
    }

    #[test]
    fn m48a_confirmed_directory_removal_retires_old_category_and_details() {
        crate::builtin::with_language(i18n::Lang::English, || {
            const OWNER: SteamId = 90;
            const APP: AppId = 730;
            const REMOVED: &str = "Retired inventory item";
            const CURRENT: &str = "Current inventory item";
            let theme = Theme::default();
            let local = Default::default();
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let client = client::Client::from_sender(tx);
            let mut registry = extensions::Registry::default();
            registry.register(Inventory::default());
            let gui = egui::Context::default();
            ui::theme::install_fonts(&gui);
            theme.apply(&gui);
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut state = client::State::default();
            state.steam_id = OWNER;
            let directory = |contexts| Event::InventoryApps { steam_id: OWNER,
                result: Ok(vec![model::InventoryApp {
                    app_id: APP, name: "Synthetic inventory game".into(), icon: None, contexts,
                }]),
            };
            state.apply(&directory(vec![(2, "Old category".into(), 1), (4, "Current category".into(), 1)]));
            for (cx, label) in [(2, REMOVED), (4, CURRENT)] {
                let item = InventoryItem {
                    name: label.into(), kind: format!("{label} details"),
                    context_id: cx, marketable: false, tradable: false, ..sample_item(42)
                };
                state.apply(&Event::Inventory(model::Inventory {
                    steam_id: OWNER, app_id: APP, context_id: cx,
                    total: 1, items: vec![item], error: None,
                }));
            }
            let mut frame = |state: &client::State, registry: &mut extensions::Registry| {
                let mut out = gui.run_ui(egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0))),
                    ..Default::default()
                }, |ui| {
                    let env = extensions::Env { state, local: &local, theme: &theme, zoom: 1.0,
                        client: &client, actions: &mut Vec::new() };
                    assert!(registry.show_page("inventory", ui, env));
                });
                textures.finish(&mut out);
                let mut text = Vec::new();
                let mut shapes: Vec<_> = out.shapes.iter().map(|shape| &shape.shape).collect();
                while let Some(shape) = shapes.pop() {
                    match shape {
                        egui::Shape::Text(t) => text.push(t.galley.job.text.clone()),
                        egui::Shape::Vec(nested) => shapes.extend(nested),
                        _ => {}
                    }
                }
                text
            };
            macro_rules! scope {
                ($body:expr) => {{
                    let env = extensions::Env { state: &state, local: &local, theme: &theme, zoom: 1.0,
                        client: &client, actions: &mut Vec::new() };
                    registry.with_ext::<Inventory, _>("inventory", env, $body).unwrap()
                }};
            }
            let has = |texts: &[String], name: &str| texts.iter().any(|t| t == name);
            registry.navigate("inventory", None);
            assert!(has(&frame(&state, &mut registry), REMOVED));
            scope!(|page, _| {
                page.search = "inventory item".into();
                page.tags.entry("synthetic".into()).or_default(); // No restriction until a value is chosen.
                assert!(page.request_external_handoff(OWNER, Some(42), "fixture", "https://example.invalid/fixture"));
            });

            // Both categories happen to reuse numeric asset 42; old cache is deliberately retained.
            state.apply(&directory(vec![(4, "Current category".into(), 1)]));
            assert!(state.inventories.contains_key(&(OWNER, APP, 2)));
            assert!(scope!(|page, ctx| page.strip_tiles(ctx.state, OWNER, APP, 2).is_empty()));
            let shown = frame(&state, &mut registry);
            assert!(!has(&shown, REMOVED));
            assert!(has(&shown, CURRENT));
            scope!(|page, ctx| {
                assert_eq!(page.app, Some((APP, 4)));
                assert!(page.external_handoff.is_none() && page.tags.is_empty());
                assert_eq!(page.strip_selected_tile(ctx.state, OWNER)
                    .map(|(app, cx, item)| (app, cx, item.asset_id)), Some((APP, 4, 42)));
                page.search = "matches nothing".into();
            });
            let shown = frame(&state, &mut registry);
            assert!(has(&shown, "No items match your filters."));
            assert!(!has(&shown, CURRENT));
            assert_eq!(scope!(|page, _| page.selected), None);
            scope!(|page, _| page.search.clear());

            // An error is not an authoritative removal, even if the other cached
            // category ranks first in fallback inventory order; preserve the current tab.
            state.apply(&Event::InventoryApps { steam_id: OWNER, result: Err("synthetic offline".into()) });
            assert!(has(&frame(&state, &mut registry), CURRENT));
            assert_eq!(scope!(|page, _| page.app), Some((APP, 4)));
            state.apply(&Event::InventoryApps { steam_id: OWNER, result: Ok(Vec::new()) });
            let shown = frame(&state, &mut registry);
            assert!(has(&shown, "No items here"));
            assert!(!has(&shown, CURRENT));
            assert_eq!(scope!(|page, _| (page.app, page.selected)), (None, None));

            // Explicit, fully scoped links still use exact matching item data.
            registry.navigate("inventory", Some("90/730/@2/42"));
            assert!(has(&frame(&state, &mut registry), REMOVED));
            assert_eq!(scope!(|page, _| (page.app, page.want_asset)), (Some((APP, 2)), Some(42)));
        });
    }

    #[test]
    fn m49x_selected_asset_retired_on_empty_refresh_and_scroll_scope_returns() {
        crate::builtin::with_language(i18n::Lang::English, || {
            const KEY: (SteamId, AppId, u64) = (90, 730, 2);
            let gui = egui::Context::default();
            let theme = Theme::default();
            ui::theme::install_fonts(&gui);
            theme.apply(&gui);
            let local = Default::default();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let client = client::Client::from_sender(tx);
            let mut registry = extensions::Registry::default();
            registry.register(Inventory::default());
            let mut state = client::State::default();
            state.steam_id = KEY.0;
            state.apply(&Event::InventoryApps { steam_id: KEY.0, result: Ok(vec![model::InventoryApp {
                app_id: KEY.1, name: "Synthetic inventory".into(), icon: None,
                contexts: vec![(2, "Items".into(), 1), (4, "Other page".into(), 1)],
            }]) });
            let item = |asset, context, marker: &str, amount| InventoryItem {
                name: marker.into(), description: vec![(marker.into(), None)],
                context_id: context, amount, marketable: false, tradable: false, icon: String::new(),
                ..sample_item(asset)
            };
            let snapshot = |context, items: Vec<InventoryItem>| Event::Inventory(model::Inventory {
                steam_id: KEY.0, app_id: KEY.1, context_id: context,
                total: items.len() as u32, items, error: None,
            });
            state.apply(&snapshot(2, vec![item(41, 2, "Original details", 17)]));
            // A nonempty sibling page deliberately reuses asset 41.
            state.apply(&snapshot(4, vec![item(41, 4, "Sibling details", 81)]));
            registry.navigate("inventory", Some("90/730/@2"));
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut frame = |state: &client::State, registry: &mut extensions::Registry, events| {
                let mut actions = Vec::new();
                let mut out = gui.run_ui(egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1160.0, 650.0))),
                    events, ..Default::default()
                }, |ui| {
                    let env = extensions::Env { state, local: &local, theme: &theme, zoom: 1.0,
                        client: &client, actions: &mut actions };
                    assert!(registry.show_page("inventory", ui, env));
                });
                textures.finish(&mut out);
                assert!(actions.is_empty(), "fresh or stale contact cannot open another extension");
                let mut text = Vec::new();
                let mut pending: Vec<_> = out.shapes.iter().map(|s| (&s.shape, s.clip_rect)).collect();
                while let Some((s, clip)) = pending.pop() {
                    match s {
                        egui::Shape::Text(s) if clip.contains(s.pos + s.galley.size() * 0.5) => {
                            text.push((s.galley.job.text.clone(), s.pos + s.galley.size() * 0.5));
                        }
                        egui::Shape::Vec(v) => pending.extend(v.iter().map(|s| (s, clip))),
                        _ => {}
                    }
                }
                let env = extensions::Env { state, local: &local, theme: &theme, zoom: 1.0,
                    client: &client, actions: &mut actions };
                let read = registry.with_ext::<Inventory, _>("inventory", env, |page, ctx| (
                    page.app, page.selected, page.strip_selected_tile(ctx.state, KEY.0)
                        .map(|(_, _, item)| item.asset_id),
                )).unwrap();
                (text, read)
            };
            let primary = |pos, pressed| vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            }];
            let label = |tx: &[(String, egui::Pos2)], name: &str| tx.iter()
                .find(|(s, _)| s == name).map(|(_, p)| *p);
            frame(&state, &mut registry, Vec::new());
            let (before, read) = frame(&state, &mut registry, Vec::new());
            // The first online frame legitimately requests the owner's directory and listings.
            // This fixture has a receiving channel but deliberately no actor; verify and drain
            // exactly those two reads before the stale-contact sequence, never authorize a write.
            assert!(matches!(rx.try_recv().expect("initial directory read"),
                Command::LoadInventoryApps { steam_id: 90 }));
            assert!(matches!(rx.try_recv().expect("initial listings read"),
                Command::LoadMyListings));
            assert!(rx.try_recv().is_err(), "no other initial request");
            assert_eq!(read, (Some((730, 2)), Some(41), Some(41)));
            assert!(label(&before, "Original details").is_some());
            let old_hit = label(&before, "×17").expect("old real tile badge");
            frame(&state, &mut registry, primary(old_hit, true));

            state.apply(&snapshot(2, vec![]));
            let (empty, read) = frame(&state, &mut registry, Vec::new());
            assert!(label(&empty, "No items here").is_some());
            assert!(label(&empty, "Original details").is_none() && label(&empty, "Sibling details").is_none());
            assert_eq!(read, (Some((730, 2)), None, None));

            // The old physical rectangle is now occupied by a lower asset ID.
            // Select by Name so initial detail differs from the hovered tile.
            let env = extensions::Env { state: &state, local: &local, theme: &theme, zoom: 1.0,
                client: &client, actions: &mut Vec::new() };
            registry.with_ext::<Inventory, _>("inventory", env, |page, _| page.sort = Sort::Name).unwrap();
            state.apply(&snapshot(2, vec![
                item(51, 2, "Alpha details", 19), item(52, 2, "Beta details", 23),
            ]));
            let (_, read) = frame(&state, &mut registry, primary(old_hit, false));
            assert_eq!(read, (Some((730, 2)), Some(51), Some(51)));
            let (new, _) = frame(&state, &mut registry, Vec::new());
            let fresh_hit = label(&new, "×23").expect("new real tile");
            frame(&state, &mut registry, primary(fresh_hit, true));
            let (_, read) = frame(&state, &mut registry, primary(fresh_hit, false));
            assert_eq!(read, (Some((730, 2)), Some(52), Some(52)));
            let (after, _) = frame(&state, &mut registry, Vec::new());
            assert!(label(&after, "Beta details").is_some() && label(&after, "Sibling details").is_none());
            assert!(rx.try_recv().is_err(), "no command from stale or fresh nonmarketable/nontradable contacts");
        });
    }

    #[test]
    fn controller_rejects_selected_assets_hidden_by_projection_or_account_change() {
        let mut page = Inventory {
            active_account: 90, rendered_owner: 90, app: Some((730, 2)), selected: Some(42),
            ..Default::default()
        };
        let mut state = client::State::default();
        state.steam_id = 90;
        let mut other = sample_item(43);
        other.name = "Other item".into();
        other.market_hash_name = other.name.clone();
        state.inventories.insert((90, 730, 2), model::Inventory {
            steam_id: 90, app_id: 730, context_id: 2, total: 3,
            items: vec![sample_item(41), sample_item(42), other], ..Default::default()
        });
        let selected = |ui: &Inventory, state: &client::State| {
            ui.strip_selected_tile(state, 90).map(|(_, _, item)| item.asset_id)
        };
        assert_eq!(selected(&page, &state), Some(42));
        page.search = "other".into();
        assert_eq!(selected(&page, &state), None);
        assert_eq!(page.strip_tiles(&state, 90, 730, 2)[0].0.asset_id, 43);
        page.search.clear();
        page.group = true;
        assert_eq!(selected(&page, &state), Some(42));
        assert_eq!(page.strip_tiles(&state, 90, 730, 2).iter().map(|(i, n)| (i.asset_id, *n))
            .collect::<Vec<_>>(), vec![(42, 4), (43, 2)]);
        for (owner, app, cx) in [(91, 730, 2), (90, 440, 2), (90, 730, 9)] {
            let items = [41, 42].map(|asset_id| InventoryItem {
                context_id: cx, ..sample_item(asset_id)
            }).into();
            state.inventories.insert((owner, app, cx), model::Inventory {
                steam_id: owner, app_id: app, context_id: cx, items, total: 2, ..Default::default()
            });
            assert_eq!(page.strip_tiles(&state, owner, app, cx).iter()
                .map(|(i, n)| (i.asset_id, *n)).collect::<Vec<_>>(), vec![(41, 4)]);
        }
        page.search = "other".into();
        assert_eq!(selected(&page, &state), None);
        page.search.clear();
        // A deep link remains exact even when the previous ordinary selection differs.
        page.selected = Some(41);
        page.want_asset = Some(42);
        assert_eq!(selected(&page, &state), None);
        page.selected = Some(42);
        assert_eq!(selected(&page, &state), Some(42));
        // Old cached rows are still present until the next render; don't use them.
        state.steam_id = 91;
        assert_eq!(selected(&page, &state), None);
    }

    #[test]
    fn inventory_cache_lookup_needs_matching_payload_identity_even_for_empty_pages() {
        let mut state = client::State::default();
        state.inventories.insert((90, 730, 2), model::Inventory {
            steam_id: 91, app_id: 730, context_id: 2, ..Default::default()
        });
        assert!(scoped_inventory(&state, 90, 730, 2).is_none());
        let row = state.inventories.get_mut(&(90, 730, 2)).unwrap();
        row.steam_id = 90;
        row.app_id = 440;
        assert!(scoped_inventory(&state, 90, 730, 2).is_none());
        let row = state.inventories.get_mut(&(90, 730, 2)).unwrap();
        row.app_id = 730;
        row.context_id = 6;
        assert!(scoped_inventory(&state, 90, 730, 2).is_none());
        state.inventories.get_mut(&(90, 730, 2)).unwrap().context_id = 2;
        assert!(scoped_inventory(&state, 90, 730, 2).is_some_and(|snapshot| snapshot.items.is_empty()));
    }

    #[test]
    fn exact_route_keeps_category_and_rejects_collision_before_the_right_snapshot() {
        let mut page = Inventory {
            active_account: 90, rendered_owner: 90, app: Some((730, 2)), selected: Some(42),
            ..Default::default()
        };
        let mut state = client::State::default();
        let mut old_item = sample_item(42);
        old_item.owner_notes.push("restriction from old category".into());
        state.inventories.insert((90, 730, 2), model::Inventory {
            steam_id: 90, app_id: 730, context_id: 2, items: vec![old_item], total: 1,
            ..Default::default()
        });
        page.on_navigate("inventory", Some("91/730/@4/42"));
        page.sync_owner(91, false);
        assert_eq!(page.strip_selection(90, 91), Some(((730, 4), None)));
        assert_eq!(page.want_asset, Some(42));
        assert!(page.strip_tiles(&state, 90, 730, 2).is_empty());
        let mut current = sample_item(42);
        current.context_id = 4;
        current.owner_notes.push("restriction from current category".into());
        let mut snapshot = model::Inventory {
            steam_id: 91, app_id: 730, context_id: 4, total: 8, ..Default::default()
        };
        assert!(exact_inventory_rows(&snapshot, 4).is_empty());
        assert!(linked_inventory_item(&snapshot, 91, 730, 4, 42).is_none());
        snapshot.items.push(current);
        assert!(!exact_inventory_rows(&snapshot, 4).is_empty());
        assert_eq!(linked_inventory_item(&snapshot, 91, 730, 4, 42).unwrap().owner_notes[0],
            "restriction from current category");
        assert_eq!(inventory_location(Some("91/730/@4")), (Some(91), Some(730), Some(4), None));
        assert_eq!(inventory_location(Some("91/730/@0/42")), (Some(91), None, None, None));
    }

    #[test]
    fn grouping_never_shares_a_siblings_hold_hint_or_multiplies_a_repeat_page() {
        let mut short = sample_item(41);
        short.tradable = false;
        short.trade_hold_days = 3;
        short.owner_notes.push("short hold".into());
        let mut long = short.clone();
        long.asset_id = 42;
        long.trade_hold_days = 7;
        long.owner_notes[0] = "long hold".into();
        let mut repeat = long.clone();
        repeat.amount = 100;
        repeat.owner_notes[0] = "late repeat".into();
        let mut equivalent = short.clone();
        equivalent.asset_id = 43;
        let snapshot = model::Inventory {
            steam_id: 90, app_id: 730, context_id: 2,
            items: vec![short, long, repeat, equivalent], ..Default::default()
        };
        let page = Inventory { group: true, want_asset: Some(42), ..Default::default() };
        let projected = page.visible_tiles(&snapshot, 2, page.want_asset, |_| None);
        assert_eq!(projected.iter().map(|(i, n)| (i.asset_id, *n)).collect::<Vec<_>>(),
            vec![(41, 4), (42, 2)]);
        assert_eq!(projected[1].0.owner_notes[0], "long hold");
    }

    fn sample_rules() -> model::fees::Rules {
        model::fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.10 }
    }

    #[test]
    fn receipts_are_exact_and_a_timeout_is_not_permission_to_retry() {
        let now = Instant::now();
        let mut ui = Inventory::default();
        ui.active_account = 7;
        ui.pending_sell = Some((1, 2, 3, now));
        ui.expire_stale_in_flight(now + IN_FLIGHT_TIMEOUT);
        assert!(ui.writes_locked());
        assert!(!ui.take_sale_receipt(4, 2, 3));
        assert!(!ui.take_sale_receipt(1, 5, 3));
        assert!(!ui.take_sale_receipt(1, 2, 6));
        assert!(ui.take_sale_receipt(1, 2, 3));
        assert!(!ui.take_sale_receipt(1, 2, 3));
        ui.unknown_result();
        assert!(!ui.arm_cancel(PendingCancel::BuyOrder(9), 1));
        ui.reset_connection(7);
        assert!(ui.writes_locked() && !ui.pending_write());
        ui.reset_connection(8);
        assert!(!ui.writes_locked());
    }

    #[test]
    fn cancellation_needs_the_same_kind_and_id_and_cannot_fire_twice() {
        let mut ui = Inventory::default();
        let now = Instant::now();
        assert!(!ui.arm_cancel(PendingCancel::Listing(0), 1));
        assert!(ui.arm_cancel(PendingCancel::Listing(5), 1));
        assert!(!ui.confirm_armed_cancel(PendingCancel::Listing(5), 1, now));
        assert!(!ui.confirm_armed_cancel(PendingCancel::BuyOrder(5), 2, now));
        assert!(!ui.confirm_armed_cancel(PendingCancel::Listing(6), 2, now));
        assert!(ui.confirm_armed_cancel(PendingCancel::Listing(5), 2, now));
        assert!(!ui.confirm_armed_cancel(PendingCancel::Listing(5), 3, now));
        assert!(!ui.arm_cancel(PendingCancel::BuyOrder(7), 4));
        assert!(ui.writes_locked());
    }

    #[test]
    fn account_switch_and_reconnect_clear_drafts_and_stale_quotes() {
        let item = sample_item(42);
        let rules = sample_rules();
        let key = (730, "Item".to_string());

        let mut ui = Inventory::default();
        ui.sync_account(7);
        ui.sell = Some(market::SellDialog::new(
            7, 730, 2, 42, item.name.clone(), String::new(), None, 2, 115, 1, 0.10, item.market_hash_name.clone(), rules,
        ));
        ui.trade = Some(trade::TradeDialog::give(7, &item, 730));
        ui.confirm_cancel = Some(PendingCancel::Listing(9));
        ui.price_queue.push_back(key.clone());
        ui.price_asked.insert(key.clone());
        ui.full_asked.insert(key.clone());
        ui.full_in_flight.insert(key.clone());
        ui.last_currency = Some(1);

        // Account switch immediately clears drafts, cancels, and quote caches.
        ui.sync_account(8);
        assert!(ui.sell.is_none());
        assert!(ui.trade.is_none());
        assert!(ui.confirm_cancel.is_none());
        assert!(ui.external_handoff.is_none());
        assert!(ui.price_queue.is_empty());
        assert!(ui.price_asked.is_empty());
        assert!(ui.full_asked.is_empty());
        assert!(ui.full_in_flight.is_empty());
        assert_eq!(ui.last_currency, None);

        // Reconnect / access rotation also clears open drafts and invalidates quotes.
        let ticket_a = std::sync::Arc::new(());
        let ticket_b = std::sync::Arc::new(());
        ui.sync_access(Some(&ticket_a), 8);
        ui.trade = Some(trade::TradeDialog::give(8, &item, 730));
        ui.full_in_flight.insert(key.clone());
        ui.last_currency = Some(23);
        ui.on_reconnect(8);
        assert!(ui.trade.is_none());
        assert!(ui.full_in_flight.is_empty());
        assert_eq!(ui.last_currency, None);

        ui.sell = Some(market::SellDialog::new(
            8, 730, 2, 42, item.name.clone(), String::new(), None, 2, 115, 23, 0.10, item.market_hash_name.clone(), rules,
        ));
        ui.price_asked.insert(key.clone());
        ui.sync_access(Some(&ticket_b), 8);
        assert!(ui.sell.is_none());
        assert!(ui.price_asked.is_empty());
        assert_eq!(ui.last_currency, None);
    }

    #[test]
    fn cancel_safety_never_submits_or_opens_browser_unexpectedly() {
        let item = sample_item(42);
        let rules = sample_rules();
        let mut ui = Inventory::default();
        ui.sync_account(7);
        ui.app = Some((730, 2));
        ui.selected = Some(42);

        // External browser handoff cannot open while a sell/trade preview is active,
        // and canceling either preview leaves no pending mutation or browser target.
        ui.sell = Some(market::SellDialog::new(
            7, 730, 2, 42, item.name.clone(), String::new(), None, 2, 115, 1, 0.10, item.market_hash_name.clone(), rules,
        ));
        assert!(!ui.request_external_handoff(7, Some(42), "Market", "https://steamcommunity.com/market/"));
        ui.cancel_sell_draft();
        assert!(ui.sell.is_none());
        assert!(!ui.writes_locked());
        assert_eq!(ui.confirm_external_handoff(7), None);

        ui.open_trade_give(7, &item, 730);
        assert!(ui.trade.is_some());
        assert!(!ui.request_external_handoff(7, Some(42), "Market", "https://steamcommunity.com/market/"));
        ui.cancel_trade_draft();
        assert!(ui.trade.is_none());
        assert!(!ui.writes_locked());
        assert_eq!(ui.confirm_external_handoff(7), None);

        // Disarming a listing cancel never starts a cancellation write.
        assert!(ui.arm_cancel(PendingCancel::Listing(11), 5));
        ui.disarm_cancel();
        assert!(!ui.confirm_armed_cancel(PendingCancel::Listing(11), 6, Instant::now()));
        assert!(!ui.writes_locked());

        // Canceling an external handoff prevents browser launch.
        assert!(ui.request_external_handoff(7, Some(42), "Market", "https://steamcommunity.com/market/"));
        ui.cancel_external_handoff();
        assert_eq!(ui.confirm_external_handoff(7), None);
    }
}
