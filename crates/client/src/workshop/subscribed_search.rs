//! Bounded, read-only search of the authenticated account's subscriptions.
//! GetUserFiles has no proven full-text parameter. Only publish the visible
//! match count and requested slice after all raw subscription pages validate.

use super::{SUBSCRIPTION_MAX_PAGES, SubscriptionScan};
use model::{AppId, SteamId, WorkshopEntry};
use net::Connection;
use proto::{CPublishedFileGetUserFilesRequest, CPublishedFileGetUserFilesResponse, PublishedFileDetails};
use std::future::Future;
use std::time::Duration;

const PAGE_SIZE: usize = 30;
const MAX_ROWS: usize = PAGE_SIZE * SUBSCRIPTION_MAX_PAGES as usize;
const ATTEMPT_BUDGET: Duration = Duration::from_secs(18);

/// Capture these fields from one admitted native query, never from a later
/// login or visit. Blank search stays on the existing server-page path.
#[derive(Clone, Copy)]
pub(crate) struct SubscribedSearchRequest<'a> {
    pub owner: SteamId,
    pub launch_epoch: u64,
    pub request_id: u64,
    pub app_id: AppId,
    pub language: &'a str,
    pub page: u32,
    pub search: &'a str,
}

#[derive(Debug)]
pub(crate) struct SubscribedSearchPage {
    pub request_id: u64,
    pub total: u64,
    pub items: Vec<WorkshopEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubscribedSearchError {
    InvalidRequest,
    Retired,
    Incomplete,
    Limit,
    ReadFailed,
    Timeout,
}

impl std::fmt::Display for SubscribedSearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidRequest => "Workshop subscription search request is invalid.",
            Self::Retired => "Workshop subscription search is no longer current.",
            Self::Incomplete => "Workshop subscription search is incomplete. Try again.",
            Self::Limit => "Workshop subscription search exceeds the scan limit.",
            Self::ReadFailed => "Could not read Workshop subscriptions. Try again.",
            Self::Timeout => "Workshop subscription search timed out. Try again.",
        })
    }
}

/// Native session adapter. Supply the existing login/transport liveness
/// check (the downgraded workshop_events source); retain the UI's current
/// request-ID and query-key gate. A retired attempt must not publish an
/// error or result into a newer login. The returned ID is the original ID.
pub(crate) async fn search_subscribed(
    conn: &Connection,
    request: SubscribedSearchRequest<'_>,
    is_current: impl Fn() -> bool,
) -> Result<SubscribedSearchPage, SubscribedSearchError> {
    search_with(
        request,
        || is_current() && !conn.is_closed() && conn.is_logged_on() && conn.steam_id() == request.owner,
        |wire| async move {
            conn.call::<_, CPublishedFileGetUserFilesResponse>("PublishedFile.GetUserFiles#1", &wire)
                .await
                .map_err(|_| SubscribedSearchError::ReadFailed)
        },
        ATTEMPT_BUDGET,
    )
    .await
}

fn get_user_files(request: SubscribedSearchRequest<'_>, page: u32) -> CPublishedFileGetUserFilesRequest {
    CPublishedFileGetUserFilesRequest {
        steamid: Some(request.owner),
        appid: Some(request.app_id),
        page: Some(page),
        numperpage: Some(PAGE_SIZE as u32),
        r#type: Some("mysubscriptions".into()),
        filetype: Some(0),
        excluded_content_descriptors: crate::hub::MATURE.to_vec(),
        ids_only: Some(false),
        return_previews: Some(true),
        return_short_description: Some(true),
        return_vote_data: Some(true),
        return_tags: Some(true),
        cache_max_age_seconds: Some(0),
        language: Some(crate::hub::language_id(request.language)),
        ..Default::default()
    }
}

pub(crate) async fn search_with<F, Fut>(
    request: SubscribedSearchRequest<'_>,
    is_current: impl Fn() -> bool,
    mut fetch: F,
    budget: Duration,
) -> Result<SubscribedSearchPage, SubscribedSearchError>
where
    F: FnMut(CPublishedFileGetUserFilesRequest) -> Fut,
    Fut: Future<Output = Result<CPublishedFileGetUserFilesResponse, SubscribedSearchError>>,
{
    use SubscribedSearchError as ErrKind;
    let needle = search_key(request.search.trim());
    if request.owner == 0 || request.launch_epoch == 0 || request.request_id == 0
        || request.app_id == 0 || needle.is_empty()
    {
        return Err(ErrKind::InvalidRequest);
    }
    if !is_current() {
        return Err(ErrKind::Retired);
    }
    // The visible page may be past the new last page; return the proven
    // total and that empty slice so the current UI can rebase normally.
    let first = u64::from(request.page.max(1) - 1) * PAGE_SIZE as u64;
    let mut scan = SubscriptionScan::default();
    let mut count = 0u64;
    let mut items = Vec::new();
    let attempt = tokio::time::timeout(budget, async {
        for page in 1..=SUBSCRIPTION_MAX_PAGES {
            if !is_current() {
                return Err(ErrKind::Retired);
            }
            let reply = fetch(get_user_files(request, page)).await;
            if !is_current() {
                return Err(ErrKind::Retired);
            }
            let reply = reply?;
            if reply.total.is_some_and(|total| total as usize > MAX_ROWS) {
                return Err(ErrKind::Limit);
            }
            let complete = scan.page_with_size(&reply, PAGE_SIZE).map_err(|_| ErrKind::Incomplete)?;
            for row in &reply.publishedfiledetails {
                if !visible(row, request.app_id)? || !matches_needle(row, &needle) {
                    continue;
                }
                if (first..first + PAGE_SIZE as u64).contains(&count) {
                    items.push(to_entry(row));
                }
                count += 1;
            }
            if complete {
                return Ok(SubscribedSearchPage { request_id: request.request_id, total: count, items });
            }
        }
        Err(ErrKind::Incomplete)
    })
    .await;
    if !is_current() {
        return Err(ErrKind::Retired);
    }
    attempt.map_err(|_| ErrKind::Timeout)?
}

// Apply visibility before comparing or copying metadata. Restricted rows
// structurally count only toward raw scan completeness. Unexplained row
// failures or contradictory app identity are not negative search evidence.
fn visible(row: &PublishedFileDetails, app_id: AppId) -> Result<bool, SubscribedSearchError> {
    if row.consumer_appid.is_some_and(|received| received != app_id) {
        return Err(SubscribedSearchError::Incomplete);
    }
    match row.result {
        Some(1) => {}
        // A missing or inaccessible item is a raw subscription, not a hit.
        Some(9 | 15) => return Ok(false),
        _ => return Err(SubscribedSearchError::Incomplete),
    }
    if row.banned()
        || row.maybe_inappropriate_sex()
        || row.spoiler_tag()
        || row.content_descriptorids.iter().any(|c| crate::hub::MATURE.contains(c))
    {
        return Ok(false);
    }
    if row.consumer_appid != Some(app_id) {
        return Err(SubscribedSearchError::Incomplete);
    }
    // Match the public Workshop page's admission rule. Absent proto
    // scalars must not default to the public file type or visibility.
    Ok(row.file_type == Some(0) && row.visibility == Some(0))
}

fn search_key(text: &str) -> String {
    // Lowercasing a string uses Greek final sigma at a word boundary, but
    // a query can end in the middle of that same word in a title or summary.
    let lower = text.to_lowercase();
    if lower.contains('ς') {
        lower.replace('ς', "σ")
    } else {
        lower
    }
}

// Preserve the native policy: case-folded title, short description and ID.
// Tags are display data (only non-admin tags); neither tag text nor a full
// description is an extra search surface.
fn matches_needle(row: &PublishedFileDetails, needle: &str) -> bool {
    search_key(row.title()).contains(needle)
        || search_key(row.short_description()).contains(needle)
        || row.publishedfileid().to_string().contains(needle)
}

fn to_entry(row: &PublishedFileDetails) -> WorkshopEntry {
    WorkshopEntry {
        id: row.publishedfileid(),
        title: row.title().to_owned(),
        preview: Some(row.preview_url().to_owned()).filter(|url| !url.is_empty()),
        description: row.short_description().to_owned(),
        size: row.file_size(),
        subscriptions: row.subscriptions() as u64,
        favorited: row.favorited() as u64,
        updated: row.time_updated() as u64,
        votes_up: row.vote_data.as_ref().map(|v| v.votes_up()).unwrap_or(0),
        votes_down: row.vote_data.as_ref().map(|v| v.votes_down()).unwrap_or(0),
        tags: row
            .tags
            .iter()
            .filter(|t| !t.adminonly() && !t.tag().is_empty())
            .map(|t| t.tag().to_owned())
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::published_file_details::Tag;
    use std::cell::Cell;
    use std::future::{pending, ready};

    const OWNER: SteamId = 1;
    const APP: AppId = 620;

    fn request(search: &str, page: u32) -> SubscribedSearchRequest<'_> {
        SubscribedSearchRequest {
            owner: OWNER,
            launch_epoch: 7,
            request_id: 42,
            app_id: APP,
            language: "schinese",
            page,
            search,
        }
    }

    fn detail(id: u64, title: &str) -> PublishedFileDetails {
        PublishedFileDetails {
            result: Some(1),
            publishedfileid: Some(id),
            consumer_appid: Some(APP),
            file_type: Some(0),
            visibility: Some(0),
            title: Some(title.into()),
            ..Default::default()
        }
    }

    fn packet(
        total: Option<u32>,
        startindex: Option<u32>,
        publishedfiledetails: Vec<PublishedFileDetails>,
    ) -> CPublishedFileGetUserFilesResponse {
        CPublishedFileGetUserFilesResponse { total, startindex, publishedfiledetails, ..Default::default() }
    }

    async fn scan(
        seek: SubscribedSearchRequest<'_>,
        mut replies: impl Iterator<Item = Result<CPublishedFileGetUserFilesResponse, SubscribedSearchError>>,
    ) -> Result<SubscribedSearchPage, SubscribedSearchError> {
        search_with(
            seek,
            || true,
            |_| ready(replies.next().expect("unexpected extra raw page")),
            ATTEMPT_BUDGET,
        )
        .await
    }

    fn rows(ids: impl IntoIterator<Item = u64>, title: &str) -> Vec<PublishedFileDetails> {
        ids.into_iter().map(|id| detail(id, title)).collect()
    }

    fn ids(result: &SubscribedSearchPage) -> Vec<u64> {
        result.items.iter().map(|row| row.id).collect()
    }

    #[tokio::test]
    async fn workshop_subscribed_search_reaches_31_and_uses_fresh_exact_get_user_files() {
        let mut performed = Vec::new();
        let result = search_with(
            request("  pOrTaL  ", 1),
            || true,
            |rq| {
                assert_eq!(rq.steamid, Some(OWNER));
                assert_eq!(rq.appid, Some(APP));
                assert_eq!(rq.numperpage, Some(30));
                assert_eq!(rq.r#type.as_deref(), Some("mysubscriptions"));
                assert_eq!(rq.filetype, Some(0));
                assert_eq!(rq.excluded_content_descriptors.as_slice(), crate::hub::MATURE);
                assert_eq!(rq.language, Some(crate::hub::language_id("schinese")));
                assert_eq!(rq.cache_max_age_seconds, Some(0));
                assert_eq!(rq.ids_only, Some(false));
                assert_eq!(rq.return_short_description, Some(true));
                assert_eq!(rq.return_tags, Some(true));
                assert!(rq.requiredtags.is_empty());
                let page = rq.page.unwrap();
                performed.push(page);
                ready(Ok(match page {
                    1 => packet(Some(31), None, rows(1..=30, "no hit")),
                    2 => packet(Some(31), Some(31), rows([31], "Portal")),
                    _ => panic!("attempt must end after the proven total"),
                }))
            },
            ATTEMPT_BUDGET,
        )
        .await
        .unwrap();
        assert_eq!(performed, [1, 2]);
        assert_eq!((result.request_id, result.total, ids(&result)), (42, 1, vec![31]));
    }

    #[tokio::test]
    async fn workshop_subscribed_search_slices_matches_not_raw_pages_and_preserves_order() {
        // 61 raw rows; only the last 31 match. No sorting by ID.
        let snapshot = || [
            Ok(packet(Some(61), Some(0), rows(1..=30, "no"))),
            Ok(packet(Some(61), Some(30), rows((31..=60).rev(), "hit"))),
            Ok(packet(Some(61), Some(60), rows([61], "hit"))),
        ];
        let first = scan(request("hit", 0), snapshot().into_iter()).await.unwrap();
        assert_eq!(first.total, 31);
        assert_eq!(ids(&first), (31..=60).rev().collect::<Vec<_>>());
        let second = scan(request("hit", 2), snapshot().into_iter()).await.unwrap();
        assert_eq!((second.total, ids(&second)), (31, vec![61]));
        let old_page = scan(request("hit", u32::MAX), snapshot().into_iter()).await.unwrap();
        assert_eq!((old_page.total, ids(&old_page)), (31, Vec::new()));
    }

    #[tokio::test]
    async fn workshop_subscribed_search_only_searches_visible_title_short_text_and_id() {
        let mut denied = detail(11, "needle");
        denied.result = Some(15);
        denied.consumer_appid = None;
        let mut banned = detail(12, "needle");
        banned.banned = Some(true);
        let mut mature = detail(13, "needle");
        mature.content_descriptorids.push(crate::hub::MATURE[0]);
        let mut sexual = detail(14, "needle");
        sexual.maybe_inappropriate_sex = Some(true);
        let mut spoiler = detail(15, "needle");
        spoiler.spoiler_tag = Some(true);
        let mut long_only = detail(16, "no");
        long_only.file_description = Some("needle".into());
        let tag = |name: &str, adminonly: bool| Tag {
            tag: Some(name.into()),
            adminonly: Some(adminonly),
            ..Default::default()
        };
        long_only.tags.push(tag("needle", false));
        let mut short = detail(17, "no");
        short.short_description = Some("NeEdLe in summary".into());
        short.tags = vec![tag("display", false), tag("admin secret", true), tag("", false)];
        let sample = vec![denied, banned, mature, sexual, spoiler, long_only, short];
        let snapshot = || std::iter::once(Ok(packet(Some(7), Some(0), sample.clone())));
        let found = scan(request("needle", 1), snapshot()).await.unwrap();
        assert_eq!((found.total, ids(&found)), (1, vec![17]));
        assert_eq!(found.items[0].tags, vec!["display".to_string()]);
        assert_eq!(found.items[0].description, "NeEdLe in summary");
        let by_id = scan(request("16", 1), snapshot()).await.unwrap();
        assert_eq!((by_id.total, ids(&by_id)), (1, vec![16]));
        let none = scan(request("14", 1), snapshot()).await.unwrap();
        assert_eq!((none.total, ids(&none)), (0, Vec::new()));
        let zero = scan(request("needle", 1), [Ok(packet(Some(0), None, vec![]))].into_iter())
            .await
            .unwrap();
        assert_eq!((zero.total, ids(&zero)), (0, Vec::new()));
    }

    #[tokio::test]
    async fn workshop_subscribed_search_filters_missing_non_public_and_non_workshop_raw_rows() {
        let first_packet = || {
            let mut page = rows(1..=30, "hit");
            page[0].result = Some(9);
            page[0].consumer_appid = None; // Tombstone can have only result + ID.
            page[1].file_type = Some(2);
            page[2].file_type = None;
            page[3].visibility = Some(1);
            page[4].visibility = Some(2);
            page[5].visibility = Some(3);
            page[6].visibility = None;
            page[7].visibility = Some(4); // Unknown, never positive evidence.
            packet(Some(31), Some(0), page)
        };

        let found = scan(
            request("hit", 1),
            [Ok(first_packet()), Ok(packet(Some(31), Some(30), rows([31], "hit")))].into_iter(),
        )
        .await
        .unwrap();
        assert_eq!(found.total, 23);
        assert_eq!(ids(&found), (9..=31).collect::<Vec<_>>());

        // Filtering the first raw row must not make its ID available again.
        let duplicate = scan(
            request("hit", 1),
            [Ok(first_packet()), Ok(packet(Some(31), Some(30), rows([1], "hit")))].into_iter(),
        )
        .await;
        assert_eq!(duplicate.unwrap_err(), SubscribedSearchError::Incomplete);
    }

    #[tokio::test]
    async fn workshop_subscribed_search_rejects_drift_overlap_offsets_and_missing_pages() {
        for bad in [
            packet(None, Some(30), rows([31], "hit")),
            packet(Some(32), Some(30), rows([31, 32], "hit")),
            packet(Some(31), Some(29), rows([31], "hit")),
            packet(Some(31), Some(31), rows([31], "hit")),
            packet(Some(31), Some(30), rows([30], "hit")),
            packet(Some(31), Some(30), vec![]),
            packet(Some(31), Some(30), rows([31, 32], "hit")),
            packet(Some(31), Some(30), rows([0], "hit")),
        ] {
            let first = packet(Some(31), Some(0), rows(1..=30, "hit"));
            let result = scan(request("hit", 1), [Ok(first), Ok(bad)].into_iter()).await;
            assert_eq!(result.unwrap_err(), SubscribedSearchError::Incomplete);
        }
        for first in [
            packet(None, None, vec![]),
            packet(Some(31), Some(0), rows(1..30, "hit")),
            packet(Some(31), Some(0), rows(1..=31, "hit")),
            packet(Some(0), Some(0), rows([1], "hit")),
        ] {
            let result = scan(request("hit", 1), [Ok(first)].into_iter()).await;
            assert_eq!(result.unwrap_err(), SubscribedSearchError::Incomplete);
        }
    }

    #[tokio::test]
    async fn workshop_subscribed_search_errors_do_not_publish_partial_counts() {
        use SubscribedSearchError as Error;
        let first = || packet(Some(31), Some(0), rows(1..=30, "hit"));
        let failed = scan(request("hit", 1), [Ok(first()), Err(Error::ReadFailed)].into_iter()).await;
        assert_eq!(failed.unwrap_err(), Error::ReadFailed);
        for (code, app) in [(None, Some(APP)), (Some(2), Some(APP)), (Some(1), Some(APP + 1)), (Some(1), None)] {
            let mut last = detail(31, "hit");
            last.result = code;
            last.consumer_appid = app;
            let last = packet(Some(31), Some(30), vec![last]);
            let result = scan(request("hit", 1), [Ok(first()), Ok(last)].into_iter()).await;
            assert_eq!(result.unwrap_err(), Error::Incomplete);
        }
    }

    #[tokio::test]
    async fn workshop_subscribed_search_caps_work_but_accepts_an_exact_complete_limit() {
        use SubscribedSearchError as Error;
        let total = MAX_ROWS as u32;
        let too_large = packet(Some(total + 1), Some(0), rows(1..=30, "hit"));
        let error = scan(request("hit", 1), [Ok(too_large)].into_iter()).await;
        assert_eq!(error.unwrap_err(), Error::Limit);
        let replies = (0..SUBSCRIPTION_MAX_PAGES).map(|page| {
            let start = page * PAGE_SIZE as u32;
            let next = start + PAGE_SIZE as u32;
            Ok(packet(Some(total), Some(start + 1), rows((start + 1..=next).map(u64::from), "hit")))
        });
        let last = scan(request("hit", SUBSCRIPTION_MAX_PAGES), replies).await.unwrap();
        assert_eq!(last.total, u64::from(total));
        assert_eq!(last.items.len(), PAGE_SIZE);
        assert_eq!(last.items.last().unwrap().id, u64::from(total));
    }

    #[tokio::test]
    async fn workshop_subscribed_search_retires_before_dispatch_and_after_a_stale_reply() {
        use SubscribedSearchError as Error;
        let already_retired = search_with(request("hit", 1), || false, |_| -> std::future::Ready<Result<CPublishedFileGetUserFilesResponse, Error>> {
            panic!("must not dispatch after retirement")
        }, ATTEMPT_BUDGET).await;
        assert_eq!(already_retired.unwrap_err(), Error::Retired);
        let live = Cell::new(true);
        let mut sent = Vec::new();
        let dropped = search_with(
            request("hit", 1),
            || live.get(),
            |rq| {
                let page = rq.page.unwrap();
                sent.push(page);
                ready(Ok(match page {
                    1 => packet(Some(31), Some(0), rows(1..=30, "hit")),
                    2 => {
                        live.set(false);
                        packet(Some(31), Some(30), rows([31], "hit"))
                    }
                    _ => panic!("retired attempt should not dispatch"),
                }))
            },
            ATTEMPT_BUDGET,
        )
        .await;
        assert_eq!(dropped.unwrap_err(), Error::Retired);
        assert_eq!(sent, [1, 2]);

        // A replacement that happens inside the first outstanding fetch
        // must take precedence even over its transport error.
        live.set(true);
        sent.clear();
        let stale_failure = search_with(request("hit", 1), || live.get(), |rq| {
            sent.push(rq.page());
            live.set(false);
            ready(Err(Error::ReadFailed))
        }, ATTEMPT_BUDGET).await;
        assert_eq!(stale_failure.unwrap_err(), Error::Retired);
        assert_eq!(sent, [1]);
    }

    #[tokio::test]
    async fn workshop_subscribed_search_rejects_blank_or_bad_scope_and_is_deadline_bounded() {
        use SubscribedSearchError as Error;
        let normal = request("hit", 1);
        for invalid in [
            request("  ", 1),
            SubscribedSearchRequest { owner: 0, ..normal },
            SubscribedSearchRequest { launch_epoch: 0, ..normal },
            SubscribedSearchRequest { app_id: 0, ..normal },
            SubscribedSearchRequest { request_id: 0, ..normal },
        ] {
            assert_eq!(scan(invalid, std::iter::empty()).await.unwrap_err(), Error::InvalidRequest);
        }
        let timeout = search_with(normal, || true, |_| {
            pending::<Result<CPublishedFileGetUserFilesResponse, Error>>()
        }, Duration::ZERO).await;
        assert_eq!(timeout.unwrap_err(), Error::Timeout);
    }

    #[tokio::test]
    async fn workshop_subscribed_search_finds_sigma_across_word_and_page_boundaries() {
        let query = "  ΟΣ  ";
        let first = || Ok(packet(Some(34), Some(0), rows(1..=30, "ΟΣ")));
        let mut by_summary = detail(32, "no hit");
        by_summary.short_description = Some("Δοκιμή οσα".into());
        let mut restricted = detail(33, "ΟΣΑ");
        restricted.banned = Some(true);
        let last = Ok(packet(
            Some(34),
            Some(30),
            vec![detail(31, "ΟΣΑ"), by_summary, restricted, detail(34, "no hit")],
        ));
        let second = scan(request(query, 2), [first(), last].into_iter()).await.unwrap();
        assert_eq!((second.request_id, second.total, ids(&second)), (42, 32, vec![31, 32]));
        assert_eq!(second.items[0].title, "ΟΣΑ");
        assert_eq!(second.items[1].description, "Δοκιμή οσα");

        // A fresh complete scan observes an unsubscribe and edited text. The
        // old visible page is empty, not an old hit or a partially read result.
        let refreshed = [
            Ok(packet(Some(33), Some(0), rows(1..=30, "ΟΣ"))),
            Ok(packet(Some(33), Some(30), rows(32..=34, "renamed"))),
        ];
        let fresh = SubscribedSearchRequest { request_id: 43, ..request(query, 2) };
        let rebased = scan(fresh, refreshed.into_iter()).await.unwrap();
        assert_eq!((rebased.request_id, rebased.total, ids(&rebased)), (43, 30, vec![]));
    }

    #[tokio::test]
    async fn m48y_late_restricted_duplicate_from_old_language_cannot_replace_new_query() {
        use SubscribedSearchError as Error;
        use tokio::sync::oneshot;
        // Old Russian query already read page 1 and its last page is in
        // flight. Replace with Japanese page 2, then clear the query while
        // the old response is still pending. No real connection is used.
        let generation = Cell::new(42u64);
        let (sent_second, second_started) = oneshot::channel::<()>();
        let (release_old, old_reply) = oneshot::channel::<()>();
        let mut gate = Some((sent_second, old_reply));
        let mut old_sent = Vec::new();
        let old = async {
            let seek = SubscribedSearchRequest { language: "russian", ..request("  пОрТаЛ  ", 2) };
            search_with(seek, || generation.get() == seek.request_id, |wire| {
                assert_eq!((wire.steamid, wire.appid, wire.language), (Some(OWNER), Some(APP), Some(8)));
                assert_eq!(wire.r#type.as_deref(), Some("mysubscriptions"));
                assert_eq!(wire.excluded_content_descriptors.as_slice(), crate::hub::MATURE);
                let page = wire.page();
                old_sent.push(page);
                let hold = if page == 2 { gate.take() } else { None };
                async move {
                    if page == 1 {
                        return Ok(packet(Some(31), Some(0), rows(1..=30, "ПОРТАЛ")));
                    }
                    let (sent, wait) = hold.expect("only old page 2 is held");
                    sent.send(()).unwrap();
                    wait.await.unwrap();
                    // A late duplicate of a raw subscription would be
                    // Incomplete on a live scan even if it is restricted.
                    let mut duplicate = detail(30, "ПОРТАЛ");
                    duplicate.banned = Some(true);
                    Ok(packet(Some(31), Some(30), vec![duplicate]))
                }
            }, ATTEMPT_BUDGET).await
        };
        let replacement = async {
            second_started.await.unwrap();
            generation.set(43);
            let seek = SubscribedSearchRequest {
                request_id: 43, language: "japanese", ..request("　ポータル　", 2)
            };
            let mut sent = Vec::new();
            let fresh = search_with(seek, || generation.get() == seek.request_id, |wire| {
                assert_eq!((wire.steamid, wire.appid, wire.language), (Some(OWNER), Some(APP), Some(10)));
                assert_eq!(wire.cache_max_age_seconds, Some(0));
                assert_eq!(wire.r#type.as_deref(), Some("mysubscriptions"));
                assert_eq!(wire.excluded_content_descriptors.as_slice(), crate::hub::MATURE);
                let page = wire.page();
                sent.push(page);
                ready(Ok(match page {
                    1 => packet(Some(32), Some(0), rows(1..=30, "ポータル")),
                    2 => {
                        let mut restricted = detail(31, "ポータル");
                        restricted.visibility = Some(1);
                        let mut summary = detail(32, "日本語");
                        summary.short_description = Some("ポータルの説明".into());
                        packet(Some(32), Some(30), vec![restricted, summary])
                    }
                    _ => panic!("new scan must stop at the proven total"),
                }))
            }, ATTEMPT_BUDGET).await.unwrap();
            assert_eq!(sent, [1, 2]);
            assert_eq!((fresh.request_id, fresh.total, ids(&fresh)), (43, 31, vec![32]));
            assert_eq!(fresh.items[0].description, "ポータルの説明");

            generation.set(44);
            let clear = SubscribedSearchRequest {
                request_id: 44, language: "japanese", ..request("　\t\u{00a0}", 1)
            };
            let blank = search_with(clear, || generation.get() == clear.request_id,
                |_| -> std::future::Ready<Result<CPublishedFileGetUserFilesResponse, Error>> {
                    panic!("blank search must never dispatch the scan adapter")
                }, ATTEMPT_BUDGET).await;
            assert_eq!(blank.unwrap_err(), Error::InvalidRequest);
            release_old.send(()).unwrap();
        };
        let (late, ()) = tokio::join!(old, replacement);
        assert_eq!(late.unwrap_err(), Error::Retired);
        assert_eq!(old_sent, [1, 2]);

        // Same restricted duplicate on a *current* query is not ordinary
        // no-match evidence or a successful deduplication.
        let current = SubscribedSearchRequest {
            request_id: 45, language: "russian", ..request("портал", 2)
        };
        let mut duplicate = detail(30, "ПОРТАЛ");
        duplicate.banned = Some(true);
        let result = scan(current, [
            Ok(packet(Some(31), Some(0), rows(1..=30, "ПОРТАЛ"))),
            Ok(packet(Some(31), Some(30), vec![duplicate])),
        ].into_iter()).await;
        assert_eq!(result.unwrap_err(), Error::Incomplete);
    }

    #[tokio::test]
    async fn m48y_localized_visible_title_summary_and_exact_wire_language() {
        for (language, wire_language, query, title, summary) in [
            ("french", 2, "  éCOLE  ", "École", "Une ÉCOLE"),
            ("russian", 8, "  мОрЕ ", "МОРЕ", "Море у берега"),
            ("schinese", 6, "　传送门　", "传送门", "传送门说明"),
            ("japanese", 10, "　ポータル　", "ポータル", "ポータルの説明"),
        ] {
            let seek = SubscribedSearchRequest { language, ..request(query, 1) };
            let mut short = detail(2, "unrelated");
            short.short_description = Some(summary.into());
            let mut restricted = detail(3, title);
            restricted.spoiler_tag = Some(true);
            let mut long_only = detail(4, "unrelated");
            long_only.file_description = Some(summary.into());
            long_only.tags.push(Tag { tag: Some(title.into()), ..Default::default() });
            let mut sent = 0;
            let result = search_with(seek, || true, |wire| {
                sent += 1;
                assert_eq!((wire.language, wire.steamid, wire.appid), (Some(wire_language), Some(OWNER), Some(APP)));
                assert_eq!(wire.r#type.as_deref(), Some("mysubscriptions"));
                ready(Ok(packet(Some(4), Some(0), vec![
                    detail(1, title), short.clone(), restricted.clone(), long_only.clone(),
                ])))
            }, ATTEMPT_BUDGET).await.unwrap();
            assert_eq!(sent, 1);
            assert_eq!((result.request_id, result.total, ids(&result)), (42, 2, vec![1, 2]));
            // Matching keys are internal; preserve exact localized display data.
            assert_eq!(result.items[0].title, title);
            assert_eq!(result.items[1].description, summary);
        }
    }

    #[tokio::test]
    async fn m49w_same_query_rebases_after_last_match_removed_despite_valid_late_page() {
        use SubscribedSearchError as Error;
        use tokio::sync::oneshot;

        let before = || [
            Ok(packet(Some(31), Some(0), rows(1..=30, "needle"))),
            Ok(packet(Some(31), Some(30), rows([31], "needle"))),
        ];
        let proof = scan(request("needle", 2), before().into_iter()).await.unwrap();
        assert_eq!((proof.request_id, proof.total, ids(&proof)), (42, 31, vec![31]));

        let active = Cell::new(42u64);
        let (entered, ready_to_replace) = oneshot::channel::<()>();
        let (release, held) = oneshot::channel::<()>();
        let mut barrier = Some((entered, held));
        let mut old_sent = Vec::new();
        let old = search_with(request("needle", 2), || active.get() == 42, |wire| {
            let page = wire.page();
            old_sent.push(page);
            let gate = if page == 2 { barrier.take() } else { None };
            async move {
                match page {
                    1 => before().into_iter().next().unwrap(),
                    2 => {
                        let (entered, held) = gate.expect("there is one old page in flight");
                        entered.send(()).unwrap();
                        held.await.unwrap();
                        before().into_iter().nth(1).unwrap()
                    }
                    _ => panic!("old scan requested an unproved page"),
                }
            }
        }, ATTEMPT_BUDGET);

        let replacement = async {
            ready_to_replace.await.unwrap();
            // Item 31 disappeared. A new nonmatch keeps raw total at 31.
            // The new snapshot also has a different observed raw order.
            let after = |page| match page {
                1 => packet(Some(31), Some(0), rows((1..=30).rev(), "needle")),
                2 => packet(Some(31), Some(30), rows([32], "unrelated")),
                _ => panic!("replacement scan went beyond the raw total"),
            };
            let mut sent = Vec::new();
            for (id, wanted) in [(43, 2), (44, 1)] {
                active.set(id);
                let seek = SubscribedSearchRequest { request_id: id, ..request("needle", wanted) };
                let found = search_with(seek, || active.get() == id, |wire| {
                    let page = wire.page();
                    sent.push((id, page));
                    ready(Ok(after(page)))
                }, ATTEMPT_BUDGET).await.unwrap();
                assert_eq!((found.request_id, found.total), (id, 30));
                if wanted == 2 {
                    assert!(found.items.is_empty());
                } else {
                    assert_eq!(ids(&found), (1u64..=30).rev().collect::<Vec<_>>());
                }
            }
            assert_eq!(sent, [(43, 1), (43, 2), (44, 1), (44, 2)]);
            release.send(()).unwrap();
        };

        let (late, ()) = tokio::join!(old, replacement);
        assert_eq!(late.unwrap_err(), Error::Retired);
        assert_eq!(old_sent, [1, 2]);
    }

    #[tokio::test]
    async fn m27u_subscribed_search_post_unsubscribe_rebase_and_cross_page_duplicate_guard() {
        // After unsubscribing the 31st match, requesting the old page 2 returns
        // the proven total (30) and an empty slice so the UI rebases to page 1.
        let shrunk = || std::iter::once(Ok(packet(Some(30), Some(0), rows(1..=30, "hit"))));
        let stale_p2 = scan(request("hit", 2), shrunk()).await.unwrap();
        assert_eq!((stale_p2.total, ids(&stale_p2)), (30, Vec::new()));
        let rebased_p1 = scan(request("hit", 1), shrunk()).await.unwrap();
        assert_eq!(rebased_p1.total, 30);
        assert_eq!(ids(&rebased_p1), (1u64..=30).collect::<Vec<_>>());

        // Mid-scan shift repeating item 30 on page 2 is rejected as Incomplete
        // rather than emitting duplicate pagination across pages.
        let dup_across_pages = [
            Ok(packet(Some(31), Some(0), rows(1..=30, "hit"))),
            Ok(packet(Some(31), Some(30), rows([30], "hit"))),
        ];
        assert_eq!(
            scan(request("hit", 2), dup_across_pages.into_iter()).await.unwrap_err(),
            SubscribedSearchError::Incomplete
        );
    }

    #[tokio::test]
    async fn m54g_scope_replacement_keeps_fresh_visible_search_and_complete_sync_distinct() {
        use SubscribedSearchError as Error;
        use tokio::sync::oneshot;

        // The search pane previously had a complete result on its second
        // visible page. This is old evidence, not the new game's count.
        let old_rows = |page| match page {
            1 => packet(Some(31), Some(0), rows(1..=30, "needle")),
            2 => packet(Some(31), Some(30), rows([31], "needle")),
            _ => panic!("old scope has only two raw pages"),
        };
        let prior = scan(request("needle", 2), (1..=2).map(|page| Ok(old_rows(page))))
            .await
            .unwrap();
        assert_eq!((prior.request_id, prior.total, ids(&prior)), (42, 31, vec![31]));

        // Reuse the same numeric ID in both synthetic scopes. Matching the
        // number alone would not establish which owner/app owns the response.
        let old_request = request("needle", 2);
        let scope = |r: SubscribedSearchRequest<'_>| (r.owner, r.launch_epoch, r.app_id, r.request_id);
        for new_request in [
            SubscribedSearchRequest { owner: OWNER + 1, launch_epoch: 8, page: 1, ..old_request },
            SubscribedSearchRequest { app_id: APP + 1, page: 1, ..old_request },
        ] {
            let live = Cell::new(scope(old_request));
            let (entered, wait_for_old_page) = oneshot::channel();
            let (release, old_reply) = oneshot::channel();
            let mut gate = Some((entered, old_reply));
            let old = search_with(
                old_request,
                || live.get() == scope(old_request),
                |wire| {
                    let page = wire.page();
                    let wait = if page == 2 { gate.take() } else { None };
                    async move {
                        if let Some((entered, old_reply)) = wait {
                            entered.send(()).unwrap();
                            old_reply.await.unwrap();
                        }
                        Ok(old_rows(page))
                    }
                },
                ATTEMPT_BUDGET,
            );

            let replacement = async {
                wait_for_old_page.await.unwrap();
                live.set(scope(new_request));

                let new_ids: Vec<_> = (101..=201).rev().collect();
                let fresh_packet = |page: u32, size: usize, repeated: bool, ids_only: bool| {
                    let start = (page as usize - 1) * size;
                    assert!(start < new_ids.len(), "read stopped on the exact snapshot");
                    let end = (start + size).min(new_ids.len());
                    let details = new_ids[start..end].iter().map(|&id| {
                        let id = if repeated && id == 101 { 201 } else { id };
                        if ids_only {
                            return PublishedFileDetails { publishedfileid: Some(id), ..Default::default() };
                        }
                        let mut row = detail(id, if matches!(id, 199 | 201) { "needle" } else { "other" });
                        row.consumer_appid = Some(new_request.app_id);
                        if id == 101 { row.result = Some(15); }
                        row
                    }).collect();
                    packet(Some(101), Some(start as u32), details)
                };
                let search = |repeated| search_with(
                    new_request,
                    || live.get() == scope(new_request),
                    move |wire| {
                        assert_eq!((wire.steamid, wire.appid, wire.cache_max_age_seconds),
                            (Some(new_request.owner), Some(new_request.app_id), Some(0)));
                        ready(Ok(fresh_packet(wire.page(), PAGE_SIZE, repeated, false)))
                    },
                    ATTEMPT_BUDGET,
                );

                // The final page must not count a repeated subscription as a
                // new row, nor may a prior visible page fill that gap.
                assert_eq!(search(true).await.unwrap_err(), Error::Incomplete);
                let sync_duplicate = super::super::subscribed_with(|page| {
                    ready(Ok(fresh_packet(page, super::super::SUBSCRIPTION_PAGE_SIZE, true, true)))
                }).await.unwrap_err();
                assert_eq!(sync_duplicate, super::super::SUBSCRIPTION_INCOMPLETE);

                let fresh = search(false).await.unwrap();
                let sync = super::super::subscribed_with(|page| {
                    ready(Ok(fresh_packet(page, super::super::SUBSCRIPTION_PAGE_SIZE, false, true)))
                }).await.unwrap();
                assert_eq!((fresh.request_id, fresh.total, ids(&fresh)), (42, 2, vec![201, 199]));
                assert_eq!(sync, new_ids);
                assert!(!sync.contains(&31));
                release.send(()).unwrap();
            };

            let (late, ()) = tokio::join!(old, replacement);
            assert_eq!(late.unwrap_err(), Error::Retired);
        }
    }
}
