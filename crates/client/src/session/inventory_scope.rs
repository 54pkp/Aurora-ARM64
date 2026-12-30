//! One confirmed operation per connection ticket. Futures stay inside the
//! online loop. A retired login cannot start a queued operation on the next one.
use super::{Command, Event, Link, Sink, SteamId};
use std::{future::Future, pin::Pin, sync::{Arc, Weak}};

#[derive(Default)]
pub(super) struct Scope {
    owner: SteamId,
    ticket: Option<Arc<()>>,
    wallet: Arc<()>,
    work: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl Scope {
    /// Compare the already-issued read witness without consuming the inventory ticket.
    pub(super) fn matches_read_key(&self, owner: SteamId, key: &Weak<()>) -> bool {
        owner != 0 && self.owner == owner
            && self.ticket.as_ref().is_some_and(|ticket| key.ptr_eq(&Arc::downgrade(ticket)))
    }

    pub(super) fn ready(&mut self, owner: SteamId, sink: &Sink) {
        if self.owner != owner {
            // Retire the previous identity, even during the online -> signed-out gap.
            // Do not drop/replay a POST already in flight.
            self.ticket = None;
            self.wallet = Arc::new(());
            self.owner = owner;
        }
        if owner == 0 || self.work.is_some() {
            return;
        }
        let key = Arc::new(());
        self.ticket = Some(key.clone());
        sink(Event::InventoryAccess { owner, key });
    }

    pub(super) fn wallet_changed(&mut self, owner: SteamId, sink: &Sink) {
        // Invalidate a sale waiting for web authentication, even A -> B -> A.
        // Do not cancel or replay a POST already submitted to Steam.
        self.wallet = Arc::new(());
        self.ready(owner, sink);
    }

    pub(super) fn rejects(&self, cmd: &Command, link: Link, currency: Option<i32>) -> bool {
        let key = match cmd {
            Command::SellItem { ticket, currency: expected, app_id, context_id, asset_id, amount, receive } => {
                if currency != Some(*expected) || !crate::market::known_currency(*expected)
                    || *app_id == 0 || *context_id == 0 || *asset_id == 0 || *amount == 0 || *receive == 0 {
                    return true;
                }
                ticket
            }
            Command::SendTradeOffer { ticket, partner, give, take, .. } => {
                if *partner == 0 || *partner == self.owner || (give.is_empty() && take.is_empty()) {
                    return true;
                }
                ticket
            }
            Command::CancelListing { listing_id: 0, .. } | Command::CancelBuyOrder { order_id: 0, .. } => return true,
            Command::CancelListing { ticket, .. } | Command::CancelBuyOrder { ticket, .. } => ticket,
            _ => return false,
        };
        link != Link::Online || !self.ticket.as_ref().is_some_and(|k| Arc::ptr_eq(k, key))
    }

    pub(super) fn wallet(&self) -> Weak<()> {
        Arc::downgrade(&self.wallet)
    }

    pub(super) fn start(&mut self, f: impl Future<Output = ()> + Send + 'static) {
        if self.ticket.take().is_some() {
            self.work = Some(Box::pin(f));
        }
    }

    pub(super) async fn next(&mut self) {
        if let Some(work) = &mut self.work {
            work.await;
            self.work = None;
        } else {
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::{Context, Waker};

    #[test]
    fn m29i_family_settings_read_compares_without_consuming_ticket() {
        let mut scope = Scope::default();
        let sink: Sink = Arc::new(|_| {});
        scope.ready(7, &sink);
        let old = Arc::downgrade(scope.ticket.as_ref().unwrap());
        assert!(scope.matches_read_key(7, &old));
        assert!(scope.matches_read_key(7, &old));
        assert!(!scope.matches_read_key(8, &old));
        scope.ready(7, &sink);
        assert!(!scope.matches_read_key(7, &old));
        let next = Arc::downgrade(scope.ticket.as_ref().unwrap());
        assert!(scope.matches_read_key(7, &next));
        scope.ready(0, &sink);
        assert!(!scope.matches_read_key(7, &next));
    }

    #[test]
    fn wave9b_noop_offers_and_signed_out_tickets_cannot_start_work() {
        let sink: Sink = Arc::new(|_| {});
        let mut s = Scope::default();
        s.ready(7, &sink);
        let ticket = s.ticket.as_ref().unwrap().clone();
        let previous_wallet = s.wallet();
        let empty = Command::SendTradeOffer { ticket: ticket.clone(), partner: 8, token: None,
            message: String::new(), give: vec![], take: vec![] };
        assert!(s.rejects(&empty, Link::Online, Some(1)));
        assert!(s.rejects(&Command::CancelListing { ticket: ticket.clone(), listing_id: 0 }, Link::Online, None));
        let valid = Command::CancelBuyOrder { ticket, order_id: 8 };
        s.ready(0, &sink);
        assert!(previous_wallet.upgrade().is_none());
        assert!(s.rejects(&valid, Link::Online, Some(1)));
        s.ready(8, &sink);
        assert!(s.rejects(&valid, Link::Online, Some(1)));
        assert!(s.work.is_none());
    }

    #[test]
    fn wave9b_fee_retry_reads_only_the_exact_current_quote() {
        let mut state = crate::State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::Wallet { currency: 1, balance: 0, pending: 0 });
        let quote = |fee_rules| Event::MarketPrice {
            app_id: 51, hash_name: "fixture".into(), full: true,
            result: Ok(model::MarketPrice { currency: 1, fee_rules, ..Default::default() }),
        };
        state.apply(&quote(None));
        assert!(state.market_fee_rules(51, "fixture").is_none());
        state.apply(&quote(Some(Default::default()))); // synthetic read result, no write command
        assert!(state.market_fee_rules(51, "fixture").is_some());
        assert!(state.market_fee_rules(52, "fixture").is_none());
        state.apply(&Event::Wallet { currency: 23, balance: 0, pending: 0 });
        assert!(state.market_fee_rules(51, "fixture").is_none());
    }

    #[test]
    fn inventory_write_ticket_only_once_even_after_an_uncertain_reply() {
        let sink: Sink = Arc::new(|_| {});
        let mut s = Scope::default();
        s.ready(7, &sink);
        let request = Command::CancelListing { listing_id: 4, ticket: s.ticket.clone().unwrap() };
        assert!(s.rejects(&request, Link::Offline, None));
        assert!(!s.rejects(&request, Link::Online, None));
        s.start(async {});
        assert!(s.rejects(&request, Link::Online, None));
        assert!(std::pin::pin!(s.next()).poll(&mut Context::from_waker(Waker::noop())).is_ready());
        s.ready(7, &sink);
        assert!(s.rejects(&request, Link::Online, None));
        s.ready(8, &sink);
        assert!(s.rejects(&request, Link::Online, None));
    }

    #[test]
    fn inventory_write_sale_cannot_survive_wallet_replacement() {
        let sink: Sink = Arc::new(|_| {});
        let mut s = Scope::default();
        s.ready(7, &sink);
        let sale = Command::SellItem { ticket: s.ticket.clone().unwrap(), currency: 23,
            app_id: 1, context_id: 2, asset_id: 3, amount: 1, receive: 4 };
        assert!(s.rejects(&sale, Link::Online, None));
        assert!(s.rejects(&sale, Link::Online, Some(1)));
        assert!(!s.rejects(&sale, Link::Online, Some(23)));
        let waiting = s.wallet();
        s.start(std::future::pending());
        s.wallet_changed(7, &sink);
        s.wallet_changed(7, &sink);
        assert!(waiting.upgrade().is_none());
        assert!(s.ticket.is_none());
        assert!(s.rejects(&sale, Link::Online, Some(23)));
        s = Scope::default();
        s.ready(7, &sink);
        assert!(s.rejects(&sale, Link::Online, Some(23)));
    }
}
