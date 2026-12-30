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
use std::sync::Weak;

// The existing desktop native catalog uses the high-bit namespace for
// WorkshopResults. Origin is the caller enum, not inferred from this number.
pub(super) const NATIVE_REQUEST_BIT: u64 = 1 << 63;

pub(super) fn selected(caller: WorkshopQueryCaller, query_type: u32, search: &str) -> bool {
    matches!(caller, WorkshopQueryCaller::Native)
        && crate::workshop::is_subscribed_query(query_type)
        && !search.trim().is_empty()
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
    source: Weak<LoginEvents>, output: Sink,
) {
    let current = || source.strong_count() != 0 && !conn.is_closed()
        && conn.is_logged_on() && conn.steam_id() == request.owner;
    let result = search_subscribed(conn, request, &current).await;
    // The UI retains the original request ID with owner, app, language,
    // search and requested page. Never re-key or recompute the scanner's
    // completed global count; the UI can reject an old reload independently.
    publish(request.request_id, result, current, &output);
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
}
