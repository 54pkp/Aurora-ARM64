//! A first, minimal trade offer window: pick who to trade with (a friend,
//! or anyone's trade URL), pick items from both inventories of the same
//! game, add a message and review before sending.

use super::{Inventory, hex};
use client::Command;
use egui::{Align, Align2, CornerRadius, Layout, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::Ctx;
use i18n::t;
use model::{AppId, InventoryItem, SteamId, TradeAsset, art};
use std::collections::{BTreeSet, HashSet};
use std::time::Instant;
use ui::{Theme, icons, widgets as w};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SideInventory<'a> {
    Loading,
    Error,
    Loaded(&'a [super::ItemSnapshot]),
}

enum SideSnap {
    Loading,
    Error,
    Loaded(Vec<super::ItemSnapshot>),
}

impl SideSnap {
    fn as_side(&self) -> SideInventory<'_> {
        match self {
            SideSnap::Loading => SideInventory::Loading,
            SideSnap::Error => SideInventory::Error,
            SideSnap::Loaded(items) => SideInventory::Loaded(items),
        }
    }
}

fn snapshot_side(ctx: &Ctx, key: (SteamId, AppId, u64)) -> SideSnap {
    match ctx.state.inventories.get(&key) {
        None => SideSnap::Loading,
        Some(inv) if inv.error.is_some() => SideSnap::Error,
        Some(inv) => SideSnap::Loaded(inv.items.iter().map(super::ItemSnapshot::from_item).collect()),
    }
}

#[derive(PartialEq, Eq)]
struct Review {
    frame: u64,
    partner: SteamId,
    give: BTreeSet<u64>,
    take: BTreeSet<u64>,
    outgoing: Vec<String>,
    incoming: Vec<String>,
    message: String,
}

pub struct TradeDialog {
    edit_id: u64,
    review: Option<Review>,
    owner: SteamId,
    app: AppId,
    context: u64,
    /// Who the offer goes to: (SteamID, name, trade URL token).
    partner: Option<(SteamId, String, Option<String>)>,
    /// Your items in the offer, and theirs (asset ids).
    give: BTreeSet<u64>,
    take: BTreeSet<u64>,
    search: String,
    url: String,
    url_error: bool,
    message: String,
    sending: bool,
}

impl TradeDialog {
    /// Offer one of your items; the partner is chosen in the window.
    pub fn give(owner: SteamId, item: &InventoryItem, app: AppId) -> Self {
        let give = if item.tradable && item.amount > 0 { [item.asset_id].into() } else { BTreeSet::new() };
        Self::new(owner, app, item.context_id, None, give, BTreeSet::new())
    }

    /// Ask someone for one of their items.
    pub fn take(owner: SteamId, item: &InventoryItem, app: AppId, partner: SteamId, name: String) -> Self {
        let take = if item.tradable && item.amount > 0 { [item.asset_id].into() } else { BTreeSet::new() };
        Self::new(owner, app, item.context_id, Some((partner, name, None)), BTreeSet::new(), take)
    }

    pub(super) fn new(
        owner: SteamId,
        app: AppId,
        context: u64,
        partner: Option<(SteamId, String, Option<String>)>,
        give: BTreeSet<u64>,
        mut take: BTreeSet<u64>,
    ) -> Self {
        let partner = partner.filter(|(p, _, _)| *p != 0 && *p != owner);
        if partner.is_none() {
            take.clear();
        }
        Self { edit_id: super::draft_id(), review: None, owner, app, context, partner, give, take, search: String::new(), url: String::new(), url_error: false, message: String::new(), sending: false }
    }

    fn item_labels(&self, ctx: &Ctx, owner: SteamId, picked: &BTreeSet<u64>) -> Vec<String> {
        let items = ctx.state.inventories.get(&(owner, self.app, self.context)).map(|inv| inv.items.as_slice()).unwrap_or_default();
        review_lines(picked, self.context, items)
    }

    pub(super) fn is_sending(&self) -> bool {
        self.sending
    }

    pub(super) fn set_partner(&mut self, partner: SteamId, name: String, token: Option<String>) -> bool {
        if self.sending || partner == 0 || partner == self.owner {
            return false;
        }
        if self.partner.as_ref().map(|p| p.0) != Some(partner) {
            self.take.clear();
        }
        self.review = None;
        self.url.clear();
        self.edit_id = super::draft_id();
        self.message.clear();
        self.partner = Some((partner, name, token));
        self.url_error = false;
        true
    }

    pub(super) fn clear_partner(&mut self) -> bool {
        if self.sending {
            return false;
        }
        self.partner = None;
        self.take.clear();
        self.review = None;
        self.edit_id = super::draft_id();
        self.message.clear();
        self.url.clear();
        self.search.clear();
        true
    }

    /// Reconcile draft selections against current owner and loaded inventories.
    /// Returns `false` if the signed-in account changed or signed out and the dialog must close.
    pub(super) fn reconcile(&mut self, me: SteamId, my_inv: SideInventory<'_>, partner_inv: SideInventory<'_>) -> bool {
        if me == 0 || self.owner != me {
            // Retire even if a caller retains the dialog and the original account returns.
            self.owner = 0;
            self.review = None;
            return false;
        }
        if self.sending {
            return true;
        }
        if self.partner.as_ref().is_some_and(|(p, _, _)| *p == 0 || *p == me) {
            self.partner = None;
            self.take.clear();
        }
        match my_inv {
            SideInventory::Error => self.give.clear(),
            SideInventory::Loaded(items) => {
                let ctx_id = self.context;
                self.give.retain(|id| items.iter().any(|i| i.asset_id == *id && i.context_id == ctx_id && i.tradable && i.amount > 0));
            }
            SideInventory::Loading => {}
        }
        if self.partner.is_none() {
            self.take.clear();
        } else {
            match partner_inv {
                SideInventory::Error => self.take.clear(),
                SideInventory::Loaded(items) => {
                    let ctx_id = self.context;
                    self.take.retain(|id| items.iter().any(|i| i.asset_id == *id && i.context_id == ctx_id && i.tradable && i.amount > 0));
                }
                SideInventory::Loading => {}
            }
        }
        true
    }

    pub(super) fn can_send(&self, me: SteamId, my_inv: SideInventory<'_>, partner_inv: SideInventory<'_>) -> bool {
        if me == 0 || self.owner != me || self.sending {
            return false;
        }
        let Some((partner, _, _)) = &self.partner else {
            return false;
        };
        if *partner == 0 || *partner == me {
            return false;
        }
        if self.give.is_empty() && self.take.is_empty() {
            return false;
        }
        let side_valid = |picked: &BTreeSet<u64>, inv: SideInventory<'_>| -> bool {
            if picked.is_empty() {
                return true;
            }
            match inv {
                SideInventory::Loaded(items) => picked
                    .iter()
                    .all(|id| items.iter().any(|i| i.asset_id == *id && i.context_id == self.context && i.tradable && i.amount > 0)),
                SideInventory::Loading | SideInventory::Error => false,
            }
        };
        side_valid(&self.give, my_inv) && side_valid(&self.take, partner_inv)
    }

    #[allow(clippy::type_complexity)]
    pub(super) fn begin_send(
        &mut self,
        me: SteamId,
        my_inv: SideInventory<'_>,
        partner_inv: SideInventory<'_>,
        already_in_flight: bool,
    ) -> Option<(SteamId, Option<String>, String, Vec<TradeAsset>, Vec<TradeAsset>)> {
        if already_in_flight || !self.can_send(me, my_inv, partner_inv) {
            return None;
        }
        let (partner, _, token) = self.partner.clone()?;
        let asset = |id: &u64| TradeAsset { app_id: self.app, context_id: self.context, asset_id: *id, amount: 1 };
        let give: Vec<TradeAsset> = self.give.iter().map(asset).collect();
        let take: Vec<TradeAsset> = self.take.iter().map(asset).collect();
        let message = self.message.trim().to_string();
        self.sending = true;
        Some((partner, token, message, give, take))
    }

    pub(super) fn has_review(&self) -> bool {
        self.review.is_some()
    }

    pub(super) fn enter_review(
        &mut self,
        frame: u64,
        me: SteamId,
        my_inv: SideInventory<'_>,
        partner_inv: SideInventory<'_>,
        outgoing: Vec<String>,
        incoming: Vec<String>,
    ) -> bool {
        if !self.can_send(me, my_inv, partner_inv) {
            return false;
        }
        let Some((partner, _, _)) = &self.partner else {
            return false;
        };
        self.review = Some(Review {
            frame,
            partner: *partner,
            give: self.give.clone(),
            take: self.take.clone(),
            outgoing,
            incoming,
            message: self.message.clone(),
        });
        true
    }

    pub(super) fn cancel_review(&mut self) {
        self.review = None;
    }

    #[allow(clippy::type_complexity, clippy::too_many_arguments)]
    pub(super) fn confirm_review(
        &mut self,
        frame: u64,
        cancel: bool,
        online: bool,
        has_access: bool,
        already_in_flight: bool,
        me: SteamId,
        my_inv: SideInventory<'_>,
        partner_inv: SideInventory<'_>,
    ) -> Option<(SteamId, Option<String>, String, Vec<TradeAsset>, Vec<TradeAsset>)> {
        if cancel || !online || !has_access {
            self.review = None;
            return None;
        }
        let review = self.review.take()?;
        if review.frame >= frame {
            return None;
        }
        if self.partner.as_ref().map(|p| p.0) != Some(review.partner)
            || self.give != review.give
            || self.take != review.take
            || self.message != review.message
        {
            return None;
        }
        self.begin_send(me, my_inv, partner_inv, already_in_flight)
    }
}

impl Inventory {
    pub(super) fn open_trade_give(&mut self, owner: SteamId, item: &InventoryItem, app: AppId) {
        if owner == 0 || app == 0 || item.context_id == 0 || item.asset_id == 0 || !item.tradable || item.amount == 0 || self.writes_locked() || self.sell.is_some() || self.trade.is_some() {
            return;
        }
        self.external_handoff = None;
        self.confirm_cancel = None;
        self.trade = Some(TradeDialog::give(owner, item, app));
    }

    pub(super) fn open_trade_take(&mut self, owner: SteamId, item: &InventoryItem, app: AppId, partner: SteamId, name: String) {
        if owner == 0 || partner == 0 || partner == owner || app == 0 || item.context_id == 0 || item.asset_id == 0 || !item.tradable || item.amount == 0 || self.writes_locked() || self.sell.is_some() || self.trade.is_some() {
            return;
        }
        self.external_handoff = None;
        self.confirm_cancel = None;
        self.trade = Some(TradeDialog::take(owner, item, app, partner, name));
    }

    pub(super) fn trade_dialog(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let already_in_flight = self.writes_locked();
        if self.trade.as_ref().is_some_and(|d| d.owner != ctx.state.steam_id || ctx.state.phase != client::state::Phase::LoggedIn) {
            self.trade = None;
            return;
        }
        if self.trade.as_ref().is_some_and(|d| !d.sending)
            && (ctx.state.inventory_access.is_none() || !ctx.state.online())
        {
            self.cancel_trade_draft();
            return;
        }
        let Some(d) = &mut self.trade else { return };
        let requested = &mut self.requested;
        let me = ctx.state.steam_id;
        if ctx.state.inventories.get(&(me, d.app, d.context)).is_some_and(|i| i.error.is_none()) {
            requested.remove(&(me, d.app, d.context));
        }
        if let Some((p, _, _)) = &d.partner {
            if ctx.state.inventories.get(&(*p, d.app, d.context)).is_some_and(|i| i.error.is_none()) {
                requested.remove(&(*p, d.app, d.context));
            }
        }
        let my_snaps = snapshot_side(ctx, (me, d.app, d.context));
        let partner_snaps = d.partner.as_ref().map(|(p, _, _)| snapshot_side(ctx, (*p, d.app, d.context)));
        let selected = (d.give.len(), d.take.len());
        if !d.reconcile(me, my_snaps.as_side(), partner_snaps.as_ref().map(SideSnap::as_side).unwrap_or(SideInventory::Loading)) {
            self.trade = None;
            return;
        }
        if selected != (d.give.len(), d.take.len()) {
            // An exchange must not become a gift after a failed or stale read.
            self.trade = None;
            ctx.toast(t!("Trade items changed. Review the offer again."));
            return;
        }
        // Both inventories of this game, loaded once (sharing `self.requested` with the main page).
        let load = |who: SteamId, app: AppId, context: u64, requested: &mut HashSet<(SteamId, AppId, u64)>, ctx: &mut Ctx| {
            if who != 0 && !ctx.state.inventories.contains_key(&(who, app, context)) && requested.insert((who, app, context)) {
                ctx.send(Command::LoadInventory { steam_id: who, app_id: app, context_id: context, language: i18n::language().steam_name().to_string() });
            }
        };
        load(me, d.app, d.context, requested, ctx);
        if let Some((p, _, _)) = &d.partner {
            load(*p, d.app, d.context, requested, ctx);
        }
        let mut close = false;
        let mut edit_offer = false;
        let mut confirm = false;
        let sending_before = d.sending;
        let partner_side = partner_snaps.as_ref().map(SideSnap::as_side).unwrap_or(SideInventory::Loading);
        if d.review.as_ref().is_some_and(|r| d.partner.as_ref().map(|p| p.0) != Some(r.partner)
            || d.give != r.give || d.take != r.take || d.message != r.message)
            || !d.can_send(me, my_snaps.as_side(), partner_side) {
            d.review = None;
        }
        // IDs alone do not prove the displayed names survived a metadata refresh.
        if d.review.as_ref().is_some_and(|r| {
            r.outgoing != d.item_labels(ctx, me, &r.give) || r.incoming != d.item_labels(ctx, r.partner, &r.take)
        }) {
            d.review = None;
            ctx.toast(t!("Trade items changed. Review the offer again."));
            return;
        }
        let mut retry_who: Option<SteamId> = None;
        let width = (ui.ctx().content_rect().width() - 80.0).clamp(360.0, 760.0);
        let modal = w::modal(ui.ctx(), egui::Id::unique(("trade-offer", d.edit_id, d.has_review()))).show(ui.ctx(), |ui| {
            ui.set_width(width);
            let sending = d.sending;
            ui.horizontal(|ui| {
                ui.label(w::text_bold(t!("New trade offer"), 18.0, t.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(!sending, |ui| {
                        if w::icon_button(ui, t, icons::X, t!("Close"), false, 0).clicked() {
                            close = true;
                        }
                    });
                });
            });
            ui.add_space(6.0);
            let Some((partner, name, _token)) = d.partner.clone() else {
                pick_partner(ui, t, ctx, d, me);
                return;
            };
            let name = partner_name(partner, &name);
            if let Some(review) = &d.review {
                ui.label(w::text_semibold(t!("Trading with {name}", name = name.clone()), 14.0, t.text));
                if name != format!("#{partner}") {
                    ui.label(w::text(format!("#{partner}"), 13.0, t.text_dim));
                }
                ui.label(w::text(format!("{} / {}", d.app, d.context), 13.0, t.text_dim));
                ui.add(egui::Label::new(w::text(t!("Steam may not ask for another confirmation. Check the details before submitting."), 13.0, t.away)).wrap());
                if review.take.is_empty() {
                    ui.label(w::text(t!("You will receive no items in return."), 13.0, t.danger));
                }
                egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                    for (rows, label) in [
                        (&review.outgoing, t!("You give ({n})", n = review.give.len())),
                        (&review.incoming, t!("You ask for ({n})", n = review.take.len())),
                    ] {
                        ui.label(w::text_semibold(label, 13.0, t.text));
                        for line in rows {
                            ui.label(w::text(line, 13.0, t.text_dim));
                        }
                    }
                    ui.label(w::text(&review.message, 13.0, t.text_dim));
                });
                let can_confirm = !sending && !already_in_flight && ctx.state.online() && ctx.state.inventory_access.is_some();
                ui.horizontal_wrapped(|ui| {
                    if !sending && w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Md).clicked() {
                        close = true;
                    }
                    if !sending {
                        edit_offer = w::button(ui, t, None, t!("Edit offer"), w::Kind::Secondary, w::Size::Md).clicked();
                    }
                    ui.add_enabled_ui(can_confirm, |ui| {
                        confirm = w::button(ui, t, Some(icons::SWAP), t!("Send trade offer"), w::Kind::Primary, w::Size::Md).clicked();
                    });
                });
                return;
            }
            let mut changed_partner = false;
            ui.horizontal(|ui| {
                ui.label(w::text(t!("Trading with {name}", name = name.clone()), 13.5, t.text_dim));
                ui.add_enabled_ui(!sending, |ui| {
                    if w::button(ui, t, None, t!("Change"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        d.clear_partner();
                        changed_partner = true;
                    }
                });
            });
            if changed_partner {
                return;
            }
            ui.add_space(8.0);
            let half = (width - 16.0) / 2.0;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                ui.vertical(|ui| {
                    ui.set_width(half);
                    w::caption(ui, t, &t!("You give ({n})", n = d.give.len()));
                    let retrying = requested.contains(&(me, d.app, d.context));
                    if item_grid(ui, t, ctx, (me, d.app, d.context), &mut d.give, half, "give", !sending, retrying) {
                        retry_who = Some(me);
                    }
                });
                ui.vertical(|ui| {
                    ui.set_width(half);
                    w::caption(ui, t, &t!("You ask for ({n})", n = d.take.len()));
                    let retrying = requested.contains(&(partner, d.app, d.context));
                    if item_grid(ui, t, ctx, (partner, d.app, d.context), &mut d.take, half, "take", !sending, retrying) {
                        retry_who = Some(partner);
                    }
                });
            });
            ui.add_space(10.0);
            ui.add_enabled_ui(!sending, |ui| {
                ui.add(egui::TextEdit::singleline(&mut d.message).id_salt(("offer-message", d.edit_id)).hint_text(t!("Message (optional)")).desired_width(f32::INFINITY).char_limit(128).margin(vec2(10.0, 8.0)));
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let ready = ctx.state.inventory_access.is_some() && !already_in_flight
                    && d.can_send(me, my_snaps.as_side(), partner_side);
                let label = if sending { t!("Sending…") } else { t!("Review trade offer") };
                if ui.add_enabled_ui(ready, |ui| w::button(ui, t, Some(icons::SWAP), label, w::Kind::Primary, w::Size::Md)).inner.clicked() {
                    let outgoing = d.item_labels(ctx, me, &d.give);
                    let incoming = d.item_labels(ctx, partner, &d.take);
                    d.enter_review(ui.ctx().cumulative_frame_nr(), me, my_snaps.as_side(), partner_side, outgoing, incoming);
                }
            });
        });
        if let Some(who) = retry_who {
            if who != 0 && requested.insert((who, d.app, d.context)) {
                ctx.send(Command::LoadInventory { steam_id: who, app_id: d.app, context_id: d.context, language: i18n::language().steam_name().to_string() });
            }
        }
        if !sending_before && (close || modal.should_close() || super::market::review_interrupted(ui)) {
            self.cancel_trade_draft();
        } else if edit_offer && !sending_before {
            // Return to this draft without retaining its approval.
            d.cancel_review();
        } else if confirm
            && let Some(ticket) = ctx.state.inventory_access.clone()
            && let Some((partner, token, message, give, take)) = d.confirm_review(
                ui.ctx().cumulative_frame_nr(),
                false,
                ctx.state.online(),
                true,
                already_in_flight,
                me,
                my_snaps.as_side(),
                partner_side,
            )
        {
            self.pending_trade = Some((partner, Instant::now()));
            ctx.send(Command::SendTradeOffer { ticket, partner, token, message, give, take });
        }
    }

    pub(super) fn trade_sent(&mut self, ctx: &mut Ctx, partner: SteamId, result: &Result<model::TradeOfferSent, String>) {
        if !self.pending_trade.is_some_and(|(p, _)| p == partner) {
            return;
        }
        self.pending_trade = None;
        self.trade = None;
        match result {
            Ok(r) if r.needs_confirmation => ctx.toast(t!("Steam requires confirmation. Check your Steam app or email.")),
            Ok(_) => ctx.toast(t!("Trade offer sent")),
            Err(_) => self.unknown_result(),
        }
    }
}

// One unit per selected asset. Inventory rows may repeat or lack a name.
fn review_lines(picked: &BTreeSet<u64>, context: u64, items: &[InventoryItem]) -> Vec<String> {
    if picked.is_empty() { return Vec::new(); }
    let mut names = std::collections::BTreeMap::new();
    for i in items.iter().filter(|i| i.context_id == context && i.tradable && i.amount > 0 && picked.contains(&i.asset_id)) {
        let name = i.name.trim();
        names.entry(i.asset_id).and_modify(|old| {
            if *old != name { *old = ""; }
        }).or_insert(name);
    }
    picked.iter().map(|id| match names.get(id) {
        Some(name) if !name.is_empty() => format!("1 × {name}  #{id}"),
        _ => format!("1 × #{id}"),
    }).collect()
}

#[test]
fn review_counts_assets_not_inventory_rows() {
    let item = |asset_id, name: &str| InventoryItem {
        asset_id, context_id: 2, name: name.into(), amount: 8, tradable: true, ..Default::default()
    };
    let picked = BTreeSet::from([7, 9, 11]);
    let rows = [item(7, "蓝"), item(7, "蓝"), item(9, "甲"), item(9, "乙"), item(11, " ")];
    assert_eq!(review_lines(&picked, 2, &rows), ["1 × 蓝  #7", "1 × #9", "1 × #11"]);
}

/// Friends to trade with, or a trade URL for anyone else.
// A persona can arrive after the relationship, or share its name with another friend.
fn partner_name(id: SteamId, name: &str) -> String {
    let name = name.trim();
    if name.is_empty() { format!("#{id}") } else { name.to_owned() }
}

fn partner_matches(id: SteamId, name: &str, query: &str) -> bool {
    if let Some(number) = query.strip_prefix('#')
        && !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
    {
        return number == id.to_string();
    }
    query.is_empty() || name.to_lowercase().contains(query) || query == id.to_string()
}

#[test]
fn exact_partner_number_cannot_match_another_display_name() {
    assert!(!partner_matches(88, "#42", "#42"));
    assert!(partner_matches(42, "", "#42"));
    assert!(partner_matches(88, "#昵称", "#昵称"));
}

#[cfg(test)]
mod trade_write_tests {
    use super::*;

    #[test]
    fn preview_expires_on_logout_or_switch_even_if_original_owner_returns() {
        let item = InventoryItem { asset_id: 10, context_id: 2, amount: 1, tradable: true, ..Default::default() };
        let snapshot = [super::super::ItemSnapshot::from_item(&item)];
        let mine = SideInventory::Loaded(&snapshot);
        let theirs = SideInventory::Loaded(&[]);
        for changed in [0, 12] {
            let mut draft = TradeDialog::give(7, &item, 730);
            assert!(draft.set_partner(9, "Fixture".into(), None));
            assert!(draft.enter_review(1, 7, mine, theirs, vec!["Fixture #10".into()], vec![]));
            assert!(!draft.is_sending());
            assert!(!draft.reconcile(changed, mine, theirs));
            assert!(!draft.has_review());
            assert!(draft.confirm_review(2, false, true, true, false, 7, mine, theirs).is_none());
            assert!(!draft.enter_review(3, 7, mine, theirs, vec![], vec![]));
            assert!(!draft.is_sending());
        }
    }

    #[test]
    fn trade_review_cancel_and_duplicate_submit_safety() {
        let item = InventoryItem { asset_id: 10, context_id: 2, name: "Hat".into(), amount: 1, tradable: true, ..Default::default() };
        let snap = [super::super::ItemSnapshot::from_item(&item)];
        let my_inv = SideInventory::Loaded(&snap);
        let partner_inv = SideInventory::Loaded(&[]);

        let mut dialog = TradeDialog::give(7, &item, 730);
        assert!(dialog.set_partner(9, "Friend".into(), None));
        assert!(dialog.enter_review(10, 7, my_inv, partner_inv, vec!["1 × Hat  #10".into()], vec![]));
        assert!(dialog.has_review());

        // Same-frame confirmation is rejected and disarms the review.
        assert!(dialog.confirm_review(10, false, true, true, false, 7, my_inv, partner_inv).is_none());
        assert!(!dialog.has_review());
        assert!(!dialog.is_sending());

        // Canceling or going offline during review never submits.
        assert!(dialog.enter_review(11, 7, my_inv, partner_inv, vec!["1 × Hat  #10".into()], vec![]));
        assert!(dialog.confirm_review(12, true, true, true, false, 7, my_inv, partner_inv).is_none());
        assert!(!dialog.has_review());
        assert!(!dialog.is_sending());

        assert!(dialog.enter_review(13, 7, my_inv, partner_inv, vec!["1 × Hat  #10".into()], vec![]));
        assert!(dialog.confirm_review(14, false, false, true, false, 7, my_inv, partner_inv).is_none());
        assert!(!dialog.has_review());
        assert!(!dialog.is_sending());

        // Confirmed send is single-use; duplicate submits and re-reviews are blocked.
        assert!(dialog.enter_review(15, 7, my_inv, partner_inv, vec!["1 × Hat  #10".into()], vec![]));
        let sent = dialog.confirm_review(16, false, true, true, false, 7, my_inv, partner_inv);
        assert!(sent.is_some());
        assert!(dialog.is_sending());
        assert!(dialog.confirm_review(17, false, true, true, false, 7, my_inv, partner_inv).is_none());
        assert!(!dialog.enter_review(18, 7, my_inv, partner_inv, vec!["1 × Hat  #10".into()], vec![]));
    }
}

fn pick_partner(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, d: &mut TradeDialog, me: SteamId) {
    ui.label(w::text(t!("Who do you want to trade with?"), 13.5, t.text_dim));
    ui.add_space(6.0);
    w::search(ui, t, &mut d.search, t!("Search friends"), ui.available_width());
    ui.add_space(6.0);
    let q = d.search.trim().to_lowercase();
    let friends: Vec<_> = ctx
        .state
        .friend_list()
        .into_iter()
        .filter(|f| f.steam_id != 0 && f.steam_id != me && partner_matches(f.steam_id, &f.name, &q))
        .collect();
    egui::ScrollArea::vertical().id_salt("trade-friends").max_height(300.0).show(ui, |ui| {
        if friends.is_empty() {
            ui.label(w::text(t!("No friends match."), 13.0, t.text_faint));
        }
        for f in &friends {
            // The order of online friends may change between press and release.
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
            let resp = ui.interact(r, ui.make_persistent_id(("trade-friend", d.edit_id, f.steam_id)), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(r, t.corner_small(), t.surface_hover);
            }
            let av = Rect::from_min_size(r.min + vec2(6.0, 6.0), vec2(28.0, 28.0));
            w::image_or_skeleton(ui, t, av, &art::avatar(f.avatar_hash.as_deref()), CornerRadius::same(4));
            let name = partner_name(f.steam_id, &f.name);
            let x = av.right() + 10.0;
            let painter = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
            let id = format!("#{}", f.steam_id);
            if name != id {
                painter.text(pos2(x, r.top() + 10.0), Align2::LEFT_CENTER, &name, w::font_medium(13.5), t.text);
                painter.text(pos2(x, r.bottom() - 11.0), Align2::LEFT_CENTER, id, w::font_medium(12.0), t.text_dim);
            } else {
                painter.text(pos2(x, r.center().y), Align2::LEFT_CENTER, &name, w::font_medium(13.5), t.text);
            }
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                d.set_partner(f.steam_id, name, None);
            }
        }
    });
    ui.add_space(10.0);
    ui.label(w::text(t!("Not friends? Paste their trade URL:"), 12.5, t.text_dim));
    ui.horizontal(|ui| {
        let r = ui.add(egui::TextEdit::singleline(&mut d.url).id_salt(("offer-url", d.edit_id)).hint_text("https://steamcommunity.com/tradeoffer/new/?partner=…&token=…").desired_width(ui.available_width() - 90.0).margin(vec2(10.0, 7.0)));
        if r.changed() {
            d.url_error = false;
        }
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if w::button(ui, t, None, t!("Use"), w::Kind::Secondary, w::Size::Sm).clicked() || enter {
            match model::parse_trade_url(d.url.trim()) {
                Some((id, token)) => {
                    let name = ctx.state.personas.get(&id).map(|p| p.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| id.to_string());
                    if !d.set_partner(id, name, token) {
                        d.url_error = true;
                    }
                }
                None => d.url_error = true,
            }
        }
    });
    if d.url_error {
        ui.label(w::text(t!("That isn't a trade URL. Find yours on Steam under Inventory › Trade Offers › Who can send me Trade Offers."), 12.0, t.danger));
    }
}

/// An inventory's tradable items as small tiles; clicking one puts it in
/// the offer or takes it out. Returns `true` if the user requested a retry.
#[allow(clippy::too_many_arguments)]
fn item_grid(ui: &mut Ui, t: &Theme, ctx: &Ctx, key: (SteamId, AppId, u64), picked: &mut BTreeSet<u64>, width: f32, salt: &str, editable: bool, retrying: bool) -> bool {
    let Some(inv) = ctx.state.inventories.get(&key) else {
        w::loading(ui, t, t!("Loading items…"));
        return false;
    };
    if let Some(e) = &inv.error {
        let text = if e == "private" { t!("This inventory is private.").to_string() } else { i18n::tr_dyn(e) };
        ui.label(w::text(text, 12.5, t.danger));
        if e != "private" {
            return ui
                .add_enabled_ui(!retrying, |ui| w::button(ui, t, Some(icons::REFRESH), t!("Try again"), w::Kind::Ghost, w::Size::Sm))
                .inner
                .clicked();
        }
        return false;
    }
    let items: Vec<&InventoryItem> = inv.items.iter().filter(|i| i.tradable && i.amount > 0 && i.context_id == key.2).collect();
    if items.is_empty() {
        ui.label(w::text(t!("No tradable items in this game."), 12.5, t.text_faint));
        return false;
    }
    let tile = 58.0;
    egui::ScrollArea::vertical().id_salt(("trade-grid", salt, key)).max_height(280.0).show(ui, |ui| {
        ui.set_width(width);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            // Picked ones first, so the offer is easy to read.
            let mut sorted = items.clone();
            sorted.sort_by_key(|i| !picked.contains(&i.asset_id));
            for item in sorted {
                let on = picked.contains(&item.asset_id);
                let (r, _) = ui.allocate_exact_size(vec2(tile, tile), Sense::hover());
                let resp = ui.interact(r, ui.make_persistent_id(("trade-asset", salt, key, item.asset_id)), Sense::click());
                let bg = hex(item.background.as_deref()).map(|c| w::mix(t.raised, c, 0.3)).unwrap_or(t.raised);
                ui.painter().rect_filled(r, t.corner_small(), bg);
                if !w::paint_contain(ui, r.shrink(4.0), &art::econ(&item.icon, 96), Align2::CENTER_CENTER) {
                    w::skeleton(ui, t, r.shrink(4.0), t.corner_small());
                }
                let edge = if on { t.accent } else if resp.hovered() { t.text_dim } else { super::rarity_color(item).unwrap_or(t.border) };
                ui.painter().rect_stroke(r, t.corner_small(), Stroke::new(if on { 2.0 } else { 1.0 }, edge), egui::StrokeKind::Inside);
                if on {
                    ui.painter().text(r.right_top() + vec2(-4.0, 3.0), Align2::RIGHT_TOP, icons::CHECK, w::font_bold(13.0), t.accent);
                }
                if resp.on_hover_text(&item.name).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && editable {
                    if on {
                        picked.remove(&item.asset_id);
                    } else {
                        picked.insert(item.asset_id);
                    }
                }
            }
        });
    });
    false
}
