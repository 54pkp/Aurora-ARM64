//! Only a successful read on this connection authorizes a single change.
//! The session polls these jobs itself. Disconnect drops them, including
//! pending web sign-in, without scheduling retries of uncertain writes.
use super::Online;
use crate::{Event, Link, Sink, reviews::Draft};
use futures_util::stream::{FuturesUnordered, StreamExt};
use model::AppId;
use std::{collections::{HashMap, HashSet}, future::Future, pin::Pin, sync::Arc};

type Job = Pin<Box<dyn Future<Output = Event> + Send>>;

#[derive(Default)]
pub(super) struct Scope {
    jobs: FuturesUnordered<Job>,
    busy: HashSet<AppId>,
    ready: HashMap<AppId, (Arc<()>, bool)>,
}

impl Scope {
    fn take(&mut self, app: AppId, ticket: &Arc<()>, delete: bool) -> bool {
        if !self.ready.get(&app).is_some_and(|(current, exists)| Arc::ptr_eq(current, ticket) && (!delete || *exists)) {
            return false;
        }
        self.ready.remove(&app);
        true
    }

    pub(super) async fn next(&mut self) -> Event {
        if self.jobs.is_empty() { return std::future::pending().await; }
        self.jobs.next().await.expect("nonempty review queue")
    }

    pub(super) fn finish(&mut self, event: Event, sink: &Sink) {
        match &event {
            Event::MyReview { app_id, ticket, result } => {
                self.busy.remove(app_id);
                if let Ok(review) = result {
                    self.ready.insert(*app_id, (ticket.clone(), review.is_some()));
                }
            }
            Event::ReviewSaved { app_id, .. } => { self.busy.remove(app_id); }
            _ => return,
        }
        sink(event);
    }
}

impl Online {
    pub(super) fn review(&mut self, app_id: AppId, edit: Option<(Arc<()>, Arc<()>, Option<Draft>)>, sink: &Sink) {
        if self.link != Link::Online || self.me == 0 { return; }
        if let Some((ticket, request, draft)) = &edit {
            if !self.review_scope.take(app_id, ticket, draft.is_none()) {
                sink(Event::ReviewSaved {
                    app_id, request: request.clone(), deleted: draft.is_none(),
                    result: Err("Review changed. Reload before trying again.".into()),
                });
                return;
            }
        }
        // Coalesce concurrent reads from the store and library. A write
        // invalidates the view and both windows request a fresh read.
        if !self.review_scope.busy.insert(app_id) { return; }
        self.review_scope.ready.remove(&app_id);
        let (conn, me, refresh, cache) = (self.conn.clone(), self.me, self.refresh_token.clone(), self.web.clone());
        self.review_scope.jobs.push(Box::pin(async move {
            let web = crate::market::web(&conn, me, &refresh, &cache).await.and_then(|w| {
                if w.me == me { Ok(w) } else { Err("Review changed. Reload before trying again.".into()) }
            });
            if let Some((_, request, draft)) = edit {
                let result = match (web, &draft) {
                    (Ok(w), Some(d)) => crate::reviews::post(&w, app_id, d).await,
                    (Ok(w), None) => crate::reviews::delete(&w, app_id).await,
                    (Err(e), _) => Err(e),
                };
                Event::ReviewSaved { app_id, request, deleted: draft.is_none(), result }
            } else {
                let result = match web {
                    Ok(w) => crate::reviews::mine(&w, app_id).await,
                    Err(e) => Err(e),
                };
                Event::MyReview { app_id, ticket: Arc::new(()), result }
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_ticket_is_single_use_and_dies_with_connection() {
        let mut s = Scope::default();
        let key = Arc::new(());
        s.ready.insert(1, (key.clone(), false));
        assert!(!s.take(2, &key, false));
        assert!(!s.take(1, &key, true));
        assert!(!s.take(1, &Arc::new(()), false));
        assert!(s.take(1, &key, false));
        assert!(!s.take(1, &key, false));
        s.ready.insert(1, (key.clone(), true));
        s = Scope::default();
        assert!(!s.take(1, &key, true));
        let fresh = Arc::new(());
        s.ready.insert(1, (fresh.clone(), true));
        assert!(!s.take(1, &key, true));
        assert!(s.take(1, &fresh, true));
    }
}
