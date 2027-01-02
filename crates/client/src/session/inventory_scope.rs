//! One confirmed operation per connection ticket. Futures stay inside the
//! online loop. A retired login cannot start a queued operation on the next one.
use super::{Command, Event, Link, Sink, SteamId};
use std::{future::Future, pin::Pin, sync::{Arc, Weak}};

/// Identity of a currency-independent inventory read. The viewer/login is
/// implicit in the owning transport's Reads, not in the inventory owner's ID.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum ReadKey {
    Items(SteamId, super::AppId, u64),
    Directory(SteamId),
}

type ReadTurns = std::sync::Mutex<std::collections::HashMap<ReadKey, Arc<()>>>;

#[derive(Default)]
pub(super) struct Reads(Arc<ReadTurns>);

pub(super) struct ReadTurn {
    turns: Arc<ReadTurns>,
    key: ReadKey,
    token: Arc<()>,
}

impl Reads {
    pub(super) fn begin(&self, key: ReadKey, started: impl FnOnce()) -> Option<ReadTurn> {
        let mut turns = self.0.lock().ok()?;
        let token = Arc::new(());
        turns.insert(key, token.clone());
        // The sink synchronously enqueues. Serialize this marker with every
        // completion so an old callback cannot appear after a newer begin.
        started();
        Some(ReadTurn { turns: self.0.clone(), key, token })
    }

    pub(super) fn retire(&self) {
        // No I/O or await under this lock, just turn changes and enqueue.
        if let Ok(mut turns) = self.0.lock() {
            turns.clear();
        }
    }
}

impl Drop for Reads {
    fn drop(&mut self) {
        self.retire();
    }
}

impl ReadTurn {
    pub(super) fn publish(self, complete: impl FnOnce()) -> bool {
        let Ok(mut turns) = self.turns.lock() else { return false };
        if !turns.get(&self.key).is_some_and(|current| Arc::ptr_eq(current, &self.token)) {
            return false;
        }
        turns.remove(&self.key);
        complete();
        true
    }
}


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
    fn m44g_inventory_read_turns_keep_each_context_and_drop_superseded_results() {
        use std::cell::RefCell;

        let reads = Reads::default();
        let a = ReadKey::Items(7, 51, 2);
        let b = ReadKey::Items(7, 51, 8);
        let c = ReadKey::Items(7, 52, 2);
        let directory = ReadKey::Directory(7);
        let visible = RefCell::new(Vec::new());
        let old = reads.begin(a, || visible.borrow_mut().push("A loading")).unwrap();
        let other_context = reads.begin(b, || visible.borrow_mut().push("B loading")).unwrap();
        let other_game = reads.begin(c, || visible.borrow_mut().push("C loading")).unwrap();
        let list = reads.begin(directory, || visible.borrow_mut().push("directory loading")).unwrap();
        let current = reads.begin(a, || visible.borrow_mut().push("A refreshing")).unwrap();

        assert!(other_context.publish(|| visible.borrow_mut().push("B empty")));
        assert!(other_game.publish(|| visible.borrow_mut().push("C rows")));
        assert!(!old.publish(|| visible.borrow_mut().push("stale A empty")));
        assert!(current.publish(|| visible.borrow_mut().push("A rows")));
        assert!(list.publish(|| visible.borrow_mut().push("directory empty")));
        assert_eq!(
            visible.into_inner(),
            ["A loading", "B loading", "C loading", "directory loading", "A refreshing",
             "B empty", "C rows", "A rows", "directory empty"],
        );
    }

    #[test]
    fn m46t_same_owner_quick_switch_isolates_timeout_stale_reply_and_recovery() {
        use std::cell::RefCell;

        let owner = 7;
        let state = RefCell::new(crate::State::default());
        state.borrow_mut().apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.borrow_mut().apply(&Event::Link(Link::Online));
        let reads = Reads::default();
        let begin = |app_id, context_id| {
            reads.begin(ReadKey::Items(owner, app_id, context_id), || {
                state.borrow_mut().apply(&Event::InventoryReadStarted { steam_id: owner, app_id, context_id });
            }).unwrap()
        };
        let finish = |turn: ReadTurn, app_id, context_id, asset_id, error: Option<&str>| {
            let items = if asset_id == 0 { Vec::new() } else {
                vec![model::InventoryItem { asset_id, context_id, amount: 1, ..Default::default() }]
            };
            turn.publish(|| state.borrow_mut().apply(&Event::Inventory(model::Inventory {
                steam_id: owner, app_id, context_id, total: items.len() as u32,
                items, error: error.map(str::to_owned), ..Default::default()
            })))
        };
        let refreshing = |app_id, context_id| state.borrow().inventory_refreshing(owner, app_id, context_id);
        let assert_rows = |app_id, context_id, asset_id| {
            let state = state.borrow();
            assert!(!state.inventory_refreshing(owner, app_id, context_id));
            let inv = state.inventories.get(&(owner, app_id, context_id)).unwrap();
            assert_eq!((inv.steam_id, inv.app_id, inv.context_id), (owner, app_id, context_id));
            assert!(inv.error.is_none());
            assert_eq!(inv.total, 1);
            assert_eq!(inv.items.len(), 1);
            assert_eq!(inv.items[0].asset_id, asset_id);
        };

        let stale_a = begin(51, 2);
        let context_b = begin(51, 8);
        let game_c = begin(52, 2);
        let current_a = begin(51, 2);
        assert!(finish(context_b, 51, 8, 801, None));
        assert_rows(51, 8, 801);

        assert!(finish(current_a, 51, 2, 0, Some("timeout")));
        assert!(!refreshing(51, 2));
        assert_eq!(state.borrow().inventories.get(&(owner, 51, 2)).unwrap().error.as_deref(), Some("timeout"));
        assert!(refreshing(52, 2));
        assert_rows(51, 8, 801);

        let retry_a = begin(51, 2);
        assert!(!finish(stale_a, 51, 2, 0, None));
        assert!(refreshing(51, 2));
        assert!(refreshing(52, 2));
        assert_rows(51, 8, 801);
        assert!(finish(game_c, 52, 2, 202, None));
        assert_rows(52, 2, 202);

        // Returning after the error accepts the new read, not the stale empty result.
        assert!(finish(retry_a, 51, 2, 201, None));
        assert_rows(51, 2, 201);
        assert_rows(51, 8, 801);
        assert_rows(52, 2, 202);

        // Cancelling/retiring a read suppresses its completion, even for the same key.
        let abandoned = begin(52, 2);
        reads.retire();
        state.borrow_mut().apply(&Event::Link(Link::Offline));
        assert!(!refreshing(52, 2));
        state.borrow_mut().apply(&Event::Link(Link::Online));
        let reopened = begin(52, 2);
        assert!(!finish(abandoned, 52, 2, 0, None));
        assert!(refreshing(52, 2));
        assert!(finish(reopened, 52, 2, 203, None));
        assert_rows(52, 2, 203);
    }



    #[test]
    fn m54w_switch_and_return_keep_reused_asset_payloads_and_confirmed_empty_scoped() {
        use std::cell::RefCell;

        let owner = 7;
        let state = RefCell::new(crate::State::default());
        state.borrow_mut().apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.borrow_mut().apply(&Event::Link(Link::Online));
        let reads = Reads::default();
        let begin = |app_id, context_id| {
            reads.begin(ReadKey::Items(owner, app_id, context_id), || {
                state.borrow_mut().apply(&Event::InventoryReadStarted { steam_id: owner, app_id, context_id });
            }).unwrap()
        };
        let finish = |turn: ReadTurn, app_id, context_id, row: Option<(u64, u64, &str, &str)>| {
            let items: Vec<_> = row.into_iter().map(|(class_id, amount, name, detail)| model::InventoryItem {
                asset_id: 91,
                context_id,
                class_id,
                amount,
                name: name.into(),
                description: vec![(detail.into(), None)],
                ..Default::default()
            }).collect();
            turn.publish(|| state.borrow_mut().apply(&Event::Inventory(model::Inventory {
                steam_id: owner, app_id, context_id, total: items.len() as u32, items, ..Default::default()
            })))
        };
        let assert_row = |app_id, context_id, expected: (u64, u64, &str, &str)| {
            let state = state.borrow();
            let inv = state.inventories.get(&(owner, app_id, context_id)).unwrap();
            assert!(!state.inventory_refreshing(owner, app_id, context_id));
            assert_eq!((inv.steam_id, inv.app_id, inv.context_id), (owner, app_id, context_id));
            assert!(inv.error.is_none());
            assert_eq!((inv.total, inv.items.len()), (1, 1));
            let item = &inv.items[0];
            assert_eq!((item.asset_id, item.context_id), (91, context_id));
            assert_eq!((item.class_id, item.amount, item.name.as_str(), item.description[0].0.as_str()), expected);
        };

        let initial = (10, 2, "A first", "A detail");
        let b = (20, 5, "B same game", "B detail");
        let c = (30, 7, "C other game", "C detail");
        assert!(finish(begin(51, 2), 51, 2, Some(initial)));
        assert_row(51, 2, initial);
        let abandoned_a = begin(51, 2);
        let b_turn = begin(51, 8);
        let c_turn = begin(52, 2);
        let return_a = begin(51, 2);
        assert!(finish(c_turn, 52, 2, Some(c)));
        assert!(finish(b_turn, 51, 8, Some(b)));
        assert!(!finish(abandoned_a, 51, 2, Some((99, 99, "old A", "old detail"))));
        {
            let state = state.borrow();
            assert!(state.inventory_refreshing(owner, 51, 2));
            assert_eq!(state.inventories.get(&(owner, 51, 2)).unwrap().items[0].name, initial.2);
        }

        assert!(finish(return_a, 51, 2, None));
        {
            let state = state.borrow();
            assert!(!state.inventory_refreshing(owner, 51, 2));
            let empty = state.inventories.get(&(owner, 51, 2)).unwrap();
            assert_eq!((empty.steam_id, empty.app_id, empty.context_id), (owner, 51, 2));
            assert!(empty.error.is_none() && empty.total == 0 && empty.items.is_empty());
        }
        assert_row(51, 8, b);
        assert_row(52, 2, c);
    }

    #[test]
    fn m44g_inventory_read_turns_retire_across_offline_and_same_viewer_reconnect() {
        let key = ReadKey::Items(7, 51, 2);
        let reads = Reads::default();
        let offline = reads.begin(key, || {}).unwrap();
        let directory = reads.begin(ReadKey::Directory(7), || {}).unwrap();
        reads.retire();
        let old_login = reads.begin(key, || {}).unwrap();
        assert!(!offline.publish(|| panic!("retired transport delivered to a reused key")));
        assert!(!directory.publish(|| panic!("retired directory delivered")));
        drop(reads);
        let new_reads = Reads::default();
        let new_login = new_reads.begin(key, || {}).unwrap();
        assert!(!old_login.publish(|| panic!("previous login delivered to the same viewer")));
        assert!(new_login.publish(|| {}));
    }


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
