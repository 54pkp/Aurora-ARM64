//! One confirmed operation per connection ticket. Futures stay inside the
//! online loop. A retired login cannot start a queued operation on the next one.
use super::{Command, Event, Link, Sink, SteamId};
use std::{future::Future, pin::Pin, sync::{Arc, Weak}};

#[derive(Default)]
pub(super) struct Scope {
    ticket: Option<Arc<()>>,
    wallet: Arc<()>,
    work: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl Scope {
    pub(super) fn ready(&mut self, owner: SteamId, sink: &Sink) {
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
            Command::SendTradeOffer { ticket, .. } | Command::CancelListing { ticket, .. }
            | Command::CancelBuyOrder { ticket, .. } => ticket,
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
