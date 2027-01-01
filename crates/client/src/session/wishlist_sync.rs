//! A wishlist operation lives in the session's select loop. Dropping the
//! connection drops its future, including any as-yet unsent write.
use super::{Online, wishlist_in_order};
use crate::{Event, Link, Sink, WishlistStatus as Status};
use model::AppId;
use std::{future::Future, pin::Pin, sync::Arc};

type Reply = Result<Vec<(AppId, u64)>, ()>;

type WireItem = proto::webui::CWishlistGetWishlistResponseWishlistItem;

// The UI ranks every returned row, but the reorder encoder deduplicates by
// AppID. A repeated or missing ID is not a snapshot we can authorize against:
// the same position may address a different game after deduplication.
fn checked_wishlist_items(items: Vec<WireItem>) -> Result<Vec<WireItem>, ()> {
    let mut seen = std::collections::HashSet::with_capacity(items.len());
    for item in &items {
        let app_id = item.appid();
        if app_id == 0 || !seen.insert(app_id) {
            return Err(());
        }
    }
    Ok(items)
}

#[derive(Default)]
pub(super) struct Worker {
    status: Status,
    /// Exact rank order and addition timestamps for the last Ready ticket.
    confirmed: Vec<(AppId, u64)>,
    task: Option<Pin<Box<dyn Future<Output = Reply> + Send>>>,
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    Load,
    Change(AppId, bool),
    Move(AppId, usize),
}

impl Worker {
    fn publish(&mut self, status: Status, sink: &Sink) {
        self.status = status.clone();
        sink(Event::WishlistStatus(status));
    }

    pub(super) fn connected(&mut self, sink: &Sink) {
        self.task = None;
        self.confirmed.clear();
        self.publish(Status::Initial(Arc::new(())), sink);
    }

    fn begin(&mut self, action: Action, ticket: &Arc<()>, sink: &Sink) -> bool {
        let current = match (&self.status, action) {
            (Status::Initial(key) | Status::Failed(key) | Status::Unconfirmed(key), Action::Load) => key,
            (Status::Ready(key), Action::Change(_, _) | Action::Move(_, _)) => key,
            _ => return false,
        };
        if self.task.is_some() || !Arc::ptr_eq(current, ticket) {
            return false;
        }
        self.publish(if matches!(action, Action::Load) { Status::Loading } else { Status::Saving }, sink);
        if let Action::Change(app_id, add) = action {
            sink(Event::WishlistChanging { app_id, add });
        }
        true
    }

    pub(super) async fn next(&mut self) -> Reply {
        match &mut self.task {
            Some(task) => task.await,
            None => std::future::pending().await,
        }
    }

    pub(super) fn finish(&mut self, result: Reply, sink: &Sink) {
        self.task = None;
        let key = Arc::new(());
        let status = match result {
            Ok(items) => {
                self.confirmed.clone_from(&items);
                sink(Event::Wishlist(items));
                Status::Ready(key)
            }
            Err(()) if matches!(self.status, Status::Saving) => Status::Unconfirmed(key),
            Err(()) => Status::Failed(key),
        };
        self.publish(status, sink);
    }
}

// Positions are relative to the list the player saw. Another device may have
// reordered the list or removed and re-added a game while the UI was open.
fn prepare_move(
    shown: &mut Vec<(AppId, u64)>,
    current: &mut [crate::wishlist::Ranked],
    app_id: AppId,
    to: usize,
) -> Result<Vec<(AppId, u32)>, ()> {
    crate::wishlist::sort(current);
    if to >= shown.len() || current.iter().map(|item| (item.app_id, item.added)).ne(shown.iter().copied()) {
        return Err(());
    }
    let from = shown.iter().position(|item| item.0 == app_id).ok_or(())?;
    let moved = shown.remove(from);
    shown.insert(to, moved);
    Ok(crate::wishlist::move_updates(current, app_id, to))
}

fn confirm_readback(action: Action, expected: &[(AppId, u64)], items: &[WireItem]) -> Reply {
    let list = wishlist_in_order(items);
    match action {
        // A successful write plus target membership alone does not establish
        // a fresh full snapshot. A delayed or partial reply can otherwise
        // erase or resurrect other rows and grant another Ready ticket.
        // Permit ranking changes of the target and shifted priority numbers,
        // but require all other rows to retain their identity, date and order.
        Action::Change(id, add)
            if list.iter().any(|(i, _)| *i == id) != add
                || list.iter().filter(|(i, _)| *i != id)
                    .ne(expected.iter().filter(|(i, _)| *i != id)) => Err(()),
        Action::Move(..) if list != expected => Err(()),
        _ => Ok(list),
    }
}

impl Online {
    pub(super) fn start_wishlist(&mut self, ticket: Arc<()>, action: Action, sink: &Sink) {
        if self.link != Link::Online || self.me == 0 || !self.wishlist.begin(action, &ticket, sink) {
            return;
        }
        let (conn, me, cache) = (self.conn.clone(), self.me, self.web.clone());
        let refresh = (!matches!(action, Action::Load)).then(|| self.refresh_token.clone());
        let mut expected = std::mem::take(&mut self.wishlist.confirmed);
        self.wishlist.task = Some(Box::pin(async move {
            use proto::webui::*;
            let read = || async {
                let reply = conn
                    .call::<_, CWishlistGetWishlistResponse>(
                        "Wishlist.GetWishlist#1",
                        &CWishlistGetWishlistRequest { steamid: Some(me) },
                    )
                    .await
                    .map_err(|_| ())?;
                checked_wishlist_items(reply.items)
            };
            if let Some(refresh) = refresh {
                let web = crate::market::web(&conn, me, &refresh, &cache).await;
                if web.as_ref().is_ok_and(|w| w.me != me) {
                    return Err(());
                }
                match action {
                    Action::Change(app_id, add) => {
                        // The service is an alternative only before sending a POST.
                        // A lost HTTP reply cannot tell us whether a write took effect.
                        if let Ok(w) = web {
                            let url = format!("https://store.steampowered.com/api/{}", if add { "addtowishlist" } else { "removefromwishlist" });
                            let r = w.http.post(url).form(&[("sessionid", w.session_id.clone()), ("appid", app_id.to_string())])
                                .send().await.map_err(|_| ())?;
                            if !r.status().is_success() {
                                return Err(());
                            }
                            let v = r.json::<serde_json::Value>().await.map_err(|_| ())?;
                            if !v.get("success").is_some_and(|s| s.as_bool() == Some(true) || s.as_i64() == Some(1)) {
                                return Err(());
                            }
                        } else if add {
                            conn.call::<_, CWishlistAddToWishlistResponse>("Wishlist.AddToWishlist#1",
                                &CWishlistAddToWishlistRequest { appid: Some(app_id), navdata: None }).await.map_err(|_| ())?;
                        } else {
                            conn.call::<_, CWishlistRemoveFromWishlistResponse>("Wishlist.RemoveFromWishlist#1",
                                &CWishlistRemoveFromWishlistRequest { appid: Some(app_id) }).await.map_err(|_| ())?;
                        }
                    }
                    Action::Move(app_id, to) => {
                        let w = web.map_err(|_| ())?;
                        let current = read().await?;
                        let mut ranked: Vec<_> = current.iter().map(|i| crate::wishlist::Ranked {
                            app_id: i.appid(), priority: i.priority(), added: i.date_added() as u64,
                        }).collect();
                        let updates = prepare_move(&mut expected, &mut ranked, app_id, to)?;
                        crate::wishlist::reorder(&w, &updates).await.map_err(|_| ())?;
                    }
                    Action::Load => unreachable!(),
                }
            }
            confirm_readback(action, &expected, &read().await?)
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wishlist_state_receives_only_current_session_results_and_retries_are_reads() {
        use super::super::login_events::LoginEvents;
        use crate::{Command, State};

        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |e| tx.send(e).unwrap());
        let drain = |ui: &mut State| {
            for event in rx.try_iter() {
                ui.apply(&event);
            }
        };
        let login = LoginEvents::new(&output);
        let send = login.events.clone();
        let mut ui = State::default();
        let mut w = Worker::default();
        send(Event::LoggedIn { steam_id: 1, account: "fixture".into() });
        w.connected(&send);
        drain(&mut ui);
        let read = |ui: &mut State, w: &mut Worker, retry: bool| {
            let Some(Command::LoadWishlist { ticket }) = ui.wishlist_load(retry) else { panic!() };
            assert!(w.begin(Action::Load, &ticket, &send));
            drain(ui);
            assert!(ui.wishlist_load(false).is_none() && ui.wishlist_ticket().is_none());
        };
        read(&mut ui, &mut w, false);
        w.finish(Err(()), &send);
        drain(&mut ui);
        assert!(ui.wishlist.is_none() && ui.wishlist_load(false).is_none());
        read(&mut ui, &mut w, true);
        w.finish(Ok(vec![(7, 0), (8, 0)]), &send);
        drain(&mut ui);
        let stale = ui.wishlist_ticket().unwrap();
        assert!(w.begin(Action::Move(8, 0), &stale, &send));
        assert!(!w.begin(Action::Move(8, 0), &stale, &send));
        w = Worker::default();
        send(Event::Link(Link::Offline));
        drain(&mut ui);
        assert!(ui.wishlist_ticket().is_none());
        send(Event::Link(Link::Online));
        w.connected(&send);
        drain(&mut ui);
        read(&mut ui, &mut w, false);
        w.finish(Ok(vec![]), &send);
        drain(&mut ui);
        assert!(ui.wishlist.as_ref().is_some_and(Vec::is_empty) && ui.wishlist_ticket().is_some());
        assert!(!w.begin(Action::Change(7, true), &stale, &send));
        drop(login);
        let next = LoginEvents::new(&output);
        (next.events)(Event::LoggedIn { steam_id: 2, account: "other".into() });
        w.connected(&next.events);
        send(Event::Wishlist(vec![(42, 0)]));
        send(Event::WishlistStatus(Status::Ready(stale)));
        drain(&mut ui);
        assert!(ui.wishlist.is_none() && ui.wishlist_ticket().is_none() && ui.wishlist_load(false).is_some());
    }

    #[test]
    fn stale_position_cannot_reorder_an_equally_long_replacement_or_new_addition() {
        let rank = |app_id, priority, added| crate::wishlist::Ranked { app_id, priority, added };
        let mut shown = vec![(7, 17), (8, 18)];
        for mut changed in [
            [rank(9, 1, 17), rank(8, 2, 18)],
            [rank(7, 2, 17), rank(8, 1, 18)],
            [rank(7, 1, 17), rank(8, 2, 19)],
        ] {
            assert!(prepare_move(&mut shown, &mut changed, 8, 0).is_err());
            assert_eq!(shown, [(7, 17), (8, 18)]);
        }
        // The wire itself can be in a different order from the ranked view.
        let mut current = [rank(8, 2, 18), rank(7, 1, 17)];
        assert_eq!(prepare_move(&mut shown, &mut current, 8, 0), Ok(vec![(8, 1), (7, 2)]));
        assert_eq!(shown, [(8, 18), (7, 17)]);
    }

    fn wire_item(appid: Option<AppId>, priority: u32, date_added: u32) -> WireItem {
        WireItem {
            appid,
            priority: Some(priority),
            date_added: Some(date_added),
            ..Default::default()
        }
    }

    #[test]
    fn ambiguous_read_never_publishes_a_list_or_grants_a_move_ticket() {
        let (tx, rx) = std::sync::mpsc::channel();
        let sink: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let mut w = Worker::default();
        w.connected(&sink);
        let Status::Initial(mut ticket) = w.status.clone() else { panic!() };

        // These rows previously put index 2 before game 9 in the UI, but
        // move_updates removed a duplicate before interpreting the index.
        let duplicate = vec![
            wire_item(Some(7), 1, 17),
            wire_item(Some(8), 2, 18),
            wire_item(Some(8), 3, 18),
            wire_item(Some(9), 4, 19),
        ];
        for malformed in [duplicate, vec![wire_item(None, 0, 0)], vec![wire_item(Some(0), 0, 0)]] {
            assert!(w.begin(Action::Load, &ticket, &sink));
            w.finish(checked_wishlist_items(malformed).map(|rows| wishlist_in_order(&rows)), &sink);
            let Status::Failed(retry) = w.status.clone() else { panic!() };
            assert!(!w.begin(Action::Move(7, 2), &ticket, &sink));
            assert!(!w.begin(Action::Move(7, 2), &retry, &sink));
            assert!(!rx.try_iter().any(|event| matches!(event, Event::Wishlist(_))));
            ticket = retry;
        }

        assert!(w.begin(Action::Load, &ticket, &sink));
        w.finish(checked_wishlist_items(vec![]).map(|rows| wishlist_in_order(&rows)), &sink);
        assert!(matches!(w.status, Status::Ready(_)));
        assert!(rx.try_iter().any(|event| matches!(event, Event::Wishlist(rows) if rows.is_empty())));
    }

    #[test]
    fn ambiguous_post_write_readback_requires_a_new_read_not_a_second_write() {
        let sink: Sink = Arc::new(|_| {});
        let mut w = Worker::default();
        w.connected(&sink);
        let Status::Initial(load) = w.status.clone() else { panic!() };
        assert!(w.begin(Action::Load, &load, &sink));
        // Real unranked entries and matching priority ties are valid.
        let good = vec![wire_item(Some(8), 0, 18), wire_item(Some(7), 0, 17)];
        w.finish(checked_wishlist_items(good).map(|rows| wishlist_in_order(&rows)), &sink);
        assert_eq!(w.confirmed, [(7, 17), (8, 18)]);
        let Status::Ready(ready) = w.status.clone() else { panic!() };
        assert!(w.begin(Action::Change(9, true), &ready, &sink));

        let repeated = wire_item(Some(9), 0, 19);
        w.finish(checked_wishlist_items(vec![repeated.clone(), repeated]).map(|rows| wishlist_in_order(&rows)), &sink);
        let Status::Unconfirmed(retry) = w.status.clone() else { panic!() };
        assert!(!w.begin(Action::Change(9, true), &ready, &sink));
        assert!(!w.begin(Action::Change(9, true), &retry, &sink));
        assert!(w.begin(Action::Load, &retry, &sink));
        let refreshed = vec![wire_item(Some(9), 1, 19), wire_item(Some(8), 0, 18)];
        w.finish(checked_wishlist_items(refreshed).map(|rows| wishlist_in_order(&rows)), &sink);
        assert_eq!(w.confirmed, [(9, 19), (8, 18)]);
        assert!(matches!(w.status, Status::Ready(_)));
    }

    #[test]
    fn wishlist_move_keeps_last_full_order_until_fresh_snapshot_and_exact_readback() {
        let (tx, rx) = std::sync::mpsc::channel();
        let send: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let before = [(7, 17), (8, 18), (9, 19)];
        let after = [(9, 19), (7, 17), (8, 18)];
        let old_wire = || {
            vec![
                wire_item(Some(9), 3, 19),
                wire_item(Some(7), 1, 17),
                wire_item(Some(8), 2, 18),
            ]
        };
        let exact_wire = || {
            vec![
                wire_item(Some(7), 2, 17),
                wire_item(Some(9), 1, 19),
                wire_item(Some(8), 3, 18),
            ]
        };
        let project = |action, expected: &[(AppId, u64)], rows| {
            checked_wishlist_items(rows).and_then(|rows| confirm_readback(action, expected, &rows))
        };
        let mut w = Worker::default();
        w.connected(&send);
        let Status::Initial(load) = w.status.clone() else { panic!() };
        assert!(w.begin(Action::Load, &load, &send));
        w.finish(project(Action::Load, &[], old_wire()), &send);
        let published = || {
            rx.try_iter()
                .filter_map(|event| match event {
                    Event::Wishlist(rows) => Some(rows),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(published(), [before.to_vec()]);

        // Reordering never interprets an index against a unique but shortened
        // preflight response, even when the requested app is still present.
        let mut prior = before.to_vec();
        let mut partial = [
            crate::wishlist::Ranked { app_id: 8, priority: 2, added: 18 },
            crate::wishlist::Ranked { app_id: 7, priority: 1, added: 17 },
        ];
        assert!(prepare_move(&mut prior, &mut partial, 8, 0).is_err());
        assert_eq!(prior, before);

        let action = Action::Move(9, 0);
        let mismatches = [
            vec![],
            vec![wire_item(Some(9), 1, 19), wire_item(Some(7), 2, 17)],
            vec![
                wire_item(Some(9), 1, 19),
                wire_item(Some(7), 2, 17),
                wire_item(Some(7), 3, 17),
            ],
            old_wire(),
            vec![
                wire_item(Some(9), 1, 29),
                wire_item(Some(7), 2, 17),
                wire_item(Some(8), 3, 18),
            ],
        ];
        for bad in mismatches {
            let Status::Ready(stale) = w.status.clone() else { panic!() };
            assert!(w.begin(action, &stale, &send));
            let mut expected = std::mem::take(&mut w.confirmed);
            let mut fresh = [
                crate::wishlist::Ranked { app_id: 9, priority: 3, added: 19 },
                crate::wishlist::Ranked { app_id: 7, priority: 1, added: 17 },
                crate::wishlist::Ranked { app_id: 8, priority: 2, added: 18 },
            ];
            assert_eq!(prepare_move(&mut expected, &mut fresh, 9, 0), Ok(vec![(9, 1), (7, 2), (8, 3)]));
            assert_eq!(expected, after);
            assert!(!w.begin(Action::Load, &stale, &send));
            assert!(!w.begin(action, &stale, &send));
            w.finish(project(action, &expected, bad), &send);
            let Status::Unconfirmed(retry) = w.status.clone() else { panic!() };
            assert!(published().is_empty());
            assert!(!w.begin(action, &retry, &send));
            assert!(w.begin(Action::Load, &retry, &send));
            w.finish(project(Action::Load, &[], old_wire()), &send);
            assert_eq!(published(), [before.to_vec()]);
            assert!(!w.begin(action, &stale, &send));
        }

        let Status::Ready(current) = w.status.clone() else { panic!() };
        assert!(w.begin(action, &current, &send));
        w.finish(project(action, &after, exact_wire()), &send);
        assert_eq!(published(), [after.to_vec()]);
        assert_eq!(w.confirmed, after);
    }

    #[test]
    fn change_readback_does_not_overwrite_other_confirmed_rows() {
        let (tx, rx) = std::sync::mpsc::channel();
        let send: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let project = |action, expected: &[(AppId, u64)], rows| {
            checked_wishlist_items(rows).and_then(|rows| confirm_readback(action, expected, &rows))
        };
        let published = || {
            rx.try_iter().filter_map(|event| match event {
                Event::Wishlist(rows) => Some(rows),
                _ => None,
            }).collect::<Vec<_>>()
        };
        let mut w = Worker::default();
        w.connected(&send);
        let Status::Initial(load) = w.status.clone() else { panic!() };
        assert!(w.begin(Action::Load, &load, &send));
        let row = |id, priority, added| wire_item(Some(id), priority, added);
        let initial = || vec![row(7, 1, 17), row(8, 2, 18)];
        w.finish(project(Action::Load, &[], initial()), &send);
        assert_eq!(published(), [vec![(7, 17), (8, 18)]]);

        // A successful add must not erase other rows. A retry is read-only.
        let add = Action::Change(9, true);
        let good = || vec![row(9, 3, 19), row(8, 2, 18), row(7, 1, 17)];
        let Status::Ready(ticket) = w.status.clone() else { panic!() };
        assert!(w.begin(add, &ticket, &send));
        let expected = std::mem::take(&mut w.confirmed);
        assert!(!w.begin(add, &ticket, &send));
        w.finish(project(add, &expected, vec![row(9, 3, 19)]), &send);
        let Status::Unconfirmed(retry) = w.status.clone() else { panic!("partial add was confirmed") };
        assert!(published().is_empty());
        assert!(!w.begin(add, &retry, &send));
        assert!(w.begin(Action::Load, &retry, &send));
        w.finish(project(Action::Load, &[], initial()), &send);
        assert_eq!(published(), [expected]);
        assert!(!w.begin(add, &ticket, &send));

        let Status::Ready(ticket) = w.status.clone() else { panic!() };
        assert!(w.begin(add, &ticket, &send));
        let expected = std::mem::take(&mut w.confirmed);
        w.finish(project(add, &expected, good()), &send);
        let all = vec![(7, 17), (8, 18), (9, 19)];
        assert_eq!(published(), [all.clone()]);

        // All these distinct-ID responses satisfy the requested removal, but
        // none proves the rest of the last confirmed list is still present.
        for wrong in [
            vec![],
            vec![row(8, 1, 18)],
            vec![row(8, 1, 18), row(10, 2, 20), row(9, 3, 19)],
            vec![row(8, 1, 28), row(9, 2, 19)],
            vec![row(9, 1, 19), row(8, 2, 18)],
            vec![row(8, 1, 18), row(8, 2, 18), row(9, 3, 19)],
        ] {
            let remove = Action::Change(7, false);
            let Status::Ready(stale) = w.status.clone() else { panic!() };
            assert!(w.begin(remove, &stale, &send));
            let expected = std::mem::take(&mut w.confirmed);
            w.finish(project(remove, &expected, wrong), &send);
            let Status::Unconfirmed(check) = w.status.clone() else { panic!("bad removal was confirmed") };
            assert!(published().is_empty());
            assert!(!w.begin(remove, &check, &send));
            assert!(w.begin(Action::Load, &check, &send));
            w.finish(project(Action::Load, &[], good()), &send);
            assert_eq!(published(), [all.clone()]);
            assert!(!w.begin(remove, &stale, &send));
        }

        // Valid removal of the last two and then the last one is not rejected.
        for (id, rows, after) in [
            (7, vec![row(9, 2, 19), row(8, 1, 18)], vec![(8, 18), (9, 19)]),
            (8, vec![row(9, 1, 19)], vec![(9, 19)]),
            (9, vec![], vec![]),
        ] {
            let Status::Ready(ticket) = w.status.clone() else { panic!() };
            let remove = Action::Change(id, false);
            assert!(w.begin(remove, &ticket, &send));
            let expected = std::mem::take(&mut w.confirmed);
            w.finish(project(remove, &expected, rows), &send);
            assert!(matches!(w.status, Status::Ready(_)));
            assert_eq!(published(), [after]);
        }
    }

    #[test]
    fn only_the_current_snapshot_can_start_one_write_and_retry_is_read_only() {
        let sink: Sink = Arc::new(|_| {});
        let mut w = Worker::default();
        w.connected(&sink);
        let Status::Initial(load) = w.status.clone() else { panic!() };
        assert!(!w.begin(Action::Change(7, true), &load, &sink));
        assert!(w.begin(Action::Load, &load, &sink));
        assert!(!w.begin(Action::Load, &load, &sink));
        w.finish(Err(()), &sink);
        let Status::Failed(retry) = w.status.clone() else { panic!() };
        assert!(!w.begin(Action::Load, &load, &sink));
        assert!(!w.begin(Action::Move(7, 0), &retry, &sink));
        assert!(w.begin(Action::Load, &retry, &sink));
        w.finish(Ok(vec![(7, 0), (8, 0)]), &sink);
        let Status::Ready(ready) = w.status.clone() else { panic!() };
        assert!(w.begin(Action::Move(7, 1), &ready, &sink));
        assert!(!w.begin(Action::Move(7, 1), &ready, &sink));
        w.finish(Err(()), &sink);
        let Status::Unconfirmed(check) = w.status.clone() else { panic!() };
        assert!(!w.begin(Action::Move(7, 1), &check, &sink));
        assert!(w.begin(Action::Load, &check, &sink));
        w.finish(Ok(vec![]), &sink);
        assert!(!w.begin(Action::Change(7, true), &ready, &sink));
        let Status::Ready(next) = w.status.clone() else { panic!() };
        w.connected(&sink);
        let Status::Initial(reconnect) = w.status.clone() else { panic!() };
        assert!(w.begin(Action::Load, &reconnect, &sink));
        w.finish(Ok(vec![]), &sink);
        assert!(!w.begin(Action::Change(7, true), &next, &sink));
        let Status::Ready(current) = w.status.clone() else { panic!() };
        assert!(w.begin(Action::Change(7, true), &current, &sink));
    }
}
