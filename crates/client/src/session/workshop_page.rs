//! Raw admission for Native Workshop Browse and empty-search Subscribed RPCs.
//! Do not turn a hidden/foreign/stale row into a metadata-only actionable entry.
use super::{
    WorkshopQueryCaller, login_events::LoginEvents, workshop_entry_from_detail,
    workshop_search::{NATIVE_REQUEST_BIT, SubscribedRead, SubscribedReads},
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
use std::collections::{HashMap, VecDeque, hash_map::Entry};
use std::sync::{Arc, Mutex, Weak};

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

// Browse uses numbered QueryFiles requests, never the optional opaque wire
// cursor. A full, identical public page at a different number contradicts
// forward progress. Do not guess from partial overlap or filtered pages.
const BROWSE_PAGE_WITNESSES: usize = 8;

#[derive(Default)]
struct BrowsePages(VecDeque<(u32, [u64; NATIVE_PAGE_SIZE as usize])>);

impl BrowsePages {
    fn confirm(&mut self, page: u32, rows: &[WorkshopEntry]) -> Result<(), &'static str> {
        if rows.len() != NATIVE_PAGE_SIZE as usize {
            return Ok(());
        }
        let mut ids = std::array::from_fn(|idx| rows[idx].id);
        ids.sort_unstable();
        if self.0.iter().any(|(previous, known)| *previous != page && *known == ids) {
            return Err(NATIVE_PAGE_UNVERIFIED);
        }
        self.0.retain(|(previous, _)| *previous != page);
        if self.0.len() == BROWSE_PAGE_WITNESSES {
            // Keep the first-page witness even over a long forward traversal.
            let oldest = usize::from(self.0.front().is_some_and(|(previous, _)| *previous == 1));
            self.0.remove(oldest);
        }
        self.0.push_back((page, ids));
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
struct BrowseQuery {
    owner: SteamId,
    launch_epoch: u64,
    app_id: AppId,
    query_type: u32,
    search: Option<String>,
    language: String,
    days: u32,
    tags: Vec<String>,
}

#[derive(Default)]
struct BrowseEvidence {
    query: Option<BrowseQuery>,
    pages: BrowsePages,
}

#[derive(Default)]
pub(super) struct BrowseReads {
    turns: SubscribedReads,
    evidence: Arc<Mutex<BrowseEvidence>>,
}

pub(super) struct BrowseRead {
    turn: SubscribedRead,
    evidence: Arc<Mutex<BrowseEvidence>>,
}

impl BrowseReads {
    fn begin(&self, request: NativePageRequest, query: BrowseQuery) -> Option<BrowseRead> {
        let turn = self.turns.begin(request.request_id)?;
        {
            let mut evidence = self.evidence.lock().ok()?;
            if evidence.query.as_ref() != Some(&query) || request.page.max(1) == 1 {
                *evidence = BrowseEvidence {
                    query: Some(query),
                    pages: BrowsePages::default(),
                };
            }
        }
        Some(BrowseRead {
            turn,
            evidence: Arc::clone(&self.evidence),
        })
    }

    pub(super) fn retire(&mut self) {
        self.turns.retire();
        self.evidence = Arc::default();
    }
}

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

    pub(super) fn begin_browse(
        &self,
        reads: &BrowseReads,
        query_type: u32,
        search: &str,
        language: &str,
        days: u32,
        tags: &[String],
    ) -> Option<BrowseRead> {
        let search = (!search.trim().is_empty()).then(|| search.to_owned());
        reads.begin(
            self.request,
            BrowseQuery {
                owner: self.request.owner,
                launch_epoch: self.request.launch_epoch,
                app_id: self.request.app_id,
                query_type: if search.is_some() { 12 } else { query_type },
                search,
                language: language.to_owned(),
                days,
                tags: tags.to_vec(),
            },
        )
    }

    pub(super) async fn read_browse(
        &self,
        conn: &Connection,
        wire: &CPublishedFileQueryFilesRequest,
        read: BrowseRead,
    ) {
        let attempt = conn.call::<_, CPublishedFileQueryFilesResponse>(
            "PublishedFile.QueryFiles#1",
            wire,
        );
        let Some(response) = read.turn.run(attempt).await else {
            return;
        };
        read.turn.finish(|| {
            self.finish(conn, || {
                let page = response.map_err(|error| error.to_string())?;
                checked_browse_page(self.request, &page, &read.evidence).map_err(str::to_owned)
            });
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

fn checked_browse_page(
    request: NativePageRequest,
    page: &CPublishedFileQueryFilesResponse,
    evidence: &Mutex<BrowseEvidence>,
) -> Result<(u64, Vec<WorkshopEntry>), &'static str> {
    let (total, items) =
        checked_native_page(request, page.total, PagePosition::Browse, &page.publishedfiledetails)?;
    evidence
        .lock()
        .map_err(|_| NATIVE_PAGE_UNVERIFIED)?
        .pages
        .confirm(request.page.max(1), &items)?;
    Ok((total, items))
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
    fn browse_query(search: &str) -> BrowseQuery {
        let r = ticket(1);
        BrowseQuery {
            owner: r.owner,
            launch_epoch: r.launch_epoch,
            app_id: r.app_id,
            query_type: 12,
            search: Some(search.to_owned()),
            language: "schinese".into(),
            days: 7,
            tags: vec!["maps".into()],
        }
    }

    fn browse_reply(ids: impl IntoIterator<Item = u64>) -> CPublishedFileQueryFilesResponse {
        CPublishedFileQueryFilesResponse {
            total: Some(300),
            publishedfiledetails: ids.into_iter().map(public).collect(),
            // Numbered QueryFiles never consumes a cursor, valid or otherwise.
            next_cursor: Some("repeated or unusable cursor".into()),
        }
    }

    #[test]
    fn w53_native_workshop_browse_rejects_repeated_numbered_page_without_guessing_overlap() {
        let reads = BrowseReads::default();
        let first = reads.begin(ticket(1), browse_query("alpha")).unwrap();
        assert_eq!(checked_browse_page(ticket(1), &browse_reply(1..=30), &first.evidence)
            .unwrap().1.len(), 30);
        let next = reads.begin(ticket(2), browse_query("alpha")).unwrap();
        assert!(checked_browse_page(ticket(2), &browse_reply((1..=30).rev()), &next.evidence)
            .is_err(), "a reordered full replay is still not a new numbered page");
        assert_eq!(checked_browse_page(ticket(2), &browse_reply(30..=59), &next.evidence)
            .unwrap().1.len(), 30, "a partial overlap is legitimate");
        let third = reads.begin(ticket(3), browse_query("alpha")).unwrap();
        assert!(checked_browse_page(ticket(3), &browse_reply(30..=59), &third.evidence)
            .is_err(), "the preceding page is also a witness, not just page 1");
        let mut hidden = browse_reply(1..=30);
        hidden.publishedfiledetails.iter_mut().for_each(|row| row.visibility = Some(2));
        let (total, items) = checked_browse_page(ticket(3), &hidden, &third.evidence).unwrap();
        assert_eq!(total, 300);
        assert!(items.is_empty(), "explicitly excluded rows are not duplicates or visible proof");
        assert!(checked_browse_page(ticket(3), &browse_reply(1..=29), &third.evidence).is_err());
        let mut history = third.evidence.lock().unwrap();
        for page in 4..=12 {
            history.pages.confirm(page, &(1..=30).map(|idx| WorkshopEntry {
                id: u64::from(page * 100 + idx), ..Default::default()
            }).collect::<Vec<_>>()).unwrap();
        }
        assert_eq!(history.pages.0.len(), BROWSE_PAGE_WITNESSES);
        drop(history);
        let late = reads.begin(ticket(13), browse_query("alpha")).unwrap();
        let mut replay = browse_reply(1..=30);
        replay.total = Some(390);
        assert!(checked_browse_page(ticket(13), &replay, &late.evidence).is_err());
    }

    #[tokio::test]
    async fn w53_native_workshop_browse_new_filter_retires_late_same_app_success_and_failure() {
        use std::future::ready;
        let (out, rx) = output();
        let login = LoginEvents::new(&out);
        let mut reads = BrowseReads::default();
        let first = reads.begin(ticket(1), browse_query("alpha")).unwrap();
        checked_browse_page(ticket(1), &browse_reply(1..=30), &first.evidence).unwrap();
        let old = reads.begin(ticket(2), browse_query("alpha")).unwrap();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (reply, delayed) = tokio::sync::oneshot::channel::<()>();
        let waiting_turn = reads.begin(ticket(3), browse_query("alpha")).unwrap();
        let waiting = tokio::spawn(async move {
            waiting_turn.turn.run(async {
                entered_tx.send(()).unwrap();
                delayed.await
            }).await
        });
        entered_rx.await.unwrap();
        let new_ticket = NativePageRequest { page: 1, ..ticket(4) };
        let new = reads.begin(new_ticket, browse_query("beta")).unwrap();
        assert!(reads.begin(ticket(2), browse_query("alpha")).is_none());
        assert!(waiting.await.unwrap().is_none(), "already dispatched old read stops waiting");
        assert!(reply.send(()).is_err(), "the superseded read dropped its late reply");
        assert!(old.turn.run(ready("this RPC may already have replied")).await.is_none());
        old.turn.finish(|| publish_native_page(ticket(2).request_id, || true,
            || checked_browse_page(ticket(2), &browse_reply(1..=30), &old.evidence)
                .map_err(str::to_owned), &login.chat));
        old.turn.finish(|| publish_native_page(ticket(2).request_id, || true,
            || Err("late failure".into()), &login.chat));
        assert!(rx.try_recv().is_err(), "no late old-query success or failure");
        new.turn.finish(|| publish_native_page(new_ticket.request_id, || true,
            || checked_browse_page(new_ticket, &browse_reply(1..=30), &new.evidence)
                .map_err(str::to_owned), &login.chat));
        assert!(matches!(rx.try_recv().unwrap(), Event::WorkshopResults {
            request_id, total: 300, items
        } if request_id == new_ticket.request_id && items.first().unwrap().id == 1));
        reads.retire();
        let after_reconnect = reads.begin(new_ticket, browse_query("beta")).unwrap();
        assert!(new.turn.run(ready(())).await.is_none(), "same ID cannot revive across transport");
        assert!(after_reconnect.turn.run(ready(())).await.is_some());
    }

    #[tokio::test]
    async fn w53_native_workshop_browse_return_to_original_retires_old_pages_and_recovers_empty_tail()
     {
        use std::future::ready;

        let (out, rx) = output();
        let login = Arc::new(LoginEvents::new(&out));
        let reads = BrowseReads::default();
        let start = |seq, page, sort, term: &str| {
            let request = NativePageRequest {
                page,
                ..ticket(seq)
            };
            let native = NativePageRead {
                request,
                source: Arc::downgrade(&login),
                output: login.chat.clone(),
            };
            let turn = native
                .begin_browse(&reads, sort, term, "schinese", 7, &["maps".to_owned()])
                .expect("a fresh native request must own its turn");
            (request, turn)
        };
        let publish =
            |(req, read): &(NativePageRequest, BrowseRead),
             response: Result<CPublishedFileQueryFilesResponse, &str>| {
                read.turn.finish(|| {
                    publish_native_page(
                        req.request_id,
                        || true,
                        || {
                            checked_browse_page(
                                *req,
                                &response.map_err(str::to_owned)?,
                                &read.evidence,
                            )
                            .map_err(str::to_owned)
                        },
                        &login.chat,
                    );
                });
            };
        let acknowledge = |req: NativePageRequest, total, expected: Vec<u64>| {
            let Event::WorkshopResults {
                request_id,
                total: actual_total,
                items,
            } = rx.try_recv().expect("an admitted page should publish")
            else {
                panic!("expected a page result");
            };
            assert_eq!(request_id, req.request_id);
            assert_eq!(actual_total, total);
            assert_eq!(items.iter().map(|row| row.id).collect::<Vec<_>>(), expected);
            assert!(
                rx.try_recv().is_err(),
                "one terminal event per simulated response"
            );
        };

        let original = start(1, 1, 0, "");
        publish(&original, Ok(browse_reply(1..=30)));
        acknowledge(original.0, 300, (1..=30).collect());
        let old_page = start(2, 2, 0, "");
        let sorted = start(3, 1, 1, "");
        publish(&sorted, Ok(browse_reply(101..=130)));
        acknowledge(sorted.0, 300, (101..=130).collect());
        let searched = start(4, 1, 1, "bridge");
        publish(&searched, Ok(browse_reply(201..=230)));
        acknowledge(searched.0, 300, (201..=230).collect());
        let old_search_tail = start(5, 3, 1, "bridge");
        let returned = start(6, 1, 0, "");

        assert!(old_page.1.turn.run(ready(())).await.is_none());
        assert!(old_search_tail.1.turn.run(ready(())).await.is_none());
        publish(&old_page, Ok(browse_reply(31..=60)));
        publish(
            &old_search_tail,
            Ok(CPublishedFileQueryFilesResponse {
                total: Some(31),
                ..Default::default()
            }),
        );
        publish(&old_search_tail, Err("late transport failure"));
        assert!(
            rx.try_recv().is_err(),
            "neither old rows, empty-tail success nor error may publish"
        );
        let same_request = NativePageRead {
            request: returned.0,
            source: Arc::downgrade(&login),
            output: login.chat.clone(),
        };
        assert!(
            same_request
                .begin_browse(&reads, 0, "", "schinese", 7, &["maps".into()])
                .is_none()
        );

        publish(&returned, Ok(browse_reply(1..=30)));
        acknowledge(returned.0, 300, (1..=30).collect());
        let replay = start(7, 2, 0, "");
        publish(&replay, Ok(browse_reply((1..=30).rev())));
        assert!(matches!(
            rx.try_recv().unwrap(),
            Event::WorkshopQueryFailed { request_id, error }
                if request_id == replay.0.request_id && error == NATIVE_PAGE_UNVERIFIED
        ));

        let tail = start(8, 3, 0, "");
        let empty = CPublishedFileQueryFilesResponse {
            total: Some(31),
            ..Default::default()
        };
        publish(&tail, Ok(empty));
        acknowledge(tail.0, 31, vec![]);
        let surviving = start(9, 2, 0, "");
        let mut short = browse_reply([31]);
        short.total = Some(31);
        publish(&surviving, Ok(short));
        acknowledge(surviving.0, 31, vec![31]);
    }

    #[test]
    fn m48u_browse_switch_game_and_tags_retries_numbered_tail_without_old_results() {
        let (out, rx) = output();
        let login = Arc::new(LoginEvents::new(&out));
        let reads = BrowseReads::default();
        let start = |seq: u64, app_id, page, term, tag: &str| {
            let request = NativePageRequest {
                app_id,
                page,
                request_id: NATIVE_REQUEST_BIT + seq,
                ..ticket(1)
            };
            let native = NativePageRead {
                request,
                source: Arc::downgrade(&login),
                output: login.chat.clone(),
            };
            let turn = native
                .begin_browse(&reads, 0, term, "schinese", 7, &[tag.to_owned()])
                .expect("a fresh numbered request must own its turn");
            (request, turn)
        };
        let response = |app_id, total, ids: Vec<u64>| CPublishedFileQueryFilesResponse {
            total: Some(total),
            publishedfiledetails: ids
                .into_iter()
                .map(|id| PublishedFileDetails {
                    creator_appid: Some(app_id),
                    consumer_appid: Some(app_id),
                    ..public(id)
                })
                .collect(),
            ..Default::default()
        };
        let finish = |(req, read): &(NativePageRequest, BrowseRead),
                      result: Result<CPublishedFileQueryFilesResponse, &str>| {
            read.turn.finish(|| {
                publish_native_page(
                    req.request_id,
                    || true,
                    || {
                        let response = result.map_err(str::to_owned)?;
                        checked_browse_page(*req, &response, &read.evidence).map_err(str::to_owned)
                    },
                    &login.chat,
                )
            })
        };
        let expect_page = |req: NativePageRequest, count, ids: Vec<u64>| {
            let Event::WorkshopResults { request_id, total, items } = rx.try_recv().unwrap() else {
                panic!("expected results for the current request");
            };
            assert_eq!((request_id, total), (req.request_id, count));
            assert_eq!(items.iter().map(|item| item.id).collect::<Vec<_>>(), ids);
            assert!(rx.try_recv().is_err());
        };
        let old = start(1, APP, 1, "bridge", "maps");
        finish(&old, Ok(response(APP, 62, (1..=30).collect())));
        expect_page(old.0, 62, (1..=30).collect());
        let old_tail = start(2, APP, 2, "bridge", "maps");

        let other_app = APP + 1;
        let first = start(3, other_app, 1, "tower", "puzzle");
        finish(&old_tail, Ok(response(APP, 62, (31..=60).collect())));
        finish(&old_tail, Err("late transport failure"));
        assert!(rx.try_recv().is_err(), "old game page and error must not publish");
        finish(&first, Ok(response(other_app, 32, (101..=130).collect())));
        expect_page(first.0, 32, (101..=130).collect());

        let failed = start(4, other_app, 2, "tower", "puzzle");
        finish(&failed, Err("temporary read failure"));
        assert!(matches!(rx.try_recv().unwrap(), Event::WorkshopQueryFailed { request_id, error }
            if request_id == failed.0.request_id && error == "temporary read failure"));
        let retry = start(5, other_app, 2, "tower", "puzzle");
        finish(&failed, Ok(response(other_app, 32, vec![131, 132])));
        assert!(rx.try_recv().is_err(), "the failed attempt cannot publish after retry");
        finish(&retry, Ok(response(other_app, 32, vec![131, 131])));
        expect_page(retry.0, 32, vec![131]);

        let past_end = start(6, other_app, 3, "tower", "puzzle");
        finish(&past_end, Ok(response(other_app, 32, vec![])));
        expect_page(past_end.0, 32, vec![]);
        let returned = start(7, other_app, 2, "tower", "puzzle");
        finish(&returned, Ok(response(other_app, 32, vec![131, 132])));
        expect_page(returned.0, 32, vec![131, 132]);
    }
}
