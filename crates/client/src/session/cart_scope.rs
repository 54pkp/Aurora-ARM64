//! Cart replies stay inside one connected session. A new connection has no
//! pending operation and cannot consume a ticket issued for an earlier cart.
//! Every transaction pre-confirmation defaults to Cancel, drops on disconnect
//! or account/currency change, and never fires on cancel.
use crate::{CartStatus as Status, Event, Link, Sink};
use model::SteamId;
use std::{future::Future, pin::Pin, sync::Arc};

pub(super) type Reply = Result<Vec<model::CartLine>, ()>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransactionKind {
    Cart,
    Purchase,
    Wallet,
    Gift,
    Refund,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Decision {
    #[default]
    Cancel,
    Confirm,
}

impl Decision {
    pub(super) fn from_buttons(confirm: bool, cancel: bool) -> Self {
        if confirm && !cancel {
            Self::Confirm
        } else {
            Self::Cancel
        }
    }
}

#[derive(Clone)]
pub(super) struct PreConfirm {
    kind: TransactionKind,
    owner: SteamId,
    ticket: Arc<()>,
    currency: Option<i32>,
    prompt: Arc<()>,
    default_decision: Decision,
}

impl PreConfirm {
    pub(super) fn open(
        kind: TransactionKind,
        owner: SteamId,
        link: Link,
        ticket: Arc<()>,
        currency: Option<i32>,
    ) -> Option<Self> {
        // Editing a cart can be currency-independent; a priced confirmation cannot.
        // An unknown wallet is not evidence for a quote, even when None == None.
        if owner == 0 || link != Link::Online
            || (kind != TransactionKind::Cart && !currency.is_some_and(crate::market::known_currency))
        {
            return None;
        }
        Some(Self {
            kind,
            owner,
            ticket,
            currency,
            prompt: Arc::new(()),
            default_decision: Decision::default(),
        })
    }

    pub(super) fn default_decision(&self) -> Decision {
        self.default_decision
    }

    pub(super) fn resolve(
        pending: &mut Option<Self>,
        owner: SteamId,
        link: Link,
        live_ticket: Option<&Arc<()>>,
        currency: Option<i32>,
        confirm: bool,
        cancel: bool,
    ) -> Option<TransactionKind> {
        let req = pending.take()?;
        let session_live = owner != 0
            && owner == req.owner
            && link == Link::Online
            && currency == req.currency
            && live_ticket.is_some_and(|live| Arc::ptr_eq(live, &req.ticket));
        let decision = Decision::from_buttons(confirm, cancel);
        if cancel || !session_live {
            return None;
        }
        if decision == Decision::Confirm {
            Some(req.kind)
        } else {
            // Default stays Cancel: keep armed while untouched, never firing a transaction.
            *pending = Some(req);
            None
        }
    }
}

#[derive(Default)]
pub(super) struct Scope {
    status: Status,
    // A read failure cannot settle a previous edit whose outcome is unknown.
    checking_edit: bool,
    preconfirm: Option<PreConfirm>,
    pub(super) pending: Option<Pin<Box<dyn Future<Output = Reply> + Send>>>,
}

impl Scope {
    fn publish(&mut self, status: Status, sink: &Sink) {
        self.status = status.clone();
        sink(Event::CartStatus(status));
    }

    pub(super) fn connected(&mut self, sink: &Sink) {
        self.pending = None;
        self.checking_edit = false;
        self.preconfirm = None;
        self.publish(Status::Initial(Arc::new(())), sink);
    }

    pub(super) fn begin(&mut self, link: Link, ticket: &Arc<()>, edit: bool, sink: &Sink) -> bool {
        if link != Link::Online {
            self.preconfirm = None;
            return false;
        }
        let current = match &self.status {
            Status::Ready(key) => key,
            Status::Initial(key) | Status::Failed(key) | Status::Unconfirmed(key) if !edit => key,
            _ => return false,
        };
        if self.pending.is_some() || !Arc::ptr_eq(ticket, current) {
            return false;
        }
        self.preconfirm = None;
        self.checking_edit = matches!(self.status, Status::Unconfirmed(_));
        self.publish(if edit { Status::Updating } else { Status::Loading }, sink);
        true
    }

    pub(super) fn begin_preconfirm(
        &mut self,
        kind: TransactionKind,
        owner: SteamId,
        link: Link,
        ticket: &Arc<()>,
        currency: Option<i32>,
    ) -> bool {
        let Status::Ready(current) = &self.status else {
            self.preconfirm = None;
            return false;
        };
        if link != Link::Online || owner == 0 || self.pending.is_some() {
            self.preconfirm = None;
            return false;
        }
        // A delayed open from a retired cart must not disarm a live review.
        if !Arc::ptr_eq(ticket, current) {
            return false;
        }
        self.preconfirm = PreConfirm::open(kind, owner, link, ticket.clone(), currency);
        self.preconfirm.is_some()
    }

    pub(super) fn resolve_preconfirm(
        &mut self,
        owner: SteamId,
        link: Link,
        currency: Option<i32>,
        confirm: bool,
        cancel: bool,
    ) -> Option<TransactionKind> {
        let live = match &self.status {
            Status::Ready(key) if self.pending.is_none() => Some(key),
            _ => None,
        };
        PreConfirm::resolve(&mut self.preconfirm, owner, link, live, currency, confirm, cancel)
    }

    pub(super) fn invalidate_review(&mut self) {
        self.preconfirm = None;
    }

    pub(super) fn review(&mut self, owner: SteamId, link: Link, currency: Option<i32>, req: super::ReviewRequest) {
        use super::{ReviewRequest, TransactionReview};
        match req {
            ReviewRequest::Open { kind, owner: expected, currency: quoted, ticket, reply } => {
                if expected != owner || quoted != currency
                    || !self.begin_preconfirm(kind, owner, link, &ticket, currency) { return; }
                let Some(p) = &self.preconfirm else { return };
                let review = TransactionReview { prompt: p.prompt.clone(), ticket, default: p.default_decision() };
                if reply.send(review).is_err() { self.invalidate_review(); }
            }
            ReviewRequest::Answer { review, choice, reply } => {
                // A delayed answer must not consume a newer review, even for the same cart ticket.
                if !self.preconfirm.as_ref().is_some_and(|p| Arc::ptr_eq(&p.prompt, &review.prompt)) { return; }
                let result = self.resolve_preconfirm(owner, link, currency,
                    choice == Decision::Confirm, choice == Decision::Cancel);
                let _ = reply.send(result);
            }
        }
    }

    pub(super) async fn next(&mut self) -> Reply {
        match &mut self.pending {
            Some(task) => task.await,
            None => std::future::pending().await,
        }
    }

    pub(super) fn finish(&mut self, result: Reply, sink: &Sink) {
        self.pending = None;
        self.preconfirm = None;
        let checking_edit = std::mem::take(&mut self.checking_edit);
        if !matches!(self.status, Status::Loading | Status::Updating) {
            return;
        }
        let ticket = Arc::new(());
        let next = match result {
            Ok(lines) => {
                sink(Event::Cart(lines));
                Status::Ready(ticket)
            }
            Err(()) if checking_edit || matches!(self.status, Status::Updating) => Status::Unconfirmed(ticket),
            Err(()) => Status::Failed(ticket),
        };
        self.publish(next, sink);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::login_events::LoginEvents;
    use crate::{Command, State};

    #[test]
    fn failed_reload_preserves_unconfirmed_edit_and_rejects_old_tickets() {
        let sink: Sink = Arc::new(|_| {});
        let old = Arc::new(());
        let mut scope = Scope { status: Status::Ready(old.clone()), ..Default::default() };
        assert!(scope.begin(Link::Online, &old, true, &sink));
        scope.finish(Err(()), &sink);
        let Status::Unconfirmed(read) = scope.status.clone() else { panic!() };
        assert!(scope.begin(Link::Online, &read, false, &sink));
        scope.finish(Err(()), &sink);
        let Status::Unconfirmed(retry) = scope.status.clone() else { panic!() };
        assert!(!scope.begin(Link::Online, &old, true, &sink));
        assert!(!scope.begin(Link::Online, &read, false, &sink));
        assert!(scope.begin(Link::Online, &retry, false, &sink));
        scope.finish(Ok(vec![]), &sink);
        let Status::Ready(fresh) = scope.status.clone() else { panic!() };
        assert!(!Arc::ptr_eq(&fresh, &old));
    }

    #[test]
    fn disconnected_cart_is_redacted_and_old_edits_cannot_follow_the_user() {
        let (tx, rx) = std::sync::mpsc::channel();
        let out: Sink = Arc::new(move |e| tx.send(e).unwrap());
        let drain = |ui: &mut State| {
            for event in rx.try_iter() {
                ui.apply(&event);
            }
        };
        let login = LoginEvents::new(&out);
        let send = login.events.clone();
        let mut ui = State::default();
        let mut scope = Scope::default();
        send(Event::LoggedIn { steam_id: 1, account: "fixture".into() });
        scope.connected(&send);
        drain(&mut ui);
        let Some(Command::LoadCart { ticket }) = ui.cart_load(false) else { panic!() };
        assert!(!scope.begin(ui.link, &ticket, true, &send));
        assert!(scope.begin(ui.link, &ticket, false, &send));
        scope.finish(Err(()), &send);
        drain(&mut ui);
        assert!(ui.cart.is_none() && ui.cart_load(false).is_none() && ui.cart_ticket().is_none());
        let Some(Command::LoadCart { ticket }) = ui.cart_load(true) else { panic!() };
        assert!(scope.begin(ui.link, &ticket, false, &send));
        scope.finish(Ok(vec![model::CartLine {
            line_item_id: 5, package_id: 9, gift_to: Some(42), is_gift: true, price: "sample".into(),
        }]), &send);
        drain(&mut ui);
        let old = ui.cart_ticket().unwrap();
        assert!(scope.begin(ui.link, &old, true, &send));
        assert!(!scope.begin(ui.link, &old, true, &send));
        scope.pending = Some(Box::pin(std::future::pending()));
        scope = Scope::default();
        send(Event::Link(Link::Offline));
        drain(&mut ui);
        let line = &ui.cart.as_ref().unwrap()[0];
        assert_eq!((line.line_item_id, line.gift_to), (0, None));
        assert!(line.is_gift && line.package_id == 9 && line.price == "sample");
        assert!(ui.cart_load(true).is_none() && ui.cart_ticket().is_none());
        send(Event::Link(Link::Online));
        scope.connected(&send);
        drain(&mut ui);
        let Some(Command::LoadCart { ticket }) = ui.cart_load(true) else { panic!() };
        assert!(scope.begin(ui.link, &ticket, false, &send));
        scope.finish(Ok(vec![]), &send);
        drain(&mut ui);
        assert!(ui.cart.as_ref().is_some_and(Vec::is_empty) && ui.cart_ticket().is_some());
        assert!(!scope.begin(ui.link, &old, true, &send));
        drop(login);
        let next = LoginEvents::new(&out);
        (next.events)(Event::LoggedIn { steam_id: 2, account: "other".into() });
        scope.connected(&next.events);
        send(Event::Cart(vec![model::CartLine::default()]));
        send(Event::CartStatus(Status::Ready(old)));
        drain(&mut ui);
        assert!(ui.cart.is_none() && ui.cart_ticket().is_none() && ui.cart_load(false).is_some());
    }

    #[test]
    fn reconnect_clears_checking_edit_so_fresh_read_failures_stay_failed() {
        let sink: Sink = Arc::new(|_| {});
        let old = Arc::new(());
        let mut scope = Scope { status: Status::Unconfirmed(old.clone()), ..Default::default() };
        assert!(scope.begin(Link::Online, &old, false, &sink));
        assert!(scope.checking_edit);
        // Reconnecting directly clears checking_edit and any pending future.
        scope.connected(&sink);
        assert!(!scope.checking_edit);
        let Status::Initial(fresh) = scope.status.clone() else { panic!() };
        assert!(scope.begin(Link::Online, &fresh, false, &sink));
        scope.finish(Err(()), &sink);
        assert!(matches!(scope.status, Status::Failed(_)));
    }

    fn open_review(scope: &mut Scope, kind: TransactionKind, ticket: &Arc<()>) -> super::super::TransactionReview {
        let (reply, mut rx) = tokio::sync::oneshot::channel();
        scope.review(7, Link::Online, Some(1), super::super::ReviewRequest::Open {
            kind, owner: 7, currency: Some(1), ticket: ticket.clone(), reply,
        });
        rx.try_recv().unwrap()
    }

    fn answer_review(scope: &mut Scope, review: super::super::TransactionReview, owner: SteamId, link: Link,
        currency: Option<i32>, choice: Decision) -> Option<TransactionKind> {
        let (reply, mut rx) = tokio::sync::oneshot::channel();
        scope.review(owner, link, currency, super::super::ReviewRequest::Answer { review, choice, reply });
        rx.try_recv().ok().flatten()
    }

    #[test]
    fn n02_cart_preconfirm_wired_to_session_defaults_cancel_and_drops_on_disconnect() {
        let ticket = Arc::new(());
        let mut s = Scope { status: Status::Ready(ticket.clone()), ..Default::default() };
        let first = open_review(&mut s, TransactionKind::Cart, &ticket);
        let current = open_review(&mut s, TransactionKind::Purchase, &ticket);
        assert_eq!(current.default, Decision::Cancel);
        assert_eq!(answer_review(&mut s, first, 7, Link::Online, Some(1), Decision::Confirm), None);
        let fallback = current.default;
        assert_eq!(answer_review(&mut s, current, 7, Link::Online, Some(1), fallback), None);
        let wallet = open_review(&mut s, TransactionKind::Wallet, &ticket);
        let sink: Sink = Arc::new(|_| {});
        s.connected(&sink);
        assert_eq!(answer_review(&mut s, wallet, 7, Link::Online, Some(1), Decision::Confirm), None);
        assert!(s.pending.is_none());
    }

    #[test]
    fn n02_gift_and_refund_preconfirm_reject_currency_or_account_mismatch() {
        let ticket = Arc::new(());
        let mut s = Scope { status: Status::Ready(ticket.clone()), ..Default::default() };
        for kind in [TransactionKind::Gift, TransactionKind::Refund] {
            for (owner, cur) in [(8, Some(1)), (7, Some(23)), (7, None)] {
                let prompt = open_review(&mut s, kind, &ticket);
                assert_eq!(answer_review(&mut s, prompt, owner, Link::Online, cur, Decision::Confirm), None);
                assert!(s.preconfirm.is_none() && s.pending.is_none());
            }
        }
    }

    #[test]
    fn wave9b_unknown_quote_does_not_arm_and_cancel_consumes_the_prompt() {
        let ticket = Arc::new(());
        let mut s = Scope { status: Status::Ready(ticket.clone()), ..Default::default() };
        for kind in [TransactionKind::Purchase, TransactionKind::Wallet, TransactionKind::Refund, TransactionKind::Gift] {
            for invalid in [None, Some(0), Some(-1), Some(999)] {
                assert!(!s.begin_preconfirm(kind, 7, Link::Online, &ticket, invalid));
                assert!(s.resolve_preconfirm(7, Link::Online, invalid, true, false).is_none());
            }
        }
        for kind in [TransactionKind::Cart, TransactionKind::Purchase] {
            assert!(s.begin_preconfirm(kind, 7, Link::Online, &ticket, Some(1)));
            assert!(s.resolve_preconfirm(7, Link::Online, Some(1), true, true).is_none());
            assert!(s.resolve_preconfirm(7, Link::Online, Some(1), true, false).is_none());
            assert!(s.pending.is_none());
        }
    }

    #[test]
    fn every_transaction_preconfirm_defaults_to_cancel_and_never_fires_on_cancel() {
        let (tx, rx) = std::sync::mpsc::channel();
        let _sink: Sink = Arc::new(move |e| tx.send(e).unwrap());
        let ticket = Arc::new(());
        let mut scope = Scope { status: Status::Ready(ticket.clone()), ..Default::default() };

        for kind in [
            TransactionKind::Cart,
            TransactionKind::Purchase,
            TransactionKind::Wallet,
            TransactionKind::Gift,
            TransactionKind::Refund,
        ] {
            assert_eq!(Decision::default(), Decision::Cancel);
            assert_eq!(Decision::from_buttons(false, false), Decision::Cancel);
            assert_eq!(Decision::from_buttons(true, true), Decision::Cancel);
            assert_eq!(Decision::from_buttons(true, false), Decision::Confirm);
            assert!(scope.begin_preconfirm(kind, 7, Link::Online, &ticket, Some(23)));
            assert_eq!(scope.preconfirm.as_ref().unwrap().default_decision(), Decision::Cancel);

            // Untouched prompt defaults to Cancel and fires nothing.
            assert_eq!(scope.resolve_preconfirm(7, Link::Online, Some(23), false, false), None);
            assert!(scope.preconfirm.is_some());

            // Cancel wins even when confirm is simultaneously true, and fires no events/transactions.
            assert_eq!(scope.resolve_preconfirm(7, Link::Online, Some(23), true, true), None);
            assert!(scope.preconfirm.is_none());
            assert!(rx.try_recv().is_err());

            // Explicit cancel clears prompt and fires nothing.
            assert!(scope.begin_preconfirm(kind, 7, Link::Online, &ticket, Some(23)));
            assert_eq!(scope.resolve_preconfirm(7, Link::Online, Some(23), false, true), None);
            assert!(scope.preconfirm.is_none());
            assert!(rx.try_recv().is_err());

            // Explicit confirm on live session is single-use.
            assert!(scope.begin_preconfirm(kind, 7, Link::Online, &ticket, Some(23)));
            assert_eq!(scope.resolve_preconfirm(7, Link::Online, Some(23), true, false), Some(kind));
            assert_eq!(scope.resolve_preconfirm(7, Link::Online, Some(23), true, false), None);
            assert!(scope.preconfirm.is_none());
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn preconfirm_drops_stale_sessions_on_disconnect_account_change_currency_change_and_reload() {
        let sink: Sink = Arc::new(|_| {});
        let ticket = Arc::new(());

        // Cannot arm when offline, reconnecting, signed out, or with a stale ticket.
        let mut scope = Scope { status: Status::Ready(ticket.clone()), ..Default::default() };
        assert!(!scope.begin_preconfirm(TransactionKind::Purchase, 7, Link::Offline, &ticket, Some(1)));
        assert!(!scope.begin_preconfirm(
            TransactionKind::Wallet,
            7,
            Link::Reconnecting { attempt: 1, retry_in: 2 },
            &ticket,
            Some(1),
        ));
        assert!(!scope.begin_preconfirm(TransactionKind::Gift, 0, Link::Online, &ticket, Some(1)));
        assert!(!scope.begin_preconfirm(TransactionKind::Refund, 7, Link::Online, &Arc::new(()), Some(1)));

        // Every session invalidation drops an armed preconfirm without firing.
        for (owner, link, currency) in [
            (7, Link::Offline, Some(1)),
            (7, Link::Reconnecting { attempt: 1, retry_in: 1 }, Some(1)),
            (0, Link::Online, Some(1)),
            (8, Link::Online, Some(1)),
            (7, Link::Online, Some(23)),
            (7, Link::Online, None),
        ] {
            let mut s = Scope { status: Status::Ready(ticket.clone()), ..Default::default() };
            assert!(s.begin_preconfirm(TransactionKind::Purchase, 7, Link::Online, &ticket, Some(1)));
            assert_eq!(s.resolve_preconfirm(owner, link, currency, true, false), None);
            assert!(s.preconfirm.is_none());
            // Even if original session parameters return, the dropped prompt cannot revive.
            assert_eq!(s.resolve_preconfirm(7, Link::Online, Some(1), true, false), None);
        }

        // Starting a cart reload/edit or reconnecting drops any armed preconfirm and pending future.
        let guard = Arc::new(());
        let held = guard.clone();
        assert!(scope.begin_preconfirm(TransactionKind::Cart, 7, Link::Online, &ticket, Some(1)));
        assert!(scope.begin(Link::Online, &ticket, false, &sink));
        assert!(scope.preconfirm.is_none());
        scope.pending = Some(Box::pin(async move {
            std::future::pending::<()>().await;
            drop(held);
            Err(())
        }));
        scope.connected(&sink);
        assert_eq!(Arc::strong_count(&guard), 1);
        assert!(scope.preconfirm.is_none());
        assert_eq!(scope.resolve_preconfirm(7, Link::Online, Some(1), true, false), None);
    }

    #[test]
    fn m44g_review_cancel_return_duplicate_preserves_reopened_prompt() {
        let ticket = Arc::new(());
        let mut scope = Scope {
            status: Status::Ready(ticket.clone()),
            ..Default::default()
        };
        let first = open_review(&mut scope, TransactionKind::Cart, &ticket);
        let delayed = super::super::TransactionReview {
            prompt: first.prompt.clone(),
            ticket: first.ticket.clone(),
            default: first.default,
        };
        assert_eq!(
            answer_review(&mut scope, first, 7, Link::Online, Some(1), Decision::Cancel),
            None
        );

        let reopened = open_review(&mut scope, TransactionKind::Cart, &ticket);
        assert_eq!(reopened.default, Decision::Cancel);
        assert_eq!(
            answer_review(&mut scope, delayed, 7, Link::Online, Some(1), Decision::Confirm),
            None
        );
        assert_eq!(
            answer_review(&mut scope, reopened, 7, Link::Online, Some(1), Decision::Confirm),
            Some(TransactionKind::Cart)
        );
        assert!(scope.preconfirm.is_none() && scope.pending.is_none());
    }

    #[test]
    fn m44g_stale_open_after_cart_reload_preserves_fresh_review() {
        assert_stale_open_preserves_fresh_review(false);
    }

    #[test]
    fn m44g_stale_open_after_cart_reconnect_preserves_fresh_review() {
        assert_stale_open_preserves_fresh_review(true);
    }

    fn assert_stale_open_preserves_fresh_review(reconnect: bool) {
        let (tx, rx) = std::sync::mpsc::channel();
        let sink: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let old_ticket = Arc::new(());
        let mut scope = Scope {
            status: Status::Ready(old_ticket.clone()),
            ..Default::default()
        };
        let old_review = open_review(&mut scope, TransactionKind::Cart, &old_ticket);
        let load_ticket = if reconnect {
            scope.connected(&sink);
            let Status::Initial(ticket) = scope.status.clone() else { panic!() };
            ticket
        } else {
            old_ticket.clone()
        };
        assert!(scope.begin(Link::Online, &load_ticket, false, &sink));
        scope.finish(Ok(vec![model::CartLine {
            line_item_id: 23,
            package_id: 42,
            ..Default::default()
        }]), &sink);
        let mut events = rx.try_iter().filter(|event| {
            matches!(event, Event::Cart(_) | Event::CartStatus(Status::Ready(_)))
        });
        let Some(Event::Cart(lines)) = events.next() else {
            panic!("reload must publish the new cart rows before the ready ticket");
        };
        assert_eq!(lines.len(), 1);
        assert_eq!((lines[0].line_item_id, lines[0].package_id), (23, 42));
        let Some(Event::CartStatus(Status::Ready(fresh_ticket))) = events.next() else {
            panic!("new snapshot must publish a fresh ready ticket");
        };
        assert!(events.next().is_none());
        assert!(!Arc::ptr_eq(&fresh_ticket, &old_ticket));
        let current = open_review(&mut scope, TransactionKind::Cart, &fresh_ticket);

        for _ in 0..2 {
            let (reply, mut rejected) = tokio::sync::oneshot::channel();
            scope.review(7, Link::Online, Some(1), super::super::ReviewRequest::Open {
                kind: TransactionKind::Cart,
                owner: 7,
                currency: Some(1),
                ticket: old_ticket.clone(),
                reply,
            });
            assert!(matches!(rejected.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Closed)));
        }
        assert_eq!(
            answer_review(&mut scope, old_review, 7, Link::Online, Some(1), Decision::Confirm),
            None
        );
        assert!(!scope.begin(Link::Online, &old_ticket, true, &sink));
        assert_eq!(
            answer_review(&mut scope, current, 7, Link::Online, Some(1), Decision::Confirm),
            Some(TransactionKind::Cart),
            "old opens must not cancel the current prompt (reconnect={reconnect})"
        );
        assert!(scope.preconfirm.is_none() && scope.pending.is_none());
        assert!(scope.begin(Link::Online, &fresh_ticket, true, &sink));
    }

    // Reproduce the engine's wait contract without an engine, account or RPC:
    // when another select branch wins, only the borrowed wait is dropped.
    fn poll_cart_once(scope: &mut Scope) -> std::task::Poll<Reply> {
        let mut next = std::pin::pin!(scope.next());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        next.as_mut().poll(&mut cx)
    }

    fn cart_event_recorder() -> (Sink, std::sync::mpsc::Receiver<Event>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let sink: Sink = Arc::new(move |event| tx.send(event).unwrap());
        (sink, rx)
    }

    #[test]
    fn m48u_cart_abandoned_wait_does_not_drop_the_current_read() {
        use std::task::Poll;

        let (sink, events) = cart_event_recorder();
        let mut cart = Scope::default();
        cart.connected(&sink);
        let Event::CartStatus(Status::Initial(ticket)) = events.try_recv().unwrap() else {
            panic!("a connection starts with an initial read ticket");
        };
        assert!(cart.begin(Link::Online, &ticket, false, &sink));
        assert!(matches!(events.try_recv(), Ok(Event::CartStatus(Status::Loading))));
        let (complete, receiver) = tokio::sync::oneshot::channel();
        cart.pending = Some(Box::pin(async move { receiver.await.unwrap_or(Err(())) }));

        assert!(matches!(poll_cart_once(&mut cart), Poll::Pending));
        assert!(!complete.is_closed(), "cancelling only the wait must retain the read");
        assert!(!cart.begin(Link::Online, &ticket, false, &sink));
        assert!(events.try_recv().is_err());
        assert!(complete.send(Ok(vec![model::CartLine {
            line_item_id: 31, package_id: 42, ..Default::default()
        }])).is_ok());
        let Poll::Ready(result) = poll_cart_once(&mut cart) else {
            panic!("a new wait must receive the existing operation");
        };
        cart.finish(result, &sink);
        assert!(matches!(events.try_recv(), Ok(Event::Cart(lines))
            if lines.len() == 1 && (lines[0].line_item_id, lines[0].package_id) == (31, 42)));
        assert!(matches!(events.try_recv(), Ok(Event::CartStatus(Status::Ready(key)))
            if !Arc::ptr_eq(&ticket, &key)));
        assert!(matches!(poll_cart_once(&mut cart), Poll::Pending));
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn m48u_cart_connection_reset_retires_a_polled_operation_before_retry() {
        use std::task::Poll;

        let (sink, events) = cart_event_recorder();
        let former = Arc::new(());
        let mut cart = Scope { status: Status::Unconfirmed(former.clone()), ..Default::default() };
        assert!(cart.begin(Link::Online, &former, false, &sink));
        assert!(matches!(events.try_recv(), Ok(Event::CartStatus(Status::Loading))));
        let (retired, receiver) = tokio::sync::oneshot::channel();
        cart.pending = Some(Box::pin(async move { receiver.await.unwrap_or(Err(())) }));
        assert!(matches!(poll_cart_once(&mut cart), Poll::Pending));
        assert!(!retired.is_closed());

        cart.connected(&sink);
        assert!(retired.is_closed(), "reset must drop the owned operation, not just its wait");
        let Event::CartStatus(Status::Initial(initial)) = events.try_recv().unwrap() else {
            panic!("the reset must publish a fresh initial ticket");
        };
        assert!(!Arc::ptr_eq(&former, &initial));
        assert!(!cart.begin(Link::Online, &former, false, &sink));
        assert!(events.try_recv().is_err());

        assert!(cart.begin(Link::Online, &initial, false, &sink));
        assert!(matches!(events.try_recv(), Ok(Event::CartStatus(Status::Loading))));
        cart.pending = Some(Box::pin(std::future::ready(Err(()))));
        let Poll::Ready(first) = poll_cart_once(&mut cart) else { panic!("ready failure"); };
        cart.finish(first, &sink);
        let Event::CartStatus(Status::Failed(retry)) = events.try_recv().unwrap() else {
            panic!("a fresh read failure must not inherit uncertainty from a retired edit");
        };
        assert!(!Arc::ptr_eq(&retry, &initial));
        assert!(!cart.begin(Link::Online, &initial, false, &sink));
        assert!(cart.begin(Link::Online, &retry, false, &sink));
        assert!(matches!(events.try_recv(), Ok(Event::CartStatus(Status::Loading))));
        cart.pending = Some(Box::pin(std::future::ready(Ok(Vec::new()))));
        let Poll::Ready(second) = poll_cart_once(&mut cart) else { panic!("ready success"); };
        cart.finish(second, &sink);
        assert!(matches!(events.try_recv(), Ok(Event::Cart(lines)) if lines.is_empty()));
        assert!(matches!(events.try_recv(), Ok(Event::CartStatus(Status::Ready(key)))
            if !Arc::ptr_eq(&retry, &key)));
        assert!(events.try_recv().is_err());
        assert!(cart.pending.is_none());
    }

}
