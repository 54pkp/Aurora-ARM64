//! Native subscribed search read adapter. The signed scanner owns raw-page
//! completeness, visibility and slicing; this module only owns admission and
//! the original source-gated terminal receipt, never the UI catalog cache.

use super::{WorkshopQueryCaller, login_events::LoginEvents};
use crate::{Event, Link, Sink};
use crate::workshop::subscribed_search::{
    SubscribedSearchError, SubscribedSearchPage, SubscribedSearchRequest, search_subscribed,
};
use model::SteamId;
use net::Connection;
use std::{future::Future, sync::Weak};
use tokio::sync::watch;

// One current native Subscribed read per transport. A bounded watch slot
// retires stale workers even while they await their current raw page, and
// does not couple this lane to Browse or the legacy catalog.
pub(super) struct SubscribedReads(watch::Sender<Option<u64>>);

impl Default for SubscribedReads {
    fn default() -> Self {
        Self(watch::channel(None).0)
    }
}

impl SubscribedReads {
    pub(super) fn superseded_or_duplicate(&self, request_id: u64) -> bool {
        self.0.borrow().is_some_and(|latest| latest >= request_id)
    }

    pub(super) fn begin(&self, request_id: u64) -> Option<SubscribedRead> {
        if request_id & NATIVE_REQUEST_BIT == 0
            || !self.0.send_if_modified(|current| {
                if current.is_some_and(|old| old >= request_id) { return false; }
                *current = Some(request_id);
                true
            })
        {
            return None;
        }
        Some(SubscribedRead { request_id, current: self.0.subscribe() })
    }

    pub(super) fn retire(&mut self) {
        let _ = self.0.send_replace(None);
        // A new transport can start afresh, but an old receiver cannot
        // become current again even if it saw the same request number.
        *self = Self::default();
    }
}

pub(super) struct SubscribedRead {
    request_id: u64,
    current: watch::Receiver<Option<u64>>,
}

impl SubscribedRead {
    fn is_current(&self) -> bool {
        *self.current.borrow() == Some(self.request_id)
    }

    async fn retired(&self) {
        let mut current = self.current.clone();
        let _ = current.wait_for(|current| *current != Some(self.request_id)).await;
    }

    pub(super) async fn run<F: Future>(&self, read: F) -> Option<F::Output> {
        tokio::select! {
            biased;
            _ = self.retired() => None,
            result = read => Some(result),
        }
    }

    pub(super) fn finish(&self, output: impl FnOnce()) {
        let current = self.current.borrow();
        if *current == Some(self.request_id) {
            // Linearize the synchronous enqueue with replacement. Never
            // hold the watch borrow across fetch or another await.
            output();
        }
    }
}

pub(super) fn subscribed(caller: WorkshopQueryCaller, query_type: u32) -> bool {
    matches!(caller, WorkshopQueryCaller::Native)
        && crate::workshop::is_subscribed_query(query_type)
}

// The existing desktop native catalog uses the high-bit namespace for
// WorkshopResults. Origin is the caller enum, not inferred from this number.
pub(super) const NATIVE_REQUEST_BIT: u64 = 1 << 63;

pub(super) fn selected(caller: WorkshopQueryCaller, query_type: u32, search: &str) -> bool {
    subscribed(caller, query_type) && !search.trim().is_empty()
}

pub(super) fn admit(
    request: SubscribedSearchRequest<'_>, link: Link, real_account: bool,
    connection_owner: SteamId, authenticated: bool,
) -> Result<(), SubscribedSearchError> {
    if request.owner == 0 || request.launch_epoch == 0 || request.app_id == 0
        || request.request_id & NATIVE_REQUEST_BIT == 0 || request.search.trim().is_empty()
        || request.language.is_empty()
    {
        return Err(SubscribedSearchError::InvalidRequest);
    }
    if link != Link::Online || !real_account || !authenticated || connection_owner != request.owner {
        return Err(SubscribedSearchError::ReadFailed);
    }
    Ok(())
}

pub(super) async fn read(
    conn: &Connection, request: SubscribedSearchRequest<'_>,
    source: Weak<LoginEvents>, output: Sink, turn: SubscribedRead,
) {
    let connection_current = || source.strong_count() != 0 && !conn.is_closed()
        && conn.is_logged_on() && conn.steam_id() == request.owner;
    let current = || turn.is_current() && connection_current();
    let Some(result) = turn.run(search_subscribed(conn, request, current)).await else { return };
    // The UI retains its own original request scope. Publish only while
    // this turn and its transport still own the result.
    turn.finish(|| publish(request.request_id, result, connection_current, &output));
}

fn valid_subscribed_page(request_id: u64, page: &SubscribedSearchPage) -> bool {
    if page.request_id != request_id
        || page.items.len() > 30
        || (page.items.len() as u64) > page.total
    {
        return false;
    }
    let mut seen = std::collections::BTreeSet::new();
    page.items.iter().all(|item| item.id != 0 && seen.insert(item.id))
}

fn publish(
    request_id: u64, result: Result<SubscribedSearchPage, SubscribedSearchError>,
    current: impl FnOnce() -> bool, output: &Sink,
) {
    if !current() { return; }
    let event = match result {
        Ok(page) if valid_subscribed_page(request_id, &page) => Event::WorkshopResults {
            request_id, total: page.total, items: page.items,
        },
        Ok(_) => WorkshopQueryCaller::Native.failure(
            request_id, SubscribedSearchError::Incomplete.to_string(),
        ),
        Err(SubscribedSearchError::Retired) => return,
        Err(error) => WorkshopQueryCaller::Native.failure(request_id, error.to_string()),
    };
    // Production passes the original LoginEvents.chat sink, not the plain
    // event sink: its lock covers the synchronous enqueue after this check.
    output(event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workshop::WORKSHOP_QUERY_SUBSCRIBED;
    use model::WorkshopEntry;
    use std::sync::{Arc, mpsc};

    fn request() -> SubscribedSearchRequest<'static> {
        SubscribedSearchRequest {
            owner: 76561197960265729, launch_epoch: 7, request_id: NATIVE_REQUEST_BIT + 9,
            app_id: 42, language: "schinese", page: 2, search: " needle ",
        }
    }

    fn sink() -> (Sink, mpsc::Receiver<Event>) {
        let (tx, rx) = mpsc::channel();
        let sink: Sink = Arc::new(move |event| { tx.send(event).unwrap(); });
        (sink, rx)
    }

    #[test]
    fn w52_workshop_session_paging_routes_only_native_nonblank_subscribed() {
        let subscribed = WORKSHOP_QUERY_SUBSCRIBED;
        assert!(selected(WorkshopQueryCaller::Native, subscribed, "  needle "));
        assert!(!selected(WorkshopQueryCaller::Native, subscribed, " \t "));
        assert!(!selected(WorkshopQueryCaller::Native, 12, "needle"));
        assert!(!selected(WorkshopQueryCaller::Legacy, subscribed, "needle"));
        // A Legacy command is not native even if it used a native-looking ID.
        assert!(!selected(WorkshopQueryCaller::Legacy, 12, "needle"));
    }

    #[test]
    fn w52_workshop_session_paging_checks_original_login_and_request_namespace() {
        let r = request();
        assert!(admit(r, Link::Online, true, r.owner, true).is_ok());
        for invalid in [
            SubscribedSearchRequest { owner: 0, ..r },
            SubscribedSearchRequest { launch_epoch: 0, ..r },
            SubscribedSearchRequest { app_id: 0, ..r },
            SubscribedSearchRequest { request_id: 9, ..r },
            SubscribedSearchRequest { language: "", ..r },
            SubscribedSearchRequest { search: "  ", ..r },
        ] {
            assert_eq!(admit(invalid, Link::Online, true, r.owner, true),
                Err(SubscribedSearchError::InvalidRequest));
        }
        assert!(admit(r, Link::Online, true, r.owner + 1, true).is_err());
        assert!(admit(r, Link::Online, true, r.owner, false).is_err());
        assert!(admit(r, Link::Online, false, r.owner, true).is_err());
        assert!(admit(r, Link::Offline, true, r.owner, true).is_err());
        assert!(admit(r, Link::Reconnecting { attempt: 1, retry_in: 1 }, true, r.owner, true).is_err());
    }

    #[test]
    fn w52_workshop_session_paging_publishes_full_count_and_later_slice_unchanged() {
        // A synthetic *completed* signed scanner receipt, not a simulation of
        // the old first-page filter. The scanner's actual multi-page tests
        // remain in workshop/subscribed_search.rs; this is its adapter seam.
        let r = request();
        let (out, rx) = sink();
        let live = LoginEvents::new(&out);
        let items = (31u64..=60).map(|id| WorkshopEntry {
            id, title: format!("needle {id}"), ..Default::default()
        }).collect();
        publish(r.request_id, Ok(SubscribedSearchPage {
            request_id: r.request_id, total: 61, items,
        }), || true, &live.chat);
        let Event::WorkshopResults { request_id, total, items } = rx.try_recv().unwrap() else {
            panic!("expected exact native result");
        };
        assert_eq!(request_id, r.request_id);
        assert_eq!(total, 61);
        assert_eq!(items.iter().map(|row|row.id).collect::<Vec<_>>(), (31u64..=60).collect::<Vec<_>>());
        // Proven empty or requested page beyond new end must remain distinct.
        let next = r.request_id + 1;
        publish(next, Ok(SubscribedSearchPage { request_id: next, total: 61, items: vec![] }),
            || true, &live.chat);
        assert!(matches!(rx.try_recv().unwrap(), Event::WorkshopResults { request_id, total: 61, ref items }
            if request_id == next && items.is_empty()));
        publish(next + 1, Ok(SubscribedSearchPage { request_id: next + 1, total: 0, items: vec![] }),
            || true, &live.chat);
        assert!(matches!(rx.try_recv().unwrap(), Event::WorkshopResults { total: 0, ref items, .. } if items.is_empty()));
    }

    #[test]
    fn w52_workshop_session_paging_failure_is_native_and_retired_never_publishes() {
        let r = request();
        let (out, rx) = sink();
        let live = LoginEvents::new(&out);
        let gated = live.chat.clone();
        for error in [SubscribedSearchError::Incomplete, SubscribedSearchError::Limit,
            SubscribedSearchError::ReadFailed, SubscribedSearchError::Timeout, SubscribedSearchError::InvalidRequest]
        {
            publish(r.request_id, Err(error), || true, &gated);
            assert!(matches!(rx.try_recv().unwrap(), Event::WorkshopQueryFailed { request_id, error: text }
                if request_id == r.request_id && text == error.to_string()));
        }
        publish(r.request_id, Ok(SubscribedSearchPage { request_id: r.request_id + 1, total: 9, items: vec![] }),
            || true, &gated);
        assert!(matches!(rx.try_recv().unwrap(), Event::WorkshopQueryFailed { request_id, .. } if request_id == r.request_id));
        publish(r.request_id, Err(SubscribedSearchError::Retired), || true, &gated);
        publish(r.request_id, Err(SubscribedSearchError::Timeout), || false, &gated);
        assert!(rx.try_recv().is_err());

        let turns = SubscribedReads::default();
        let old = turns.begin(r.request_id).unwrap();
        let blank = turns.begin(r.request_id + 1).unwrap();
        assert!(turns.begin(r.request_id + 1).is_none(), "same request is not a new read");
        old.finish(|| publish(r.request_id, Err(SubscribedSearchError::ReadFailed), || true, &gated));
        assert!(rx.try_recv().is_err(), "superseded failure must not enqueue");
        let clear_id = r.request_id + 1;
        blank.finish(|| publish(clear_id, Ok(SubscribedSearchPage {
            request_id: clear_id, total: 0, items: vec![],
        }), || true, &gated));
        assert!(matches!(rx.try_recv().unwrap(), Event::WorkshopResults {
            request_id, total: 0, ..
        } if request_id == clear_id));

        // Simulate revocation in the check-to-enqueue gap. The original
        // actual scoped sink, even cloned, drops this stale response.
        publish(r.request_id, Ok(SubscribedSearchPage { request_id: r.request_id, total: 1, items: vec![] }),
            || { drop(live); true }, &gated);
        assert!(rx.try_recv().is_err());
        let fresh = LoginEvents::new(&out);
        let new_id = r.request_id + 2;
        publish(new_id, Err(SubscribedSearchError::ReadFailed), || true, &fresh.chat);
        assert!(matches!(rx.try_recv().unwrap(), Event::WorkshopQueryFailed { request_id, .. } if request_id == new_id));
        // A late failure carrying the old source cannot overwrite the fresh visit.
        publish(r.request_id, Err(SubscribedSearchError::ReadFailed), || true, &gated);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn w53_native_workshop_replacement_retires_obsolete_subscribed_scan() {
        use crate::workshop::subscribed_search::search_with;
        use proto::{CPublishedFileGetUserFilesResponse, PublishedFileDetails};
        use std::{future::ready, time::Duration};
        use tokio::sync::oneshot;

        fn raw(id: u64, title: &str) -> PublishedFileDetails {
            PublishedFileDetails {
                result: Some(1), publishedfileid: Some(id), consumer_appid: Some(42),
                file_type: Some(0), visibility: Some(0), title: Some(title.into()),
                ..Default::default()
            }
        }

        for clear in [false, true] {
            let mut turns = SubscribedReads::default();
            let (out, rx) = sink();
            let r = SubscribedSearchRequest { page: 1, search: "alpha", ..request() };
            let old = turns.begin(r.request_id).unwrap();
            let (dispatched, first_started) = oneshot::channel();
            let (release, first_reply) = oneshot::channel::<()>();
            let out_old = out.clone();
            let scan_old = tokio::spawn(async move {
                let mut sent = Vec::new();
                let mut gate = Some((dispatched, first_reply));
                // Intentionally let the stale response reach the scanner:
                // its original before/after-fetch checks must suffice even
                // if the outer task cancellation loses a race.
                let result = search_with(r, || old.is_current(), |wire| {
                    sent.push(wire.page());
                    let (dispatched, wait) = gate.take().expect("old scan must not send page 2");
                    dispatched.send(()).unwrap();
                    async move {
                        wait.await.unwrap();
                        Ok(CPublishedFileGetUserFilesResponse {
                            total: Some(31), startindex: Some(0),
                            publishedfiledetails: (1..=30).map(|id| raw(id, "alpha")).collect(),
                            ..Default::default()
                        })
                    }
                }, Duration::from_secs(2)).await;
                assert_eq!(result.as_ref().unwrap_err(), &SubscribedSearchError::Retired);
                old.finish(|| publish(r.request_id, result, || true, &out_old));
                sent
            });
            first_started.await.unwrap();
            assert!(!subscribed(WorkshopQueryCaller::Native, 12), "Browse has its own lane");
            assert!(!subscribed(WorkshopQueryCaller::Legacy, WORKSHOP_QUERY_SUBSCRIBED));
            assert!(turns.superseded_or_duplicate(r.request_id));
            assert!(!turns.superseded_or_duplicate(r.request_id + 1));
            let queued_b = turns.begin(r.request_id + 1).unwrap();
            let current = turns.begin(r.request_id + 2).unwrap();
            assert!(turns.begin(r.request_id + 1).is_none());
            assert!(queued_b.run(async { panic!("superseded B must not start its wire read") }).await.is_none());
            release.send(()).unwrap();
            assert_eq!(scan_old.await.unwrap(), [1]);
            assert!(rx.try_recv().is_err(), "obsolete success and failure are not terminal receipts");

            let newest_id = r.request_id + 2;
            let mut sent_current = Vec::new();
            if clear {
                // The actor uses this same turn for the native blank server
                // page. Never invoke the nonblank search adapter for Clear.
                assert!(!selected(WorkshopQueryCaller::Native, WORKSHOP_QUERY_SUBSCRIBED, ""));
                current.finish(|| out(Event::WorkshopResults { request_id: newest_id, total: 1,
                    items: vec![WorkshopEntry { id: 71, ..Default::default() }],
                }));
            } else {
                let rc = SubscribedSearchRequest { request_id: newest_id, search: "gamma", ..r };
                let result = current.run(search_with(rc, || current.is_current(), |wire| {
                    sent_current.push(wire.page());
                    ready(Ok(CPublishedFileGetUserFilesResponse {
                        total: Some(1), startindex: Some(0),
                        publishedfiledetails: vec![raw(71, "gamma")], ..Default::default()
                    }))
                }, Duration::from_secs(2))).await.expect("current scan must remain live");
                current.finish(|| publish(newest_id, result, || true, &out));
            }
            assert_eq!(sent_current, if clear { vec![] } else { vec![1] });
            assert!(matches!(rx.try_recv().unwrap(), Event::WorkshopResults {
                request_id, total: 1, ref items,
            } if request_id == newest_id && items.len() == 1 && items[0].id == 71));
            assert!(rx.try_recv().is_err(), "only the current read may publish once");

            turns.retire();
            let next_login = turns.begin(newest_id).unwrap();
            assert!(!current.is_current(), "old transport cannot revive across a same-ID login");
            assert!(next_login.is_current());
        }
    }

    #[test]
    fn m27u_workshop_session_paging_rejects_duplicate_zero_and_oversized_items() {
        let r = request();
        let (out, rx) = sink();
        let live = LoginEvents::new(&out);
        let entry = |id| WorkshopEntry { id, title: format!("needle {id}"), ..Default::default() };

        // Duplicate workshop IDs on a page fail closed as Incomplete.
        publish(r.request_id, Ok(SubscribedSearchPage {
            request_id: r.request_id, total: 2, items: vec![entry(7), entry(7)],
        }), || true, &live.chat);
        assert!(matches!(rx.try_recv().unwrap(), Event::WorkshopQueryFailed { request_id, .. }
            if request_id == r.request_id));

        // Zero ID fails closed.
        publish(r.request_id, Ok(SubscribedSearchPage {
            request_id: r.request_id, total: 1, items: vec![entry(0)],
        }), || true, &live.chat);
        assert!(matches!(rx.try_recv().unwrap(), Event::WorkshopQueryFailed { request_id, .. }
            if request_id == r.request_id));

        // Slice exceeding reported total or page cap fails closed.
        publish(r.request_id, Ok(SubscribedSearchPage {
            request_id: r.request_id, total: 1, items: vec![entry(7), entry(8)],
        }), || true, &live.chat);
        assert!(matches!(rx.try_recv().unwrap(), Event::WorkshopQueryFailed { request_id, .. }
            if request_id == r.request_id));

        let oversized: Vec<_> = (1u64..=31).map(entry).collect();
        publish(r.request_id, Ok(SubscribedSearchPage {
            request_id: r.request_id, total: 31, items: oversized,
        }), || true, &live.chat);
        assert!(matches!(rx.try_recv().unwrap(), Event::WorkshopQueryFailed { request_id, .. }
            if request_id == r.request_id));
    }

    #[tokio::test]
    async fn m53z_subscribed_retry_after_game_return_drops_old_terminals() {
        use crate::workshop::subscribed_search::search_with;
        use proto::{CPublishedFileGetUserFilesResponse, PublishedFileDetails};
        use std::{future::ready, time::Duration};

        fn reply(app: u32, start: u32, ids: &[u64], title: &str) -> CPublishedFileGetUserFilesResponse {
            CPublishedFileGetUserFilesResponse {
                total: Some(32),
                startindex: Some(start),
                publishedfiledetails: ids.iter().map(|&id| PublishedFileDetails {
                    result: Some(1), publishedfileid: Some(id), consumer_appid: Some(app),
                    file_type: Some(0), visibility: Some(0), title: Some(title.into()),
                    ..Default::default()
                }).collect(),
                ..Default::default()
            }
        }

        async fn scan(
            turn: &SubscribedRead, r: SubscribedSearchRequest<'_>, first: u64, tail: [u64; 2],
        ) -> Result<SubscribedSearchPage, SubscribedSearchError> {
            let ids = (first..first + 30).collect::<Vec<_>>();
            let mut dispatched = Vec::new();
            let result = turn.run(search_with(r, || turn.is_current(), |wire| {
                assert_eq!(wire.appid, Some(r.app_id));
                let page = wire.page();
                dispatched.push(page);
                ready(Ok(match page {
                    1 => reply(r.app_id, 0, &ids, r.search),
                    2 => reply(r.app_id, 30, &tail, r.search),
                    _ => panic!("a complete two-page snapshot must not poll again"),
                }))
            }, Duration::from_secs(2))).await.expect("the active search must settle");
            assert_eq!(dispatched, [1, 2]);
            result
        }

        let reads = SubscribedReads::default();
        let (out, rx) = sink();
        let login = LoginEvents::new(&out);
        let r = SubscribedSearchRequest { page: 2, search: "bridge", ..request() };
        let original = reads.begin(r.request_id).unwrap();
        // The original game completed a scan but did not publish before the switch.
        let late_a = scan(&original, r, 1, [31, 32]).await;
        let b = SubscribedSearchRequest {
            request_id: r.request_id + 1, app_id: r.app_id + 1, page: 1, search: "tower", ..r
        };
        let other = reads.begin(b.request_id).unwrap();
        let late_b = scan(&other, b, 101, [131, 132]).await;

        // Revisit A with the same keyword/page as the first visit. Reusing
        // scope values must not revive that original request.
        let a = SubscribedSearchRequest { request_id: b.request_id + 1, ..r };
        let failed = reads.begin(a.request_id).unwrap();
        let incomplete = scan(&failed, a, 201, [230, 232]).await;
        assert_eq!(incomplete.as_ref().unwrap_err(), &SubscribedSearchError::Incomplete);
        failed.finish(|| publish(a.request_id, incomplete, || true, &login.chat));
        assert!(matches!(rx.try_recv().unwrap(), Event::WorkshopQueryFailed { request_id, error }
            if request_id == a.request_id && error == SubscribedSearchError::Incomplete.to_string()));

        let retry = SubscribedSearchRequest { request_id: a.request_id + 1, ..a };
        let current = reads.begin(retry.request_id).unwrap();
        assert!(reads.begin(retry.request_id).is_none(), "duplicate dispatch is not a new attempt");
        original.finish(|| publish(r.request_id, late_a, || true, &login.chat));
        other.finish(|| publish(b.request_id, late_b, || true, &login.chat));
        failed.finish(|| publish(a.request_id, Err(SubscribedSearchError::Timeout), || true, &login.chat));
        assert!(rx.try_recv().is_err(), "retired results must not enqueue during retry");

        let result = scan(&current, retry, 201, [231, 232]).await;
        current.finish(|| publish(retry.request_id, result, || true, &login.chat));
        let Event::WorkshopResults { request_id, total, items } = rx.try_recv().unwrap() else {
            panic!("the new attempt must settle with the requested slice");
        };
        assert_eq!((request_id, total), (retry.request_id, 32));
        assert_eq!(items.iter().map(|item| item.id).collect::<Vec<_>>(), [231, 232]);
        assert!(items.iter().all(|item| item.title == "bridge"), "distinct IDs may share a title");
        assert!(rx.try_recv().is_err());
    }
}
