//! Cart replies stay inside one connected session. A new connection has no
//! pending operation and cannot consume a ticket issued for an earlier cart.
use crate::{CartStatus as Status, Event, Link, Sink};
use std::{future::Future, pin::Pin, sync::Arc};

pub(super) type Reply = Result<Vec<model::CartLine>, ()>;

#[derive(Default)]
pub(super) struct Scope {
    status: Status,
    // A read failure cannot settle a previous edit whose outcome is unknown.
    checking_edit: bool,
    pub(super) pending: Option<Pin<Box<dyn Future<Output = Reply> + Send>>>,
}

impl Scope {
    fn publish(&mut self, status: Status, sink: &Sink) {
        self.status = status.clone();
        sink(Event::CartStatus(status));
    }

    pub(super) fn connected(&mut self, sink: &Sink) {
        self.pending = None;
        self.publish(Status::Initial(Arc::new(())), sink);
    }

    pub(super) fn begin(&mut self, link: Link, ticket: &Arc<()>, edit: bool, sink: &Sink) -> bool {
        let current = match &self.status {
            Status::Ready(key) => key,
            Status::Initial(key) | Status::Failed(key) | Status::Unconfirmed(key) if !edit => key,
            _ => return false,
        };
        if link != Link::Online || self.pending.is_some() || !Arc::ptr_eq(ticket, current) {
            return false;
        }
        self.checking_edit = matches!(self.status, Status::Unconfirmed(_));
        self.publish(if edit { Status::Updating } else { Status::Loading }, sink);
        true
    }

    pub(super) async fn next(&mut self) -> Reply {
        match &mut self.pending {
            Some(task) => task.await,
            None => std::future::pending().await,
        }
    }

    pub(super) fn finish(&mut self, result: Reply, sink: &Sink) {
        self.pending = None;
        if !matches!(self.status, Status::Loading | Status::Updating) {
            return;
        }
        let ticket = Arc::new(());
        let next = match result {
            Ok(lines) => {
                sink(Event::Cart(lines));
                Status::Ready(ticket)
            }
            Err(()) if self.checking_edit || matches!(self.status, Status::Updating) => Status::Unconfirmed(ticket),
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
}
