//! Raw admission for Native Workshop Browse and empty-search Subscribed RPCs.
//! Do not turn a hidden/foreign/stale row into a metadata-only actionable entry.
use super::{
    WorkshopQueryCaller, login_events::LoginEvents, workshop_entry_from_detail,
    workshop_search::NATIVE_REQUEST_BIT,
};
use crate::{
    Event, Sink,
    hub::{MATURE, WorkshopItemFailure},
};
use model::{AppId, SteamId, WorkshopEntry};
use net::Connection;
use proto::{
    CPublishedFileGetUserFilesRequest, CPublishedFileGetUserFilesResponse,
    CPublishedFileQueryFilesRequest, CPublishedFileQueryFilesResponse, PublishedFileDetails,
};
use std::collections::{HashMap, hash_map::Entry};
use std::sync::{Arc, Weak};

// The Native catalog projects this row into a model without scope/visibility.
// Use presence, not proto scalar defaults (e.g. an omitted type/visibility
// decodes as 0), before treating a success row as a public Workshop item.
fn native_workshop_row(row: &PublishedFileDetails, app: AppId) -> Result<(), WorkshopItemFailure> {
    use WorkshopItemFailure::{Hidden, Missing, Private, Rejected, Unavailable};

    if app == 0 || row.publishedfileid() == 0 || row.consumer_appid.is_some_and(|id| id != app) {
        return Err(Rejected);
    }
    match row.result {
        Some(1) => {}
        Some(9) => return Err(Missing),
        Some(15) => return Err(Private),
        Some(_) => return Err(Unavailable),
        None => return Err(Rejected),
    }
    if row.consumer_appid != Some(app) || row.file_type != Some(0) {
        return Err(Rejected);
    }
    if row.banned()
        || row.maybe_inappropriate_sex()
        || row.spoiler_tag()
        || row
            .content_descriptorids
            .iter()
            .any(|code| MATURE.contains(code))
    {
        return Err(Hidden);
    }
    // Public is the only positive catalog/action evidence. Friends-only,
    // private, and unlisted are not public; unknown responses fail closed.
    match row.visibility {
        Some(0) => Ok(()),
        Some(1..=3) => Err(Private),
        _ => Err(Rejected),
    }
}

const NATIVE_PAGE_SIZE: u64 = 30;
const NATIVE_PAGE_UNVERIFIED: &str = "Workshop page could not be verified.";

#[derive(Clone, Copy)]
pub(super) struct NativePageRequest {
    pub owner: SteamId,
    pub launch_epoch: u64,
    pub request_id: u64,
    pub app_id: AppId,
    pub page: u32,
}

impl NativePageRequest {
    fn valid(self) -> bool {
        self.owner != 0
            && self.launch_epoch != 0
            && self.request_id & NATIVE_REQUEST_BIT != 0
            && self.app_id != 0
    }
}

#[derive(Clone, Copy)]
enum PagePosition {
    // QueryFiles does not echo an offset. Its rows stay bound to this RPC's ticket.
    Browse,
    Subscribed(Option<u32>),
}

pub(super) struct NativePageRead {
    request: NativePageRequest,
    source: Weak<LoginEvents>,
    output: Sink,
}

// These wire constraints narrow the catalog read only; they never stand in
// for the public, per-row proof below and do not grant subscription access.
pub(super) fn scope_browse(req: &mut CPublishedFileQueryFilesRequest) {
    req.filetype = Some(0); // matching type: Workshop Items
    req.return_details = Some(true);
    req.excluded_content_descriptors = MATURE.to_vec();
}

pub(super) fn scope_subscribed(req: &mut CPublishedFileGetUserFilesRequest) {
    req.filetype = Some(0);
    req.excluded_content_descriptors = MATURE.to_vec();
}

impl NativePageRead {
    pub(super) fn admit(
        request: NativePageRequest,
        online_with_language: bool,
        conn: &Connection,
        source: &Arc<LoginEvents>,
    ) -> Option<Self> {
        // Keep only the original login's revocable sink and a weak witness.
        // A worker must not keep the previous login alive across a switch.
        let read = Self {
            request,
            source: Arc::downgrade(source),
            output: source.chat.clone(),
        };
        if !request.valid() || !online_with_language || !read.is_current(conn) {
            (read.output)(
                WorkshopQueryCaller::Native
                    .failure(request.request_id, NATIVE_PAGE_UNVERIFIED.to_owned()),
            );
            return None;
        }
        Some(read)
    }

    pub(super) fn is_current(&self, conn: &Connection) -> bool {
        self.source.strong_count() != 0
            && !conn.is_closed()
            && conn.is_logged_on()
            && conn.steam_id() == self.request.owner
    }

    pub(super) fn finish_browse(
        &self,
        conn: &Connection,
        response: Result<CPublishedFileQueryFilesResponse, net::Error>,
    ) {
        self.finish(conn, || {
            let page = response.map_err(|error| error.to_string())?;
            self.decode_page(page.total, PagePosition::Browse, &page.publishedfiledetails)
        });
    }

    pub(super) fn finish_subscribed(
        &self,
        conn: &Connection,
        response: Result<CPublishedFileGetUserFilesResponse, net::Error>,
    ) {
        self.finish(conn, || {
            let page = response.map_err(|error| error.to_string())?;
            self.decode_page(
                page.total,
                PagePosition::Subscribed(page.startindex),
                &page.publishedfiledetails,
            )
        });
    }

    fn decode_page(
        &self,
        total: Option<u32>,
        position: PagePosition,
        rows: &[PublishedFileDetails],
    ) -> Result<(u64, Vec<WorkshopEntry>), String> {
        checked_native_page(self.request, total, position, rows).map_err(str::to_owned)
    }

    fn finish(
        &self,
        conn: &Connection,
        read: impl FnOnce() -> Result<(u64, Vec<WorkshopEntry>), String>,
    ) {
        publish_native_page(
            self.request.request_id,
            || self.is_current(conn),
            read,
            &self.output,
        );
    }
}

fn publish_native_page(
    request_id: u64,
    current: impl Fn() -> bool,
    read: impl FnOnce() -> Result<(u64, Vec<WorkshopEntry>), String>,
    output: &Sink,
) {
    if !current() {
        return;
    }
    // The production sink independently rechecks revocation through enqueue.
    let event = match read() {
        Ok((total, items)) => Event::WorkshopResults {
            request_id,
            total,
            items,
        },
        Err(error) => WorkshopQueryCaller::Native.failure(request_id, error),
    };
    if current() {
        output(event);
    }
}

fn checked_native_page(
    request: NativePageRequest,
    total: Option<u32>,
    position: PagePosition,
    rows: &[PublishedFileDetails],
) -> Result<(u64, Vec<WorkshopEntry>), &'static str> {
    let total = u64::from(total.ok_or(NATIVE_PAGE_UNVERIFIED)?);
    let offset = u64::from(request.page.max(1) - 1) * NATIVE_PAGE_SIZE;
    let remaining = total.saturating_sub(offset);
    // A later subscribed slice with live rows needs a corroborated position;
    // absence on the initial slice or an independently proven empty end is OK.
    let located = match position {
        PagePosition::Browse => true,
        PagePosition::Subscribed(Some(index)) => {
            matches!(u64::from(index).checked_sub(offset), Some(0 | 1))
        }
        PagePosition::Subscribed(None) => offset == 0 || (remaining == 0 && rows.is_empty()),
    };
    if !request.valid() || !located
        // An underfilled raw slice is not a complete negative (or positive) page.
        || rows.len() as u64 != remaining.min(NATIVE_PAGE_SIZE)
    {
        return Err(NATIVE_PAGE_UNVERIFIED);
    }

    // Classify the entire raw page before copying any row metadata. An
    // excluded duplicate cannot be restored by a later visible copy.
    let mut by_id: HashMap<u64, (usize, &PublishedFileDetails)> = HashMap::with_capacity(rows.len());
    let mut ordered: Vec<Option<&PublishedFileDetails>> = Vec::with_capacity(rows.len());
    let mut had_conflict = false;
    for row in rows {
        let id = row
            .publishedfileid
            .filter(|&id| id != 0)
            .ok_or(NATIVE_PAGE_UNVERIFIED)?;
        if matches!(position, PagePosition::Browse)
            && row.creator_appid.is_some_and(|id| id != request.app_id)
        {
            return Err(NATIVE_PAGE_UNVERIFIED);
        }
        let visible = match native_workshop_row(row, request.app_id) {
            Ok(()) => Some(row),
            Err(
                WorkshopItemFailure::Missing
                | WorkshopItemFailure::Private
                | WorkshopItemFailure::Hidden,
            ) => None,
            _ => return Err(NATIVE_PAGE_UNVERIFIED),
        };
        match by_id.entry(id) {
            Entry::Vacant(slot) => {
                slot.insert((ordered.len(), row));
                ordered.push(visible);
            }
            Entry::Occupied(slot) => {
                let &(idx, first) = slot.get();
                let old = &mut ordered[idx];
                if *old != visible || first != row {
                    *old = None;
                    had_conflict = true;
                }
            }
        }
    }

    // A non-empty raw page where every row was unambiguously classified as
    // explicitly excluded (Missing / Private / Hidden) with no conflicting
    // duplicates still confirms this page cursor and its genuine non-zero
    // total without leaking excluded metadata. Reject if the empty projection
    // came from conflicting duplicate rows.
    if !rows.is_empty() && ordered.iter().all(Option::is_none) && had_conflict {
        return Err(NATIVE_PAGE_UNVERIFIED);
    }
    // Keep server paging; filtered or omitted rows are never negative
    // subscription evidence. An explicit empty/out-of-range page still
    // carries its genuine total so the catalog can rebase as before.
    Ok((
        total,
        ordered
            .into_iter()
            .flatten()
            .map(workshop_entry_from_detail)
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, sync::mpsc};

    const APP: AppId = 42;

    fn ticket(page: u32) -> NativePageRequest {
        NativePageRequest {
            owner: 7,
            launch_epoch: 3,
            request_id: NATIVE_REQUEST_BIT + u64::from(page),
            app_id: APP,
            page,
        }
    }

    fn public(id: u64) -> PublishedFileDetails {
        PublishedFileDetails {
            publishedfileid: Some(id),
            consumer_appid: Some(APP),
            creator_appid: Some(APP),
            file_type: Some(0),
            result: Some(1),
            visibility: Some(0),
            title: Some(format!("public {id}")),
            ..Default::default()
        }
    }

    fn output() -> (Sink, mpsc::Receiver<Event>) {
        let (tx, rx) = mpsc::channel();
        (Arc::new(move |event| tx.send(event).unwrap()), rx)
    }

    #[test]
    fn m25g_catalog_scope_narrows_wire_filters_without_replacing_query_identity() {
        let mut browse = CPublishedFileQueryFilesRequest {
            appid: Some(APP),
            creator_appid: Some(APP),
            page: Some(2),
            numperpage: Some(30),
            query_type: Some(12),
            requiredtags: vec!["tag".into()],
            search_text: Some("needle".into()),
            language: Some(6),
            ..Default::default()
        };
        scope_browse(&mut browse);
        assert_eq!(
            (
                browse.appid,
                browse.creator_appid,
                browse.page,
                browse.numperpage,
                browse.query_type
            ),
            (Some(APP), Some(APP), Some(2), Some(30), Some(12))
        );
        assert_eq!(
            (browse.filetype, browse.return_details, browse.admin_query),
            (Some(0), Some(true), None)
        );
        assert_eq!(
            (
                browse.search_text.as_deref(),
                browse.language,
                browse.requiredtags.as_slice()
            ),
            (Some("needle"), Some(6), &["tag".to_owned()][..])
        );
        assert_eq!(browse.excluded_content_descriptors, MATURE.to_vec());

        let mut sub = CPublishedFileGetUserFilesRequest {
            appid: Some(APP),
            steamid: Some(7),
            r#type: Some("mysubscriptions".into()),
            page: Some(3),
            numperpage: Some(30),
            ids_only: Some(false),
            ..Default::default()
        };
        scope_subscribed(&mut sub);
        assert_eq!(
            (
                sub.appid,
                sub.steamid,
                sub.page,
                sub.numperpage,
                sub.r#type.as_deref()
            ),
            (
                Some(APP),
                Some(7),
                Some(3),
                Some(30),
                Some("mysubscriptions")
            )
        );
        assert_eq!(
            (sub.filetype, sub.ids_only, sub.admin_query),
            (Some(0), Some(false), None)
        );
        assert_eq!(sub.excluded_content_descriptors, MATURE.to_vec());
    }

    #[test]
    fn m25g_catalog_multi_page_never_publishes_a_foreign_or_shifted_slice() {
        let (out, rx) = output();
        let login = LoginEvents::new(&out);
        let request = ticket(2);
        let row = public(31);
        for (position, items, ok) in [
            (PagePosition::Browse, vec![row.clone()], true),
            (
                PagePosition::Browse,
                vec![PublishedFileDetails {
                    consumer_appid: Some(9),
                    ..row.clone()
                }],
                false,
            ),
            (
                PagePosition::Browse,
                vec![PublishedFileDetails {
                    creator_appid: Some(9),
                    ..row.clone()
                }],
                false,
            ),
            (PagePosition::Subscribed(Some(0)), vec![public(1)], false),
            (PagePosition::Subscribed(None), vec![public(1)], false),
            (PagePosition::Subscribed(Some(29)), vec![public(30)], false),
            (PagePosition::Subscribed(Some(32)), vec![public(32)], false),
            (PagePosition::Subscribed(Some(30)), vec![row.clone()], true),
            (
                PagePosition::Subscribed(Some(31)),
                vec![PublishedFileDetails {
                    creator_appid: Some(9),
                    ..row.clone()
                }],
                true,
            ),
        ] {
            publish_native_page(
                request.request_id,
                || true,
                || checked_native_page(request, Some(31), position, &items).map_err(str::to_owned),
                &login.chat,
            );
            let event = rx.try_recv().unwrap();
            if ok {
                assert!(
                    matches!(event, Event::WorkshopResults { request_id, total: 31, items }
                    if request_id == request.request_id && items.len() == 1 && items[0].id == 31)
                );
            } else {
                assert!(
                    matches!(event, Event::WorkshopQueryFailed { request_id, .. } if request_id == request.request_id)
                );
            }
        }
    }

    #[test]
    fn m25g_catalog_excluded_duplicate_cannot_reappear_as_an_actionable_row() {
        let a = public(1);
        let other = public(2);
        for forbidden in [
            PublishedFileDetails {
                visibility: Some(1),
                ..a.clone()
            },
            PublishedFileDetails {
                visibility: Some(2),
                ..a.clone()
            },
            PublishedFileDetails {
                visibility: Some(3),
                ..a.clone()
            },
            PublishedFileDetails {
                banned: Some(true),
                ..a.clone()
            },
            PublishedFileDetails {
                maybe_inappropriate_sex: Some(true),
                ..a.clone()
            },
            PublishedFileDetails {
                spoiler_tag: Some(true),
                ..a.clone()
            },
            PublishedFileDetails {
                content_descriptorids: vec![3],
                ..a.clone()
            },
            PublishedFileDetails {
                result: Some(9),
                ..a.clone()
            },
            PublishedFileDetails {
                result: Some(15),
                ..a.clone()
            },
            PublishedFileDetails {
                title: Some("conflicting public copy".into()),
                ..a.clone()
            },
        ] {
            for rows in [
                vec![a.clone(), forbidden.clone(), a.clone(), other.clone()],
                vec![forbidden.clone(), a.clone(), a.clone(), other.clone()],
            ] {
                let (total, page) =
                    checked_native_page(ticket(1), Some(4), PagePosition::Browse, &rows).unwrap();
                assert_eq!(total, 4);
                assert_eq!(page.iter().map(|r| r.id).collect::<Vec<_>>(), vec![2]);
            }
        }
        let (_, dedup) = checked_native_page(
            ticket(1),
            Some(3),
            PagePosition::Browse,
            &[other.clone(), a.clone(), other.clone()],
        )
        .unwrap();
        assert_eq!(dedup.iter().map(|r| r.id).collect::<Vec<_>>(), vec![2, 1]);
    }

    #[test]
    fn m25g_catalog_empty_requires_positive_total_and_page_evidence() {
        let pos = PagePosition::Browse;
        let a = public(1);
        for invalid in [
            PublishedFileDetails {
                result: None,
                ..a.clone()
            },
            PublishedFileDetails {
                result: Some(2),
                ..a.clone()
            },
            PublishedFileDetails {
                consumer_appid: None,
                ..a.clone()
            },
            PublishedFileDetails {
                publishedfileid: None,
                ..a.clone()
            },
            PublishedFileDetails {
                publishedfileid: Some(0),
                ..a.clone()
            },
            PublishedFileDetails {
                file_type: None,
                ..a.clone()
            },
            PublishedFileDetails {
                file_type: Some(2),
                ..a.clone()
            },
            PublishedFileDetails {
                visibility: None,
                ..a.clone()
            },
            PublishedFileDetails {
                visibility: Some(4),
                ..a.clone()
            },
        ] {
            assert!(checked_native_page(ticket(1), Some(1), pos, &[invalid]).is_err());
        }
        // An explicitly private row on a verified single-item page confirms
        // the non-zero total with an empty visible projection and no leaked metadata.
        let (t, p) = checked_native_page(
            ticket(1),
            Some(1),
            pos,
            &[PublishedFileDetails {
                visibility: Some(2),
                title: Some("private title".into()),
                ..a.clone()
            }],
        )
        .unwrap();
        assert!(t == 1 && p.is_empty());
        for position in [pos, PagePosition::Subscribed(None)] {
            assert!(checked_native_page(ticket(1), None, position, &[]).is_err());
            assert!(checked_native_page(ticket(1), Some(2), position, &[]).is_err());
            assert!(checked_native_page(ticket(1), Some(31), position, &[a.clone()]).is_err());
            assert!(checked_native_page(ticket(2), Some(30), position, &[a.clone()]).is_err());
            let (t, p) = checked_native_page(ticket(1), Some(0), position, &[]).unwrap();
            assert!(t == 0 && p.is_empty());
            let (t, p) = checked_native_page(ticket(3), Some(31), position, &[]).unwrap();
            assert!(t == 31 && p.is_empty());
        }
    }

    #[test]
    fn m25g_catalog_signed_sink_discards_retired_during_parse_before_enqueue() {
        let request = ticket(1);
        let (out, rx) = output();
        let login = LoginEvents::new(&out);
        let gated = login.chat.clone();
        let live = Cell::new(true);
        publish_native_page(
            request.request_id,
            || live.get(),
            || {
                live.set(false);
                Ok((0, Vec::new()))
            },
            &gated,
        );
        assert!(rx.try_recv().is_err());
        publish_native_page(
            request.request_id,
            || true,
            || {
                drop(login);
                Err("late".into())
            },
            &gated,
        );
        assert!(rx.try_recv().is_err());
        let next = LoginEvents::new(&out);
        publish_native_page(
            request.request_id + 1,
            || true,
            || Ok((0, Vec::new())),
            &next.chat,
        );
        assert!(
            matches!(rx.try_recv().unwrap(), Event::WorkshopResults { request_id, total: 0, .. } if request_id == request.request_id + 1)
        );
    }

    #[test]
    fn w53_verified_filtered_native_workshop_page_keeps_pager() {
        let (out, rx) = output();
        let login = LoginEvents::new(&out);

        // Page 1: total=31, all 30 rows explicitly removed / private / hidden.
        let filtered_page1: Vec<PublishedFileDetails> = (1..=30)
            .map(|i| {
                let mut row = public(i);
                row.title = Some(format!("filtered-secret-{i}"));
                match i % 6 {
                    0 => row.result = Some(9),                  // Missing
                    1 => row.result = Some(15),                 // Private
                    2 => row.visibility = Some(2),              // Private
                    3 => row.banned = Some(true),               // Hidden
                    4 => row.spoiler_tag = Some(true),          // Hidden
                    _ => row.content_descriptorids = vec![3],   // Hidden (MATURE)
                }
                row
            })
            .collect();
        let page2_row = public(31);

        for (pos1, pos2) in [
            (PagePosition::Browse, PagePosition::Browse),
            (PagePosition::Subscribed(Some(0)), PagePosition::Subscribed(Some(30))),
            (PagePosition::Subscribed(None), PagePosition::Subscribed(Some(31))),
        ] {
            let req1 = ticket(1);
            publish_native_page(
                req1.request_id,
                || true,
                || checked_native_page(req1, Some(31), pos1, &filtered_page1).map_err(str::to_owned),
                &login.chat,
            );
            assert!(matches!(
                rx.try_recv().unwrap(),
                Event::WorkshopResults { request_id, total: 31, items }
                    if request_id == req1.request_id && items.is_empty()
            ));

            let req2 = ticket(2);
            publish_native_page(
                req2.request_id,
                || true,
                || checked_native_page(req2, Some(31), pos2, &[page2_row.clone()]).map_err(str::to_owned),
                &login.chat,
            );
            assert!(matches!(
                rx.try_recv().unwrap(),
                Event::WorkshopResults { request_id, total: 31, items }
                    if request_id == req2.request_id
                        && items.len() == 1
                        && items[0].id == 31
                        && items[0].title == "public 31"
            ));

            // True total=0 still yields total=0 with empty items.
            let req0 = ticket(1);
            publish_native_page(
                req0.request_id,
                || true,
                || checked_native_page(req0, Some(0), pos1, &[]).map_err(str::to_owned),
                &login.chat,
            );
            assert!(matches!(
                rx.try_recv().unwrap(),
                Event::WorkshopResults { request_id, total: 0, items }
                    if request_id == req0.request_id && items.is_empty()
            ));
        }

        // Unverified / contradictory pages still fail closed with WorkshopQueryFailed:
        // short page, out-of-range, foreign app, unknown result, and conflicting duplicates.
        let private1 = PublishedFileDetails { visibility: Some(2), ..public(1) };
        let missing1 = PublishedFileDetails { result: Some(9), ..public(1) };
        let conflict_public1 = PublishedFileDetails { title: Some("conflict".into()), ..public(1) };
        for (req, total, pos, rows) in [
            (ticket(1), Some(31), PagePosition::Browse, filtered_page1[..29].to_vec()),
            (ticket(2), Some(30), PagePosition::Browse, vec![private1.clone()]),
            (
                ticket(1),
                Some(1),
                PagePosition::Browse,
                vec![PublishedFileDetails { consumer_appid: Some(APP + 1), ..private1.clone() }],
            ),
            (
                ticket(1),
                Some(1),
                PagePosition::Browse,
                vec![PublishedFileDetails { creator_appid: Some(APP + 1), ..private1.clone() }],
            ),
            (
                ticket(1),
                Some(1),
                PagePosition::Browse,
                vec![PublishedFileDetails { result: Some(2), ..public(1) }],
            ),
            (ticket(1), Some(2), PagePosition::Browse, vec![public(1), private1.clone()]),
            (ticket(1), Some(2), PagePosition::Browse, vec![public(1), conflict_public1]),
            (ticket(1), Some(2), PagePosition::Browse, vec![private1, missing1]),
        ] {
            publish_native_page(
                req.request_id,
                || true,
                || checked_native_page(req, total, pos, &rows).map_err(str::to_owned),
                &login.chat,
            );
            assert!(matches!(
                rx.try_recv().unwrap(),
                Event::WorkshopQueryFailed { request_id, .. } if request_id == req.request_id
            ));
        }
    }
}
