//! The item panel's market side: prices, order book, price history, selling,
//! gifting to a friend, and your own listings. Selling goes through Steam's
//! market with your signed-in session. Further confirmation is not guaranteed.

use ui::widgets::EditMenu;
use super::{Inventory, hex, wallet_currency};
use client::Command;
use crate::bigpicture::steam_skin_store_extra::MarketFeeGate;
use egui::{Align, Align2, CornerRadius, Layout, Margin, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::Ctx;
use i18n::t;
use model::{AppId, InventoryItem, ListingStatus, MarketPrice, SteamId, art, fees, format_money};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use ui::{Theme, icons, widgets as w};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PriceCacheView {
    /// Missing from cache (initial load or LRU-evicted) or cached in a different wallet currency.
    MissingOrStaleCurrency,
    /// Cached error from an earlier attempt.
    Error,
    /// Cached `Ok` in the active wallet currency.
    MatchingCurrency,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SellState {
    /// Verified against the signed-in account's loaded inventory.
    Ready,
    /// Inventory is reloading/evicted; keep dialog visible but block submission.
    WaitingInventory,
    /// Owner, currency, or item is no longer valid; dialog must close.
    Stale,
}

// Keep a shortcut tied to the side of the order book the user actually saw.
// Manual input is independent of subsequent quote changes.
#[derive(Clone, Copy)]
enum Prefill {
    BelowAsk(u64),
    HighestBid(u64),
}

impl Prefill {
    fn value(self) -> u64 {
        match self { Self::BelowAsk(v) | Self::HighestBid(v) => v }
    }

    fn matches(self, price: &MarketPrice) -> bool {
        match self {
            Self::BelowAsk(v) => price.lowest_sell.and_then(|ask| ask.checked_sub(1)) == Some(v),
            Self::HighestBid(v) => price.highest_buy == Some(v),
        }
    }
}

/// Focused action inside the Steam Game Mode D01 sell fee-preview modal.
/// Always defaults to `Cancel` on open, stage transition, and disable clamping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SellModalAction {
    Cancel,
    Edit,
    Primary,
}

impl SellModalAction {
    fn clamp(self, has_edit: bool, has_primary: bool) -> Self {
        match self {
            Self::Edit if !has_edit => Self::Cancel,
            Self::Primary if !has_primary => Self::Cancel,
            other => other,
        }
    }

    fn cycle(self, forward: bool, has_edit: bool, has_primary: bool) -> Self {
        let mut actions = [Self::Cancel; 3];
        let mut len = 1usize;
        if has_edit {
            actions[len] = Self::Edit;
            len += 1;
        }
        if has_primary {
            actions[len] = Self::Primary;
            len += 1;
        }
        let slice = &actions[..len];
        let idx = slice.iter().position(|&a| a == self).unwrap_or(0);
        let next = if forward {
            (idx + 1) % slice.len()
        } else {
            (idx + slice.len() - 1) % slice.len()
        };
        slice[next]
    }
}

/// "Put up for sale" dialog.
pub struct SellDialog {
    edit_id: u64,
    owner: SteamId,
    app: AppId,
    context: u64,
    asset: u64,
    name: String,
    icon: String,
    name_color: Option<String>,
    max_amount: u64,
    amount: u64,
    /// What the buyer pays, as typed.
    pays: String,
    prefill: Option<Prefill>,
    currency: i32,
    game_fee: f64,
    hash: String,
    // The opener binds this to the observed store region. Never reuse a
    // sale review across a region change, even with the same wallet currency.
    quote_country: Option<String>,
    rules: fees::Rules,
    review: Option<(SaleReview, u64)>,
    sending: bool,
    steam_focus: SellModalAction,
    last_logged_quote: Option<(u64, client::market::SellerFeePreview, bool)>,
    last_logged_blocked: Option<MarketFeeGate>,
}

impl SellDialog {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        owner: SteamId,
        app: AppId,
        context: u64,
        asset: u64,
        name: String,
        icon: String,
        name_color: Option<String>,
        max_amount: u64,
        pays: u64,
        currency: i32,
        game_fee: f64,
        hash: String,
        rules: fees::Rules,
    ) -> Self {
        Self {
            edit_id: super::draft_id(),
            owner,
            app,
            context,
            asset,
            name,
            icon,
            name_color,
            max_amount: max_amount.max(1),
            amount: 1,
            prefill: None,
            pays: if pays == 0 { String::new() } else { format!("{}.{:02}", pays / 100, pays % 100) },
            currency,
            game_fee,
            hash,
            quote_country: None,
            rules,
            review: None,
            sending: false,
            steam_focus: SellModalAction::Cancel,
            last_logged_quote: None,
            last_logged_blocked: None,
        }
    }

    fn price_input(&mut self, ui: &mut Ui, steam_skin: bool) -> egui::Response {
        let mut edit = egui::TextEdit::singleline(&mut self.pays)
            .id_salt(("sell-price", self.edit_id))
            .desired_width(120.0)
            .margin(vec2(10.0, 6.0));
        if steam_skin {
            use crate::bigpicture::steam_skin::SpPalette;
            // A clean editor has no monetary value. The label is display-only,
            // so it cannot produce a quote, arm a review, or look like a bid.
            edit = edit.hint_text(w::text(t!("Price"), 13.0, SpPalette::FIELD_LABEL));
        }
        let resp = ui.add(edit).with_edit_menu();
        if resp.changed() {
            self.prefill = None;
        }
        resp
    }

    fn record_preview_telemetry(&mut self, preview: Option<client::market::SellerFeePreview>, reviewing: bool) {
        let Some(p) = preview else { return };
        let entry = (self.amount, p, reviewing);
        if self.last_logged_quote == Some(entry) {
            return;
        }
        self.last_logged_quote = Some(entry);
        tracing::info!(
            target: "aurora::market::n0708",
            app_id = self.app,
            currency = self.currency,
            quantity = self.amount,
            buyer_pays = p.buyer_pays,
            you_receive = p.you_receive,
            steam_fee = p.steam_fee,
            game_fee = p.game_fee,
            total_fee = p.total_fee,
            review_armed = reviewing,
            listing_submitted = false,
            "n0708 market fee preview quote"
        );
    }

    fn record_blocked_telemetry(&mut self, gate: MarketFeeGate) {
        if self.last_logged_blocked == Some(gate) {
            return;
        }
        self.last_logged_blocked = Some(gate);
        tracing::info!(
            target: "aurora::market::n0708",
            app_id = self.app,
            currency = self.currency,
            gate = ?gate,
            listing_submitted = false,
            "n0708 market fee preview blocked"
        );
    }

    fn enter_blocked_gate(&mut self, gate: MarketFeeGate) {
        if self.review.is_some() {
            self.cancel_review();
        }
        if self.last_logged_blocked.is_none() {
            self.steam_focus = SellModalAction::Cancel;
        }
        self.record_blocked_telemetry(gate);
    }

    fn clear_blocked_gate(&mut self) {
        if self.last_logged_blocked.take().is_some() {
            self.steam_focus = SellModalAction::Cancel;
        }
    }

    fn log_cancelled(&self, reason: &'static str) {
        tracing::info!(
            target: "aurora::market::n0708",
            app_id = self.app,
            currency = self.currency,
            review_was_armed = self.review.is_some(),
            reason,
            listing_submitted = false,
            "n0708 market fee preview cancelled without listing"
        );
    }

    pub(super) fn asset(&self) -> u64 {
        self.asset
    }

    pub(super) fn is_sending(&self) -> bool {
        self.sending
    }

    pub(super) fn reconcile(&mut self, me: SteamId, currency: i32, inv_state: Option<Result<&[super::ItemSnapshot], ()>>) -> SellState {
        if me == 0 || self.owner != me || self.currency != currency {
            return SellState::Stale;
        }
        if self.sending {
            return SellState::Ready;
        }
        match inv_state {
            None => SellState::WaitingInventory,
            Some(Err(())) => SellState::Stale,
            Some(Ok(items)) => {
                let Some(found) = items.iter().find(|i| i.asset_id == self.asset && i.context_id == self.context && i.marketable && i.amount > 0) else {
                    return SellState::Stale;
                };
                self.max_amount = found.amount.max(1);
                self.amount = self.amount.clamp(1, self.max_amount);
                SellState::Ready
            }
        }
    }

    fn quote_valid(
        &self,
        active_currency: Option<i32>,
        online: bool,
        has_access: bool,
        price: Option<&Result<MarketPrice, String>>,
        fee_rules: Option<fees::Rules>,
    ) -> bool {
        active_currency == Some(self.currency)
            && !model::currency(self.currency).0.is_empty()
            && has_access
            && online
            && usable_rules(&self.rules, self.game_fee)
            && price.is_some_and(|r| {
                r.as_ref().is_ok_and(|p| {
                    p.currency == self.currency
                        && (self.sending || self.prefill.is_none_or(|basis| basis.matches(p)))
                })
            })
            && fee_rules == Some(self.rules)
    }

    fn cancel_review(&mut self) {
        self.review = None;
        self.steam_focus = SellModalAction::Cancel;
    }

    fn submit_guarded(&mut self, gate: MarketFeeGate, current: Option<SaleReview>, frame: u64,
        clicked: bool, cancel: bool, in_flight: bool) -> Option<SaleReview> {
        if gate != MarketFeeGate::ReviewOnly {
            self.cancel_review();
            return None;
        }
        self.submit_step(current, frame, clicked, cancel, in_flight)
    }

    fn submit_step(
        &mut self,
        current: Option<SaleReview>,
        frame: u64,
        clicked: bool,
        cancel: bool,
        already_in_flight: bool,
    ) -> Option<SaleReview> {
        if self.sending || already_in_flight {
            self.review = None;
            return None;
        }
        let was_reviewing = self.review.is_some();
        let sale = consent(&mut self.review, current, frame, clicked, cancel);
        if !was_reviewing && let Some((armed, _)) = self.review {
            // Entering confirmation always resets safe default focus to Cancel.
            self.steam_focus = SellModalAction::Cancel;
            tracing::info!(
                target: "aurora::market::n0708",
                app_id = armed.app,
                currency = armed.currency,
                quantity = armed.amount,
                buyer_pays = armed.pays,
                you_receive = armed.receive,
                listing_submitted = false,
                "n0708 market fee preview review armed"
            );
        }
        let sale = sale?;
        self.sending = true;
        Some(sale)
    }

}

// Keep the exact minor units. The store formatter rounds some currencies.
fn precise(units: u64, currency: i32) -> String {
    format!(
        "{} {}.{:02}",
        model::currency(currency).0,
        units / 100,
        units % 100
    )
}

// There is no country allowlist. Use Steam's live store-country context and
// actual negative evidence; a price/read error is never evidence of eligibility.
fn country_known(country: &str) -> bool {
    country.len() == 2 && country.bytes().all(|b| b.is_ascii_alphabetic())
        && !["XX", "ZZ"].iter().any(|s| country.eq_ignore_ascii_case(s))
}

fn reported_region_block(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    (lower.contains("region") || lower.contains("country") || lower.contains("location"))
        && ["restrict", "not available", "unavailable", "not eligible", "not supported", "disabled", "blocked"]
            .iter().any(|part| lower.contains(part))
}

fn market_restricted(state: &client::State, key: &(AppId, String), reviewed_country: Option<&str>) -> bool {
    !country_known(&state.country) || reviewed_country.is_some_and(|c| !c.eq_ignore_ascii_case(&state.country))
        || [state.market_prices.get(key).and_then(|r| r.as_ref().err()),
            state.my_listings.as_ref().and_then(|r| r.as_ref().err()),
            state.market_history.as_ref().and_then(|r| r.as_ref().err())]
            .into_iter().flatten().any(|err| reported_region_block(err))
}

// Do not let a valid per-item override hide a malformed wallet fee envelope.
// Passing None here makes both the gate and its read-only retry inspect the bad default.
fn quoted_item_fee(rules: Option<fees::Rules>, item_fee: Option<f64>) -> Option<f64> {
    if rules.is_some_and(|r| !(0.0..=1.0).contains(&r.game_default)) { None } else { item_fee }
}

/// Controller actions are explicitly bound to an owned selected asset. They can
/// only read a quote or open the existing *unarmed* manual price editor.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum StripSaleKind { Retry, Preview }

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) struct StripSale {
    pub(crate) owner: SteamId,
    pub(crate) app: AppId,
    pub(crate) context: u64,
    pub(crate) asset: u64,
    pub(crate) kind: StripSaleKind,
}

impl Inventory {
    pub(crate) fn strip_sale(&self, state: &client::State, owner: SteamId) -> Option<StripSale> {
        if owner != state.steam_id || self.writes_locked() || self.sell.is_some() ||
            self.trade.is_some() || self.external_handoff.is_some() || self.confirm_cancel.is_some() { return None; }
        let (app, context, item) = self.strip_selected_tile(state, owner)?;
        let asset = item.asset_id;
        if !item.marketable || item.amount == 0 || item.market_hash_name.trim().is_empty() { return None; }
        let key = (app, item.market_hash_name.clone());
        let kind = match sale_fee_gate(state, owner, &key, item.market_fee, self.full_in_flight.contains(&key), None) {
            MarketFeeGate::Missing { retry: true } => StripSaleKind::Retry,
            MarketFeeGate::ReviewOnly if self.access.as_ref().zip(state.inventory_access.as_ref())
                .is_some_and(|(a,b)| std::sync::Arc::ptr_eq(a,b)) => StripSaleKind::Preview,
            _ => return None,
        };
        Some(StripSale { owner, app, context, asset, kind })
    }

    /// Checked again on activation, not merely when painting a focusable chip.
    /// None is returned for a preview: only the existing second, manual
    /// confirmation in sell_dialog can ever produce a listing command.
    pub(crate) fn activate_strip_sale(&mut self, state: &client::State, action: StripSale) -> Option<Command> {
        if self.strip_sale(state, action.owner) != Some(action) { return None; }
        let StripSale { owner, app, context, asset, kind } = action;
        let inv = state.inventories.get(&(owner, app, context))?;
        let item = super::linked_inventory_item(inv, owner, app, context, asset)?;
        let key = (app, item.market_hash_name.clone());
        match kind {
            StripSaleKind::Retry => {
                let cmd = take_fee_retry(true, state, owner, &key, item.market_fee, None, &mut self.full_in_flight)?;
                self.full_asked.insert(key);
                Some(cmd)
            }
            StripSaleKind::Preview => {
                let currency = state.market_currency()?;
                let rules = state.market_fee_rules(app, &key.1)?;
                self.open_sell(state, item, item.amount, app, rules, item.market_fee.unwrap_or(rules.game_default), None, currency);
                None
            }
        }
    }
}

impl Inventory {
    pub(crate) fn listing_preview_gate(state: &client::State, app: AppId, hash: &str, currency: i32) -> MarketFeeGate {
        let key = (app, hash.to_owned());
        let rules = state.market_fee_rules(app, hash);
        MarketFeeGate::for_quote(market_restricted(state, &key, None),
            app != 0 && !hash.trim().is_empty() && state.market_currency() == Some(currency),
            false, rules, None)
    }
}

fn sale_fee_gate(state: &client::State, owner: SteamId, key: &(AppId, String), item_fee: Option<f64>,
    in_flight: bool, reviewed_country: Option<&str>) -> MarketFeeGate {
    let can_query = owner != 0 && owner == state.steam_id && state.account != "demo"
        && state.phase == client::state::Phase::LoggedIn && state.online() && state.market_currency().is_some()
        && key.0 != 0 && !key.1.trim().is_empty();
    let rules = state.market_fee_rules(key.0, &key.1);
    MarketFeeGate::for_quote(market_restricted(state, key, reviewed_country), can_query, in_flight,
        rules, quoted_item_fee(rules, item_fee))
}

// Only an explicit click can acquire this slot. It is released by Inventory's
// existing matching full MarketPrice event (or account reset), never by repaint.
fn take_fee_retry(clicked: bool, state: &client::State, owner: SteamId, key: &(AppId, String),
    item_fee: Option<f64>, reviewed_country: Option<&str>, pending: &mut std::collections::HashSet<(AppId, String)>) -> Option<Command> {
    if !clicked { return None; }
    let item_fee = quoted_item_fee(state.market_fee_rules(key.0, &key.1), item_fee);
    let cmd = MarketFeeGate::retry_quote(state, owner, key.0, &key.1, item_fee,
        market_restricted(state, key, reviewed_country), pending.contains(key))?;
    if pending.insert(key.clone()) { Some(cmd) } else { None }
}

// Keep the reason for the read failure separate from permission to list.
// Unknown server errors are not assumed to be transport errors.
fn fee_reason(gate: MarketFeeGate, state: &client::State, key: &(AppId, String)) -> Option<&'static str> {
    if matches!(gate, MarketFeeGate::Missing { .. }) {
        if !state.online() { return Some(t!("You're offline")); }
        if let Some(Err(error)) = state.market_prices.get(key) {
            let lower = error.to_ascii_lowercase();
            if ["timed out", "timeout", "network", "connection refused", "connection reset", "dns"]
                .iter().any(|part| lower.contains(part)) {
                return Some(t!("Connection error"));
            }
        }
    }
    gate.reason()
}

fn fee_notice(ui: &mut Ui, t: &Theme, gate: MarketFeeGate, state: &client::State, key: &(AppId, String)) -> bool {
    if let Some(reason) = fee_reason(gate, state, key) {
        ui.label(w::text(reason, 12.5, t.away));
    }
    matches!(gate, MarketFeeGate::Missing { retry: true })
        && ui.link(w::text(t!("Retry"), 12.5, t.accent)).clicked()
}

fn usable_rules(rules: &fees::Rules, game: f64) -> bool {
    (0.0..=1.0).contains(&rules.percent)
        && (0.0..=1.0).contains(&rules.game_default)
        && (0.0..=1.0).contains(&game)
        && rules.minimum <= i32::MAX as u64
        && rules.base <= i32::MAX as u64
}

/// Strictly read-only fee preview wired directly to `client::market::checked_seller_fee_preview`,
/// preserving exact decimal rounding, 1-unit fee floor, and Steam's 32-bit wire limit.
fn checked_fee_preview(
    limit: u64,
    currency: i32,
    game_fee: f64,
    rules: &fees::Rules,
) -> Option<client::market::SellerFeePreview> {
    client::market::checked_seller_fee_preview(limit, Some(currency), Some(game_fee), Some(rules)).ok()
}

/// Deduplicated structured journal telemetry for inline inventory fee preview.
fn emit_inline_preview_telemetry(
    ctx: &egui::Context,
    app_id: AppId,
    hash_name: &str,
    currency: i32,
    preview: client::market::SellerFeePreview,
) {
    let key = egui::Id::unique(("n0708-inline-preview", app_id, hash_name, currency));
    let prev = ctx.data(|d| d.get_temp::<client::market::SellerFeePreview>(key));
    if prev == Some(preview) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(key, preview));
    tracing::info!(
        target: "aurora::market::n0708",
        app_id,
        currency,
        buyer_pays = preview.buyer_pays,
        you_receive = preview.you_receive,
        steam_fee = preview.steam_fee,
        game_fee = preview.game_fee,
        total_fee = preview.total_fee,
        surface = "inventory_detail",
        listing_submitted = false,
        "n0708 market inline fee preview"
    );
}

/// SteamOS D01 centered modal shell (`#0e141b` surface, `2px #23262e` border,
/// `2px` sharp corners, `MODAL_SCRIM_40` dim backdrop).
fn steam_d01_modal(id: egui::Id) -> egui::Modal {
    use crate::bigpicture::steam_skin::{SpMetrics, SpPalette};
    let cr = CornerRadius::same(SpMetrics::RADIUS_SM.round() as u8);
    let frame = egui::Frame::new()
        .fill(SpPalette::GREYNEUTRAL_2)
        .stroke(Stroke::new(2.0, SpPalette::GREYNEUTRAL_6))
        .corner_radius(cr)
        .inner_margin(Margin::same(24))
        .shadow(egui::Shadow {
            offset: [0, 6],
            blur: 24,
            spread: 0,
            color: egui::Color32::from_rgba_unmultiplied(0, 0, 0, 140),
        });
    egui::Modal::new(id)
        .backdrop_color(SpPalette::MODAL_SCRIM_40)
        .frame(frame)
}

/// SteamOS D01 modal action button: white-inversion focus (`#ffffff` fill,
/// `#0e141b` ink), `>= 44px` hit target, `2px` sharp radius, zero cyan focus ring.
fn steam_d01_modal_button(
    ui: &mut Ui,
    label: &str,
    primary: bool,
    focused: bool,
    enabled: bool,
) -> egui::Response {
    use crate::bigpicture::steam_skin::{SpMetrics, SpPalette};
    let font = w::font_semibold(14.5);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, SpPalette::HIGH_EMPHASIS);
    let min_w = (galley.size().x + 32.0).max(112.0);
    let desired = vec2(min_w, 44.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);
    let hovered = enabled && resp.hovered();
    let show_focus = enabled && focused;
    let (fill, fg, stroke) = if !enabled {
        (SpPalette::GREYNEUTRAL_5, SpPalette::GREYNEUTRAL_10, Stroke::new(1.0, SpPalette::GREYNEUTRAL_6))
    } else if show_focus {
        (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK, Stroke::NONE)
    } else if primary {
        let bg = if hovered { SpPalette::BLUE_9 } else { SpPalette::BLUE_8 };
        (bg, SpPalette::HIGH_EMPHASIS, Stroke::NONE)
    } else {
        let bg = if hovered { SpPalette::GREYNEUTRAL_7 } else { SpPalette::GREYNEUTRAL_6 };
        (bg, SpPalette::HIGH_EMPHASIS, Stroke::new(1.0, SpPalette::GREYNEUTRAL_8))
    };
    let cr = CornerRadius::same(SpMetrics::RADIUS_SM.round() as u8);
    ui.painter().rect_filled(rect, cr, fill);
    if stroke != Stroke::NONE {
        ui.painter().rect_stroke(rect, cr, stroke, egui::StrokeKind::Inside);
    }
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, w::font_semibold(14.5), fg);
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

fn format_preview_cell(
    preview: Option<client::market::SellerFeePreview>,
    amount: u64,
    currency: i32,
) -> String {
    if preview.is_some() {
        precise(amount, currency)
    } else {
        "—".to_owned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SaleReview {
    owner: SteamId,
    app: AppId,
    context: u64,
    asset: u64,
    currency: i32,
    amount: u64,
    pays: u64,
    receive: u64,
}

impl SaleReview {
    fn checked(self, available: u64) -> Option<Self> {
        if self.owner == 0
            || self.app == 0
            || self.context == 0
            || self.asset == 0
            || self.amount == 0
            || self.amount > available
            || self.receive == 0
            || self.receive > self.pays
            || self.pays.checked_mul(self.amount)? > i64::MAX as u64
            || model::currency(self.currency).0.is_empty()
        {
            return None;
        }
        Some(self)
    }
}

// Consent is consumed once, only after a separate review frame.
fn consent(
    review: &mut Option<(SaleReview, u64)>,
    current: Option<SaleReview>,
    frame: u64,
    clicked: bool,
    cancel: bool,
) -> Option<SaleReview> {
    if cancel
        || current.is_none()
        || review
            .as_ref()
            .is_some_and(|(old, _)| Some(*old) != current)
    {
        *review = None;
        return None;
    }
    if !clicked {
        return None;
    }
    match *review {
        Some((_, at)) if frame > at => review.take().map(|(sale, _)| sale),
        Some(_) => None,
        None => {
            *review = Some((current?, frame));
            None
        }
    }
}

// Bound the work even for extreme pasted amounts. Use the same forward fee
// calculation as Steam's preview and show the attainable price, not a fee gap.
#[cfg(test)]
fn amounts(limit: u64, game: f64, rules: &fees::Rules) -> Option<(u64, u64)> {
    if !usable_rules(rules, game) || limit == 0 || limit > (1u64 << 53) - 1 {
        return None;
    }
    let mut low = 0;
    let mut high = limit;
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        if fees::buyer_pays(mid, game, rules) <= limit {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    (low > 0).then(|| (fees::buyer_pays(low, game, rules), low))
}

/// Leave room above the fold for price, fee details and sell review controls.
fn detail_art_height(width: f32, viewport_height: f32) -> f32 {
    let width = width.max(0.0);
    if width <= 480.0 || viewport_height <= 800.0 {
        (width * 0.42).min(136.0).min((viewport_height - 294.0).max(0.0))
    } else {
        (width * 0.7).min(viewport_height * 0.30)
    }
}

/// Numeric order-book units only: a localized lowest-price string cannot be
/// inverted safely. Same attainable buyer amount and rounding as SellDialog.
#[cfg(test)]
fn inline_fees(reference: Option<u64>, item_fee: f64, rules: &fees::Rules) -> Option<(u64, u64, u64, u64)> {
    let (pays, receive) = amounts(reference?, item_fee, rules)?;
    let (steam, publisher) = fees::split(receive, item_fee, rules);
    Some((pays, steam, publisher, receive))
}

fn money(cents: u64, currency: i32) -> String {
    if model::currency(currency).0.is_empty() { return t!("Unknown").to_string(); }
    format_money(cents.min(i64::MAX as u64) as i64, currency)
}

// Missing proceeds decode as zero. A partial sum is not the expected payout.
fn active_payout(rows: &[model::MyListing], currency: i32) -> Option<u64> {
    let mut total = 0u64;
    for row in rows.iter().filter(|l| l.status == ListingStatus::Active) {
        if row.currency != currency || row.you_receive == 0 || row.amount == 0 {
            return None;
        }
        total = total.checked_add(row.you_receive.checked_mul(row.amount)?)?;
    }
    (total != 0 && total <= i64::MAX as u64).then_some(total)
}

// Focus may be lost and regained within one GUI frame (e.g. app switching).
pub(super) fn review_interrupted(ui: &Ui) -> bool {
    ui.input(|i| i.key_pressed(egui::Key::Escape)
        || !i.viewport().focused.unwrap_or(i.raw.focused)
        || i.viewport().minimized == Some(true)
        || i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))))
}

// An order can partially fill between two clicks without changing its ID.
#[derive(Clone, Debug, PartialEq, Eq)]
enum CancelReview {
    Listing(u64, AppId, String, String, i32, u64, u64, u64, ListingStatus),
    BuyOrder(u64, AppId, String, String, i32, u64, u64, u64),
}

fn cancel_review(data: &model::MyListings, target: super::PendingCancel) -> Option<CancelReview> {
    match target {
        super::PendingCancel::Listing(id) => {
            let mut rows = data.listings.iter().filter(|l| l.listing_id == id);
            let l = rows.next()?;
            rows.next().is_none().then(|| CancelReview::Listing(id, l.app_id, l.market_hash_name.clone(),
                l.name.clone(), l.currency, l.buyer_pays, l.you_receive, l.amount, l.status))
        }
        super::PendingCancel::BuyOrder(id) => {
            let mut rows = data.buy_orders.iter().filter(|o| o.order_id == id);
            let o = rows.next()?;
            rows.next().is_none().then(|| CancelReview::BuyOrder(id, o.app_id, o.market_hash_name.clone(),
                o.name.clone(), o.currency, o.price, o.quantity, o.remaining))
        }
    }
}

// The decoder uses zero for omitted fields. Do not present those as free
// orders or report a filled order when the remaining quantity is absent.
fn order_labels(o: &model::BuyOrder) -> (String, String) {
    let amount = if o.remaining > 0 && o.remaining <= o.quantity {
        t!("{left} of {n} left", left = o.remaining, n = o.quantity)
    } else {
        t!("Unknown").to_owned()
    };
    let price = if o.price == 0 || o.price > i64::MAX as u64 {
        t!("Unknown").to_owned()
    } else {
        money(o.price, o.currency)
    };
    (amount, price)
}

// The order book may contain only one of the two fields.
fn buy_summary(highest: Option<u64>, count: Option<u64>, currency: i32) -> Option<String> {
    match (highest, count) {
        (Some(price), Some(n @ 1..)) => Some(t!("Highest buy order: {price} ({n} requests)", price = money(price, currency), n = n)),
        (Some(price), _) => Some(t!("Highest buy order: {price}", price = money(price, currency))),
        (None, Some(0)) => Some(t!("No buy orders right now").to_owned()),
        (None, Some(n)) => Some(t!("Buy orders: {n}", n = n)),
        (None, None) => None,
    }
}

// Never strip a foreign currency symbol or guess a thousands separator.
fn parse_amount(s: &str) -> Option<u64> {
    let mut parts = s.trim().split(['.', ',']);
    let whole = parts.next()?;
    let frac = parts.next().unwrap_or("");
    if parts.next().is_some() || frac.len() > 2 || (whole.is_empty() && frac.is_empty())
        || !whole.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let units = if whole.is_empty() { 0 } else { whole.parse::<u64>().ok()? };
    let cents = if frac.is_empty() { 0 } else { frac.parse::<u64>().ok()? * if frac.len() == 1 { 10 } else { 1 } };
    units.checked_mul(100)?.checked_add(cents).filter(|&v| v > 0 && v < 1u64 << 53)
}

impl Inventory {
    /// Right-hand panel for the selected item.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn detail(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, item: &InventoryItem, count: u64, app: AppId, mine: bool) {
        egui::Frame::new().fill(t.surface).stroke(Stroke::new(1.0, t.border)).corner_radius(t.corner()).inner_margin(Margin::same(16)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let wdt = ui.available_width();
            let image_h = detail_art_height(wdt, ui.clip_rect().height());
            if image_h >= 16.0 {
                let (r, _) = ui.allocate_exact_size(vec2(wdt, image_h), Sense::hover());
                let bg = hex(item.background.as_deref()).map(|c| w::mix(t.raised, c, 0.3)).unwrap_or(t.raised);
                ui.painter().rect_filled(r, t.corner_small(), bg);
                let icon = item.icon_large.as_deref().filter(|v| !v.trim().is_empty()).unwrap_or(&item.icon);
                super::item_art(ui, t, item, icon, 512, r.shrink(5.0));
                ui.add_space(4.0);
            }
            ui.add(egui::Label::new(w::text_bold(&item.name, 18.0, hex(item.name_color.as_deref()).unwrap_or(t.text))).wrap());
            if !item.kind.is_empty() {
                ui.label(w::text(&item.kind, 13.0, t.text_dim));
            }
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                let (ok, no) = (t.online, t.text_faint);
                w::pill(ui, if item.tradable { t!("Tradable") } else { t!("Not tradable") }, if item.tradable { ok } else { no }, t.raised);
                w::pill(ui, if item.marketable { t!("Marketable") } else { t!("Not marketable") }, if item.marketable { ok } else { no }, t.raised);
                if count > 1 {
                    w::pill(ui, &t!("You have {n}", n = count), t.text, t.raised);
                }
            });
            if item.marketable && !item.market_hash_name.is_empty() {
                ui.add_space(4.0);
                self.market_section(ui, t, ctx, item, count, app, mine);
            } else if mine {
                ui.add_space(12.0);
                let why = if item.market_hold_days > 0 && !item.marketable {
                    t!("This item can be sold on the Market once its {n}-day hold ends.", n = item.market_hold_days).to_string()
                } else {
                    t!("This item can't be sold on the Community Market.").to_string()
                };
                ui.label(w::text(why, 12.5, t.text_faint));
            }

            // Holds and owner-only notes ("Tradable After ...").
            for note in &item.owner_notes {
                w::markup_label(ui, note.trim(), 12.5, t.away);
            }
            if !item.tradable && item.trade_hold_days > 0 && item.owner_notes.is_empty() {
                ui.label(w::text(t!("New items of this kind can't be traded for {n} days.", n = item.trade_hold_days), 12.5, t.text_faint));
            }
            // A trading card: its whole set, and which cards this inventory has.
            if let Some((game, foil)) = item.card_set {
                ui.add_space(10.0);
                let owner = self.resolved_owner(ctx.state.steam_id);
                let hint = if mine { t!("Every card of this game, and which ones you have") } else { t!("Every card of this game, and which ones they have") };
                if w::button(ui, t, Some(icons::MEDAL), t!("See set"), w::Kind::Secondary, w::Size::Sm).on_hover_text(hint).clicked() {
                    ctx.navigate("profile", Some(format!("{owner}/cards/{game}{}", if foil { "/foil" } else { "" })));
                }
            }

            if item.tradable {
                ui.add_space(12.0);
                w::caption(ui, t, t!("Trade"));
                let trade_busy = self.writes_locked() || self.sell.is_some() || ctx.state.inventory_access.is_none() || !ctx.state.online();
                if mine {
                    ui.add(egui::Label::new(w::text(t!("Offer it to a friend, or to anyone with their trade URL, alone or for some of their items."), 12.5, t.text_dim)).wrap());
                    ui.add_space(4.0);
                    ui.add_enabled_ui(!trade_busy, |ui| {
                        if w::button(ui, t, Some(icons::SWAP), t!("Trade…"), w::Kind::Secondary, w::Size::Sm).clicked() {
                            self.open_trade_give(ctx.state.steam_id, item, app);
                        }
                    });
                } else if ctx.state.steam_id != 0 {
                    let owner = self.resolved_owner(ctx.state.steam_id);
                    if owner != 0 && owner != ctx.state.steam_id {
                        ui.add(egui::Label::new(w::text(t!("Ask for it in a trade, for some of your items or as a gift."), 12.5, t.text_dim)).wrap());
                        ui.add_space(4.0);
                        ui.add_enabled_ui(!trade_busy, |ui| {
                            if w::button(ui, t, Some(icons::SWAP), t!("Ask for it in a trade…"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                let name = ctx.state.personas.get(&owner).map(|p| p.name.clone()).unwrap_or_else(|| owner.to_string());
                                self.open_trade_take(ctx.state.steam_id, item, app, owner, name);
                            }
                        });
                    }
                }
            }

            if !item.description.is_empty() {
                ui.add_space(12.0);
                w::caption(ui, t, t!("Description"));
                // Steam descriptions mix BBCode ([color=…]) and HTML.
                for (line, color) in &item.description {
                    if !line.trim().is_empty() {
                        w::markup_label(ui, line.trim(), 12.5, hex(color.as_deref()).unwrap_or(t.text_dim));
                    }
                }
            }
            if !item.tags.is_empty() {
                ui.add_space(12.0);
                w::caption(ui, t, t!("Tags"));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for (cat, tag, color) in &item.tags {
                        let on = self.tags.get(cat).is_some_and(|s| s.contains(tag));
                        let r = w::tinted_chip(ui, t, tag, hex(color.as_deref()), on).on_hover_text(t!("{category} — click to show only these", category = cat));
                        if r.clicked() {
                            self.tags.entry(cat.clone()).or_default().insert(tag.clone());
                        }
                    }
                });
            }
            ui.add_space(12.0);
            let owner = self.resolved_owner(ctx.state.steam_id);
            ui.horizontal_wrapped(|ui| {
                for (label, link) in &item.actions {
                    if !label.is_empty()
                        && super::validate_external_url(link).is_some()
                        && w::button(ui, t, Some(icons::EXTERNAL), label, w::Kind::Ghost, w::Size::Sm)
                            .on_hover_text(t!("Opens in your browser"))
                            .clicked()
                    {
                        self.request_external_handoff(owner, Some(item.asset_id), label.clone(), link);
                    }
                }
                if w::button(ui, t, Some(icons::COPY), t!("Copy item ID"), w::Kind::Ghost, w::Size::Sm).clicked() {
                    ui.ctx().copy_text(item.asset_id.to_string());
                    ctx.toast(t!("Item ID copied"));
                }
            });
        });
    }

    /// Decide whether selecting an item should trigger a `full: true` market
    /// price fetch: fetches on initial load, LRU eviction, or stale wallet
    /// currency, and upgrades a `full: false` overview entry once without
    /// duplicating in-flight requests or auto-retrying errors.
    pub(super) fn should_fetch_full_price(&mut self, key: &(AppId, String), view: PriceCacheView) -> bool {
        if self.full_in_flight.contains(key) {
            return false;
        }
        match view {
            PriceCacheView::MissingOrStaleCurrency => {
                self.full_asked.insert(key.clone());
                self.full_in_flight.insert(key.clone());
                true
            }
            PriceCacheView::MatchingCurrency => {
                if self.full_asked.insert(key.clone()) {
                    self.full_in_flight.insert(key.clone());
                    true
                } else {
                    false
                }
            }
            PriceCacheView::Error => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn market_section(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, item: &InventoryItem, count: u64, app: AppId, mine: bool) {
        w::caption(ui, t, t!("Community Market"));
        let key = (app, item.market_hash_name.clone());
        let scope = (ctx.state.steam_id, self.resolved_owner(ctx.state.steam_id), app, item.context_id, item.asset_id);
        let Some(currency) = wallet_currency(ctx) else {
            let online = ctx.state.online();
            ui.label(w::text(if online { MarketFeeGate::wallet_unavailable_reason() } else { t!("You're offline") }, 12.5, t.away));
            // Steam pushes verified wallet data; there is no wallet-fetch
            // command. Queue one *read* for this exact item when it arrives.
            if self.wallet_quote_retry == Some(scope) {
                ui.label(w::text(t!("Waiting for Steam…"), 12.5, t.text_dim));
            } else if online && ctx.state.phase == client::state::Phase::LoggedIn && ctx.state.account != "demo"
                && scope.0 != 0 && ui.link(t!("Retry")).clicked() {
                self.wallet_quote_retry = Some(scope);
                ui.ctx().request_repaint();
            }
            return;
        };
        let requested = self.wallet_quote_retry.take() == Some(scope);
        let cached = ctx.state.market_prices.get(&key);
        let view = match cached {
            None => PriceCacheView::MissingOrStaleCurrency,
            Some(Err(_)) => PriceCacheView::Error,
            Some(Ok(p)) if p.currency != currency => PriceCacheView::MissingOrStaleCurrency,
            Some(Ok(_)) => PriceCacheView::MatchingCurrency,
        };
        if !market_restricted(ctx.state, &key, None) {
            let fetch = if requested {
                self.full_asked.insert(key.clone());
                self.full_in_flight.insert(key.clone())
            } else {
                self.should_fetch_full_price(&key, view)
            };
            if fetch {
                ctx.send(Command::MarketPrice { app_id: app, hash_name: item.market_hash_name.clone(), currency, country: ctx.state.country.clone(), full: true, retry_web: requested });
            }
        }
        let gate = sale_fee_gate(ctx.state, ctx.state.steam_id, &key, item.market_fee, self.full_in_flight.contains(&key), None);
        if (mine || matches!(view, PriceCacheView::Error) || gate == MarketFeeGate::Restricted)
            && let Some(cmd) = take_fee_retry(fee_notice(ui, t, gate, ctx.state, &key), ctx.state, ctx.state.steam_id, &key,
                item.market_fee, None, &mut self.full_in_flight) {
            ctx.send(cmd);
        }
        let price = match cached {
            None => {
                ui.label(w::text(if self.full_in_flight.contains(&key) { t!("Loading…") } else { t!("Unavailable") }, 12.5, t.text_dim));
                return;
            }
            Some(Ok(p)) if p.currency != currency => {
                ui.label(w::text(if self.full_in_flight.contains(&key) { t!("Loading…") } else { t!("Unavailable") }, 12.5, t.text_dim));
                return;
            }
            Some(Err(e)) => {
                ui.label(w::text(i18n::tr_dyn(e), 12.5, t.text_faint));
                if market_link(ui, t) {
                    let owner = self.resolved_owner(ctx.state.steam_id);
                    self.request_external_handoff(owner, Some(item.asset_id), item.name.clone(), &client::market::listing_url(app, &item.market_hash_name));
                }
                return;
            }
            Some(Ok(p)) if self.full_in_flight.contains(&key) && p.lowest.is_none() && p.lowest_sell.is_none() && p.median.is_none() && p.volume.is_none() => {
                ui.label(w::text(if self.full_in_flight.contains(&key) { t!("Loading…") } else { t!("Unavailable") }, 12.5, t.text_dim));
                return;
            }
            Some(Ok(p)) => p.clone(),
        };
        let lowest = price.lowest_sell.filter(|&v| v > 0).map(|c| money(c, currency))
            .or_else(|| price.lowest.clone().filter(|v| !v.trim().is_empty()));
        ui.horizontal(|ui| {
            ui.label(w::text(t!("Starting at"), 13.0, t.text_dim));
            ui.label(w::text_bold(lowest.unwrap_or_else(|| t!("Unavailable").into()), 20.0, t.text));
        });
        let rules = ctx.state.market_fee_rules(app, &item.market_hash_name)
            .filter(|r| usable_rules(r, item.market_fee.unwrap_or(r.game_default)));
        if mine && gate == MarketFeeGate::ReviewOnly && let Some(rules) = rules {
            let game_fee = item.market_fee.unwrap_or(rules.game_default);
            // Use a live ask when present. A bid-only reference is explicitly
            // labelled rather than misrepresented as the lowest listing.
            let ask = price.lowest_sell.filter(|v| *v > 0);
            let bid = price.highest_buy.filter(|v| *v > 0);
            if ask.is_none() && let Some(b) = bid {
                ui.label(w::text(t!("Highest buy order: {price}", price = money(b, currency)), 12.5, t.text_dim));
            }
            if let Some(preview) = ask.or(bid).and_then(|limit| checked_fee_preview(limit, currency, game_fee, &rules)) {
                emit_inline_preview_telemetry(ui.ctx(), app, &item.market_hash_name, currency, preview);
                ui.horizontal_wrapped(|ui| {
                    for (label, value) in [
                        (t!("Buyer pays"), preview.buyer_pays),
                        (t!("Steam fee"), preview.steam_fee),
                        (t!("Game fee"), preview.game_fee),
                        (t!("You receive"), preview.you_receive),
                    ] {
                        ui.label(w::text(format!("{label}: {}", precise(value, currency)), 12.5, t.text));
                    }
                });
            } else {
                ui.label(w::text(format!("{}: {}", t!("You receive"), t!("Unavailable")), 12.5, t.text_faint));
            }
            ui.add_space(3.0);
            let min_pay = client::market::buyer_pays_exact(1, game_fee, &rules);
            // Steam extensions' two shortcuts: undercut the cheapest listing by
            // one unit, or sell straight to the highest buy order.
            let quick = min_pay.and_then(|min| price.lowest_sell.filter(|&v| v > min).map(|v| v - 1));
            let sell_busy = self.writes_locked() || self.trade.is_some() || self.sell.is_some()
                || ctx.state.inventory_access.is_none() || !ctx.state.online();
            ui.add_enabled_ui(!sell_busy, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    let quote_label = |q: Option<u64>| q.map(|v| money(v, currency)).unwrap_or_else(|| t!("Unavailable").into());
                    let undercut = ui.add_enabled_ui(quick.is_some(), |ui| {
                        w::button(ui, t, Some(icons::LIGHTNING), &t!("Quick sell · {price}", price = quote_label(quick)), w::Kind::Primary, w::Size::Sm)
                            .on_hover_text(t!("List it just below the cheapest listing, so it sells first.")).clicked()
                    }).inner;
                    if undercut && let Some(q) = quick {
                        self.open_sell(ctx.state, item, count, app, rules, game_fee, Some(Prefill::BelowAsk(q)), currency);
                    }
                    let bid = min_pay.and_then(|min| price.highest_buy.filter(|b| *b >= min));
                    let sell_now = ui.add_enabled_ui(bid.is_some(), |ui| {
                        w::button(ui, t, Some(icons::COINS), &t!("Sell now · {price}", price = quote_label(bid)), w::Kind::Secondary, w::Size::Sm)
                            .on_hover_text(t!("List it at the highest buy order, so it sells right away.")).clicked()
                    }).inner;
                    if sell_now && let Some(b) = bid {
                        self.open_sell(ctx.state, item, count, app, rules, game_fee, Some(Prefill::HighestBid(b)), currency);
                    }
                    if w::button(ui, t, Some(icons::TAG), t!("Sell…"), w::Kind::Secondary, w::Size::Sm).clicked() {
                        self.open_sell(ctx.state, item, count, app, rules, game_fee, None, currency);
                    }
                });
            });
        }
        let mut facts = Vec::new();
        if let Some(m) = &price.median {
            facts.push(t!("Median price: {price}", price = m));
        }
        if let Some(v) = price.volume {
            facts.push(t!("{n} sold in 24 hours", n = v).to_string());
        }
        if let Some(n) = price.sell_count {
            facts.push(t!("{n} for sale", n = n).to_string());
        }
        if !facts.is_empty() {
            ui.label(w::text(facts.join(" · "), 12.5, t.text_dim));
        }
        if let Some(summary) = buy_summary(price.highest_buy, price.buy_count, currency) {
            ui.label(w::text(summary, 12.5, t.text_dim));
        }
        if !price.history.is_empty() {
            ui.add_space(8.0);
            chart(ui, t, &price, currency);
        }
        if !price.sell_ladder.is_empty() || !price.buy_ladder.is_empty() {
            ui.add_space(6.0);
            ladders(ui, t, &price, currency);
        }

        ui.add_space(4.0);
        if market_link(ui, t) {
            let owner = self.resolved_owner(ctx.state.steam_id);
            self.request_external_handoff(owner, Some(item.asset_id), item.name.clone(), &client::market::listing_url(app, &item.market_hash_name));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn open_sell(&mut self, state: &client::State, item: &InventoryItem, count: u64, app: AppId, rules: fees::Rules, game_fee: f64, prefill: Option<Prefill>, currency: i32) {
        let owner = state.steam_id;
        let key = (app, item.market_hash_name.clone());
        if sale_fee_gate(state, owner, &key, item.market_fee, self.full_in_flight.contains(&key), None) != MarketFeeGate::ReviewOnly
            || state.market_fee_rules(app, &key.1) != Some(rules) || state.market_currency() != Some(currency)
            || state.inventory_access.is_none() || owner == 0
            || item.asset_id == 0
            || app == 0
            || item.context_id == 0
            || !item.marketable
            || item.amount == 0
            || item.market_hash_name.trim().is_empty()
            || model::currency(currency).0.is_empty()
            || !usable_rules(&rules, game_fee)
            || self.writes_locked()
            || self.trade.is_some()
            || self.sell.is_some()
        {
            return;
        }
        self.external_handoff = None;
        self.confirm_cancel = None;
        let mut dialog = SellDialog::new(
            owner,
            app,
            item.context_id,
            item.asset_id,
            item.name.clone(),
            item.icon.clone(),
            item.name_color.clone(),
            // Grouped tiles stand for several assets; sell from this stack only.
            item.amount.max(1).min(count.max(1)),
            prefill.map_or(0, Prefill::value),
            currency,
            game_fee,
            item.market_hash_name.clone(),
            rules,
        );
        dialog.quote_country = Some(state.country.clone());
        dialog.prefill = prefill;
        tracing::info!(
            target: "aurora::market::n0708",
            app_id = app,
            currency,
            prefill_buyer_pays = prefill.map_or(0, Prefill::value),
            listing_submitted = false,
            "n0708 market fee preview dialog opened"
        );
        self.sell = Some(dialog);
    }

    pub(super) fn item_listed(&mut self, ctx: &mut Ctx, app_id: AppId, context_id: u64, result: &Result<bool, String>) {
        match result {
            Ok(true) => ctx.toast(t!("Steam requires confirmation. Check your Steam app or email.")),
            Ok(false) => ctx.toast(t!("Listing submitted. Check its status in My listings.")),
            Err(_) => self.unknown_result(),
        }
        // Never decrement the cache in response to a receipt. Refresh only
        // the confirmed account and inventory slot, once per in-flight action.
        let steam_id = ctx.state.steam_id;
        self.requested.insert((steam_id, app_id, context_id));
        ctx.send(Command::LoadInventory { steam_id, app_id, context_id, language: i18n::language().steam_name().to_string() });
        ctx.send(Command::LoadMyListings);
    }

    pub(super) fn sell_dialog(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let already_in_flight = self.writes_locked();
        let Some(d) = self.sell.as_mut() else { return };
        let me = ctx.state.steam_id;
        if me == 0 || me != d.owner || d.quote_country.is_none() {
            self.sell = None;
            return;
        }
        let key = (d.app, d.hash.clone());
        let live_item_fee = ctx.state.inventories.get(&(d.owner, d.app, d.context))
            .and_then(|inv| inv.items.iter().find(|i| i.asset_id == d.asset && i.context_id == d.context && i.market_hash_name == d.hash))
            .and_then(|item| item.market_fee);
        let steam_skin = crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ui.ctx());
        let gate = sale_fee_gate(ctx.state, d.owner, &key, live_item_fee, self.full_in_flight.contains(&key), d.quote_country.as_deref());
        if gate != MarketFeeGate::ReviewOnly {
            // A previously armed review is not reusable when the next quote arrives.
            d.enter_blocked_gate(gate);
            let mut retry = false;
            let mut close = false;
            let can_retry = matches!(gate, MarketFeeGate::Missing { retry: true });
            let modal_id = egui::Id::unique(("sell-blocked-fees", d.edit_id));
            let blocked_modal = if steam_skin { steam_d01_modal(modal_id) } else { ui::widgets::modal(ui.ctx(), modal_id) };
            let blocked = blocked_modal.show(ui.ctx(), |ui| {
                use crate::bigpicture::steam_skin::SpPalette;
                ui.set_width(420.0);
                let title_col = if steam_skin { SpPalette::HIGH_EMPHASIS } else { t.text };
                let dim_col = if steam_skin { SpPalette::FIELD_LABEL } else { t.text_dim };
                ui.label(w::text_bold(t!("Put up for sale"), 18.0, title_col));
                ui.add_space(6.0);
                if d.sending {
                    ui.label(w::text(t!("Listing your item…"), 13.0, dim_col));
                } else if steam_skin {
                    if let Some(reason) = fee_reason(gate, ctx.state, &key) {
                        ui.label(w::text(reason, 13.0, t.away));
                    }
                    ui.add_space(12.0);
                    d.steam_focus = d.steam_focus.clamp(false, can_retry);
                    let nav = ui.input(|i| {
                        let back = i.key_pressed(egui::Key::ArrowLeft)
                            || (i.key_pressed(egui::Key::Tab) && i.modifiers.shift);
                        let fwd = i.key_pressed(egui::Key::ArrowRight)
                            || (i.key_pressed(egui::Key::Tab) && !i.modifiers.shift);
                        let act = i.key_pressed(egui::Key::Enter);
                        (back, fwd, act)
                    });
                    if nav.0 { d.steam_focus = d.steam_focus.cycle(false, false, can_retry); }
                    if nav.1 { d.steam_focus = d.steam_focus.cycle(true, false, can_retry); }
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        let cancel_resp = steam_d01_modal_button(
                            ui, t!("Cancel"), false, d.steam_focus == SellModalAction::Cancel, true,
                        );
                        if cancel_resp.clicked() {
                            d.steam_focus = SellModalAction::Cancel;
                            close = true;
                        }
                        if can_retry {
                            let retry_resp = steam_d01_modal_button(
                                ui, t!("Retry"), true, d.steam_focus == SellModalAction::Primary, true,
                            );
                            if retry_resp.clicked() {
                                d.steam_focus = SellModalAction::Primary;
                                retry = true;
                            }
                        }
                    });
                    if nav.2 {
                        match d.steam_focus {
                            SellModalAction::Primary if can_retry => retry = true,
                            _ => close = true,
                        }
                    }
                } else {
                    retry = fee_notice(ui, t, gate, ctx.state, &key);
                    close = w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Md).clicked();
                }
            });
            if !d.sending && (close || blocked.should_close() || review_interrupted(ui)) {
                let reason = if close { "user_cancel" } else if blocked.should_close() { "modal_dismiss" } else { "review_interrupted" };
                d.log_cancelled(reason);
                self.cancel_sell_draft();
            } else if let Some(cmd) = take_fee_retry(retry, ctx.state, d.owner, &key, live_item_fee,
                d.quote_country.as_deref(), &mut self.full_in_flight) {
                ctx.send(cmd);
            }
            return;
        }
        d.clear_blocked_gate();
        let currency = d.currency;
        let rules = d.rules;
        let valid_quote = d.quote_valid(
            wallet_currency(ctx),
            ctx.state.online(),
            ctx.state.inventory_access.is_some(),
            ctx.state.market_prices.get(&key),
            ctx.state.market_fee_rules(d.app, &d.hash),
        );
        if !valid_quote {
            d.log_cancelled("quote_invalidated");
            self.sell = None;
            ctx.toast(t!("Sale details changed. Review the item and price again."));
            return;
        }
        let snaps: Option<Result<Vec<super::ItemSnapshot>, ()>> = ctx.state.inventories.get(&(d.owner, d.app, d.context)).map(|inv| {
            if inv.error.is_some() || !inv.items.iter().any(|item| {
                item.asset_id == d.asset && item.context_id == d.context && item.name == d.name
                    && item.market_hash_name == d.hash && item.market_fee.unwrap_or(rules.game_default) == d.game_fee
                    && item.marketable && item.amount >= d.amount
                    && (d.review.is_none() || item.amount == d.max_amount)
            }) {
                Err(())
            } else {
                Ok(inv.items.iter().map(super::ItemSnapshot::from_item).collect())
            }
        });
        let inv_ref = snaps.as_ref().map(|r| r.as_deref().map_err(|_| ()));
        let state = d.reconcile(me, currency, inv_ref);
        if state == SellState::Stale {
            d.log_cancelled("inventory_stale");
            ctx.toast(t!("Sale details changed. Review the item and price again."));
            self.sell = None;
            return;
        }
        let sending = d.sending;
        let mut close = false;
        let reviewing = d.review.is_some();
        let mut edit_sale = false;
        let mut clicked = false;
        let mut current = None;
        let modal_id = egui::Id::unique(("sell-item", d.edit_id, reviewing));
        let shell = if steam_skin { steam_d01_modal(modal_id) } else { ui::widgets::modal(ui.ctx(), modal_id) };
        let modal = shell.show(ui.ctx(), |ui| {
            use crate::bigpicture::steam_skin::{SpMetrics, SpPalette};
            ui.set_width(420.0);
            let title_col = if steam_skin { SpPalette::HIGH_EMPHASIS } else { t.text };
            let dim_col = if steam_skin { SpPalette::FIELD_LABEL } else { t.text_dim };
            let faint_col = if steam_skin { SpPalette::GREYNEUTRAL_11 } else { t.text_faint };
            let well_bg = if steam_skin { SpPalette::GREYNEUTRAL_5 } else { t.raised };
            let well_cr = if steam_skin { CornerRadius::same(SpMetrics::RADIUS_SM.round() as u8) } else { t.corner_small() };
            let well_stroke = if steam_skin { Stroke::new(1.0, SpPalette::GREYNEUTRAL_8) } else { Stroke::NONE };

            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
                ui.painter().rect_filled(r, well_cr, well_bg);
                w::paint_contain(ui, r.shrink(4.0), &art::econ(&d.icon, 192), Align2::CENTER_CENTER);
                ui.vertical(|ui| {
                    ui.label(w::text_bold(t!("Put up for sale"), 18.0, title_col));
                    ui.label(w::text_semibold(&d.name, 14.0, hex(d.name_color.as_deref()).unwrap_or(title_col)));
                });
            });
            ui.add_space(12.0);
            ui.label(w::text(format!("{} / {} / #{}", d.app, d.context, d.asset), 13.0, dim_col));
            let mut price_editing = false;
            ui.add_enabled_ui(!sending && !reviewing, |ui| {
                ui.horizontal(|ui| {
                    ui.label(w::text(t!("Maximum buyer price"), 13.5, dim_col));
                    price_editing = d.price_input(ui, steam_skin).has_focus();
                    ui.label(w::text(model::currency(currency).0, 12.5, faint_col));
                });
                if d.max_amount > 1 {
                    ui.horizontal(|ui| {
                        ui.label(w::text(t!("Quantity"), 13.5, dim_col));
                        ui.add(egui::DragValue::new(&mut d.amount).range(1..=d.max_amount));
                        ui.label(w::text(t!("of {n}", n = d.max_amount), 12.5, faint_col));
                    });
                }
            });
            let parsed_pays = parse_amount(&d.pays);
            let preview = parsed_pays.and_then(|limit| checked_fee_preview(limit, currency, d.game_fee, &rules));
            d.record_preview_telemetry(preview, reviewing);
            let (pays, steam_fee, game_fee, receive) = preview
                .map(|p| (p.buyer_pays, p.steam_fee, p.game_fee, p.you_receive))
                .unwrap_or_default();
            if ctx.state.inventory_access.is_some() && state == SellState::Ready && !sending && !already_in_flight {
                current = SaleReview { owner: me, app: d.app, context: d.context, asset: d.asset, currency, amount: d.amount, pays, receive }
                    .checked(d.max_amount);
            }
            ui.add_space(8.0);
            egui::Frame::new().fill(well_bg).stroke(well_stroke).corner_radius(well_cr).inner_margin(Margin::same(12)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let row = |ui: &mut Ui, k: &str, v: String, strong: bool| {
                    ui.horizontal(|ui| {
                        ui.label(w::text(k, 13.0, dim_col));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(if strong { w::text_bold(v, 15.0, title_col) } else { w::text(v, 13.0, title_col) });
                        });
                    });
                };
                row(ui, t!("Quantity"), d.amount.to_string(), false);
                row(ui, t!("Buyer pays"), format_preview_cell(preview, pays, currency), true);
                row(ui, t!("Steam fee"), format_preview_cell(preview, steam_fee, currency), false);
                row(ui, t!("Game fee"), format_preview_cell(preview, game_fee, currency), false);
                row(ui, t!("You receive"), format_preview_cell(preview, receive, currency), true);
                if let Some(sale) = current {
                    row(ui, t!("Total received"), precise(sale.receive * sale.amount, currency), true);
                }
            });
            if state == SellState::WaitingInventory {
                ui.label(w::text(t!("Waiting for inventory to load…"), 12.5, faint_col));
            } else if !sending && !d.pays.trim().is_empty() && (parsed_pays.is_none() || parsed_pays.is_some_and(|v| v > i32::MAX as u64) || (receive > 0 && current.is_none())) {
                ui.label(w::text(t!("Enter a valid price."), 12.5, t.danger));
            } else if parsed_pays.is_some() && receive == 0 {
                ui.label(w::text(t!("That's below the lowest price Steam allows."), 12.5, t.danger));
            }
            ui.add_space(6.0);
            ui.add(egui::Label::new(w::text(t!("Steam may not ask for another confirmation. Check the details before submitting."), 13.0, t.away)).wrap());
            ui.add_space(8.0);
            let label = if sending { t!("Listing your item…") } else if reviewing { t!("Confirm sale") } else { t!("Review sale") };
            if steam_skin {
                let has_edit = reviewing && !sending;
                let has_primary = !sending && current.is_some();
                d.steam_focus = d.steam_focus.clamp(has_edit, has_primary);
                let nav = if !sending && !price_editing {
                    ui.input(|i| {
                        let back = i.key_pressed(egui::Key::ArrowLeft)
                            || (i.key_pressed(egui::Key::Tab) && i.modifiers.shift);
                        let fwd = i.key_pressed(egui::Key::ArrowRight)
                            || (i.key_pressed(egui::Key::Tab) && !i.modifiers.shift);
                        let act = i.key_pressed(egui::Key::Enter);
                        (back, fwd, act)
                    })
                } else {
                    (false, false, false)
                };
                if nav.0 { d.steam_focus = d.steam_focus.cycle(false, has_edit, has_primary); }
                if nav.1 { d.steam_focus = d.steam_focus.cycle(true, has_edit, has_primary); }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(10.0, 8.0);
                    let cancel_resp = steam_d01_modal_button(
                        ui, t!("Cancel"), false, d.steam_focus == SellModalAction::Cancel, !sending,
                    );
                    if !sending && cancel_resp.clicked() {
                        d.steam_focus = SellModalAction::Cancel;
                        close = true;
                    }
                    if has_edit {
                        let edit_resp = steam_d01_modal_button(
                            ui, t!("Edit sale"), false, d.steam_focus == SellModalAction::Edit, true,
                        );
                        if edit_resp.clicked() {
                            d.steam_focus = SellModalAction::Edit;
                            edit_sale = true;
                        }
                    }
                    let primary_resp = steam_d01_modal_button(
                        ui, label, true, d.steam_focus == SellModalAction::Primary, has_primary,
                    );
                    if has_primary && primary_resp.clicked() {
                        d.steam_focus = SellModalAction::Primary;
                        clicked = true;
                    }
                });
                if nav.2 && !sending {
                    match d.steam_focus {
                        SellModalAction::Cancel => close = true,
                        SellModalAction::Edit if has_edit => edit_sale = true,
                        SellModalAction::Primary if has_primary => clicked = true,
                        _ => {}
                    }
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    close = !sending && w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Md).clicked();
                    if reviewing && !sending {
                        edit_sale = w::button(ui, t, None, t!("Edit sale"), w::Kind::Secondary, w::Size::Md).clicked();
                    }
                    ui.add_enabled_ui(current.is_some(), |ui| {
                        clicked = w::button(ui, t, Some(icons::TAG), label, w::Kind::Primary, w::Size::Md).clicked();
                    });
                });
            }
        });
        let cancel = close || modal.should_close() || review_interrupted(ui);
        // Re-read the current quote/owner/region and in-flight state at the
        // actual consent boundary, for BOTH Review sale and final Confirm sale.
        let final_gate = sale_fee_gate(ctx.state, d.owner, &key, live_item_fee,
            self.full_in_flight.contains(&key), d.quote_country.as_deref());
        if !sending && cancel {
            let reason = if close { "user_cancel" } else if modal.should_close() { "modal_dismiss" } else { "review_interrupted" };
            d.log_cancelled(reason);
            self.cancel_sell_draft();
        } else if edit_sale && !sending {
            d.cancel_review();
        } else if let Some(ticket) = ctx.state.inventory_access.clone()
            && let Some(sale) = d.submit_guarded(final_gate, current, ui.ctx().cumulative_frame_nr(), clicked, false, already_in_flight)
        {
            let key = (d.app, d.context, d.asset);
            let cmd = Command::SellItem { ticket, currency: sale.currency, app_id: sale.app, context_id: sale.context,
                asset_id: sale.asset, amount: sale.amount, receive: sale.receive };
            self.pending_sell = Some((key.0, key.1, key.2, Instant::now()));
            ctx.send(cmd);
            ctx.toast(t!("Listing your item…"));
        }
    }

    pub(super) fn reconcile_listings(&mut self, listing_ids: &[u64], order_ids: &[u64]) {
        match self.confirm_cancel {
            Some(super::PendingCancel::Listing(id)) if !listing_ids.contains(&id) => self.confirm_cancel = None,
            Some(super::PendingCancel::BuyOrder(id)) if !order_ids.contains(&id) => self.confirm_cancel = None,
            _ => {}
        }
    }

    /// Your listings (active, waiting for confirmation, on hold) and buy orders.
    pub(super) fn listings_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let data = match &ctx.state.my_listings {
            None => {
                self.confirm_cancel = None;
                for _ in 0..5 {
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 58.0), Sense::hover());
                    w::skeleton(ui, t, r.shrink2(vec2(0.0, 4.0)), t.corner_small());
                }
                return;
            }
            Some(Err(e)) => {
                self.confirm_cancel = None;
                w::empty(ui, t, icons::WARNING, t!("Couldn't load your listings"), &i18n::tr_dyn(e));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if w::button(ui, t, Some(icons::REFRESH), t!("Try again"), w::Kind::Secondary, w::Size::Sm).clicked()
                        && self.request_listings_refresh(Instant::now())
                    {
                        ctx.send(Command::LoadMyListings);
                    }
                });
                return;
            }
            Some(Ok(d)) => d.clone(),
        };
        let listing_ids: Vec<u64> = data.listings.iter().map(|l| l.listing_id).collect();
        let order_ids: Vec<u64> = data.buy_orders.iter().map(|o| o.order_id).collect();
        self.reconcile_listings(&listing_ids, &order_ids);
        let interrupted = review_interrupted(ui);
        let review_id = ui.make_persistent_id(("cancel-review", ctx.state.steam_id));
        if let Some(target) = self.confirm_cancel {
            let current = cancel_review(&data, target);
            if current.is_none() || current != ui.data(|d| d.get_temp::<CancelReview>(review_id)) {
                self.confirm_cancel = None;
                ctx.toast(t!("Market details changed. Review the entry again."));
            }
        }
        let owner = self.resolved_owner(ctx.state.steam_id);
        ui.horizontal(|ui| {
            if let Some(currency) = wallet_currency(ctx)
                && let Some(total) = active_payout(&data.listings, currency) {
                ui.label(w::text(t!("You'll receive {total} if everything sells", total = money(total, currency)), 13.0, t.text_dim));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if w::button(ui, t, Some(icons::REFRESH), t!("Refresh"), w::Kind::Ghost, w::Size::Sm).clicked()
                    && self.request_listings_refresh(Instant::now())
                {
                    self.confirm_cancel = None;
                    ctx.send(Command::LoadMyListings);
                    ctx.send(Command::LoadMarketHistory);
                }
                if w::button(ui, t, Some(icons::EXTERNAL), t!("Market history"), w::Kind::Ghost, w::Size::Sm).on_hover_text(t!("Opens in your browser")).clicked() {
                    self.request_external_handoff(owner, None, t!("Market history"), "https://steamcommunity.com/market/#myhistory");
                }
            });
        });
        ui.add_space(8.0);
        if data.listings.is_empty() && data.buy_orders.is_empty() {
            w::empty(ui, t, icons::STOREFRONT, t!("Nothing on the market"), t!("Items you put up for sale show up here."));
            return;
        }
        egui::ScrollArea::vertical().id_salt("my-listings").auto_shrink([false, false]).show(ui, |ui| {
            let groups = [
                (ListingStatus::NeedsConfirmation, t!("Waiting for confirmation"), t!("Steam requires confirmation. Check your Steam app or email.")),
                (ListingStatus::Active, t!("On sale"), ""),
                (ListingStatus::OnHold, t!("On hold"), t!("Steam is holding these for a few days before they go on sale.")),
            ];
            for (status, title, hint) in groups {
                let rows: Vec<_> = data.listings.iter().filter(|l| l.status == status).collect();
                if rows.is_empty() {
                    continue;
                }
                ui.label(w::text_bold(format!("{title} ({})", rows.len()), 15.0, t.text));
                if !hint.is_empty() {
                    ui.label(w::text(hint, 12.5, t.text_faint));
                }
                ui.add_space(4.0);
                for l in rows {
                    let sub = if l.created > 0 { format!("{} · {}", l.game, ui::ago(l.created)) } else { l.game.clone() };
                    let id = l.listing_id;
                    let busy = id == 0 || self.writes_locked() || ctx.state.inventory_access.is_none() || !ctx.state.online();
                    let armed = self.confirm_cancel == Some(super::PendingCancel::Listing(id));
                    let mut arm = false;
                    let mut disarm = false;
                    let mut confirm = false;
                    row(ui, t, &l.icon, &l.name, l.name_color.as_deref(), &sub, |ui| {
                        if armed && !busy {
                            if w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                                disarm = true;
                            }
                            if w::button(ui, t, Some(icons::X), t!("Confirm"), w::Kind::Primary, w::Size::Sm).clicked() {
                                confirm = true;
                            }
                        } else {
                            ui.add_enabled_ui(!busy, |ui| {
                                if w::button(ui, t, Some(icons::X), t!("Remove"), w::Kind::Ghost, w::Size::Sm).clicked() {
                                    arm = true;
                                }
                            });
                        }
                        ui.vertical(|ui| {
                            ui.with_layout(Layout::top_down(Align::Max), |ui| {
                                if l.you_receive == 0 {
                                    ui.label(w::text(t!("Unknown"), 14.0, t.text_dim));
                                } else {
                                    let unit = money(l.buyer_pays, l.currency);
                                    let label = if l.amount > 1 { format!("{} × {unit}", l.amount) } else { unit };
                                    ui.label(w::text_bold(label, 14.0, t.text));
                                    ui.label(w::text(t!("you get {price}", price = money(l.you_receive, l.currency)), 12.0, t.text_dim));
                                }
                            });
                        });
                    });
                    if (busy && armed) || interrupted {
                        self.disarm_cancel();
                    } else if arm {
                        let target = super::PendingCancel::Listing(id);
                        if let Some(snapshot) = cancel_review(&data, target)
                            && self.arm_cancel(target, ui.ctx().cumulative_frame_nr())
                        {
                            ui.data_mut(|d| d.insert_temp(review_id, snapshot));
                        }
                    } else if disarm {
                        self.disarm_cancel();
                    } else if confirm
                        && let Some(ticket) = ctx.state.inventory_access.clone()
                        && self.confirm_armed_cancel(super::PendingCancel::Listing(id), ui.ctx().cumulative_frame_nr(), Instant::now())
                    {
                        ctx.send(Command::CancelListing { ticket, listing_id: id });
                    }
                }
                ui.add_space(14.0);
            }
            if !data.buy_orders.is_empty() {
                ui.label(w::text_bold(format!("{} ({})", t!("Buy orders"), data.buy_orders.len()), 15.0, t.text));
                ui.add_space(4.0);
                for o in &data.buy_orders {
                    let (sub, price) = order_labels(o);
                    let id = o.order_id;
                    let busy = id == 0 || self.writes_locked() || ctx.state.inventory_access.is_none() || !ctx.state.online();
                    let armed = self.confirm_cancel == Some(super::PendingCancel::BuyOrder(id));
                    let mut arm = false;
                    let mut disarm = false;
                    let mut confirm = false;
                    row(ui, t, &o.icon, &o.name, None, &sub, |ui| {
                        if armed && !busy {
                            if w::button(ui, t, None, t!("Keep"), w::Kind::Ghost, w::Size::Sm).clicked() {
                                disarm = true;
                            }
                            if w::button(ui, t, Some(icons::X), t!("Confirm"), w::Kind::Primary, w::Size::Sm).clicked() {
                                confirm = true;
                            }
                        } else {
                            ui.add_enabled_ui(!busy, |ui| {
                                if w::button(ui, t, Some(icons::X), t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                                    arm = true;
                                }
                            });
                        }
                        ui.label(w::text_bold(price, 14.0, t.text));
                    });
                    if (busy && armed) || interrupted {
                        self.disarm_cancel();
                    } else if arm {
                        let target = super::PendingCancel::BuyOrder(id);
                        if let Some(snapshot) = cancel_review(&data, target)
                            && self.arm_cancel(target, ui.ctx().cumulative_frame_nr())
                        {
                            ui.data_mut(|d| d.insert_temp(review_id, snapshot));
                        }
                    } else if disarm {
                        self.disarm_cancel();
                    } else if confirm
                        && let Some(ticket) = ctx.state.inventory_access.clone()
                        && self.confirm_armed_cancel(super::PendingCancel::BuyOrder(id), ui.ctx().cumulative_frame_nr(), Instant::now())
                    {
                        ctx.send(Command::CancelBuyOrder { ticket, order_id: id });
                    }
                }
            }
            if let Some(Ok(history)) = &ctx.state.market_history
                && !history.entries.is_empty()
            {
                ui.add_space(14.0);
                ui.label(w::text_bold(format!("{} ({})", t!("Market history"), history.entries.len()), 15.0, t.text));
                ui.add_space(4.0);
                for entry in &history.entries {
                    let kind_label = match entry.kind {
                        model::MarketHistoryKind::Sold => t!("Sold"),
                        model::MarketHistoryKind::Purchased => t!("Purchased"),
                        model::MarketHistoryKind::Listed => t!("Listed"),
                        model::MarketHistoryKind::Cancelled => t!("Cancelled"),
                        model::MarketHistoryKind::Other(_) => t!("Unknown"),
                    };
                    let sub = if entry.time > 0 {
                        format!("{kind_label} · {}", ui::ago(entry.time))
                    } else {
                        kind_label.to_string()
                    };
                    let price = if entry.price == 0 {
                        t!("Unknown").to_string()
                    } else if entry.amount > 1 {
                        format!("{} × {}", entry.amount, money(entry.price, entry.currency))
                    } else {
                        money(entry.price, entry.currency)
                    };
                    row(ui, t, &entry.icon, &entry.name, None, &sub, |ui| {
                        ui.label(w::text_bold(price, 14.0, t.text));
                    });
                }
            }
        });
    }
}

fn row(ui: &mut Ui, t: &Theme, icon: &str, name: &str, color: Option<&str>, sub: &str, right: impl FnOnce(&mut Ui)) {
    egui::Frame::new().fill(t.surface).corner_radius(t.corner_small()).inner_margin(Margin::symmetric(10, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::hover());
            ui.painter().rect_filled(r, CornerRadius::same(4), t.raised);
            if !icon.is_empty() {
                w::paint_contain(ui, r.shrink(3.0), &art::econ(icon, 192), Align2::CENTER_CENTER);
            }
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add(egui::Label::new(w::text_semibold(name, 14.0, hex(color).unwrap_or(t.text))).truncate());
                ui.label(w::text(sub, 12.0, t.text_dim));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), right);
        });
    });
    ui.add_space(6.0);
}

fn market_link(ui: &mut Ui, t: &Theme) -> bool {
    ui.link(w::text(format!("{}  {}", icons::EXTERNAL, t!("Open the market page")), 12.5, t.accent))
        .on_hover_text(t!("Opens in your browser"))
        .clicked()
}

const HISTORY_DAY: u64 = 86_400;

#[derive(Clone, Copy)]
struct HistoryWindow {
    start: u64,
    end: u64,
    bucket: u64,
    all: bool,
}

impl HistoryWindow {
    fn new(days: u64, now: u64) -> Self {
        Self {
            start: if days == 0 { 0 } else { now.saturating_sub(days.saturating_mul(HISTORY_DAY)) },
            end: now,
            bucket: if days > 0 && days <= 7 { HISTORY_DAY / 4 } else { HISTORY_DAY },
            all: days == 0,
        }
    }

    fn horizontal_bounds(self, first_bucket: u64, last_bucket: u64) -> (u64, u64) {
        if self.all { (first_bucket, last_bucket) } else { (self.start, self.end) }
    }
}

// History reports median prices. Missing purchase counts decode to zero.
// Keep the chart's unit fallback weight separate from reported volume.
fn history_points(history: &[(u64, f64, u32)], window: HistoryWindow) -> Vec<(u64, f64, Option<u64>)> {
    let mut buckets = std::collections::BTreeMap::new();
    for &(time, median, count) in history {
        if time < window.start || time > window.end || !median.is_finite() || !(0.0..=1e12).contains(&median) {
            continue;
        }
        // The first UTC bucket may straddle the start of a rolling window.
        // Its displayed timestamp must not precede the admitted interval.
        let at = (time / window.bucket * window.bucket).max(window.start);
        let entry = buckets.entry(at).or_insert((0.0, 0.0, Some(0u64)));
        let weight = count.max(1) as f64;
        entry.1 += weight;
        entry.0 += (median - entry.0) * (weight / entry.1);
        entry.2 = entry.2.filter(|_| count != 0).and_then(|n| n.checked_add(u64::from(count)));
    }
    buckets.into_iter().map(|(time, (price, _, sold))| (time, price, sold)).collect()
}

/// Average of median sale prices over time, with a range switch. Steam reports recent
/// sales hour by hour; they're grouped (per day, or per 6 hours for a week)
/// so the line shows the trend instead of every single sale.
fn chart(ui: &mut Ui, t: &Theme, p: &MarketPrice, currency: i32) {
    let id = ui.scope_id().with("price-range");
    let mut days: u64 = ui.data(|d| d.get_temp(id)).unwrap_or(30);
    ui.label(w::text_semibold(t!("Average of median sale prices"), 12.5, t.text_dim));
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (d, label) in [(7u64, "1W"), (30, "1M"), (90, "3M"), (365, "1Y"), (0, t!("All"))] {
            if w::chip(ui, t, label, days == d).clicked() {
                days = d;
            }
        }
    });
    ui.data_mut(|d| d.insert_temp(id, days));

    // Use one wall-clock sample for both admission and the time axis. A
    // failed clock read must not rebase the range to a sale or admit future data.
    let window = SystemTime::now().duration_since(UNIX_EPOCH).ok()
        .map(|utc| HistoryWindow::new(days, utc.as_secs()));
    let points = window.map_or_else(Vec::new, |window| history_points(&p.history, window));
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 120.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, t.corner_small(), t.raised);
    let (Some(window), [first, _, ..]) = (window, points.as_slice()) else {
        painter.text(rect.center(), Align2::CENTER_CENTER, t!("Not enough sales yet"), w::font(12.0), t.text_faint);
        return;
    };
    let (t0, t1) = window.horizontal_bounds(first.0, points[points.len() - 1].0);
    // Scale with headroom; ignore the top 3% so one odd sale can't flatten it.
    let mut sorted: Vec<f64> = points.iter().map(|h| h.1).collect();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let top = sorted[((sorted.len() as f64 * 0.97) as usize).min(sorted.len() - 1)];
    let bottom = sorted[0];
    let mean = sorted.iter().sum::<f64>() / sorted.len() as f64;
    let span = (top - bottom).max(mean * 0.12).max(0.01);
    let lo = (bottom - span * 0.15).max(0.0);
    let hi = (top + span * 0.15).max(lo + 0.01);
    let inner = Rect::from_min_max(rect.min + vec2(8.0, 20.0), rect.max - vec2(8.0, 18.0));
    let at = |h: &(u64, f64, Option<u64>)| {
        let x = inner.left() + ((h.0 - t0) as f64 / (t1 - t0).max(1) as f64) as f32 * inner.width();
        let y = inner.bottom() - (((h.1.min(hi) - lo) / (hi - lo)) as f32) * inner.height();
        pos2(x, y)
    };
    let line: Vec<_> = points.iter().map(|h| at(h)).collect();
    // Soft fill under the line.
    let mesh_color = t.accent.gamma_multiply(0.12);
    for pair in line.windows(2) {
        let quad = vec![pair[0], pair[1], pos2(pair[1].x, inner.bottom()), pos2(pair[0].x, inner.bottom())];
        painter.add(egui::Shape::convex_polygon(quad, mesh_color, Stroke::NONE));
    }
    painter.add(egui::Shape::line(line.clone(), Stroke::new(2.0, t.accent)));
    let cents = |v: f64| money((v * 100.0).round() as u64, currency);
    painter.text(rect.left_top() + vec2(8.0, 4.0), Align2::LEFT_TOP, cents(hi), w::font(10.5), t.text_faint);
    painter.text(rect.left_bottom() + vec2(8.0, -4.0), Align2::LEFT_BOTTOM, cents(lo), w::font(10.5), t.text_faint);
    if let Some(pos) = resp.hover_pos() {
        let i = line
            .iter()
            .enumerate()
            .min_by(|a, b| (a.1.x - pos.x).abs().partial_cmp(&(b.1.x - pos.x).abs()).unwrap_or(std::cmp::Ordering::Equal))
            .map(|x| x.0)
            .unwrap_or(0);
        let h = points[i];
        painter.vline(line[i].x, inner.y_range(), Stroke::new(1.0, t.text_faint.gamma_multiply(0.5)));
        painter.circle_filled(line[i], 4.0, t.accent);
        let label = match h.2 {
            Some(n) => format!("{} · {} · {}", ui::date(h.0), cents(h.1), t!("{n} sold", n = n)),
            None => format!("{} · {}", ui::date(h.0), cents(h.1)),
        };
        painter.text(pos2(rect.center().x, rect.top() + 4.0), Align2::CENTER_TOP, label, w::font_semibold(11.0), t.text);
    }
}

/// Cheapest listings next to the highest buy orders, as a compact table.
fn ladders(ui: &mut Ui, t: &Theme, p: &MarketPrice, currency: i32) {
    let rows = p.sell_ladder.len().max(p.buy_ladder.len()).min(5);
    let line = 18.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), line * (rows as f32 + 1.0) + 4.0), Sense::hover());
    let painter = ui.painter();
    let half = rect.width() / 2.0;
    let sides = [(t!("For sale"), &p.sell_ladder, t.text), (t!("Buy orders"), &p.buy_ladder, t.online)];
    for (k, (title, list, color)) in sides.into_iter().enumerate() {
        let left = rect.left() + k as f32 * half;
        let right = left + half - 12.0;
        painter.text(pos2(left, rect.top() + line / 2.0), Align2::LEFT_CENTER, title, w::font_semibold(11.5), t.text_dim);
        if list.is_empty() {
            painter.text(pos2(left, rect.top() + line * 1.5), Align2::LEFT_CENTER, "—", w::font(12.0), t.text_faint);
        }
        for (i, (price, n)) in list.iter().take(rows).enumerate() {
            let y = rect.top() + line * (i as f32 + 1.5);
            painter.text(pos2(left, y), Align2::LEFT_CENTER, money(*price, currency), w::font(12.0), color);
            painter.text(pos2(right, y), Align2::RIGHT_CENTER, n.to_string(), w::font(12.0), t.text_faint);
        }
    }
}

#[cfg(test)]
mod w37_inventory_detail_tests {
    use super::*;
    #[test]
    fn inline_preview_uses_the_same_attainable_sale_proceeds() {
        let rules = fees::Rules { minimum: 2, percent: 0.05, base: 1, game_default: 0.10 };
        for game in [0.0, 0.10, 0.12] {
            for limit in [3, 6, 19, 23, 100, 103, 121, 999, 1000] {
                if let Some((pays, steam, publisher, receive)) = inline_fees(Some(limit), game, &rules) {
                    assert_eq!(pays, fees::buyer_pays(receive, game, &rules));
                    assert_eq!(pays, receive + steam + publisher);
                    assert!(pays <= limit && fees::buyer_pays(receive + 1, game, &rules) > limit);
                } else { assert!(limit < fees::buyer_pays(1, game, &rules)); }
            }
        }
        assert!(inline_fees(None, 0.10, &rules).is_none());
        assert!(inline_fees(Some(100), f64::NAN, &rules).is_none());
    }
    #[test]
    fn compact_art_leaves_room_for_market_actions() {
        assert_eq!(detail_art_height(360.0, 720.0), 136.0);
        assert_eq!(detail_art_height(360.0, 350.0), 56.0);
        assert_eq!(detail_art_height(360.0, 240.0), 0.0);
        assert!(detail_art_height(640.0, 1000.0) > 136.0);
    }
}

#[cfg(test)]
mod write_tests {
    use super::*;
    #[test]
    fn shortcut_invalidates_only_on_its_own_quote_change() {
        let mut book = MarketPrice { lowest_sell: Some(101), highest_buy: Some(100), ..Default::default() };
        let quick = Prefill::BelowAsk(100);
        let bid = Prefill::HighestBid(100);
        assert!(quick.matches(&book) && bid.matches(&book));
        book.highest_buy = Some(98);
        assert!(quick.matches(&book) && !bid.matches(&book));
        book.lowest_sell = None;
        assert!(!quick.matches(&book));
    }

    #[test]
    fn active_payout_needs_complete_same_currency_rows() {
        let mut row = model::MyListing { currency: 23, amount: 3, you_receive: 15, ..Default::default() };
        assert_eq!(active_payout(&[row.clone()], 23), Some(45));
        assert_eq!(active_payout(&[row.clone()], 1), None);
        row.status = ListingStatus::OnHold;
        assert_eq!(active_payout(&[row.clone()], 23), None);
        row.status = ListingStatus::Active;
        row.you_receive = 0;
        assert_eq!(active_payout(&[row], 23), None);
    }

    #[test]
    fn returning_to_editor_needs_new_sale_review() {
        let quote = sample();
        let mut review = Some((quote, 1));
        assert_eq!(consent(&mut review, Some(quote), 2, true, true), None);
        assert!(review.is_none());
        assert_eq!(consent(&mut review, Some(quote), 3, true, false), None);
        assert_eq!(review, Some((quote, 3)));
    }

    #[test]
    fn partial_fill_or_replacement_invalidates_cancel_review() {
        let mut data = model::MyListings::default();
        data.buy_orders.push(model::BuyOrder { order_id: 9, quantity: 4, remaining: 3, ..Default::default() });
        let target = super::super::PendingCancel::BuyOrder(9);
        let initial = cancel_review(&data, target).unwrap();
        data.buy_orders[0].remaining = 2;
        assert_ne!(Some(initial), cancel_review(&data, target));
        data.buy_orders.push(data.buy_orders[0].clone());
        assert!(cancel_review(&data, target).is_none());
    }

    #[test]
    fn history_weights_do_not_invent_sales() {
        let rows = [(1, 1.0, 3), (2, 5.0, 0), (3, f64::NAN, 1), (86_400, 4.0, 2), (u64::MAX, f64::NAN, 1)];
        assert_eq!(history_points(&rows, HistoryWindow::new(7, HISTORY_DAY)), [(0, 2.0, None), (86_400, 4.0, Some(2))]);
        let large = [(1, 1.0, u32::MAX), (2, 1.0, 1)];
        assert_eq!(history_points(&large, HistoryWindow::new(30, HISTORY_DAY))[0].2, Some(1u64 << 32));
        let end = 40 * HISTORY_DAY + 123;
        let recent = HistoryWindow::new(7, end);
        let rows = [(recent.start - 1, 99.0, 10), (recent.start, 2.0, 0), (recent.start + 1, 6.0, 2)];
        let points = history_points(&rows, recent);
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].0, recent.start);
        assert!((points[0].1 - 14.0 / 3.0).abs() < 1e-12);
        assert_eq!(points[0].2, None, "a price weight is not a reported sale count");
    }

    #[test]
    fn inventory_item_chart_recent_range_does_not_rebase_to_old_sale() {
        let old_sale = 100 * HISTORY_DAY;
        let now = 500 * HISTORY_DAY + 123;
        let price = MarketPrice { history: vec![
            (old_sale, 2.0, 0),
            (old_sale + HISTORY_DAY, 4.0, 3),
            (now + 1, 99.0, 20),
        ], ..Default::default() };

        for days in [7, 30, 90, 365] {
            let recent = HistoryWindow::new(days, now);
            assert!(history_points(&price.history, recent).is_empty(), "{days} day window must not slide back");
            assert_eq!(recent.horizontal_bounds(old_sale, old_sale + HISTORY_DAY), (now - days * HISTORY_DAY, now));
        }
        let all = HistoryWindow::new(0, now);
        let points = history_points(&price.history, all);
        assert_eq!(points, [(old_sale, 2.0, None), (old_sale + HISTORY_DAY, 4.0, Some(3))]);
        assert_eq!(all.horizontal_bounds(points[0].0, points[1].0), (old_sale, old_sale + HISTORY_DAY));
    }

    #[test]
    fn inventory_item_chart_admits_both_utc_window_edges_but_not_adjacent_rows() {
        let now = 400 * HISTORY_DAY + 123;
        for days in [7, 30, 90, 365] {
            let window = HistoryWindow::new(days, now);
            let start = now - days * HISTORY_DAY;
            let rows = [(now + 1, 30.0, 1), (now, 2.0, 1), (start - 1, 10.0, 1), (start, 1.0, 1)];
            assert_eq!(history_points(&rows, window), [(start, 1.0, Some(1)), (now - 123, 2.0, Some(1))]);
        }
    }

    fn sample() -> SaleReview {
        SaleReview {
            owner: 7,
            app: 12,
            context: 2,
            asset: 4,
            currency: 23,
            amount: 3,
            pays: 115,
            receive: 100,
        }
    }
    #[test]
    fn unknown_cannot_look_like_dollars() {
        for currency in [0, -1, 99999] {
            assert_eq!(money(101, currency), t!("Unknown"));
            assert!(
                SaleReview {
                    currency,
                    ..sample()
                }
                .checked(3)
                .is_none()
            );
        }
        assert_eq!(precise(101, 23), "CNY 1.01");
        assert_eq!(precise(101, 8), "JPY 1.01");
    }
    #[test]
    fn exact_review_only_once() {
        let mut v = None;
        let s = sample().checked(3);
        assert!(consent(&mut v, s, 10, true, false).is_none());
        assert!(consent(&mut v, s, 10, true, false).is_none());
        assert_eq!(consent(&mut v, s, 11, true, false), s);
        assert!(v.is_none());
        assert!(consent(&mut v, s, 12, true, false).is_none());
        assert!(consent(&mut v, s, 13, true, true).is_none());
        assert!(v.is_none());
    }
    #[test]
    fn revisions_disarm() {
        let s = sample();
        for changed in [
            None,
            Some(SaleReview { owner: 8, ..s }),
            Some(SaleReview { app: 13, ..s }),
            Some(SaleReview { context: 3, ..s }),
            Some(SaleReview { asset: 5, ..s }),
            Some(SaleReview { amount: 1, ..s }),
            Some(SaleReview { currency: 8, ..s }),
            Some(SaleReview { pays: 112, ..s }),
            Some(SaleReview { receive: 98, ..s }),
        ] {
            let mut v = Some((s, 1));
            assert!(consent(&mut v, changed, 2, true, false).is_none());
            assert!(v.is_none());
            assert!(consent(&mut v, Some(s), 3, true, false).is_none());
        }
        assert!(s.checked(2).is_none());
        assert!(
            SaleReview {
                amount: u64::MAX,
                ..s
            }
            .checked(u64::MAX)
            .is_none()
        );
    }
    #[test]
    fn reject_ambiguous_manual_prices() {
        for s in [
            "$1.23",
            "¥1",
            "1 2.34",
            "1,234",
            "-1",
            "1.005",
            "NaN",
            "0",
            "18446744073709551615",
        ] {
            assert_eq!(parse_amount(s), None);
        }
        assert_eq!(parse_amount("12,3"), Some(1230));
        assert_eq!(parse_amount("12.03"), Some(1203));
    }
    #[test]
    fn show_actual_attainable_unit_price() {
        let r = fees::Rules {
            minimum: 1,
            percent: 0.05,
            base: 0,
            game_default: 0.10,
        };
        assert!(amounts(2, 0.1, &r).is_none());
        assert!(amounts(100, f64::NAN, &r).is_none());
        assert!(amounts(u64::MAX, 0.1, &r).is_none());
        assert_eq!(amounts(115, 0.1, &r), Some((115, 100)));
        for limit in 3..5000 {
            let (pays, receive) = amounts(limit, 0.1, &r).unwrap();
            assert_eq!(pays, fees::buyer_pays(receive, 0.1, &r));
            assert!(pays <= limit && fees::buyer_pays(receive + 1, 0.1, &r) > limit);
        }
    }

    fn fee_state() -> client::State {
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "synthetic-owner".into();
        state.country = "JP".into();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.wallet = Some((0, 23));
        state.quote_currency = Some(23);
        state
    }

    #[test]
    fn n07_08_inventory_market_disables_listing_when_fee_rules_or_currency_missing() {
        let mut state = fee_state();
        let key = (12, "quoted item".to_string());
        let gate = |state: &client::State| Inventory::listing_preview_gate(state, key.0, &key.1, 23);
        assert!(matches!(gate(&state), MarketFeeGate::Missing { .. }));
        state.market_prices.insert(key.clone(), Ok(MarketPrice { currency: 23,
            fee_rules: Some(fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.1 }), ..Default::default() }));
        assert_eq!(gate(&state), MarketFeeGate::ReviewOnly);
        state.wallet = None;
        assert!(matches!(gate(&state), MarketFeeGate::Missing { .. }));
        state.market_prices.insert(key.clone(), Err("This region is restricted".into()));
        assert_eq!(gate(&state), MarketFeeGate::Restricted);
    }

    #[test]
    fn quote_transport_failure_and_unknown_fees_remain_distinct_and_both_block_sales() {
        let mut state = fee_state();
        let key = (7, "fixture".to_owned());
        for (error, expected) in [("connection reset", t!("Connection error")),
            ("no fee schedule", t!("Market fees unavailable. Selling is disabled."))] {
            state.market_prices.insert(key.clone(), Err(error.into()));
            let blocked = sale_fee_gate(&state, 7, &key, None, false, None);
            assert!(matches!(blocked, MarketFeeGate::Missing { .. }));
            assert_eq!(fee_reason(blocked, &state, &key), Some(expected));
        }
        assert_eq!(fee_reason(MarketFeeGate::Restricted, &state, &key), MarketFeeGate::Restricted.reason());
    }

    #[test]
    fn w40a_selected_asset_retries_one_read_and_opens_only_an_unarmed_sale_editor() {
        let mut state = fee_state();
        state.inventory_access = Some(std::sync::Arc::new(()));
        let item = InventoryItem { asset_id: 15, context_id: 2, name: "Item".into(), market_hash_name: "TF item".into(),
            marketable: true, amount: 2, ..Default::default() };
        let key = (440, item.market_hash_name.clone());
        state.inventories.insert((7, 440, 2), model::Inventory { steam_id: 7, app_id: 440, context_id: 2,
            items: vec![item], ..Default::default() });
        let mut inv = Inventory { active_account: 7, rendered_owner: 7, app: Some((440, 2)), selected: Some(15),
            access: state.inventory_access.clone(), ..Default::default() };
        state.market_prices.insert(key.clone(), Err("timeout".into()));
        let retry = inv.strip_sale(&state, 7).unwrap();
        assert_eq!(retry.kind, StripSaleKind::Retry);
        assert!(matches!(inv.activate_strip_sale(&state, retry), Some(Command::MarketPrice {
            app_id: 440, currency: 23, full: true, retry_web: true, country, hash_name }) if country == "JP" && hash_name == key.1));
        assert!(inv.activate_strip_sale(&state, retry).is_none());
        assert!(inv.sell.is_none() && inv.pending_sell.is_none());
        inv.full_in_flight.remove(&key); // simulate the full price receipt
        state.market_prices.insert(key.clone(), Ok(MarketPrice {
            currency: 23, lowest_sell: Some(116), highest_buy: Some(112), fee_rules: Some(fees::Rules {
                minimum: 1, percent: 0.05, base: 0, game_default: 0.1 }), ..Default::default()
        }));
        let preview = inv.strip_sale(&state, 7).unwrap();
        assert_eq!(preview.kind, StripSaleKind::Preview);
        inv.selected = Some(99);
        assert!(inv.activate_strip_sale(&state, preview).is_none() && inv.sell.is_none());
        inv.selected = Some(15);
        inv.search = "does not match".into();
        assert!(inv.strip_sale(&state, 7).is_none());
        inv.search.clear();
        assert!(inv.activate_strip_sale(&state, preview).is_none());
        let dialog = inv.sell.as_mut().unwrap();
        assert_eq!((dialog.owner, dialog.app, dialog.context, dialog.asset), (7, 440, 2, 15));
        let first_edit_id = dialog.edit_id;
        assert!(dialog.pays.is_empty() && dialog.prefill.is_none());
        assert_eq!(parse_amount(&dialog.pays), None);
        assert_eq!(dialog.steam_focus, SellModalAction::Cancel);
        assert!(dialog.review.is_none() && !dialog.sending && inv.pending_sell.is_none());
        assert!(inv.activate_strip_sale(&state, preview).is_none() && inv.pending_sell.is_none());

        // Closing and opening a manual preview must not inherit a previous
        // price, edit session, or action focus.
        let dialog = inv.sell.as_mut().unwrap();
        dialog.pays = "1.15".into();
        dialog.steam_focus = SellModalAction::Primary;
        inv.cancel_sell_draft();
        assert!(inv.activate_strip_sale(&state, preview).is_none());
        let reopened = inv.sell.as_ref().unwrap();
        assert_ne!(reopened.edit_id, first_edit_id);
        assert!(reopened.pays.is_empty() && reopened.prefill.is_none() && reopened.review.is_none());
        assert_eq!(reopened.steam_focus, SellModalAction::Cancel);
        assert!(inv.pending_sell.is_none());

        inv.cancel_sell_draft();
        let item = &state.inventories.get(&(7, 440, 2)).unwrap().items[0];
        let rules = state.market_fee_rules(440, &key.1).unwrap();
        inv.open_sell(&state, item, item.amount, 440, rules, rules.game_default, Some(Prefill::BelowAsk(115)), 23);
        let shortcut = inv.sell.as_ref().unwrap();
        assert!(matches!(shortcut.prefill, Some(Prefill::BelowAsk(115))));
        assert_eq!(parse_amount(&shortcut.pays), Some(115));
        assert!(shortcut.review.is_none() && inv.pending_sell.is_none());
    }

    #[test]
    fn actual_fee_retry_reads_only_once_per_quote_in_flight() {
        let mut state = fee_state();
        let key = (12, "synthetic item".to_owned());
        let mut pending = std::collections::HashSet::new();
        state.market_prices.insert(key.clone(), Ok(MarketPrice { currency: 23, ..Default::default() }));
        assert_eq!(sale_fee_gate(&state, 7, &key, None, false, None), MarketFeeGate::Missing { retry: true });
        assert!(take_fee_retry(false, &state, 7, &key, None, None, &mut pending).is_none());
        assert!(take_fee_retry(true, &state, 8, &key, None, None, &mut pending).is_none());
        assert!(matches!(take_fee_retry(true, &state, 7, &key, None, None, &mut pending),
            Some(Command::MarketPrice { app_id: 12, hash_name, currency: 23, country, full: true, retry_web: true })
                if hash_name == key.1 && country == "JP"));
        assert!(take_fee_retry(true, &state, 7, &key, None, None, &mut pending).is_none());
        assert_eq!(sale_fee_gate(&state, 7, &key, None, true, None), MarketFeeGate::Missing { retry: false });
        pending.remove(&key); // the host's matching full MarketPrice receipt
        state.market_prices.insert(key.clone(), Err("synthetic transient read error".into()));
        assert!(matches!(take_fee_retry(true, &state, 7, &key, None, None, &mut pending),
            Some(Command::MarketPrice { full: true, retry_web: true, .. })));
        pending.remove(&key);
        // A good item override cannot conceal a corrupted base-currency quote.
        let broken = fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: f64::NAN };
        state.market_prices.insert(key.clone(), Ok(MarketPrice { currency: 23, fee_rules: Some(broken), ..Default::default() }));
        assert_eq!(sale_fee_gate(&state, 7, &key, Some(0.1), false, None), MarketFeeGate::Missing { retry: true });
        assert!(matches!(take_fee_retry(true, &state, 7, &key, Some(0.1), None, &mut pending), Some(Command::MarketPrice { full: true, retry_web: true, .. })));
        pending.remove(&key);
        state.market_prices.insert(key.clone(), Err("Community Market is not available in your region".into()));
        assert_eq!(sale_fee_gate(&state, 7, &key, None, false, None), MarketFeeGate::Restricted);
        assert!(take_fee_retry(true, &state, 7, &key, None, None, &mut pending).is_none());
        assert!(pending.is_empty());
    }

    #[test]
    fn missing_changed_or_invalid_fees_revoke_an_open_sale_review_before_confirm() {
        let mut state = fee_state();
        let key = (12, "synthetic item".to_owned());
        let valid = fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.10 };
        let price = |rules| Ok(MarketPrice { currency: 23, fee_rules: rules, ..Default::default() });
        let mut d = SellDialog::new(7, 12, 2, 4, "Synthetic".into(), String::new(), None, 3, 115, 23, 0.1, key.1.clone(), valid);
        let sale = sample().checked(3);
        for invalid in [None, Some(fees::Rules { percent: f64::NAN, ..valid }),
            Some(fees::Rules { game_default: 1.01, ..valid }),
            Some(fees::Rules { minimum: u32::MAX as u64 + 1, ..valid })] {
            state.market_prices.insert(key.clone(), price(Some(valid)));
            let ready = sale_fee_gate(&state, 7, &key, None, false, Some("JP"));
            assert_eq!(ready, MarketFeeGate::ReviewOnly);
            assert!(d.submit_guarded(ready, sale, 10, true, false, false).is_none());
            assert!(d.review.is_some());
            state.market_prices.insert(key.clone(), price(invalid));
            let blocked = sale_fee_gate(&state, 7, &key, None, false, Some("JP"));
            assert_eq!(blocked, MarketFeeGate::Missing { retry: true });
            assert!(d.submit_guarded(blocked, sale, 11, true, false, false).is_none());
            assert!(d.review.is_none() && !d.sending);
        }
        state.market_prices.insert(key.clone(), price(Some(valid)));
        assert_eq!(sale_fee_gate(&state, 7, &key, Some(f64::INFINITY), false, Some("JP")), MarketFeeGate::Missing { retry: true });
        assert_eq!(sale_fee_gate(&state, 7, &key, None, false, Some("US")), MarketFeeGate::Restricted);
        state.my_listings = Some(Err("Market restricted in this country".into()));
        assert_eq!(sale_fee_gate(&state, 7, &key, None, false, Some("JP")), MarketFeeGate::Restricted);
        assert!(d.submit_guarded(MarketFeeGate::Restricted, sale, 12, true, false, false).is_none());
        // Recovery only enables a fresh two-step review; it never issues a listing.
        let ready = MarketFeeGate::ReviewOnly;
        assert!(d.submit_guarded(ready, sale, 13, false, false, false).is_none());
        assert!(d.submit_guarded(ready, sale, 14, true, false, false).is_none());
        assert_eq!(d.submit_guarded(ready, sale, 15, true, false, false), sale);
    }

    #[test]
    fn stale_quote_and_currency_rejected_for_sell_dialog() {
        let rules = fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.10 };
        let mut dialog = SellDialog::new(7, 730, 2, 42, "AK".into(), String::new(), None, 1, 100, 1, 0.10, "AK".into(), rules);
        dialog.prefill = Some(Prefill::BelowAsk(100));

        let fresh = Ok(MarketPrice { currency: 1, lowest_sell: Some(101), highest_buy: Some(95), fee_rules: Some(rules), ..Default::default() });
        assert!(dialog.quote_valid(Some(1), true, true, Some(&fresh), Some(rules)));

        // Currency mismatch, missing wallet currency, offline, or missing access ticket are rejected.
        assert!(!dialog.quote_valid(Some(23), true, true, Some(&fresh), Some(rules)));
        assert!(!dialog.quote_valid(None, true, true, Some(&fresh), Some(rules)));
        assert!(!dialog.quote_valid(Some(1), false, true, Some(&fresh), Some(rules)));
        assert!(!dialog.quote_valid(Some(1), true, false, Some(&fresh), Some(rules)));

        // Missing, errored, wrong-currency, or moved quotes and changed fee rules are rejected.
        assert!(!dialog.quote_valid(Some(1), true, true, None, Some(rules)));
        let err: Result<MarketPrice, String> = Err("stale".into());
        assert!(!dialog.quote_valid(Some(1), true, true, Some(&err), Some(rules)));
        let wrong_currency = Ok(MarketPrice { currency: 23, lowest_sell: Some(101), ..Default::default() });
        assert!(!dialog.quote_valid(Some(1), true, true, Some(&wrong_currency), Some(rules)));
        let moved_ask = Ok(MarketPrice { currency: 1, lowest_sell: Some(98), ..Default::default() });
        assert!(!dialog.quote_valid(Some(1), true, true, Some(&moved_ask), Some(rules)));
        let changed_rules = fees::Rules { percent: 0.08, ..rules };
        assert!(!dialog.quote_valid(Some(1), true, true, Some(&fresh), Some(changed_rules)));
        assert!(!dialog.quote_valid(Some(1), true, true, Some(&fresh), None));
    }

    #[test]
    fn sell_submit_step_is_single_use_and_cancel_never_submits() {
        let rules = fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.10 };
        let mut dialog = SellDialog::new(7, 12, 2, 4, "Item".into(), String::new(), None, 3, 115, 23, 0.10, "Item".into(), rules);
        let review = sample().checked(3);

        // First click enters review; same-frame click and cancel both refuse submission.
        assert_eq!(dialog.submit_step(review, 10, true, false, false), None);
        assert_eq!(dialog.submit_step(review, 10, true, false, false), None);
        assert_eq!(dialog.submit_step(review, 11, true, true, false), None);
        assert!(!dialog.is_sending());

        // Re-enter review, confirm on a later frame once, then reject duplicate clicks.
        assert_eq!(dialog.submit_step(review, 12, true, false, false), None);
        assert_eq!(dialog.submit_step(review, 13, true, false, true), None);
        assert_eq!(dialog.submit_step(review, 14, true, false, false), None);
        assert_eq!(dialog.submit_step(review, 15, true, false, false), review);
        assert!(dialog.is_sending());
        assert_eq!(dialog.submit_step(review, 16, true, false, false), None);
    }
}


#[cfg(test)]
mod w33_fee_tests {
    use super::*;
    #[test]
    fn item_override_cannot_hide_malformed_wallet_default() {
        for game_default in [f64::NAN, f64::INFINITY, -0.01, 1.01] {
            let r = fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default };
            assert!(!usable_rules(&r, 0.10));
        }
    }
}

#[cfg(test)]
mod w95_a7_n0708_ui_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct EventSink(Arc<Mutex<Vec<String>>>);

    struct FieldFmt(String);
    impl tracing::field::Visit for FieldFmt {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if !self.0.is_empty() { self.0.push(' '); }
            self.0.push_str(&format!("{}={:?}", field.name(), value));
        }
        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            if !self.0.is_empty() { self.0.push(' '); }
            self.0.push_str(&format!("{}={}", field.name(), value));
        }
        fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
            if !self.0.is_empty() { self.0.push(' '); }
            self.0.push_str(&format!("{}={}", field.name(), value));
        }
        fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
            if !self.0.is_empty() { self.0.push(' '); }
            self.0.push_str(&format!("{}={}", field.name(), value));
        }
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            if !self.0.is_empty() { self.0.push(' '); }
            self.0.push_str(&format!("{}={}", field.name(), value));
        }
    }

    impl tracing::Subscriber for EventSink {
        fn register_callsite(&self, _: &'static tracing::Metadata<'static>) -> tracing::subscriber::Interest {
            tracing::subscriber::Interest::sometimes()
        }
        fn enabled(&self, meta: &tracing::Metadata<'_>) -> bool {
            meta.target() == "aurora::market::n0708"
        }
        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            if event.metadata().target() != "aurora::market::n0708" { return; }
            let mut fmt = FieldFmt(String::new());
            event.record(&mut fmt);
            self.0.lock().unwrap().push(fmt.0);
        }
        fn enter(&self, _span: &tracing::span::Id) {}
        fn exit(&self, _span: &tracing::span::Id) {}
    }

    #[test]
    fn n0708_clean_steam_price_hint_is_not_a_quote_and_default_parity_holds() {
        let rules = fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.1 };
        let render = |steam_skin, pays| {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut d = SellDialog::new(7, 440, 2, 15, "Fixture".into(), String::new(), None, 1, pays, 23, 0.1, "Fixture".into(), rules);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                assert!(!d.price_input(ui, steam_skin).changed());
            });
            let text = textures.with_frame(&mut output, |_, output| {
                output.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                }).collect::<Vec<_>>()
            });
            (parse_amount(&d.pays), text)
        };

        let (clean, steam_text) = render(true, 0);
        assert_eq!(clean, None);
        assert!(steam_text.iter().any(|line| line == t!("Price")));
        assert!(!render(false, 0).1.iter().any(|line| line == t!("Price")));
        let (quoted, quoted_text) = render(true, 115);
        assert_eq!(quoted, Some(115));
        assert!(quoted_text.iter().any(|line| line == "1.15"));
        assert!(!quoted_text.iter().any(|line| line == t!("Price")));
    }

    #[test]
    fn n0708_checked_fee_preview_matches_market_exact_rounding_and_wire_bounds() {
        // Exact decimal arithmetic avoids IEEE-754 underflow (60 * 0.15 == 9, not 8).
        let rules = fees::Rules { minimum: 0, percent: 0.05, base: 0, game_default: 0.15 };
        let preview = checked_fee_preview(72, 23, 0.15, &rules).expect("exact preview");
        assert_eq!(preview.you_receive, 60);
        assert_eq!(preview.steam_fee, 3);
        assert_eq!(preview.game_fee, 9);
        assert_eq!(preview.total_fee, 12);
        assert_eq!(preview.buyer_pays, 72);
        assert_eq!(preview.buyer_pays, preview.you_receive + preview.steam_fee + preview.game_fee);

        // Positive percentage fees enforce a >= 1 minor-unit floor even if rules.minimum == 0.
        assert!(checked_fee_preview(2, 23, 0.10, &rules).is_none());
        let min_preview = checked_fee_preview(3, 23, 0.10, &rules).expect("min 3-unit sale");
        assert_eq!((min_preview.buyer_pays, min_preview.you_receive, min_preview.steam_fee, min_preview.game_fee), (3, 1, 1, 1));

        // Wire bounds and invalid currency fail closed.
        assert!(checked_fee_preview(i32::MAX as u64 + 1, 23, 0.10, &rules).is_none());
        assert!(checked_fee_preview(115, 0, 0.10, &rules).is_none());
        assert!(!usable_rules(&fees::Rules { minimum: i32::MAX as u64 + 1, ..rules }, 0.10));
        assert!(!usable_rules(&fees::Rules { base: i32::MAX as u64 + 1, ..rules }, 0.10));
    }

    #[test]
    fn n0708_steam_d01_modal_defaults_to_cancel_and_uses_white_inversion_without_cyan_ring() {
        use crate::bigpicture::steam_skin::SpPalette;

        let rules = fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.10 };
        let mut d = SellDialog::new(7, 440, 2, 15, "Key".into(), String::new(), None, 1, 115, 23, 0.10, "Key".into(), rules);
        assert_eq!(d.steam_focus, SellModalAction::Cancel);

        // Cycling and clamping preserve Cancel as safe default whenever a target is unavailable.
        assert_eq!(SellModalAction::Cancel.cycle(true, false, true), SellModalAction::Primary);
        assert_eq!(SellModalAction::Primary.cycle(true, false, true), SellModalAction::Cancel);
        assert_eq!(SellModalAction::Primary.clamp(false, false), SellModalAction::Cancel);
        assert_eq!(SellModalAction::Edit.clamp(false, true), SellModalAction::Cancel);

        // Arming confirmation review resets focus back to Cancel (never pre-selecting Confirm sale).
        d.steam_focus = SellModalAction::Primary;
        let review = SaleReview { owner: 7, app: 440, context: 2, asset: 15, currency: 23, amount: 1, pays: 115, receive: 100 }.checked(1);
        assert!(d.submit_step(review, 10, true, false, false).is_none());
        assert!(d.review.is_some());
        assert_eq!(d.steam_focus, SellModalAction::Cancel);
        d.cancel_review();
        assert!(d.review.is_none());
        assert_eq!(d.steam_focus, SellModalAction::Cancel);

        // White-inversion focused D01 button uses FOCUS_BG + FOCUS_INK, >=44px height, zero cyan ring.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 200.0));
        let mut btn_rect = Rect::ZERO;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            btn_rect = steam_d01_modal_button(ui, "Cancel", false, true, true).rect;
        });
        textures.with_frame(&mut out, |_, out| {
            assert!(btn_rect.height() >= 44.0);
            let has_white_fill = out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG));
            let has_focus_ink = out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.fallback_color == SpPalette::FOCUS_INK));
            let has_cyan_stroke = out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0 && (r.stroke.color == SpPalette::BLUE_8 || r.stroke.color == SpPalette::BLUE_9 || r.stroke.color == SpPalette::FRIEND_ONLINE)));
            assert!(has_white_fill, "focused D01 modal button must paint white inversion fill");
            assert!(has_focus_ink, "focused D01 modal button must paint dark FOCUS_INK label");
            assert!(!has_cyan_stroke, "SteamGameMode D01 modal button must not paint cyan focus ring");
        });
    }

    #[test]
    fn n0708_quote_preview_and_cancel_emit_deduplicated_structured_telemetry_without_listing() {
        let sink = EventSink::default();
        let rules = fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.10 };
        let preview_115 = checked_fee_preview(115, 23, 0.10, &rules).unwrap();
        let preview_230 = checked_fee_preview(230, 23, 0.10, &rules).unwrap();
        let mut d = SellDialog::new(7, 440, 2, 15, "Key".into(), String::new(), None, 2, 115, 23, 0.10, "Key".into(), rules);
        let ctx = egui::Context::default();

        tracing::subscriber::with_default(sink.clone(), || {
            tracing::callsite::rebuild_interest_cache();
            // Identical frame-to-frame quote is logged only once.
            d.record_preview_telemetry(Some(preview_115), false);
            d.record_preview_telemetry(Some(preview_115), false);
            // Updated quote logs once with new values.
            d.record_preview_telemetry(Some(preview_230), false);
            // Arming review emits review_armed with listing_submitted=false.
            let sale = SaleReview { owner: 7, app: 440, context: 2, asset: 15, currency: 23, amount: 1, pays: 230, receive: 200 }.checked(2);
            assert!(d.submit_step(sale, 10, true, false, false).is_none());
            // Cancelling emits cancelled-without-listing event.
            d.log_cancelled("user_cancel");
            // Inline preview also deduplicates per context/item/quote.
            emit_inline_preview_telemetry(&ctx, 440, "Key", 23, preview_115);
            emit_inline_preview_telemetry(&ctx, 440, "Key", 23, preview_115);
        });

        let events = sink.0.lock().unwrap();
        assert_eq!(events.len(), 5, "expected 5 deduplicated n0708 telemetry events, got: {events:?}");
        assert!(events[0].contains("buyer_pays=115") && events[0].contains("you_receive=100")
            && events[0].contains("steam_fee=5") && events[0].contains("game_fee=10")
            && events[0].contains("listing_submitted=false"));
        assert!(events[1].contains("buyer_pays=230") && events[1].contains("you_receive=200")
            && events[1].contains("listing_submitted=false"));
        assert!(events[2].contains("n0708 market fee preview review armed")
            && events[2].contains("listing_submitted=false"));
        assert!(events[3].contains("n0708 market fee preview cancelled without listing")
            && events[3].contains("review_was_armed=true")
            && events[3].contains("listing_submitted=false"));
        assert!(events[4].contains("surface=inventory_detail")
            && events[4].contains("buyer_pays=115")
            && events[4].contains("listing_submitted=false"));
    }

    #[test]
    fn n0708_blocked_gate_preserves_retry_navigation_and_resets_to_cancel_on_transitions() {
        let rules = fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.10 };
        let mut d = SellDialog::new(7, 440, 2, 15, "Key".into(), String::new(), None, 1, 115, 23, 0.10, "Key".into(), rules);
        let review = SaleReview { owner: 7, app: 440, context: 2, asset: 15, currency: 23, amount: 1, pays: 115, receive: 100 }.checked(1);
        assert!(d.submit_step(review, 10, true, false, false).is_none());
        d.steam_focus = SellModalAction::Primary;

        // Entering blocked state disarms review and resets focus to Cancel.
        d.enter_blocked_gate(MarketFeeGate::Missing { retry: true });
        assert!(d.review.is_none());
        assert_eq!(d.steam_focus, SellModalAction::Cancel);

        // Navigating to Retry persists across subsequent frames while blocked.
        d.steam_focus = d.steam_focus.cycle(true, false, true);
        assert_eq!(d.steam_focus, SellModalAction::Primary);
        d.enter_blocked_gate(MarketFeeGate::Missing { retry: true });
        assert_eq!(d.steam_focus, SellModalAction::Primary);

        // Recovering back to ReviewOnly resets safe default focus to Cancel.
        d.clear_blocked_gate();
        assert_eq!(d.steam_focus, SellModalAction::Cancel);
        assert!(d.last_logged_blocked.is_none());

        // Fee cell display distinguishes unavailable preview from verified zero fee.
        assert_eq!(format_preview_cell(None, 0, 23), "—");
        let zero_game = checked_fee_preview(105, 23, 0.0, &rules).expect("0% game fee preview");
        assert_eq!(zero_game.game_fee, 0);
        assert_eq!(format_preview_cell(Some(zero_game), zero_game.game_fee, 23), "CNY 0.00");
        assert_eq!(format_preview_cell(Some(zero_game), zero_game.buyer_pays, 23), "CNY 1.05");
    }
}
