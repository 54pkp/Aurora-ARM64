//! ISteamUGC: the Workshop for games. Queries, subscriptions, votes,
//! favorites, downloads and publishing/updating go to Steam's PublishedFile
//! service through Aurora. Game-side install queries prefer the current library's
//! private item and fall back to existing Steam content, without mirroring either tree.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::ifaces::{This, copy_out, put, slice, text};
use crate::protocol::{Reply, Request, UgcItem, UgcQuery, UgcUpdate};
use crate::state::{Bytes, lock};
use crate::vt::Fp;
use std::collections::{HashMap, HashSet};
use std::ffi::c_char;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const QUERY_COMPLETED: i32 = 3401;
const REQUEST_DETAILS_RESULT: i32 = 3402;
const CREATE_ITEM_RESULT: i32 = 3403;
const SUBMIT_ITEM_UPDATE_RESULT: i32 = 3404;
const ITEM_INSTALLED: i32 = 3405;
const DOWNLOAD_ITEM_RESULT: i32 = 3406;
const FAVORITES_CHANGED: i32 = 3407;
const SET_VOTE_RESULT: i32 = 3408;
const GET_VOTE_RESULT: i32 = 3409;
const START_PLAYTIME_RESULT: i32 = 3410;
const STOP_PLAYTIME_RESULT: i32 = 3411;
const DELETE_ITEM_RESULT: i32 = 3417;
const SUBSCRIBE_RESULT: i32 = 1313;
const UNSUBSCRIBE_RESULT: i32 = 1315;
const FILE_SUBSCRIBED: i32 = 1321;
const FILE_UNSUBSCRIBED: i32 = 1322;

const INVALID: u64 = u64::MAX;
const OK: i32 = 1;
const FAIL: i32 = 2;

/// SteamUGCDetails_t up to m_unNumChildren: the part every SDK version has
/// (newer ones append m_ulTotalFilesSize, which old games have no room for).
const DETAILS: usize = 9772;
const DETAILS_PADDED: usize = 9776;

pub fn imp(name: &str) -> Option<Fp> {
    macro_rules! f {
        ($f:expr) => {
            Some($f as Fp)
        };
    }
    match name {
        "CreateQueryUserUGCRequest" => f!(create_user),
        "CreateQueryAllUGCRequestPage" | "CreateQueryAllUGCRequest" => f!(create_all_page),
        "CreateQueryAllUGCRequestCursor" => f!(create_all_cursor),
        "CreateQueryUGCDetailsRequest" => f!(create_details),
        "SendQueryUGCRequest" => f!(send_query),
        "GetQueryUGCResult" => f!(result),
        "GetQueryUGCNumTags" => f!(num_tags),
        "GetQueryUGCTag" => f!(tag),
        "GetQueryUGCTagDisplayName" => f!(tag_display),
        "GetQueryUGCPreviewURL" => f!(preview_url),
        "GetQueryUGCMetadata" => f!(metadata),
        "GetQueryUGCChildren" => f!(children),
        "GetQueryUGCStatistic" => f!(statistic),
        "GetQueryUGCNumAdditionalPreviews" => f!(num_previews),
        "GetQueryUGCAdditionalPreview" => f!(preview),
        "GetQueryUGCNumKeyValueTags" => f!(num_kv),
        "GetQueryUGCKeyValueTag" => f!(kv),
        "GetQueryFirstUGCKeyValueTag" => f!(first_kv),
        "ReleaseQueryUGCRequest" => f!(release),
        "AddRequiredTag" => f!(add_required_tag),
        "AddRequiredTagGroup" => f!(add_tag_group),
        "AddExcludedTag" => f!(add_excluded_tag),
        "SetReturnOnlyIDs" => f!(only_ids),
        "SetReturnKeyValueTags" => f!(return_kv),
        "SetReturnLongDescription" => f!(long_description),
        "SetReturnMetadata" => f!(return_metadata),
        "SetReturnChildren" => f!(return_children),
        "SetReturnAdditionalPreviews" => f!(return_previews),
        "SetReturnTotalOnly" => f!(total_only),
        "SetReturnPlaytimeStats" => f!(playtime_days),
        "SetLanguage" => f!(language),
        "SetAllowCachedResponse" => f!(max_age),
        "SetCloudFileNameFilter" => f!(cloud_filename),
        "SetMatchAnyTag" => f!(match_any),
        "SetSearchText" => f!(search),
        "SetRankedByTrendDays" => f!(trend_days),
        "SetTimeCreatedDateRange" => f!(created_range),
        "SetTimeUpdatedDateRange" => f!(updated_range),
        "AddRequiredKeyValueTag" => f!(add_kv),
        "SetAdminQuery" => f!(yes),
        "RequestUGCDetails" => f!(request_details),
        "CreateItem" => f!(create_item),
        "StartItemUpdate" => f!(start_update),
        "SetItemTitle" => f!(set_item_title),
        "SetItemDescription" => f!(set_item_description),
        "SetItemUpdateLanguage" => f!(set_item_language),
        "SetItemMetadata" => f!(set_item_metadata),
        "SetItemVisibility" => f!(set_item_visibility),
        "SetItemTags" => f!(set_item_tags),
        "SetItemContent" => f!(set_item_content),
        "SetItemPreview" => f!(set_item_preview),
        "RemoveAllItemKeyValueTags" => f!(remove_all_item_kv),
        "RemoveItemKeyValueTags" => f!(remove_item_kv),
        "AddItemKeyValueTag" => f!(add_item_kv),
        "SubmitItemUpdate" => f!(submit_update),
        "GetItemUpdateProgress" => f!(update_progress),
        "DeleteItem" => f!(delete_item),
        "SetUserItemVote" => f!(set_vote),
        "GetUserItemVote" => f!(get_vote),
        "AddItemToFavorites" => f!(favorite_add),
        "RemoveItemFromFavorites" => f!(favorite_remove),
        "SubscribeItem" => f!(subscribe),
        "UnsubscribeItem" => f!(unsubscribe),
        "GetNumSubscribedItems" => f!(count),
        "GetSubscribedItems" => f!(items),
        "GetItemState" => f!(state),
        "GetItemInstallInfo" => f!(install_info),
        "GetItemDownloadInfo" => f!(download_info),
        "DownloadItem" => f!(download),
        "BInitWorkshopForGameServer" => f!(yes),
        "StartPlaytimeTracking" => f!(start_playtime),
        "StopPlaytimeTracking" | "StopPlaytimeTrackingForAllItems" => f!(stop_playtime),
        _ => None,
    }
}

#[derive(Default)]
struct UpdateState {
    update: UgcUpdate,
    /// EItemUpdateStatus: 0 Invalid, 1 PreparingConfig, 2 PreparingContent,
    /// 3 UploadingContent, 4 UploadingPreviewFile, 5 CommittingChanges.
    status: i32,
    processed: u64,
    total: u64,
}

const DOWNLOAD_SAMPLE_INTERVAL: Duration = Duration::from_millis(250);
const DOWNLOAD_SAMPLE_TTL: Duration = Duration::from_millis(500);

struct ActiveDownload {
    app: u32,
    attempt: Option<u64>,
    query_started: Option<Instant>,
    in_flight: bool,
    denied: bool,
    wire: Option<(Instant, u64, Option<u64>)>,
}

impl ActiveDownload {
    fn new(app: u32, attempt: Option<u64>) -> Self {
        Self { app, attempt, query_started: None, in_flight: false, denied: false, wire: None }
    }

    fn poll_due(&mut self, now: Instant) -> Option<u64> {
        let attempt = self.attempt?;
        if self.in_flight || self.denied || self.query_started.is_some_and(|start|
            now.saturating_duration_since(start) < DOWNLOAD_SAMPLE_INTERVAL) {
            return None;
        }
        self.in_flight = true;
        self.query_started = Some(now);
        Some(attempt)
    }

    fn accept(&mut self, id: u64, attempt: u64, started: Instant, now: Instant, response: Option<Reply>) {
        if self.attempt != Some(attempt) || self.query_started != Some(started) || !self.in_flight { return; }
        self.in_flight = false;
        self.wire = match response {
            Some(Reply::UgcDownloadProgress { id: matched_item, attempt: matched_attempt, received, total })
                if id == matched_item && attempt == matched_attempt && received != 0
                    && now.saturating_duration_since(started) < DOWNLOAD_SAMPLE_TTL => {
                Some((started, received, total.filter(|&n| n != 0 && n >= received)))
            }
            Some(Reply::Err { .. }) => {
                // Includes legacy hosts rejecting the unknown read request.
                self.denied = true;
                None
            }
            _ => None,
        };
    }

    fn snapshot(&self, now: Instant) -> (u64, u64) {
        self.wire.filter(|(at, _, _)| now.saturating_duration_since(*at) < DOWNLOAD_SAMPLE_TTL)
            .map_or((0, 0), |(_, received, total)| (received, total.unwrap_or(0)))
    }
}

struct QueryState {
    query: UgcQuery,
    items: Vec<UgcItem>,
    active_call: Option<u64>,
}

impl QueryState {
    fn new(query: UgcQuery) -> Self {
        Self { query, items: Vec::new(), active_call: None }
    }

    fn edit(&mut self, f: impl FnOnce(&mut UgcQuery)) {
        f(&mut self.query);
        self.items.clear();
        self.active_call = None;
    }

    fn start(&mut self, call: u64) -> UgcQuery {
        self.items.clear();
        self.active_call = Some(call);
        self.query.clone()
    }

    fn accept(&mut self, call: u64, eresult: i32, items: Vec<UgcItem>) -> bool {
        if self.active_call != Some(call) {
            return false;
        }
        self.active_call = None;
        if eresult == OK {
            self.items = items;
        }
        true
    }
}

#[derive(Default)]
struct Ugc {
    next: u64,
    queries: HashMap<u64, QueryState>,
    updates: HashMap<u64, UpdateState>,
    subscribed: Option<Vec<u64>>,
    /// In-flight item attempts; installation facts are stored separately.
    downloading: HashMap<u64, ActiveDownload>,
    queued: HashSet<u64>,
}

static U: LazyLock<Mutex<Ugc>> = LazyLock::new(|| Mutex::new(Ugc { next: 1, ..Default::default() }));

/// Lock order: this first, then the global state.
fn u() -> MutexGuard<'static, Ugc> {
    U.lock().unwrap_or_else(|e| e.into_inner())
}

extern "C" fn yes() -> bool {
    true
}

fn app_id() -> u32 {
    lock().session.as_ref().map(|s| s.app_id).unwrap_or(0)
}

// --------------------------------------------------------------- queries

fn new_query(q: UgcQuery) -> u64 {
    let mut u = u();
    let h = u.next;
    u.next += 1;
    let language = lock().session.as_ref().map(|s| s.game_language.clone()).unwrap_or_default();
    u.queries.insert(h, QueryState::new(UgcQuery { language, ..q }));
    h
}

/// Editing a query invalidates results and any older in-flight read.
fn with_query(h: u64, f: impl FnOnce(&mut UgcQuery)) -> bool {
    match u().queries.get_mut(&h) {
        Some(q) => {
            q.edit(f);
            true
        }
        None => false,
    }
}

extern "C" fn create_user(_t: This, account: u32, list: i32, matching: i32, sort: i32, creator: u32, consumer: u32, page: u32) -> u64 {
    new_query(UgcQuery { kind: 0, account, list, matching, sort, creator_app: creator, consumer_app: consumer, page, ..Default::default() })
}

extern "C" fn create_all_page(_t: This, query: i32, matching: i32, creator: u32, consumer: u32, page: u32) -> u64 {
    new_query(UgcQuery { kind: 1, query, matching, creator_app: creator, consumer_app: consumer, page, ..Default::default() })
}

extern "C" fn create_all_cursor(_t: This, query: i32, matching: i32, creator: u32, consumer: u32, cursor: *const c_char) -> u64 {
    let c = unsafe { text(cursor) };
    // "*" (or empty) means the first page.
    let cursor = Some(if c.is_empty() { "*".to_string() } else { c });
    new_query(UgcQuery { kind: 1, query, matching, creator_app: creator, consumer_app: consumer, page: 1, cursor, ..Default::default() })
}

extern "C" fn create_details(_t: This, ids: *const u64, n: u32) -> u64 {
    if ids.is_null() || n == 0 {
        return INVALID;
    }
    let ids = (0..n as usize).map(|i| unsafe { ids.add(i).read_unaligned() }).collect();
    new_query(UgcQuery { kind: 2, ids, ..Default::default() })
}

/// SteamUGCQueryCompleted_t: handle, EResult, returned, total, cached, next cursor.
fn query_completed(h: u64, eresult: i32, returned: u32, total: u32, cursor: &str) -> Vec<u8> {
    let mut b = Bytes::new(280);
    b.u64(0, h).i32(8, eresult).u32(12, returned).u32(16, total).str(21, 256, cursor);
    b.0
}

extern "C" fn send_query(_t: This, h: u64) -> u64 {
    let (call, q) = {
        let mut g = u();
        let Some(entry) = g.queries.get_mut(&h) else { return 0 };
        let call = lock().new_call();
        (call, entry.start(call))
    };
    std::thread::spawn(move || {
        let (eresult, total, items, cursor) = match crate::ipc::request(Request::UgcQuery(Box::new(q))) {
            Some(Reply::UgcResults { eresult, total, items, cursor }) => (eresult, total, items, cursor),
            _ => (FAIL, 0, Vec::new(), String::new()),
        };
        let n = items.len() as u32;
        // Serialize publication and the callback with edits/re-submissions. A
        // superseded call must not advertise successful, readable results.
        let mut g = u();
        let accepted = g.queries.get_mut(&h).is_some_and(|e| e.accept(call, eresult, items));
        let (eresult, n, total, cursor) = if accepted && eresult == OK {
            (eresult, n, total, cursor)
        } else {
            (if accepted { eresult } else { FAIL }, 0, 0, String::new())
        };
        crate::log!("ugc: query {h}: result {eresult}, {n} of {total}");
        lock().complete(call, QUERY_COMPLETED, query_completed(h, eresult, n, total, &cursor), eresult != OK);
    });
    call
}

/// A result of a finished query.
fn item_of(h: u64, i: u32) -> Option<UgcItem> {
    u().queries.get(&h)?.items.get(i as usize).cloned()
}

/// SteamUGCDetails_t (Windows packing).
fn details(it: &UgcItem) -> Vec<u8> {
    let mut b = Bytes::new(DETAILS_PADDED);
    let tags: Vec<&str> = it.tags.iter().map(|(t, _)| t.as_str()).collect();
    b.u64(0, it.id).i32(8, it.result).i32(12, it.file_type).u32(16, it.creator_app).u32(20, it.consumer_app);
    b.str(24, 129, &it.title).str(153, 8000, &it.description);
    b.u64(8160, it.owner).u32(8168, it.created).u32(8172, it.updated).u32(8176, it.created).i32(8180, it.visibility);
    b.u8(8184, it.banned as u8).u8(8185, it.accepted as u8).u8(8186, (tags.join(",").len() > 1024) as u8).str(8187, 1025, &tags.join(","));
    b.u64(9216, it.file).u64(9224, it.preview_file).str(9232, 260, &it.file_name);
    b.i32(9492, it.file_size.min(i32::MAX as u64) as i32).i32(9496, it.preview_size.min(i32::MAX as u64) as i32).str(9500, 256, &it.url);
    b.u32(9756, it.votes_up).u32(9760, it.votes_down).u32(9764, it.score.to_bits()).u32(9768, it.children.len() as u32);
    b.0
}

fn write(out: *mut u8, data: &[u8]) {
    if !out.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), out, data.len()) };
    }
}

extern "C" fn result(_t: This, h: u64, i: u32, out: *mut u8) -> bool {
    let Some(it) = item_of(h, i) else { return false };
    write(out, &details(&it)[..DETAILS]);
    true
}

extern "C" fn num_tags(_t: This, h: u64, i: u32) -> u32 {
    item_of(h, i).map(|it| it.tags.len() as u32).unwrap_or(0)
}

extern "C" fn tag(_t: This, h: u64, i: u32, tag: u32, buf: *mut c_char, len: u32) -> bool {
    let Some((t, _)) = item_of(h, i).and_then(|it| it.tags.get(tag as usize).cloned()) else { return false };
    copy_out(&t, buf, len as usize);
    true
}

extern "C" fn tag_display(_t: This, h: u64, i: u32, tag: u32, buf: *mut c_char, len: u32) -> bool {
    let Some((t, d)) = item_of(h, i).and_then(|it| it.tags.get(tag as usize).cloned()) else { return false };
    copy_out(if d.is_empty() { &t } else { &d }, buf, len as usize);
    true
}

extern "C" fn preview_url(_t: This, h: u64, i: u32, buf: *mut c_char, len: u32) -> bool {
    let Some(it) = item_of(h, i) else { return false };
    copy_out(&it.preview_url, buf, len as usize);
    true
}

extern "C" fn metadata(_t: This, h: u64, i: u32, buf: *mut c_char, len: u32) -> bool {
    let Some(it) = item_of(h, i) else { return false };
    copy_out(&it.metadata, buf, len as usize);
    true
}

extern "C" fn children(_t: This, h: u64, i: u32, out: *mut u64, max: u32) -> bool {
    let Some(it) = item_of(h, i) else { return false };
    for (k, id) in it.children.iter().take(max as usize).enumerate() {
        if !out.is_null() {
            unsafe { out.add(k).write_unaligned(*id) };
        }
    }
    true
}

extern "C" fn statistic(_t: This, h: u64, i: u32, stat: i32, out: *mut u64) -> bool {
    let Some(v) = item_of(h, i).and_then(|it| it.stats.iter().find(|(s, _)| *s == stat).map(|(_, v)| *v)) else { return false };
    put(out, v);
    true
}

extern "C" fn num_previews(_t: This, h: u64, i: u32) -> u32 {
    item_of(h, i).map(|it| it.previews.len() as u32).unwrap_or(0)
}

#[allow(clippy::too_many_arguments)]
extern "C" fn preview(_t: This, h: u64, i: u32, p: u32, url: *mut c_char, url_len: u32, name: *mut c_char, name_len: u32, kind: *mut i32) -> bool {
    let Some((u, t, n)) = item_of(h, i).and_then(|it| it.previews.get(p as usize).cloned()) else { return false };
    copy_out(&u, url, url_len as usize);
    copy_out(&n, name, name_len as usize);
    put(kind, t);
    true
}

extern "C" fn num_kv(_t: This, h: u64, i: u32) -> u32 {
    item_of(h, i).map(|it| it.kv.len() as u32).unwrap_or(0)
}

#[allow(clippy::too_many_arguments)]
extern "C" fn kv(_t: This, h: u64, i: u32, k: u32, key: *mut c_char, key_len: u32, value: *mut c_char, value_len: u32) -> bool {
    let Some((a, b)) = item_of(h, i).and_then(|it| it.kv.get(k as usize).cloned()) else { return false };
    copy_out(&a, key, key_len as usize);
    copy_out(&b, value, value_len as usize);
    true
}

extern "C" fn first_kv(_t: This, h: u64, i: u32, key: *const c_char, value: *mut c_char, value_len: u32) -> bool {
    let key = unsafe { text(key) };
    let Some(v) = item_of(h, i).and_then(|it| it.kv.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())) else { return false };
    copy_out(&v, value, value_len as usize);
    true
}

extern "C" fn release(_t: This, h: u64) -> bool {
    u().queries.remove(&h).is_some()
}

extern "C" fn add_required_tag(_t: This, h: u64, tag: *const c_char) -> bool {
    let t = unsafe { text(tag) };
    with_query(h, |q| q.required_tags.push(t))
}

/// SteamParamStringArray_t: const char** strings, int32 count.
fn string_array(p: *const u8) -> Vec<String> {
    if p.is_null() {
        return Vec::new();
    }
    let w = size_of::<usize>();
    let d = slice(p, w + 4);
    let list = usize::from_le_bytes(d[..w].try_into().unwrap()) as *const *const c_char;
    let n = i32::from_le_bytes(d[w..w + 4].try_into().unwrap()).clamp(0, 1024) as usize;
    if list.is_null() {
        return Vec::new();
    }
    (0..n).map(|i| unsafe { text(*list.add(i)) }).collect()
}

extern "C" fn add_tag_group(_t: This, h: u64, tags: *const u8) -> bool {
    let g = string_array(tags);
    with_query(h, |q| q.tag_groups.push(g))
}

extern "C" fn add_excluded_tag(_t: This, h: u64, tag: *const c_char) -> bool {
    let t = unsafe { text(tag) };
    with_query(h, |q| q.excluded_tags.push(t))
}

macro_rules! flag {
    ($name:ident, $field:ident) => {
        extern "C" fn $name(_t: This, h: u64, on: bool) -> bool {
            with_query(h, |q| q.$field = on)
        }
    };
}
flag!(only_ids, only_ids);
flag!(return_kv, kv_tags);
flag!(long_description, long_description);
flag!(return_metadata, metadata);
flag!(return_children, children);
flag!(return_previews, previews);
flag!(total_only, total_only);
flag!(match_any, match_any);

extern "C" fn playtime_days(_t: This, h: u64, days: u32) -> bool {
    with_query(h, |q| q.playtime_days = days)
}

extern "C" fn language(_t: This, h: u64, l: *const c_char) -> bool {
    let l = unsafe { text(l) };
    with_query(h, |q| q.language = l)
}

extern "C" fn max_age(_t: This, h: u64, seconds: u32) -> bool {
    with_query(h, |q| q.max_age = seconds)
}

extern "C" fn cloud_filename(_t: This, h: u64, name: *const c_char) -> bool {
    let n = unsafe { text(name) };
    with_query(h, |q| q.cloud_filename = n)
}

extern "C" fn search(_t: This, h: u64, s: *const c_char) -> bool {
    let s = unsafe { text(s) };
    with_query(h, |q| q.search = s)
}

extern "C" fn trend_days(_t: This, h: u64, days: u32) -> bool {
    with_query(h, |q| q.trend_days = days)
}

extern "C" fn created_range(_t: This, h: u64, start: u32, end: u32) -> bool {
    with_query(h, |q| q.created = (start, end))
}

extern "C" fn updated_range(_t: This, h: u64, start: u32, end: u32) -> bool {
    with_query(h, |q| q.updated = (start, end))
}

extern "C" fn add_kv(_t: This, h: u64, key: *const c_char, value: *const c_char) -> bool {
    let (k, v) = unsafe { (text(key), text(value)) };
    with_query(h, |q| q.kv.push((k, v)))
}

/// SteamUGCRequestUGCDetailsResult_t: details (the common layout) then "cached".
extern "C" fn request_details(_t: This, id: u64, _max_age: u32) -> u64 {
    let call = lock().new_call();
    std::thread::spawn(move || {
        let item = match crate::ipc::request(Request::UgcQuery(Box::new(UgcQuery { kind: 2, ids: vec![id], long_description: true, ..Default::default() }))) {
            Some(Reply::UgcResults { items, .. }) => items.into_iter().next(),
            _ => None,
        };
        let mut b = details(&item.clone().unwrap_or(UgcItem { id, result: FAIL, ..Default::default() }));
        b.extend_from_slice(&[0u8; 8]);
        lock().complete(call, REQUEST_DETAILS_RESULT, b, item.is_none());
    });
    call
}

// ------------------------------------------------------------ publishing

fn with_update(h: u64, f: impl FnOnce(&mut UgcUpdate)) -> bool {
    match u().updates.get_mut(&h) {
        Some(st) if st.status == 0 => {
            f(&mut st.update);
            true
        }
        _ => false,
    }
}

/// CreateItemResult_t: EResult (0), PublishedFileId_t (8), bool needs_agreement (16).
extern "C" fn create_item(_t: This, app: u32, kind: i32) -> u64 {
    let call = lock().new_call();
    std::thread::spawn(move || {
        let (eresult, id, needs_agreement) = match crate::ipc::request(Request::UgcCreateItem { consumer_app: app, file_type: kind }) {
            Some(Reply::UgcCreated { eresult, id, needs_agreement }) => (eresult, id, needs_agreement),
            _ => (FAIL, 0, false),
        };
        crate::log!("ugc: create item (app {app}, type {kind}): eresult {eresult}, id {id}");
        let mut b = Bytes::new(24);
        b.i32(0, eresult).u64(8, id).u8(16, needs_agreement as u8);
        lock().complete(call, CREATE_ITEM_RESULT, b.0, eresult != OK);
    });
    call
}

extern "C" fn start_update(_t: This, app: u32, id: u64) -> u64 {
    if id == 0 {
        return INVALID;
    }
    let mut u = u();
    let h = u.next;
    u.next += 1;
    u.updates.insert(
        h,
        UpdateState {
            update: UgcUpdate { consumer_app: app, id, ..Default::default() },
            status: 0,
            processed: 0,
            total: 0,
        },
    );
    h
}

extern "C" fn set_item_title(_t: This, h: u64, title: *const c_char) -> bool {
    let s = unsafe { text(title) };
    with_update(h, |u| u.title = Some(s))
}

extern "C" fn set_item_description(_t: This, h: u64, desc: *const c_char) -> bool {
    let s = unsafe { text(desc) };
    with_update(h, |u| u.description = Some(s))
}

extern "C" fn set_item_language(_t: This, h: u64, lang: *const c_char) -> bool {
    let s = unsafe { text(lang) };
    with_update(h, |u| u.language = Some(s))
}

extern "C" fn set_item_metadata(_t: This, h: u64, meta: *const c_char) -> bool {
    let s = unsafe { text(meta) };
    with_update(h, |u| u.metadata = Some(s))
}

extern "C" fn set_item_visibility(_t: This, h: u64, vis: i32) -> bool {
    with_update(h, |u| u.visibility = Some(vis))
}

extern "C" fn set_item_tags(_t: This, h: u64, tags: *const u8) -> bool {
    let list = string_array(tags);
    with_update(h, |u| u.tags = Some(list))
}

extern "C" fn set_item_content(_t: This, h: u64, folder: *const c_char) -> bool {
    let s = unsafe { text(folder) };
    if s.is_empty() {
        return false;
    }
    with_update(h, |u| u.content_path = Some(s))
}

extern "C" fn set_item_preview(_t: This, h: u64, preview: *const c_char) -> bool {
    let s = unsafe { text(preview) };
    if s.is_empty() {
        return false;
    }
    with_update(h, |u| u.preview_path = Some(s))
}

extern "C" fn remove_all_item_kv(_t: This, h: u64) -> bool {
    with_update(h, |u| {
        u.clear_kv_tags = true;
        u.add_kv_tags.clear();
    })
}

extern "C" fn remove_item_kv(_t: This, h: u64, key: *const c_char) -> bool {
    let k = unsafe { text(key) };
    if k.is_empty() {
        return false;
    }
    with_update(h, |u| u.remove_kv_keys.push(k))
}

extern "C" fn add_item_kv(_t: This, h: u64, key: *const c_char, value: *const c_char) -> bool {
    let (k, v) = unsafe { (text(key), text(value)) };
    if k.is_empty() {
        return false;
    }
    with_update(h, |u| u.add_kv_tags.push((k, v)))
}

/// SubmitItemUpdateResult_t: EResult (0), bool needs_agreement (4), PublishedFileId_t (8).
extern "C" fn submit_update(_t: This, h: u64, note: *const c_char) -> u64 {
    let note = unsafe { text(note) };
    let upd = {
        let mut g = u();
        let Some(st) = g.updates.get_mut(&h) else {
            let mut b = Bytes::new(16);
            b.i32(0, FAIL);
            let mut s = lock();
            let call = s.new_call();
            s.complete(call, SUBMIT_ITEM_UPDATE_RESULT, b.0, true);
            return call;
        };
        st.update.change_note = note;
        let total = st
            .update
            .content_path
            .as_deref()
            .and_then(|p| std::fs::metadata(p).ok().map(|m| m.len()))
            .unwrap_or(0)
            + st.update
                .preview_path
                .as_deref()
                .and_then(|p| std::fs::metadata(p).ok().map(|m| m.len()))
                .unwrap_or(0);
        st.status = if st.update.content_path.is_some() {
            3 // UploadingContent
        } else if st.update.preview_path.is_some() {
            4 // UploadingPreviewFile
        } else {
            5 // CommittingChanges
        };
        st.processed = 0;
        st.total = total;
        st.update.clone()
    };
    let item_id = upd.id;
    let call = lock().new_call();
    std::thread::spawn(move || {
        let (eresult, id, needs_agreement) = match crate::ipc::request(Request::UgcUpdateItem(Box::new(upd))) {
            Some(Reply::UgcUpdated { eresult, id, needs_agreement }) => (eresult, id, needs_agreement),
            _ => (FAIL, item_id, false),
        };
        if let Some(st) = u().updates.get_mut(&h) {
            if eresult == OK {
                st.processed = st.total;
            }
            st.status = 0;
        }
        crate::log!("ugc: submit update {h} (item {id}): eresult {eresult}");
        let mut b = Bytes::new(16);
        b.i32(0, eresult).u8(4, needs_agreement as u8).u64(8, id);
        lock().complete(call, SUBMIT_ITEM_UPDATE_RESULT, b.0, eresult != OK);
    });
    call
}

extern "C" fn update_progress(_t: This, h: u64, processed: *mut u64, total: *mut u64) -> i32 {
    let g = u();
    match g.updates.get(&h) {
        Some(st) => {
            put(processed, st.processed);
            put(total, st.total);
            st.status
        }
        None => {
            put(processed, 0);
            put(total, 0);
            0
        }
    }
}

/// DeleteItemResult_t: EResult (0), PublishedFileId_t (8).
extern "C" fn delete_item(_t: This, id: u64) -> u64 {
    let call = lock().new_call();
    std::thread::spawn(move || {
        let eresult = match crate::ipc::request(Request::UgcDeleteItem { id }) {
            Some(Reply::Result { eresult }) => eresult,
            _ => FAIL,
        };
        let mut b = Bytes::new(16);
        b.i32(0, eresult).u64(8, id);
        lock().complete(call, DELETE_ITEM_RESULT, b.0, eresult != OK);
    });
    call
}

// --------------------------------------------------- votes and favorites

/// Run `req` in the background and finish an API call with `make(reply)`.
fn call(req: Request, callback: i32, make: impl FnOnce(Option<Reply>) -> Vec<u8> + Send + 'static) -> u64 {
    let call = lock().new_call();
    std::thread::spawn(move || {
        let data = make(crate::ipc::request(req));
        lock().complete(call, callback, data, false);
    });
    call
}

fn eresult(r: &Option<Reply>) -> i32 {
    match r {
        Some(Reply::Result { eresult }) => *eresult,
        _ => FAIL,
    }
}

extern "C" fn set_vote(_t: This, id: u64, up: bool) -> u64 {
    call(Request::UgcVote { id, up }, SET_VOTE_RESULT, move |r| {
        let mut b = Bytes::new(16);
        b.u64(0, id).i32(8, eresult(&r)).u8(12, up as u8);
        b.0
    })
}

extern "C" fn get_vote(_t: This, id: u64) -> u64 {
    call(Request::UgcGetVote { id }, GET_VOTE_RESULT, move |r| {
        let mut b = Bytes::new(16);
        match r {
            Some(Reply::UgcVote { eresult, up, down, skipped }) => b.u64(0, id).i32(8, eresult).u8(12, up as u8).u8(13, down as u8).u8(14, skipped as u8),
            _ => b.u64(0, id).i32(8, FAIL),
        };
        b.0
    })
}

fn favorite(id: u64, on: bool) -> u64 {
    call(Request::UgcSubscribe { id, list: 2, on }, FAVORITES_CHANGED, move |r| {
        let mut b = Bytes::new(16);
        b.u64(0, id).i32(8, eresult(&r)).u8(12, on as u8);
        b.0
    })
}

extern "C" fn favorite_add(_t: This, _app: u32, id: u64) -> u64 {
    favorite(id, true)
}

extern "C" fn favorite_remove(_t: This, _app: u32, id: u64) -> u64 {
    favorite(id, false)
}

// ----------------------------------------------------------- subscriptions

/// RemoteStorage(Un)SubscribePublishedFileResult_t: EResult, item.
fn subscription(id: u64, on: bool) -> u64 {
    call(Request::UgcSubscribe { id, list: 1, on }, if on { SUBSCRIBE_RESULT } else { UNSUBSCRIBE_RESULT }, move |r| {
        let result = eresult(&r);
        if result == OK {
            if let Some(list) = u().subscribed.as_mut() {
                list.retain(|x| *x != id);
                if on {
                    list.push(id);
                }
            }
            let mut b = Bytes::new(16);
            b.u64(0, id).u32(8, app_id());
            lock().post(if on { FILE_SUBSCRIBED } else { FILE_UNSUBSCRIBED }, b.0);
            // Steam downloads what you subscribe to.
            if on && !installed(id) {
                start_download(id);
            }
        }
        let mut b = Bytes::new(16);
        b.i32(0, result).u64(8, id);
        b.0
    })
}

extern "C" fn subscribe(_t: This, id: u64) -> u64 {
    subscription(id, true)
}

extern "C" fn unsubscribe(_t: This, id: u64) -> u64 {
    subscription(id, false)
}

/// The subscriptions (loaded once; offline: what's installed).
fn subscribed() -> Vec<u64> {
    if let Some(list) = u().subscribed.clone() {
        return list;
    }
    let list = match crate::ipc::request(Request::UgcSubscribed) {
        Some(Reply::UgcIds { ids }) => ids,
        _ => installed_items(),
    };
    crate::log!("ugc: {} subscribed item(s)", list.len());
    u().subscribed = Some(list.clone());
    // Like Steam: subscribed items the game can't find yet get downloaded.
    for id in list.iter().filter(|id| !installed(**id)) {
        start_download(*id);
    }
    list
}

extern "C" fn count(_t: This) -> u32 {
    subscribed().len() as u32
}

extern "C" fn items(_t: This, out: *mut u64, max: u32) -> u32 {
    let list = subscribed();
    let n = list.len().min(max as usize);
    for (i, id) in list.iter().take(n).enumerate() {
        if !out.is_null() {
            unsafe { out.add(i).write_unaligned(*id) };
        }
    }
    n as u32
}

/// EItemState: 1 subscribed, 4 installed, 16 downloading, 32 download pending.
extern "C" fn state(_t: This, id: u64) -> u32 {
    let sub = subscribed().contains(&id);
    let (downloading, pending) = {
        let u = u();
        (u.downloading.contains_key(&id), u.queued.contains(&id))
    };
    (sub as u32) | if installed(id) { 4 } else { 0 } | if downloading { 16 } else { 0 } | if pending && !downloading { 32 } else { 0 }
}

// ---------------------------------------------------------------- content

// The producer (client::workshop::private_record_path) hashes the canonical
// *library*, not the game, global Steam root, or lowercased display path.
fn library_of(install: &Path) -> Option<&Path> {
    if !install.is_absolute() { return None; }
    let common = install.parent()?;
    let apps = common.parent()?;
    let named = |p: &Path, n: &str| p.file_name().and_then(|f| f.to_str()).is_some_and(|f| f.eq_ignore_ascii_case(n));
    (named(common, "common") && named(apps, "steamapps")).then(|| apps.parent()).flatten()
}

fn plain_meta(path: &Path) -> Option<std::fs::Metadata> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { return None; }
    }
    (!meta.file_type().is_symlink()).then_some(meta)
}

// Segments are fixed literals, a digest, or formatted numeric IDs only.
fn checked_tree(root: &Path, parts: &[&str]) -> Option<PathBuf> {
    let mut p = root.to_path_buf();
    if !p.is_absolute() || !plain_meta(&p)?.is_dir() { return None; }
    for &part in parts {
        p.push(part);
        if !plain_meta(&p)?.is_dir() { return None; }
    }
    Some(p)
}

fn app_roots(library: &Path, data_and_key: Option<(&Path, &[u8])>, app: u32) -> Vec<PathBuf> {
    use sha1::{Digest, Sha1};
    let mut roots = Vec::with_capacity(2);
    if app == 0 { return roots; }
    let app = app.to_string();
    if let Some((data, canonical_library_key)) = data_and_key {
        let tag = format!("{:x}", Sha1::digest(canonical_library_key));
        roots.extend(checked_tree(data, &["workshop-records", &tag, "workshop", "content", &app]));
    }
    roots.extend(checked_tree(library, &["steamapps", "workshop", "content", &app]));
    roots
}

fn unix_data_home() -> Option<String> {
    if let Ok(path) = std::env::var("XDG_DATA_HOME") {
        if path.starts_with('/') { return Some(path); }
    }
    let home = std::env::var("HOME").ok()?;
    home.starts_with('/').then(|| format!("{}/.local/share", home.trim_end_matches('/')))
}

fn private_location(library: &Path) -> Option<(PathBuf, Vec<u8>)> {
    // ProjectDirs("dev", "SteamInRust", "SteamInRust"), read only: unlike the
    // writer we must never create a data directory just to answer a query.
    #[cfg(windows)]
    {
        if crate::win::running_under_wine() {
            // The producer is Linux. Hash its POSIX path, not the Wine drive
            // letter. Never select another library when the launch hint differs.
            let install = std::env::var("STEAM_COMPAT_INSTALL_PATH").ok()?;
            if !install.starts_with('/') || install.split('/').any(|s| matches!(s, "." | "..")) { return None; }
            let common = install.trim_end_matches('/').rsplit_once('/')?.0;
            let apps = common.strip_suffix("/common")?;
            let host_library = apps.strip_suffix("/steamapps")?;
            let host_library = if host_library.is_empty() { "/" } else { host_library };
            let mapped = |p: &str| PathBuf::from(crate::win::wine_dos_path(p)
                .unwrap_or_else(|| format!("Z:{}", p.replace('/', "\\"))));
            if mapped(host_library).canonicalize().ok()?.as_path() != library { return None; }
            let base = format!("{}/steaminrust", unix_data_home()?.trim_end_matches('/'));
            return Some((mapped(&base), host_library.as_bytes().to_vec()));
        }
        let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        if !base.is_absolute() { return None; }
        Some((base.join("SteamInRust").join("SteamInRust").join("data"),
            library.as_os_str().as_encoded_bytes().to_vec()))
    }
    #[cfg(not(windows))]
    {
        let base = PathBuf::from(unix_data_home()?).join("steaminrust");
        Some((base, library.as_os_str().as_encoded_bytes().to_vec()))
    }
}

fn workshop_dirs() -> Vec<PathBuf> {
    let session = {
        let g = lock();
        g.session.as_ref().map(|s| (PathBuf::from(&s.install_dir), s.app_id))
    };
    let Some((install, app)) = session else { return Vec::new() };
    let Some(library) = library_of(&install) else { return Vec::new() };
    let private = library.canonicalize().ok().and_then(|canonical| private_location(&canonical));
    app_roots(library, private.as_ref().map(|(p, key)| (p.as_path(), key.as_slice())), app)
}

fn has_content(path: &Path) -> bool {
    std::fs::read_dir(path).is_ok_and(|rd| rd.flatten().any(|e|
        plain_meta(&e.path()).is_some_and(|m| m.is_file() || m.is_dir())))
}

fn local_item(roots: &[PathBuf], id: u64) -> Option<PathBuf> {
    if id == 0 { return None; }
    let name = id.to_string();
    roots.iter().filter_map(|root| checked_tree(root, &[&name])).find(|p| has_content(p))
}

fn local_items(roots: &[PathBuf]) -> Vec<u64> {
    let mut ids = std::collections::BTreeSet::new();
    for root in roots {
        let Ok(rd) = std::fs::read_dir(root) else { continue };
        for e in rd.flatten() {
            let name = e.file_name();
            let Some(id) = name.to_str().and_then(|s| s.parse::<u64>().ok()) else { continue };
            if id != 0 && name.to_str() == Some(id.to_string().as_str()) &&
                plain_meta(&e.path()).is_some_and(|m| m.is_dir()) && has_content(&e.path()) { ids.insert(id); }
        }
    }
    ids.into_iter().collect()
}

fn installed_items() -> Vec<u64> { local_items(&workshop_dirs()) }
fn item_dir(id: u64) -> Option<PathBuf> { local_item(&workshop_dirs(), id) }
fn installed(id: u64) -> bool {
    if u().downloading.contains_key(&id) { return false; }
    item_dir(id).is_some()
}

fn dir_size(p: &Path) -> u64 {
    let mut total = 0u64;
    let mut pending = vec![p.to_path_buf()];
    while let Some(dir) = pending.pop() {
        if !plain_meta(&dir).is_some_and(|m| m.is_dir()) { continue; }
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        for e in rd.flatten() {
            let path = e.path();
            let Some(meta) = plain_meta(&path) else { continue };
            if meta.is_dir() { pending.push(path); }
            else if meta.is_file() { total = total.saturating_add(meta.len()); }
        }
    }
    total
}

extern "C" fn install_info(_t: This, id: u64, size: *mut u64, folder: *mut c_char, folder_size: u32, stamp: *mut u32) -> bool {
    if u().downloading.contains_key(&id) { return false; }
    let Some(dir) = item_dir(id) else { return false };
    put(size, dir_size(&dir));
    copy_out(&dir.to_string_lossy(), folder, folder_size as usize);
    let t = plain_meta(&dir).and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs().min(u32::MAX as u64) as u32);
    put(stamp, t);
    true
}

extern "C" fn download_info(_t: This, id: u64, done: *mut u64, total: *mut u64) -> bool {
    let now = Instant::now();
    let app = app_id();
    let attempt = {
        let mut state = u();
        let Some(current) = state.downloading.get_mut(&id) else { return false };
        if current.app != 0 && current.app != app { return false; }
        let (received, expected) = current.snapshot(now);
        put(done, received);
        put(total, expected);
        current.poll_due(now)
    };
    if let Some(attempt) = attempt {
        // Games may call this every frame. Do not block the calling thread on
        // IPC or allow multiple reads at once for the same in-flight attempt.
        fn finish(id: u64, app: u32, attempt: u64, started: Instant, response: Option<Reply>) {
            if let Some(current) = u().downloading.get_mut(&id) && current.app == app {
                current.accept(id, attempt, started, Instant::now(), response);
            }
        }
        let worker = std::thread::Builder::new().name("ugc-readback".into()).spawn(move || {
            finish(id, app, attempt, now, crate::ipc::request(Request::UgcDownloadProgress { id, attempt }));
        });
        if worker.is_err() { finish(id, app, attempt, now, None); }
    }
    true
}

/// Download in the background; DownloadItemResult_t and ItemInstalled_t after.
fn start_download(id: u64) -> bool {
    {
        let mut u = u();
        if u.downloading.contains_key(&id) || !u.queued.insert(id) {
            return true;
        }
    }
    std::thread::spawn(move || {
        // One at a time, like Steam's download queue.
        static ONE: Mutex<Option<u64>> = Mutex::new(Some(1));
        let mut turn = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let app = app_id();
        let attempt = if app == 0 { None } else {
            let issued = *turn;
            *turn = issued.and_then(|n| n.checked_add(1));
            issued
        };
        u().downloading.insert(id, ActiveDownload::new(app, attempt));
        crate::log!("ugc: downloading item {id}");
        let r = crate::ipc::request(Request::UgcDownload { id, attempt });
        {
            let mut u = u();
            u.downloading.remove(&id);
            u.queued.remove(&id);
        }
        let app = if app == 0 { app_id() } else { app };
        let result = match &r {
            Some(Reply::UgcDownloaded { eresult, .. }) => *eresult,
            _ => FAIL,
        };
        crate::log!("ugc: item {id} download result {result}");
        let mut b = Bytes::new(24);
        b.u32(0, app).u64(8, id).i32(16, result);
        let mut g = lock();
        g.post(DOWNLOAD_ITEM_RESULT, b.0);
        if result == OK {
            let mut b = Bytes::new(32);
            b.u32(0, app).u64(8, id);
            g.post(ITEM_INSTALLED, b.0);
        }
    });
    true
}

extern "C" fn download(_t: This, id: u64, _high_priority: bool) -> bool {
    id != 0 && start_download(id)
}

extern "C" fn start_playtime(_t: This, _ids: *const u64, _n: u32) -> u64 {
    let mut b = Bytes::new(4);
    b.i32(0, OK);
    let mut g = lock();
    let call = g.new_call();
    g.complete(call, START_PLAYTIME_RESULT, b.0, false);
    call
}

extern "C" fn stop_playtime(_t: This) -> u64 {
    let mut b = Bytes::new(4);
    b.i32(0, OK);
    let mut g = lock();
    let call = g.new_call();
    g.complete(call, STOP_PLAYTIME_RESULT, b.0, false);
    call
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m48h_sdk_progress_cache_keeps_only_current_exact_fresh_readback() {
        let at = Instant::now();
        let mut active = ActiveDownload::new(42, Some(7));
        assert_eq!(active.poll_due(at), Some(7));
        assert_eq!(active.poll_due(at), None);
        active.accept(23, 6, at, at, Some(Reply::Ok));
        assert!(active.in_flight, "old worker cannot overwrite the current attempt");
        active.accept(23, 7, at, at, Some(Reply::UgcDownloadProgress {
            id: 24, attempt: 7, received: 90, total: Some(100),
        }));
        assert_eq!(active.snapshot(at), (0, 0));
        let at = at + DOWNLOAD_SAMPLE_INTERVAL;
        assert_eq!(active.poll_due(at), Some(7));
        active.accept(23, 7, at, at, Some(Reply::UgcDownloadProgress {
            id: 23, attempt: 7, received: 23, total: None,
        }));
        assert_eq!(active.snapshot(at), (23, 0), "zero is the SDK's unknown-total sentinel");
        let at = at + DOWNLOAD_SAMPLE_INTERVAL;
        assert_eq!(active.poll_due(at), Some(7));
        active.accept(23, 7, at, at, Some(Reply::UgcDownloadProgress {
            id: 23, attempt: 7, received: 41, total: Some(100),
        }));
        assert_eq!(active.snapshot(at), (41, 100));
        assert_eq!(active.snapshot(at + DOWNLOAD_SAMPLE_TTL), (0, 0));
        let at = at + DOWNLOAD_SAMPLE_TTL;
        assert_eq!(active.poll_due(at), Some(7));
        active.accept(23, 7, at, at, Some(Reply::Err { message: "unsupported read request".into() }));
        assert_eq!(active.poll_due(at + DOWNLOAD_SAMPLE_INTERVAL), None);
        assert_eq!(active.snapshot(at), (0, 0));
    }

    #[test]
    fn details_layout() {
        let it = UgcItem {
            id: 42,
            result: 1,
            title: "A map".into(),
            owner: 76561197960287930,
            tags: vec![("Maps".into(), String::new()), ("Co-op".into(), String::new())],
            file: 7,
            file_name: "map.bsp".into(),
            votes_up: 3,
            children: vec![1, 2],
            ..Default::default()
        };
        let d = details(&it);
        assert_eq!(d.len(), DETAILS_PADDED);
        assert_eq!(u64::from_le_bytes(d[0..8].try_into().unwrap()), 42);
        assert_eq!(&d[24..29], b"A map");
        assert_eq!(u64::from_le_bytes(d[8160..8168].try_into().unwrap()), 76561197960287930);
        assert_eq!(&d[8187..8197], b"Maps,Co-op");
        assert_eq!(u64::from_le_bytes(d[9216..9224].try_into().unwrap()), 7);
        assert_eq!(&d[9232..9239], b"map.bsp");
        assert_eq!(u32::from_le_bytes(d[9756..9760].try_into().unwrap()), 3);
        assert_eq!(u32::from_le_bytes(d[9768..9772].try_into().unwrap()), 2);
        let c = query_completed(5, 1, 2, 10, "next");
        assert_eq!(c.len(), 280);
        assert_eq!(&c[21..25], b"next");
    }

    #[test]
    fn wave26_workshop_library_requires_an_absolute_steam_game_layout() {
        let root = std::env::temp_dir().join("aurora-ugc-path-test");
        let game = root.join("steamapps").join("common").join("game");
        assert_eq!(library_of(&game), Some(root.as_path()));
        assert!(library_of(Path::new("steamapps/common/game")).is_none());
        assert!(library_of(&root.join("other/common/game")).is_none());
        assert!(library_of(&root.join("steamapps/workshop/game")).is_none());
    }

    #[test]
    fn wave26_workshop_prefers_current_library_and_falls_back_per_item() {
        use sha1::{Digest, Sha1};
        // Unique new directory; never touch any real Steam or Aurora tree.
        let temp = std::env::temp_dir().join(format!("aurora-w26-ugc-{}-{:x}", std::process::id(), rand::random::<u64>()));
        std::fs::create_dir(&temp).unwrap();
        let lib = temp.join("library");
        let data = temp.join("data");
        let official = lib.join("steamapps/workshop/content/42");
        std::fs::create_dir_all(&official).unwrap();
        let lib = lib.canonicalize().unwrap();
        let key = lib.as_os_str().as_encoded_bytes();
        let tag = format!("{:x}", Sha1::digest(key));
        let private = data.join("workshop-records").join(tag).join("workshop/content/42");
        for (parent,id,body) in [(&official,"7","steam"), (&private,"7","owned"), (&official,"8","old"), (&private,"9","new")] {
            std::fs::create_dir_all(parent.join(id)).unwrap();
            std::fs::write(parent.join(id).join("data"), body).unwrap();
        }
        std::fs::create_dir(private.join("8")).unwrap(); // empty private entry cannot shadow a valid Steam install
        let roots = app_roots(&lib, Some((&data,key)), 42);
        assert_eq!(local_items(&roots), vec![7,8,9]);
        assert_eq!(local_item(&roots,7).unwrap(), private.join("7"));
        assert_eq!(local_item(&roots,8).unwrap().canonicalize().unwrap(), official.join("8").canonicalize().unwrap());
        assert!(local_item(&roots,0).is_none() && local_item(&roots,10).is_none());
        assert_eq!(dir_size(&local_item(&roots,9).unwrap()), 3);
        assert!(local_item(&app_roots(&lib,Some((&data,b"another library")),42),9).is_none());
        assert!(local_items(&app_roots(&lib,Some((&data,key)),43)).is_empty());
        assert_eq!(std::fs::read(official.join("7/data")).unwrap().as_slice(), b"steam");
        assert!(!official.join("9").exists());
        #[cfg(unix)] {
            std::os::unix::fs::symlink(private.join("7"), official.join("20")).unwrap();
            std::os::unix::fs::symlink(&private, private.join("7/loop")).unwrap();
            assert!(local_item(&roots,20).is_none());
            assert_eq!(dir_size(&private.join("7")),5);
        }
        std::fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn m55o_query_generation_rejects_late_filters_and_retries() {
        let mut q = QueryState::new(UgcQuery { consumer_app: 42, ..Default::default() });
        let row = |id| UgcItem { id, consumer_app: 42, ..Default::default() };
        let first = q.start(1);
        q.edit(|q| q.search = "new".into());
        assert!(!q.accept(1, OK, vec![row(10)]));
        assert!(q.items.is_empty());
        let second = q.start(2);
        assert_eq!((first.search.as_str(), second.search.as_str(), second.consumer_app), ("", "new", 42));
        q.start(3);
        assert!(q.accept(3, OK, vec![row(30)]));
        assert!(!q.accept(2, OK, vec![row(20)]));
        assert_eq!(q.items[0].id, 30);
        assert!(!q.accept(3, OK, vec![row(99)]));
        q.start(4);
        assert!(q.accept(4, FAIL, vec![row(40)]));
        assert!(q.items.is_empty());
        q.start(5);
        assert!(q.accept(5, OK, vec![row(50)]));
        assert_eq!(q.items[0].id, 50);
    }

    #[test]
    fn query_builder() {
        let h = create_all_page(std::ptr::null_mut(), 0, 0, 480, 480, 1);
        let tag = c"Maps";
        assert!(add_required_tag(std::ptr::null_mut(), h, tag.as_ptr()));
        assert!(only_ids(std::ptr::null_mut(), h, true));
        assert!(!only_ids(std::ptr::null_mut(), h + 1000, true));
        let q = u().queries[&h].query.clone();
        assert_eq!((q.kind, q.consumer_app, q.required_tags.as_slice(), q.only_ids), (1, 480, &["Maps".to_string()][..], true));
        assert!(release(std::ptr::null_mut(), h));
    }
}
