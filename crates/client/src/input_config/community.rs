use super::{BindingChoice, CommunityCacheVersion, LayoutDocument, MAX_BYTES};
use super::current::{self, CurrentReadError};
use model::AppId;
use net::Connection;
use proto::*;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock, atomic::{AtomicBool, Ordering}};
use std::time::Duration;

const CONTROLLER_CONFIGS_APP: u32 = 241100;
/// `EPublishedFileInfoMatchingFileType::k_PFI_MatchingFileType_ControllerBindings` (request filter).
const QUERY_CONTROLLER_BINDINGS: u32 = 15;
/// `EWorkshopFileType::k_EWorkshopFileTypeControllerBinding` (response `PublishedFileDetails.file_type`).
pub(super) const DETAIL_CONTROLLER_BINDING: u32 = 12;
const PAGE_SIZE: u32 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutRequest {
    pub account: u32,
    pub app_id: AppId,
    pub request_id: u64,
}

// Offline schema source: bundled SteamUI AccountHardware.GetDesiredControllerConfigForApp#1
// (authenticated privilege 1). Its repeated rows are selection pointers, not layouts.
const CURRENT_CONFIG_METHOD: &str = "AccountHardware.GetDesiredControllerConfigForApp#1";

#[derive(Clone, PartialEq, prost::Message)]
struct DesiredControllerRequest {
    #[prost(string, optional, tag = "1")]
    serial_number: Option<String>,
    // Field 2 is controller_code. Never supply codes or guess a serial.
    #[prost(uint32, optional, tag = "3")]
    accountid: Option<u32>,
    #[prost(string, optional, tag = "4")]
    appidorname: Option<String>,
    #[prost(int32, optional, tag = "5")]
    controller_type: Option<i32>,
    #[prost(bool, optional, tag = "6")]
    only_for_this_serial: Option<bool>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct DesiredControllerRow {
    #[prost(string, optional, tag = "1")]
    appidorname: Option<String>,
    #[prost(uint64, optional, tag = "2")]
    publishedfileid: Option<u64>,
    #[prost(string, optional, tag = "3")]
    templatename: Option<String>,
    #[prost(string, optional, tag = "4")]
    serial_number: Option<String>,
    #[prost(bool, optional, tag = "5")]
    autosave: Option<bool>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct DesiredControllerResponse {
    #[prost(message, repeated, tag = "1")]
    configurations: Vec<DesiredControllerRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CurrentControllerSource {
    PublishedFile(u64),
    TemplateName(String),
}

struct CurrentControllerTarget {
    owner: model::SteamId,
    epoch: u64,
    key: LayoutRequest,
    serial: String,
    controller_type: i32,
    retired: std::sync::atomic::AtomicBool,
    // Bound exactly once by the actor, never inferred from the next account.
    transport: OnceLock<Box<dyn Fn() -> bool + Send + Sync>>,
}

impl CurrentControllerTarget {
    fn matches(&self, owner: model::SteamId, epoch: u64, key: LayoutRequest, serial: &str, ty: i32) -> bool {
        self.owner == owner && self.epoch == epoch && self.key == key && self.serial == serial && self.controller_type == ty
    }
    fn intent_live(&self) -> bool { !self.retired.load(std::sync::atomic::Ordering::Acquire) }
    fn live(&self) -> bool { self.intent_live() && self.transport.get().is_none_or(|check| check()) }
    fn retire(&self) { self.retired.store(true, std::sync::atomic::Ordering::Release); }
}

/// Per Client, shared with its clones. A replacement intent retires the previous
/// view immediately, even if the actor has not dequeued the new command yet.
#[derive(Clone, Default)]
pub(crate) struct CurrentControllerSlot(Arc<Mutex<(u64, std::sync::Weak<CurrentControllerTarget>)>>);

impl CurrentControllerSlot {
    pub(crate) fn install(&self, lookup: &CurrentControllerLookup) -> bool {
        let mut last = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if lookup.order <= last.0 { lookup.target.retire(); return false; }
        if let Some(old) = last.1.upgrade() { old.retire(); }
        *last = (lookup.order, Arc::downgrade(&lookup.target));
        true
    }
}

/// A current-selection preview only. This never selects or caches a layout.
pub struct CurrentControllerPreview {
    target: Arc<CurrentControllerTarget>,
    source: CurrentControllerSource,
    document: Result<LayoutDocument, CurrentReadError>,
}

impl CurrentControllerPreview {
    pub fn matches(&self, owner: model::SteamId, epoch: u64, key: LayoutRequest,
        serial: &str, controller_type: i32) -> bool {
        self.target.live() && self.target.matches(owner, epoch, key, serial, controller_type)
    }

    pub fn source(&self) -> &CurrentControllerSource { &self.source }
    pub fn document(&self) -> Result<&LayoutDocument, &str> { self.checked_document().map_err(CurrentReadError::reason) }
    pub fn checked_document(&self) -> Result<&LayoutDocument, CurrentReadError> {
        if !self.target.live() { return Err(CurrentReadError::Revoked); }
        self.document.as_ref().map_err(|err| *err)
    }
}

pub type CurrentControllerPreviewResult = Result<CurrentControllerPreview, &'static str>;

type TypedResult = Result<CurrentControllerPreview, CurrentReadError>;

pub(crate) enum CurrentControllerReply {
    Legacy(tokio::sync::oneshot::Sender<CurrentControllerPreviewResult>),
    Typed(tokio::sync::oneshot::Sender<TypedResult>),
}
impl CurrentControllerReply {
    pub(crate) fn is_closed(&self) -> bool {
        match self { Self::Legacy(tx) => tx.is_closed(), Self::Typed(tx) => tx.is_closed() }
    }
    pub(crate) fn finish(self, value: TypedResult) {
        match self {
            Self::Legacy(tx) => { let _ = tx.send(value.map_err(CurrentReadError::reason)); }
            Self::Typed(tx) => { let _ = tx.send(value); }
        }
    }
}

/// A readout borrowed for one draw; no cross-page result bus or config writes.
pub enum CurrentControllerStatus<'a> {
    Pending,
    Layout { published_file_id: u64, document: &'a LayoutDocument },
    Template { name: &'a str },
    Failed(CurrentReadError),
}

pub struct CurrentControllerVisit {
    target: Arc<CurrentControllerTarget>,
    inbox: Option<tokio::sync::oneshot::Receiver<TypedResult>>,
    result: Option<TypedResult>,
}

impl CurrentControllerVisit {
    pub(crate) fn scope(state: &crate::State) -> Result<(model::SteamId, u64), CurrentReadError> {
        if !state.online() { return Err(CurrentReadError::Offline); }
        if state.account == "demo" { return Err(CurrentReadError::PermissionDenied); }
        if state.phase != crate::state::Phase::LoggedIn || state.steam_id == 0 { return Err(CurrentReadError::WrongOwner); }
        let scope = (state.steam_id, state.launch_epoch);
        // The reducer clears this accepted LaunchEpoch tuple on LoggedIn
        // (including same-owner) and transport loss; no store read is needed.
        if scope.1 == 0 || state.store_recs_identity != Some(scope) { return Err(CurrentReadError::Revoked); }
        Ok(scope)
    }
    /// Poll only for the controller and request currently shown in this menu.
    /// A mismatch permanently retires the visit; changing away and back cannot revive it.
    pub fn poll(&mut self, state: &crate::State, key: LayoutRequest, serial: &str, ty: i32) -> CurrentControllerStatus<'_> {
        let scope = Self::scope(state).ok();
        self.read(scope, key, serial, ty)
    }
    fn read(&mut self, scope: Option<(model::SteamId, u64)>, key: LayoutRequest, serial: &str, ty: i32) -> CurrentControllerStatus<'_> {
        if !scope.is_some_and(|(owner, epoch)| self.target.matches(owner, epoch, key, serial, ty)) || !self.target.live() {
            self.close();
        }
        if let Some(rx) = self.inbox.as_mut() {
            use tokio::sync::oneshot::error::TryRecvError;
            match rx.try_recv() {
                Ok(result) => { self.inbox = None; self.result = Some(result); }
                Err(TryRecvError::Empty) => return CurrentControllerStatus::Pending,
                Err(TryRecvError::Closed) => { self.inbox = None; self.result = Some(Err(CurrentReadError::Transport)); }
            }
        }
        match self.result.as_ref() {
            None => CurrentControllerStatus::Pending,
            Some(Err(e)) => CurrentControllerStatus::Failed(*e),
            Some(Ok(p)) if !Arc::ptr_eq(&p.target, &self.target) || !self.target.live() => CurrentControllerStatus::Failed(CurrentReadError::Revoked),
            Some(Ok(p)) => match (p.source(), p.checked_document()) {
                (CurrentControllerSource::PublishedFile(id), Ok(document)) => CurrentControllerStatus::Layout { published_file_id: *id, document },
                (CurrentControllerSource::TemplateName(name), Err(CurrentReadError::TemplateOnly)) => CurrentControllerStatus::Template { name },
                (_, Err(e)) => CurrentControllerStatus::Failed(e),
                _ => CurrentControllerStatus::Failed(CurrentReadError::ConflictingBody),
            },
        }
    }
    /// Call on Back or controller removal, or simply drop this non-cloneable visit.
    pub fn close(&mut self) {
        self.target.retire();
        self.inbox = None;
        self.result = Some(Err(CurrentReadError::Revoked));
    }
}
impl Drop for CurrentControllerVisit { fn drop(&mut self) { self.target.retire(); } }

/// Captures the explicit UI intent. The one-shot can be claimed only once even
/// if the command is cloned. Serial numbers and returned documents are not logged.
#[derive(Clone)]
pub struct CurrentControllerLookup {
    target: Arc<CurrentControllerTarget>,
    order: u64,
    reply: Arc<Mutex<Option<CurrentControllerReply>>>,
}

impl CurrentControllerLookup {
    pub(crate) fn begin(owner: model::SteamId, epoch: u64, key: LayoutRequest, serial: String,
        controller_type: i32) -> Option<(Self, tokio::sync::oneshot::Receiver<CurrentControllerPreviewResult>)> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let lookup = Self::prepare(owner, epoch, key, serial, controller_type, CurrentControllerReply::Legacy(tx))?;
        Some((lookup, rx))
    }

    pub(crate) fn begin_visit(owner: model::SteamId, epoch: u64, key: LayoutRequest, serial: String,
        ty: i32) -> Option<(Self, CurrentControllerVisit)> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let lookup = Self::prepare(owner, epoch, key, serial, ty, CurrentControllerReply::Typed(tx))?;
        let visit = CurrentControllerVisit { target: lookup.target.clone(), inbox: Some(rx), result: None };
        Some((lookup, visit))
    }

    fn prepare(owner: model::SteamId, epoch: u64, key: LayoutRequest, serial: String, controller_type: i32,
        reply: CurrentControllerReply) -> Option<Self> {
        if owner == 0 || epoch == 0 || key.account == 0 || key.account != model::account_id(owner)
            || key.app_id == 0 || key.request_id == 0 || controller_type <= 0 || serial.is_empty()
            || serial.len() > 128 || serial.trim() != serial || serial.chars().any(char::is_control) {
            return None;
        }
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let order = NEXT.fetch_update(Relaxed, Relaxed, |n| n.checked_add(1)).ok()?;
        Some(Self {
            target: Arc::new(CurrentControllerTarget { owner, epoch, key, serial, controller_type,
                retired: false.into(), transport: OnceLock::new() }),
            order, reply: Arc::new(Mutex::new(Some(reply))),
        })
    }

    pub(crate) fn order(&self) -> u64 { self.order }
    pub(crate) fn admits(&self, owner: model::SteamId, epoch: u64) -> bool {
        (self.target.owner, self.target.epoch) == (owner, epoch)
    }
    pub(crate) fn bind_transport(&self, check: impl Fn() -> bool + Send + Sync + 'static) -> bool {
        self.target.intent_live() && self.target.transport.set(Box::new(check)).is_ok()
    }
    pub(crate) fn intent_live(&self) -> bool { self.target.intent_live() }
    pub(crate) fn live(&self) -> bool { self.target.live() }
    pub(crate) fn take_reply(&self) -> Option<CurrentControllerReply> {
        self.reply.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    fn wire(&self) -> DesiredControllerRequest {
        DesiredControllerRequest {
            serial_number: Some(self.target.serial.clone()),
            accountid: Some(self.target.key.account),
            appidorname: Some(self.target.key.app_id.to_string()),
            controller_type: Some(self.target.controller_type),
            only_for_this_serial: Some(true),
        }
    }
}

fn exact_current_source(rows: &[DesiredControllerRow], target: &CurrentControllerTarget)
    -> Result<CurrentControllerSource, CurrentReadError> {
    use CurrentReadError::*;
    if rows.is_empty() { return Err(NoSelection); }
    if rows.len() > 64 { return Err(TooLarge); }
    let app = target.key.app_id.to_string();
    let mut exact = rows.iter().filter(|r| r.appidorname.as_deref() == Some(app.as_str())
        && r.serial_number.as_deref() == Some(target.serial.as_str()));
    let row = exact.next().ok_or(WrongTarget)?;
    // Names/titles are never identities. Even byte-identical selection pointers
    // must not be collapsed into one successful personal/current selection.
    let same = |r: &DesiredControllerRow| (r.publishedfileid, &r.templatename, r.autosave)
        == (row.publishedfileid, &row.templatename, row.autosave);
    if let Some(other) = exact.next() {
        return Err(if same(other) && exact.all(same) { Duplicate } else { Ambiguous });
    }
    match (row.publishedfileid.unwrap_or(0), row.templatename.as_deref().unwrap_or("")) {
        (id, "") if id != 0 => Ok(CurrentControllerSource::PublishedFile(id)),
        (0, name) if !name.is_empty() && name.len() <= 128 && !name.starts_with('.')
            && !name.contains("..")
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) =>
            Ok(CurrentControllerSource::TemplateName(name.to_owned())),
        _ => Err(MissingDescriptor),
    }
}

pub(crate) async fn read_current_controller(conn: &Connection, lookup: CurrentControllerLookup,
    current: impl Fn() -> bool) -> Result<CurrentControllerPreview, CurrentReadError> {
    let target = &lookup.target;
    let check = || current::access(current(), !conn.is_closed() && conn.is_logged_on(), conn.steam_id(), target.owner);
    let reply: DesiredControllerResponse = current::authenticated(conn, target.owner, CURRENT_CONFIG_METHOD,
        &lookup.wire(), 64 * 1024, &check).await?;
    let source = exact_current_source(&reply.configurations, target)?;
    let document = match &source {
        CurrentControllerSource::PublishedFile(id) => current::published(conn, *id, target.key.app_id, target.owner, &check).await,
        CurrentControllerSource::TemplateName(_) => Err(CurrentReadError::TemplateOnly),
    };
    // A readable descriptor with an unreadable body stays explicitly distinct;
    // loss of the original authority revokes even the descriptor itself.
    check()?;
    Ok(CurrentControllerPreview { target: lookup.target, source, document })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CommunitySort { #[default] Votes, Recent }

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommunityQuery { search: String, sort: CommunitySort }
impl CommunityQuery {
    pub fn new(text: &str, sort: CommunitySort) -> Self {
        Self { search: text.chars().filter(|c| !c.is_control()).take(96)
            .collect::<String>().trim().to_owned(), sort }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueryMode {
    /// Live Steam CM query: `appid = 241100`, `filetype = 15`, `required_kv_tags = [app = <game>]`.
    KvApp,
    /// Secondary fallback if a title ever uses `appid` as the kv-tag key.
    KvAppId,
}

impl QueryMode {
    const FIRST_PAGE_ORDER: [Self; 2] = [Self::KvApp, Self::KvAppId];

    fn kv_key(self) -> &'static str {
        match self {
            Self::KvApp => "app",
            Self::KvAppId => "appid",
        }
    }

    fn build_request(self, app_id: AppId, page: u32) -> CPublishedFileQueryFilesRequest {
        self.build_scoped_request(app_id, page, &CommunityQuery::default())
    }

    fn build_scoped_request(self, app_id: AppId, page: u32, query: &CommunityQuery) -> CPublishedFileQueryFilesRequest {
        CPublishedFileQueryFilesRequest {
            query_type: Some(match query.sort { CommunitySort::Votes => 0, CommunitySort::Recent => 1 }),
            search_text: (!query.search.is_empty()).then(|| query.search.clone()),
            page: Some(page.max(1)),
            numperpage: Some(PAGE_SIZE),
            // Steam indexes controller configs under consumer appid 241100, NOT creator_appid.
            appid: Some(CONTROLLER_CONFIGS_APP),
            filetype: Some(QUERY_CONTROLLER_BINDINGS),
            required_kv_tags: vec![c_published_file_query_files_request::KvTag {
                key: Some(self.kv_key().into()),
                value: Some(app_id.to_string()),
            }],
            return_details: Some(true),
            return_tags: Some(true),
            return_kv_tags: Some(true),
            return_vote_data: Some(true),
            return_short_description: Some(true),
            return_metadata: Some(true),
            return_playtime_stats: Some(30),
            strip_description_bbcode: Some(true),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone)]
pub struct CommunityCursor {
    app_id: AppId,
    page: u32,
    mode: QueryMode,
    query: CommunityQuery,
}

#[cfg(feature = "desktop-chat-roster-test")]
impl CommunityCursor {
    /// Offline desktop replay fixture: an opaque continuation with the same
    /// admission and continuation construction as a synthetic first page.
    #[doc(hidden)]
    pub fn m35k_desktop_fixture_next(app: AppId, query: CommunityQuery) -> Option<Self> {
        let mut cursor = next_cursor(app, 1, QueryMode::KvApp, PAGE_SIZE as usize, u64::from(PAGE_SIZE) + 1)?;
        cursor.query = query;
        Some(cursor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommunityLayout {
    pub id: u64,
    pub author: u64,
    pub title: String,
    pub description: String,
    pub controller_type: String,
    pub votes_up: u32,
    pub votes_down: u32,
    pub sessions: u64,
    pub content_handle: Option<u64>,
    pub updated_at: Option<u32>,
}

impl CommunityLayout {
    /// A public row can still be displayed when revision evidence is absent,
    /// but it cannot authorize downloading and applying an unreviewed version.
    pub fn download_version(&self) -> Option<(u64, u64, Option<u32>)> {
        Some((self.author, self.content_handle.filter(|&handle| handle != 0)?, self.updated_at))
            .filter(|(creator, _, _)| *creator != 0)
    }
}

#[derive(Debug, Clone, Default)]
pub struct CommunityPage {
    pub items: Vec<CommunityLayout>,
    pub next: Option<CommunityCursor>,
}

fn explicit_app_tag(detail: &PublishedFileDetails) -> Result<Option<AppId>, ()> {
    let mut app = None;
    for tag in &detail.kvtags {
        if !matches!(tag.key().to_ascii_lowercase().as_str(),
            "app" | "appid" | "app_id" | "gameid" | "game_id") {
            continue;
        }
        let id = tag.value().parse::<u32>().ok().filter(|id| *id != 0).ok_or(())?;
        if app.is_some_and(|prior| prior != id) { return Err(()); }
        app = Some(id);
    }
    Ok(app)
}

fn belongs_to(detail: &PublishedFileDetails, app_id: AppId, query_scoped_to_app: bool) -> bool {
    if app_id == 0 { return false; }
    let consumer = detail.consumer_appid();
    if consumer != 0 && consumer != CONTROLLER_CONFIGS_APP && consumer != app_id {
        return false;
    }
    match explicit_app_tag(detail) {
        Err(()) => return false,
        Ok(Some(tagged)) => return tagged == app_id,
        Ok(None) => {}
    }
    if consumer == app_id && consumer != CONTROLLER_CONFIGS_APP { return true; }
    let numbers: std::collections::BTreeSet<_> = detail.tags.iter()
        .filter_map(|tag| tag.tag().parse::<u32>().ok().filter(|id| *id != 0)).collect();
    if numbers.len() == 1 && numbers.contains(&app_id) { return true; }
    // Only a genuine app-filtered QueryFiles response has this provenance.
    // A bare GetDetails(id) cannot use the controller bucket as app proof.
    query_scoped_to_app && consumer == CONTROLLER_CONFIGS_APP
}

fn controller_file(detail: &PublishedFileDetails) -> bool {
    let ft = detail.file_type();
    (ft == DETAIL_CONTROLLER_BINDING || ft == 0)
        && (detail.consumer_appid() == CONTROLLER_CONFIGS_APP || detail.creator_appid() == CONTROLLER_CONFIGS_APP)
        && !detail.banned()
        && detail.publishedfileid() != 0
}

fn preview_text(raw: &str, limit: usize, multiline: bool) -> String {
    let mut out = String::new();
    let mut separator = None;
    for c in raw.chars().take(limit) {
        if matches!(c, '\u{feff}' | '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            continue;
        }
        if c.is_whitespace() || c.is_control() {
            if multiline && matches!(c, '\r' | '\n') {
                separator = Some('\n');
            } else if separator.is_none() {
                separator = Some(' ');
            }
        } else {
            if let Some(sep) = separator.take() && !out.is_empty() {
                out.push(sep);
            }
            out.push(c);
        }
    }
    out
}

// Metadata is a display hint only. Conflicting device families are not
// evidence that the layout supports either device.
fn preview_controller(d: &PublishedFileDetails) -> String {
    let tags = d.kvtags.iter().filter(|t| t.key().trim().eq_ignore_ascii_case("controller_type"))
        .map(|t| (t.value(), true)).chain(d.tags.iter().map(|t| (t.tag(), false)));
    let mut family = String::new();
    for (tag, declared) in tags {
        let tag = tag.trim().trim_matches('\u{feff}').trim();
        if tag.len() > 120 || !tag.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            continue;
        }
        let token = tag.to_ascii_lowercase();
        if token.is_empty() || (!declared && !token.starts_with("controller_")) || matches!(token.as_str(),
            "unknown" | "none" | "controller_" | "controller_type" | "controller_support" | "controller_template" | "controller_templates"
            | "controller_binding" | "controller_bindings" | "controller_layout" | "controller_layouts"
            | "controller_config" | "controller_configs" | "controller_configuration" | "controller_configurations")
        {
            continue;
        }
        if !family.is_empty() && family != token {
            return String::new();
        }
        family = token;
    }
    family
}

fn preview_title_description(d: &PublishedFileDetails) -> (String, String) {
    let title = preview_text(d.title(), 256, false);
    let description = [d.file_description(), d.short_description()].into_iter().find_map(|raw| {
        let text = preview_text(raw, 2048, true);
        let body = text.strip_prefix(title.as_str()).and_then(|s| s.strip_prefix('\n')).unwrap_or(&text);
        (!body.is_empty() && body != title.as_str()).then(|| body.to_owned())
    }).unwrap_or_default();
    (title, description)
}

fn layout_from_detail(d: PublishedFileDetails) -> CommunityLayout {
    let controller_type = preview_controller(&d);
    let (title, description) = preview_title_description(&d);
    CommunityLayout {
        id: d.publishedfileid(),
        author: d.creator(),
        title,
        description,
        controller_type,
        votes_up: d.vote_data.as_ref().map_or(0, |v| v.votes_up()),
        votes_down: d.vote_data.as_ref().map_or(0, |v| v.votes_down()),
        content_handle: d.hcontent_file,
        updated_at: d.time_updated,
        sessions: d
            .playtime_stats
            .as_ref()
            .map_or_else(|| d.lifetime_playtime_sessions(), |v| v.num_sessions()),
    }
}

// Duplicate sightings of a row can be collapsed when the version and
// displayed review evidence agree. Vote/session counts are not identity.
// A conflicting visible title or description must not choose a claimant
// by response order, even when both claim the same version fields.
fn same_catalog_version(old: &PublishedFileDetails, new: &PublishedFileDetails) -> bool {
    (old.creator, old.hcontent_file, old.time_updated, old.file_size)
        == (new.creator, new.hcontent_file, new.time_updated, new.file_size)
        && preview_controller(old) == preview_controller(new)
        && preview_title_description(old) == preview_title_description(new)
}

fn page_items(details: Vec<PublishedFileDetails>, app_id: AppId) -> Vec<CommunityLayout> {
    let mut points = BTreeMap::new();
    let mut ordered: Vec<PublishedFileDetails> = Vec::new();
    let mut collisions = std::collections::BTreeSet::new();
    for detail in details.into_iter()
        .filter(|d| controller_file(d) && !d.file_url().is_empty() && belongs_to(d, app_id, true))
    {
        let id = detail.publishedfileid();
        match points.entry(id) {
            std::collections::btree_map::Entry::Vacant(v) => {
                v.insert(ordered.len());
                ordered.push(detail);
            }
            std::collections::btree_map::Entry::Occupied(o) => {
                if !same_catalog_version(&ordered[*o.get()], &detail) {
                    collisions.insert(id);
                }
            }
        }
    }
    ordered.into_iter()
        .filter(|d| !collisions.contains(&d.publishedfileid()))
        .take(PAGE_SIZE as usize)
        .map(layout_from_detail)
        .collect()
}

fn next_cursor(app_id: AppId, page: u32, mode: QueryMode, raw_count: usize, total: u64) -> Option<CommunityCursor> {
    if app_id == 0 || raw_count == 0 || u64::from(page) * u64::from(PAGE_SIZE) >= total {
        return None;
    }
    Some(CommunityCursor { app_id, page: page.checked_add(1)?, mode, query: CommunityQuery::default() })
}

fn response_page(
    app_id: AppId,
    page: u32,
    mode: QueryMode,
    response: CPublishedFileQueryFilesResponse,
) -> CommunityPage {
    let raw_count = response.publishedfiledetails.len();
    let total = response.total();
    let first_sample = response.publishedfiledetails.first().map(|d| {
        (
            d.publishedfileid(),
            d.file_type(),
            d.creator_appid(),
            d.consumer_appid(),
            !d.file_url().is_empty(),
            d.banned(),
        )
    });
    let items = page_items(response.publishedfiledetails, app_id);
    let next = next_cursor(app_id, page, mode, raw_count, u64::from(total));
    tracing::info!(
        app_id,
        ?mode,
        page,
        total,
        raw_count,
        kept = items.len(),
        ?first_sample,
        "Queried Steam community controller layouts"
    );
    CommunityPage { items, next }
}

const EMPTY_PAGE_LOOKAHEAD: usize = 2;

async fn query_pages<F>(
    app_id: AppId,
    cursor: Option<CommunityCursor>,
    fetch: impl FnMut(QueryMode, u32) -> F,
) -> Result<CommunityPage, String>
where
    F: std::future::Future<Output = Result<CPublishedFileQueryFilesResponse, String>>,
{
    query_pages_scoped(app_id, cursor, &CommunityQuery::default(), fetch).await
}

async fn query_pages_scoped<F>(
    app_id: AppId,
    cursor: Option<CommunityCursor>,
    query: &CommunityQuery,
    mut fetch: impl FnMut(QueryMode, u32) -> F,
) -> Result<CommunityPage, String>
where
    F: std::future::Future<Output = Result<CPublishedFileQueryFilesResponse, String>>,
{
    if app_id == 0 || cursor.as_ref().is_some_and(|c| c.app_id != app_id || &c.query != query) {
        return Err("Community layout page belongs to a different game".into());
    }
    let (single_mode, page) = match cursor {
        Some(c) => (Some(c.mode), c.page.max(1)),
        None => (None, 1),
    };
    let modes: &[QueryMode] = match &single_mode {
        Some(mode) => std::slice::from_ref(mode),
        None => &QueryMode::FIRST_PAGE_ORDER,
    };
    let mut next = None;

    for &mode in modes {
        let mut result = response_page(app_id, page, mode, fetch(mode, page).await?);
        if let Some(next) = &mut result.next { next.query = query.clone(); }
        if !result.items.is_empty() {
            return Ok(result);
        }
        // A later empty fallback must not overwrite the first viable cursor.
        if next.is_none() {
            next = result.next;
        }
    }

    // A raw page can contain only rejected rows. Skip a bounded gap within the
    // chosen mode; if the budget runs out, expose the first unqueried page.
    for _ in 0..EMPTY_PAGE_LOOKAHEAD {
        let Some(resume) = next.take() else { break };
        let (mode, page) = (resume.mode, resume.page);
        let mut result = response_page(app_id, page, mode, fetch(mode, page).await?);
        if let Some(next) = &mut result.next { next.query = query.clone(); }
        if !result.items.is_empty() {
            return Ok(result);
        }
        next = result.next;
    }

    Ok(CommunityPage { items: Vec::new(), next })
}

pub(crate) async fn query(conn: &Connection, app_id: AppId, cursor: Option<CommunityCursor>) -> Result<CommunityPage, String> {
    query_pages(app_id, cursor, |mode, page| async move {
        let req = mode.build_request(app_id, page);
        conn.call::<_, CPublishedFileQueryFilesResponse>("PublishedFile.QueryFiles#1", &req)
            .await
            .map_err(|err| err.to_string())
    }).await
}

pub(crate) async fn query_scoped(conn: &Connection, app_id: AppId, cursor: Option<CommunityCursor>,
    query: &CommunityQuery, current: impl Fn() -> bool + Sync) -> Result<CommunityPage, String> {
    let current = &current;
    query_pages_scoped(app_id, cursor, query, |mode, page| async move {
        if !current() { return Err("Community layout query revoked".into()); }
        let req = mode.build_scoped_request(app_id, page, query);
        let result = conn.call::<_, CPublishedFileQueryFilesResponse>("PublishedFile.QueryFiles#1", &req)
            .await.map_err(|err| err.to_string());
        if !current() { return Err("Community layout query revoked".into()); }
        result
    }).await
}

#[cfg(test)]
#[tokio::test]
async fn m29p_community_committed_query_sort_are_scoped() {
    let q = CommunityQuery::new("  query  ", CommunitySort::Recent);
    let req = QueryMode::KvApp.build_scoped_request(42, 3, &q);
    assert_eq!(req.search_text.as_deref(), Some("query"));
    assert_eq!(req.query_type, Some(1));
    let mut cursor = next_cursor(42, 1, QueryMode::KvApp, 1, 999).unwrap();
    cursor.query = q.clone();
    for (app, other) in [(43, q.clone()), (42, CommunityQuery::new("other", CommunitySort::Recent)),
        (42, CommunityQuery::new("query", CommunitySort::Votes))] {
        assert!(query_pages_scoped(app, Some(cursor.clone()), &other, |_, _| async {
            panic!("stale cursor performed RPC");
            #[allow(unreachable_code)] Ok(CPublishedFileQueryFilesResponse::default())
        }).await.is_err());
    }
    assert_eq!(CommunityQuery::new(&"x".repeat(110), CommunitySort::Votes).search.chars().count(), 96);
    let fixture = |page| CPublishedFileQueryFilesResponse {
        total: Some(PAGE_SIZE*2), publishedfiledetails: vec![PublishedFileDetails {
            publishedfileid: Some(100+u64::from(page)), consumer_appid: Some(CONTROLLER_CONFIGS_APP),
            file_type: Some(DETAIL_CONTROLLER_BINDING), file_url: Some("https://steamusercontent.example/synthetic".into()),
            kvtags: vec![published_file_details::KvTag { key: Some("app".into()), value: Some("42".into()) }],
            ..Default::default()
        }], ..Default::default()
    };
    let first = query_pages_scoped(42,None,&q, |mode,page| {
        assert_eq!((mode,page),(QueryMode::KvApp,1));
        std::future::ready(Ok(fixture(page)))
    }).await.unwrap();
    let cursor = first.next.unwrap();
    assert_eq!(cursor.query, q);
    let second = query_pages_scoped(42,Some(cursor),&q, |mode,page| {
        assert_eq!((mode,page),(QueryMode::KvApp,2));
        assert_eq!(mode.build_scoped_request(42,page,&q).query_type,Some(1));
        std::future::ready(Ok(fixture(page)))
    }).await.unwrap();
    assert_eq!(second.items[0].id,102);
    assert!(second.next.is_none());
}

fn trusted(url: &reqwest::Url) -> bool {
    url.scheme() == "https" && url.port_or_known_default() == Some(443) && url.username().is_empty()
        && url.password().is_none() && url.host_str().is_some_and(|host| {
            matches!(host, "steamusercontent-a.akamaihd.net" | "steamuserimages-a.akamaihd.net" | "steamcdn-a.akamaihd.net")
            || host.ends_with(".steamusercontent.com") || host.ends_with(".steamstatic.com")
            || host.ends_with(".steamcontent.com")
        })
}

fn http() -> Result<&'static reqwest::Client, String> {
    static HTTP: OnceLock<Result<reqwest::Client, reqwest::Error>> = OnceLock::new();
    HTTP.get_or_init(|| reqwest::Client::builder().https_only(true)
        .timeout(Duration::from_secs(20)).connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none()).build()).as_ref().map_err(ToString::to_string)
}

pub(super) fn download_detail(details: &[PublishedFileDetails], id: u64, app_id: Option<AppId>) -> Option<&PublishedFileDetails> {
    if id == 0 || app_id == Some(0) { return None; }
    let mut exact = details.iter().filter(|d| d.publishedfileid() == id);
    let detail = exact.next()?;
    if exact.next().is_some() || detail.result() != 1 || detail.banned()
        || !app_id.is_none_or(|app| controller_file(detail) && belongs_to(detail, app, false))
    {
        return None;
    }
    Some(detail)
}

pub(super) fn details_request(id: u64) -> CPublishedFileGetDetailsRequest {
    CPublishedFileGetDetailsRequest {
        publishedfileids: vec![id], includetags: Some(true), includekvtags: Some(true), ..Default::default()
    }
}

async fn fetch_download_detail(conn: &Connection, id: u64, app_id: Option<AppId>,
    check: &impl Fn() -> Result<(), CurrentReadError>) -> Result<PublishedFileDetails, String> {
    if id == 0 || app_id == Some(0) { return Err("invalid controller layout target".into()); }
    let req = details_request(id);
    let details = current::guarded(check, || conn.call::<_, CPublishedFileGetDetailsResponse>(
        "PublishedFile.GetDetails#1", &req)).await
        .map_err(|error| error.reason().to_owned())?.map_err(|err| err.to_string())?;
    let detail = download_detail(&details.publishedfiledetails, id, app_id).ok_or_else(|| {
        let sample = details.publishedfiledetails.first().map(|d| {
            (d.publishedfileid(), d.result(), d.file_type(), d.creator_appid(), d.consumer_appid(), d.banned())
        });
        tracing::warn!(id, ?app_id, ?sample, "Steam GetDetails did not match expected controller layout");
        "Steam did not return a matching controller layout".to_string()
    })?;
    Ok(detail.clone())
}

fn review_version_matches(row: &CommunityLayout, detail: &PublishedFileDetails) -> bool {
    row.id != 0 && row.download_version().is_some_and(|(creator, handle, updated)|
        updated.is_some_and(|v| v != 0) && detail.publishedfileid == Some(row.id)
            && detail.creator == Some(creator) && detail.hcontent_file == Some(handle)
            && detail.time_updated == updated)
}

#[test]
fn m29p_memory_review_refuses_changed_id_creator_handle_or_timestamp() {
    let row = CommunityLayout { id: 42, author: 9, title: "Fixture".into(), description: String::new(),
        controller_type: "controller_xboxone".into(), votes_up: 0, votes_down: 0, sessions: 0,
        content_handle: Some(7), updated_at: Some(11) };
    let detail = PublishedFileDetails { publishedfileid: Some(42), creator: Some(9), hcontent_file: Some(7),
        time_updated: Some(11), ..Default::default() };
    assert!(review_version_matches(&row,&detail));
    for changed in [
        PublishedFileDetails { publishedfileid: Some(43), ..detail.clone() },
        PublishedFileDetails { creator: Some(10), ..detail.clone() },
        PublishedFileDetails { hcontent_file: Some(8), ..detail.clone() },
        PublishedFileDetails { time_updated: Some(12), ..detail.clone() },
    ] { assert!(!review_version_matches(&row,&changed)); }
    assert!(!review_version_matches(&CommunityLayout { updated_at: None, ..row },&detail));
}

// The review has no cache lease, path, selection or writer. The exact
// version must survive both metadata checks and the guarded body read.
pub(crate) async fn review_memory(conn: &Connection, app_id: AppId, row: &CommunityLayout,
    current: impl Fn() -> bool) -> Result<LayoutDocument, String> {
    let check = || if current() { Ok(()) } else { Err(CurrentReadError::Revoked) };
    if row.id == 0 || !row.download_version().is_some_and(|(_, _, time)| time.is_some_and(|v| v != 0)) {
        return Err("Community layout version unavailable".into());
    }
    let detail = fetch_download_detail(conn, row.id, Some(app_id), &check).await?;
    if !review_version_matches(row, &detail) { return Err("Community layout version changed".into()); }
    let (text, doc) = read_layout_body(detail.file_url(), &check).await.map_err(|e| e.reason().to_owned())?;
    if detail.file_size.is_some_and(|size| size != text.len() as u64) {
        return Err("Community layout body size differs from the reviewed version".into());
    }
    // Recheck the same exact version after reading; never substitute a new
    // revision under a stable Workshop ID.
    let after = fetch_download_detail(conn, row.id, Some(app_id), &check).await?;
    if !review_version_matches(row, &after) || after.file_size != detail.file_size
        || after.file_url() != detail.file_url() || !current() {
        return Err("Community layout version changed".into());
    }
    Ok(doc)
}

pub(super) async fn download_text(conn: &Connection, id: u64, app_id: Option<AppId>) -> Result<String, String> {
    let detail = fetch_download_detail(conn, id, app_id, &|| Ok(())).await?;
    read_layout_body(detail.file_url(), &|| Ok(())).await
        .map(|(text, _)| text).map_err(|error| error.reason().to_owned())
}

pub(super) async fn read_layout_body(raw: &str, check: &impl Fn() -> Result<(), CurrentReadError>)
    -> Result<(String, LayoutDocument), CurrentReadError> {
    use CurrentReadError::*;
    fn safe_text(s: &str) -> bool { !s.contains('\\') && !s.chars().any(char::is_control) }
    let mut url = reqwest::Url::parse(raw).map_err(|_| UnsafeUrl)?;
    if !safe_text(raw) || !trusted(&url) { return Err(UnsafeUrl); }
    // One deadline including redirects and all body chunks. Redirects are
    // explicit so a revoked selection does not initiate the *next* request.
    let read = async {
        let client = http().map_err(|_| FetchFailed)?;
        for redirects in 0..=5 {
            let mut response = current::guarded(check, || client.get(url.clone()).send())
                .await?.map_err(|_| FetchFailed)?;
            if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                let location = response.headers().get(reqwest::header::LOCATION)
                    .and_then(|h| h.to_str().ok()).filter(|s| !s.is_empty() && safe_text(s)).ok_or(UnsafeUrl)?;
                url = url.join(location).map_err(|_| UnsafeUrl)?;
                if redirects == 5 || !trusted(&url) { return Err(UnsafeUrl); }
                continue;
            }
            if matches!(response.status().as_u16(), 401 | 403) { return Err(PermissionDenied); }
            if !response.status().is_success() { return Err(FetchFailed); }
            if response.content_length().is_some_and(|n| n > MAX_BYTES as u64) { return Err(TooLarge); }
            let mut bytes = Vec::new();
            loop {
                check()?;
                let part = response.chunk().await;
                check()?;
                let Some(chunk) = part.map_err(|_| FetchFailed)? else { break };
                if chunk.len() > MAX_BYTES - bytes.len() { return Err(TooLarge); }
                bytes.extend_from_slice(&chunk);
            }
            let text = String::from_utf8(bytes).map_err(|_| InvalidDocument)?;
            let document = LayoutDocument::parse(&text).map_err(|_| InvalidDocument)?;
            check()?;
            return Ok((text, document));
        }
        Err(UnsafeUrl)
    };
    let result = tokio::time::timeout(Duration::from_secs(20), read).await;
    check()?;
    result.map_err(|_| FetchFailed)?
}

// Full Steam identity, login epoch and transport generation (zero is a valid first transport).
type DownloadScope = (model::SteamId, u64, u64);

// One admitted in-flight cache write per real account/game. A replacement
// invalidates the older worker even when the on-disk bytes happen to be equal.
#[derive(Default)]
struct DownloadBook {
    latest: BTreeMap<(u32, AppId), (u64, Arc<DownloadScope>)>,
}

impl DownloadBook {
    fn begin(&mut self, key: LayoutRequest, id: u64, scope: DownloadScope) -> Result<Arc<DownloadScope>, String> {
        let target = (key.account, key.app_id);
        if scope.1 == 0 || model::account_id(scope.0) != key.account || key.account == 0 || key.app_id == 0 || key.request_id == 0 || id == 0
            || self.latest.get(&target).is_some_and(|(old, _)| *old >= key.request_id)
            || (!self.latest.contains_key(&target) && self.latest.len() >= 128)
        {
            return Err("community layout request is stale or unavailable".into());
        }
        let lease = Arc::new(scope);
        self.latest.insert(target, (key.request_id, lease.clone()));
        Ok(lease)
    }

    fn current(&self, key: LayoutRequest, lease: &Arc<DownloadScope>) -> bool {
        self.latest.get(&(key.account, key.app_id))
            .is_some_and(|(id, live)| *id == key.request_id && Arc::ptr_eq(live, lease))
    }

    fn end(&mut self, key: LayoutRequest, lease: &Arc<DownloadScope>) {
        if self.current(key, lease) { self.latest.remove(&(key.account, key.app_id)); }
    }

    fn retire(&mut self, scope: DownloadScope) {
        self.latest.retain(|_, (_, stamp)| **stamp != scope);
    }
}

static DOWNLOADS: OnceLock<Mutex<DownloadBook>> = OnceLock::new();

fn downloads() -> &'static Mutex<DownloadBook> {
    DOWNLOADS.get_or_init(|| Mutex::new(DownloadBook::default()))
}

pub(super) fn retire_downloads(scope: DownloadScope) {
    downloads().lock().unwrap_or_else(|e| e.into_inner()).retire(scope);
}

pub(crate) struct DownloadLease {
    key: LayoutRequest,
    id: u64,
    stamp: Arc<DownloadScope>,
}

impl DownloadLease {
    fn begin(key: LayoutRequest, id: u64, scope: DownloadScope) -> Result<Self, String> {
        let stamp = downloads().lock().unwrap_or_else(|e| e.into_inner()).begin(key, id, scope)?;
        Ok(Self { key, id, stamp })
    }

    // No lock across a network await. The final local compare-and-publish is
    // serialized with replacement and retirement of this exact reservation.
    fn publish(&self, version: CommunityCacheVersion, doc: &LayoutDocument, retired: &AtomicBool)
        -> Result<BindingChoice, String> {
        let book = downloads().lock().unwrap_or_else(|e| e.into_inner());
        if retired.load(Ordering::Acquire) || !book.current(self.key, &self.stamp) {
            return Err("community layout request changed; reopen and retry".into());
        }
        version.publish(doc)
    }
}

impl Drop for DownloadLease {
    fn drop(&mut self) {
        downloads().lock().unwrap_or_else(|e| e.into_inner()).end(self.key, &self.stamp);
    }
}

/// Immutable click intent. Only the actor can attach a successful download
/// lease. An event containing merely the same public IDs cannot authorize apply.
#[derive(Clone)]
pub struct CommunityDownload {
    key: LayoutRequest,
    id: u64,
    owner: model::SteamId,
    login: u64,
    revision: u64,
    preferences: u64,
    source_version: (u64, u64, Option<u32>),
    retired: Arc<AtomicBool>,
    receipt: Arc<OnceLock<DownloadLease>>,
}

impl CommunityDownload {
    pub fn capture(key: LayoutRequest, row: &CommunityLayout, owner: model::SteamId, login: u64)
        -> Option<Self> {
        Some(Self { key, id: row.id, owner, login, revision: super::selection(key.app_id).0,
            preferences: crate::preferences_revision(), source_version: row.download_version()?,
            retired: Arc::new(AtomicBool::new(false)), receipt: Arc::new(OnceLock::new()) })
    }

    pub fn retire_preview(&self) {
        // Serialize with the final cache publication and callback. Workers
        // test this bit before starting subsequent reads as well.
        let _book = downloads().lock().unwrap_or_else(|e| e.into_inner());
        self.retired.store(true, Ordering::Release);
    }

    fn matches_detail(&self, detail: &PublishedFileDetails) -> bool {
        let (creator, handle, updated) = self.source_version;
        detail.publishedfileid == Some(self.id) && detail.creator == Some(creator)
            && detail.hcontent_file == Some(handle) && detail.time_updated == updated
    }

    pub(crate) fn key(&self) -> LayoutRequest { self.key }

    fn valid_for(&self, owner: model::SteamId, login: u64, revision: u64, preferences: u64) -> bool {
        owner != 0 && login != 0 && self.key.account == model::account_id(owner)
            && self.owner == owner && self.login == login && self.revision == revision
            && self.preferences == preferences && self.receipt.get().is_none()
            && !self.retired.load(Ordering::Acquire)
    }

    // Reserve before spawn. A delayed first poll can only inspect this lease,
    // never re-register an old task in a new connection's download book.
    pub(crate) fn reserve(&self, scope: DownloadScope) -> Result<DownloadLease, String> {
        if !self.valid_for(scope.0, scope.1, super::selection(self.key.app_id).0, crate::preferences_revision()) {
            return Err("community layout session or selection changed; reopen and retry".into());
        }
        DownloadLease::begin(self.key, self.id, scope)
    }

    fn may_start(&self, book: &DownloadBook, lease: &DownloadLease) -> bool {
        !self.retired.load(Ordering::Acquire) && self.key == lease.key && self.id == lease.id
            && (self.owner, self.login) == (lease.stamp.0, lease.stamp.1)
            && book.current(self.key, &lease.stamp)
    }

    pub fn apply(&self, owner: model::SteamId, key: LayoutRequest, choice: &BindingChoice) -> bool {
        let book = downloads().lock().unwrap_or_else(|e| e.into_inner());
        let mut selections = super::bindings_lock().lock().unwrap_or_else(|e| e.into_inner());
        let applied = self.apply_in(owner, key, choice, &book, &mut selections, crate::preferences_revision());
        drop(selections);
        drop(book);
        if applied { crate::preferences_changed(); }
        applied
    }

    fn apply_in(&self, owner: model::SteamId, key: LayoutRequest, choice: &BindingChoice,
        book: &DownloadBook, selections: &mut super::Selections, preferences: u64) -> bool {
        let Some(lease) = self.receipt.get() else { return false };
        if self.retired.load(Ordering::Acquire) || self.owner != owner || self.key != key
            || choice != &BindingChoice::Community(self.id)
            || !book.current(key, &lease.stamp) || self.preferences != preferences
            || selections.revisions.get(&key.app_id).copied().unwrap_or(0) != self.revision {
            return false;
        }
        super::update_selection(selections, key.app_id, choice.clone());
        true
    }
}

pub(crate) async fn download(conn: &Connection, ticket: CommunityDownload, lease: DownloadLease)
    -> Result<BindingChoice, String> {
    let CommunityDownload { key, id, .. } = ticket;
    if !ticket.may_start(&downloads().lock().unwrap_or_else(|e| e.into_inner()), &lease) {
        return Err("community layout request changed; reopen and retry".into());
    }
    let version = CommunityCacheVersion::capture(key, id)?;
    if version.selected.0 != ticket.revision || version.preferences != ticket.preferences {
        return Err("community layout selection changed; reopen and retry".into());
    }
    let check = || {
        let book = downloads().lock().unwrap_or_else(|e| e.into_inner());
        if ticket.may_start(&book, &lease) { Ok(()) } else { Err(CurrentReadError::Revoked) }
    };
    let detail = fetch_download_detail(conn, id, Some(key.app_id), &check).await?;
    if !ticket.matches_detail(&detail) {
        return Err("community layout version changed; refresh and review it again".into());
    }
    let (text, doc) = read_layout_body(detail.file_url(), &check).await
        .map_err(|error| error.reason().to_owned())?;
    if detail.file_size.is_some_and(|size| size != text.len() as u64) {
        return Err("community layout body size differs from the reviewed version".into());
    }
    let choice = lease.publish(version, &doc, &ticket.retired)?;
    // Keep the exact reservation live through the UI callback. Retirement or
    // replacement after the cache write still invalidates the pending apply.
    ticket.receipt.set(lease).map_err(|_| "duplicate community layout receipt".to_string())?;
    Ok(choice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;

    #[test]
    fn w52_current_lookup_uses_verified_wire_and_exact_descriptor() {
        let owner = model::account_to_steam_id(7);
        let key = LayoutRequest { account: 7, app_id: 41, request_id: 9 };
        let (lookup, _) = CurrentControllerLookup::begin(owner, 13, key, "fixture-pad".into(), 2).unwrap();
        assert_eq!(lookup.wire().encode_to_vec(), [
            10, 11, b'f', b'i', b'x', b't', b'u', b'r', b'e', b'-', b'p', b'a', b'd',
            24, 7, 34, 2, b'4', b'1', 40, 2, 48, 1,
        ]);
        let fixture = |app: &str, serial: &str, id| DesiredControllerRow {
            appidorname: Some(app.into()), serial_number: Some(serial.into()),
            publishedfileid: Some(id), ..Default::default()
        };
        let correct = fixture("41", "fixture-pad", 12);
        let other_app = fixture("42", "fixture-pad", 21);
        let other_controller = fixture("41", "other", 21);
        let wildcard = fixture("41", "", 21);
        assert!(exact_current_source(&[wildcard.clone(), other_app.clone(), other_controller.clone()], &lookup.target).is_err());
        assert_eq!(exact_current_source(&[other_app, other_controller, wildcard, correct.clone()], &lookup.target),
            Ok(CurrentControllerSource::PublishedFile(12)));
        assert!(exact_current_source(&[correct.clone(), fixture("41", "fixture-pad", 15)], &lookup.target).is_err());
        let unverified = DesiredControllerRow { templatename: Some("looks_like_a_template".into()), ..correct };
        assert!(exact_current_source(&[unverified], &lookup.target).is_err());
    }

    #[test]
    fn w52_descriptor_distinguishes_empty_wrong_duplicate_competing_and_template_only() {
        use CurrentReadError::*;
        let key = LayoutRequest { account: 7, app_id: 41, request_id: 9 };
        let (lookup, _) = CurrentControllerLookup::begin(model::account_to_steam_id(7), 13, key, "pad".into(), 2).unwrap();
        let row = |id: Option<u64>, name: Option<&str>| DesiredControllerRow {
            appidorname: Some("41".into()), serial_number: Some("pad".into()),
            publishedfileid: id, templatename: name.map(str::to_owned), ..Default::default()
        };
        let pick = |rows: &[DesiredControllerRow]| exact_current_source(rows, &lookup.target);
        let a = row(Some(9), None);
        let b = row(Some(10), None);
        assert_eq!(pick(&[]), Err(NoSelection));
        assert_eq!(pick(&[DesiredControllerRow { serial_number: None, ..a.clone() }]), Err(WrongTarget));
        assert_eq!(pick(&[row(None, None)]), Err(MissingDescriptor));
        assert_eq!(pick(&[row(Some(9), Some("same"))]), Err(MissingDescriptor));
        assert_eq!(pick(&[row(None, Some("../same"))]), Err(MissingDescriptor));
        assert_eq!(pick(&[a.clone(), a.clone()]), Err(Duplicate));
        assert_eq!(pick(&[a, b]), Err(Ambiguous));
        assert_eq!(pick(&[row(None, Some("same.vdf"))]), Ok(CurrentControllerSource::TemplateName("same.vdf".into())));
        assert_eq!(pick(&vec![row(None, Some("same")); 65]), Err(TooLarge));
    }

    // In-memory one-shots only: no CM job, HTTP client, cache path or device.
    fn current_session_fixture() -> (model::SteamId, LayoutRequest, CurrentControllerLookup, CurrentControllerVisit) {
        let owner = model::account_to_steam_id(7);
        let key = LayoutRequest { account: 7, app_id: 41, request_id: 9 };
        let (lookup, view) = CurrentControllerLookup::begin_visit(owner, 13, key, "fixture".into(), 2).unwrap();
        (owner, key, lookup, view)
    }

    #[test]
    fn w52_current_session_visit_preserves_typed_terminals_and_verified_layout_only() {
        use CurrentControllerStatus::*;
        for reason in [CurrentReadError::PermissionDenied, CurrentReadError::Rejected, CurrentReadError::ForeignPrivate, CurrentReadError::Duplicate,
            CurrentReadError::Ambiguous, CurrentReadError::NoSelection, CurrentReadError::WrongTarget] {
            let (owner, key, lookup, mut view) = current_session_fixture();
            assert!(matches!(view.read(Some((owner, 13)), key, "fixture", 2), Pending));
            lookup.take_reply().unwrap().finish(Err(reason));
            assert!(matches!(view.read(Some((owner, 13)), key, "fixture", 2), Failed(e) if e == reason));
        }
        let (owner, key, lookup, mut view) = current_session_fixture();
        let body = LayoutDocument::parse(r#""controller_mappings" { "appid" "41" "title" "Synthetic" }"#).unwrap();
        let row = CurrentControllerPreview { target: lookup.target.clone(),
            source: CurrentControllerSource::PublishedFile(19), document: Ok(body) };
        lookup.take_reply().unwrap().finish(Ok(row));
        assert!(matches!(view.read(Some((owner, 13)), key, "fixture", 2),
            Layout { published_file_id: 19, document } if document.title() == Some("Synthetic")));
        let (_, _, lookup, mut other) = current_session_fixture();
        lookup.take_reply().unwrap().finish(Ok(CurrentControllerPreview { target: lookup.target.clone(),
            source: CurrentControllerSource::TemplateName("simple.vdf".into()), document: Err(CurrentReadError::TemplateOnly) }));
        assert!(matches!(other.read(Some((owner, 13)), key, "fixture", 2), Template { name: "simple.vdf" }));
        let (_, _, lookup, mut other) = current_session_fixture();
        lookup.take_reply().unwrap().finish(Ok(CurrentControllerPreview { target: lookup.target.clone(),
            source: CurrentControllerSource::PublishedFile(19), document: Err(CurrentReadError::ConflictingBody) }));
        assert!(matches!(other.read(Some((owner, 13)), key, "fixture", 2), Failed(CurrentReadError::ConflictingBody)));
    }

    #[test]
    fn w52_current_session_visit_retires_even_buffered_results_on_any_target_change() {
        let owner = model::account_to_steam_id(7);
        let key = LayoutRequest { account: 7, app_id: 41, request_id: 9 };
        for (scope, seen, serial, ty) in [
            (None, key, "fixture", 2),
            (Some((model::account_to_steam_id(9), 13)), key, "fixture", 2),
            (Some((owner, 14)), key, "fixture", 2),
            (Some((owner, 13)), LayoutRequest { app_id: 42, ..key }, "fixture", 2),
            (Some((owner, 13)), LayoutRequest { request_id: 10, ..key }, "fixture", 2),
            (Some((owner, 13)), key, "other", 2),
            (Some((owner, 13)), key, "fixture", 4),
        ] {
            let (_, _, lookup, mut view) = current_session_fixture();
            lookup.take_reply().unwrap().finish(Err(CurrentReadError::Duplicate));
            assert!(matches!(view.read(scope, seen, serial, ty), CurrentControllerStatus::Failed(CurrentReadError::Revoked)));
            assert!(!lookup.live());
            assert!(matches!(view.read(Some((owner,13)), key, "fixture", 2), CurrentControllerStatus::Failed(CurrentReadError::Revoked)));
        }
    }

    #[test]
    fn w52_current_session_visit_fences_dispatch_replacement_back_and_transport_after_publication() {
        let slot = CurrentControllerSlot::default();
        let (owner, key, old, mut previous) = current_session_fixture();
        assert!(slot.install(&old));
        let old_reply = old.take_reply().unwrap();
        let (_, _, new, mut current) = current_session_fixture(); // identical public fields, different ticket lifetime
        assert!(slot.install(&new));
        assert!(!old.live());
        old_reply.finish(Err(CurrentReadError::Rejected));
        assert!(matches!(previous.read(Some((owner,13)), key, "fixture", 2),
            CurrentControllerStatus::Failed(CurrentReadError::Revoked)));
        drop(previous);
        assert!(new.live());
        let live = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let witness = live.clone();
        assert!(new.bind_transport(move || witness.load(std::sync::atomic::Ordering::Acquire)));
        assert!(!new.bind_transport(|| true));
        new.take_reply().unwrap().finish(Err(CurrentReadError::NoSelection));
        assert!(matches!(current.read(Some((owner,13)), key, "fixture", 2),
            CurrentControllerStatus::Failed(CurrentReadError::NoSelection)));
        live.store(false, std::sync::atomic::Ordering::Release);
        assert!(matches!(current.read(Some((owner,13)), key, "fixture", 2),
            CurrentControllerStatus::Failed(CurrentReadError::Revoked)));
        live.store(true, std::sync::atomic::Ordering::Release);
        assert!(!new.live()); // once the visit observed retirement it cannot be revived
        let (_, _, another, menu) = current_session_fixture();
        let pending = another.take_reply().unwrap();
        drop(menu);
        assert!(pending.is_closed());
        assert!(!another.live());
    }

    #[test]
    fn w52_current_lookup_is_one_shot_and_cannot_relabel_the_target() {
        let owner = model::account_to_steam_id(7);
        let key = LayoutRequest { account: 7, app_id: 41, request_id: 9 };
        let (lookup, _) = CurrentControllerLookup::begin(owner, 13, key, "fixture".into(), 2).unwrap();
        assert!(lookup.admits(owner, 13));
        assert!(!lookup.admits(owner, 14));
        assert!(!lookup.admits(model::account_to_steam_id(8), 13));
        assert!(lookup.clone().take_reply().is_some());
        assert!(lookup.take_reply().is_none());
        assert!(CurrentControllerLookup::begin(owner, 13, key, "".into(), 2).is_none());
        assert!(CurrentControllerLookup::begin(owner, 13, key, "fixture".into(), 0).is_none());
        let preview = CurrentControllerPreview { target: lookup.target,
            source: CurrentControllerSource::TemplateName("fixture".into()), document: Err(CurrentReadError::TemplateOnly) };
        assert!(preview.matches(owner, 13, key, "fixture", 2));
        assert!(!preview.matches(owner, 14, key, "fixture", 2));
        assert!(!preview.matches(owner, 13, key, "other", 2));
        assert!(!preview.matches(owner, 13, LayoutRequest { app_id: 42, ..key }, "fixture", 2));
        assert!(!preview.matches(owner, 13, LayoutRequest { request_id: 10, ..key }, "fixture", 2));
        assert!(preview.document().is_err());
    }

    #[test]
    fn w40_community_page_identity_keeps_same_named_distinct_workshop_items() {
        let detail = |id| PublishedFileDetails {
            publishedfileid: Some(id), creator: Some(7), title: Some("Same".into()),
            consumer_appid: Some(CONTROLLER_CONFIGS_APP), file_type: Some(DETAIL_CONTROLLER_BINDING),
            file_url: Some("https://images.steamusercontent.com/ugc/1/file".into()),
            ..Default::default()
        };
        let rows = page_items(vec![detail(8), detail(8), detail(9), detail(0)], 42);
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), vec![8, 9]);
        assert!(rows.iter().all(|r| r.author == 7 && r.title == "Same"));
        let next = next_cursor(42, 1, QueryMode::KvApp, 30, 80).unwrap();
        assert_eq!((next.app_id, next.page, next.mode), (42, 2, QueryMode::KvApp));
        assert!(next_cursor(42, u32::MAX, QueryMode::KvApp, 1, u64::MAX).is_none());
        assert!(next_cursor(42, 2, QueryMode::KvApp, 0, 80).is_none());
    }

    #[test]
    fn m26w_catalog_never_chooses_the_first_conflicting_version() {
        let mut reviewed = synthetic_layout_detail(8, 42);
        reviewed.hcontent_file = Some(700);
        reviewed.time_updated = Some(4);
        reviewed.file_size = Some(50);
        let mut changed = reviewed.clone();
        changed.hcontent_file = Some(701);
        let mut other = reviewed.clone();
        other.publishedfileid = Some(9); // identical title, different item
        let ids = |rows| page_items(rows, 42).into_iter().map(|r| r.id).collect::<Vec<_>>();
        assert_eq!(ids(vec![reviewed.clone(), reviewed.clone(), other.clone()]), [8, 9]);
        for rows in [vec![reviewed.clone(), other.clone(), changed.clone()],
            vec![changed, other.clone(), reviewed.clone()]] {
            assert_eq!(ids(rows), [9]);
        }
        let mut wrong_device = reviewed.clone();
        wrong_device.kvtags.push(published_file_details::KvTag {
            key: Some("controller_type".into()), value: Some("controller_ps5".into()),
        });
        assert_eq!(ids(vec![reviewed, wrong_device, other]), [9]);
    }

    #[test]
    fn m46c_catalog_conflicting_visible_metadata_does_not_select_a_stale_duplicate() {
        let mut row = synthetic_layout_detail(8, 42);
        row.title = Some("Same".into());
        row.file_description = Some("Same\nOriginal bindings".into());
        row.creator = Some(7);
        row.hcontent_file = Some(700);
        row.time_updated = Some(4);
        row.file_size = Some(50);
        let mut twin = row.clone();
        twin.publishedfileid = Some(9);
        twin.creator = Some(17);
        let ids = |rows| page_items(rows, 42).into_iter().map(|r| (r.id, r.author)).collect::<Vec<_>>();
        let mut rephrased = row.clone();
        rephrased.file_description = Some("Original \t bindings".into());
        rephrased.vote_data = Some(Default::default());
        assert_eq!(ids(vec![row.clone(), rephrased, twin.clone()]), [(8, 7), (9, 17)]);
        let mut changed_body = row.clone();
        changed_body.file_description = Some("Changed bindings".into());
        let mut changed_title = row.clone();
        changed_title.title = Some("Replacement".into());
        for conflicting in [changed_body, changed_title] {
            for entries in [vec![row.clone(), twin.clone(), conflicting.clone()],
                            vec![conflicting, twin.clone(), row.clone()]] {
                assert_eq!(ids(entries), [(9, 17)]);
            }
        }
    }

    fn synthetic_layout_detail(id: u64, app_id: AppId) -> PublishedFileDetails {
        PublishedFileDetails {
            publishedfileid: Some(id),
            consumer_appid: Some(CONTROLLER_CONFIGS_APP),
            file_type: Some(DETAIL_CONTROLLER_BINDING),
            file_url: Some("https://steamusercontent.example/synthetic".into()),
            kvtags: vec![published_file_details::KvTag {
                key: Some("app".into()),
                value: Some(app_id.to_string()),
            }],
            ..Default::default()
        }
    }

    fn synthetic_query_response(
        total: u32,
        publishedfiledetails: Vec<PublishedFileDetails>,
    ) -> Result<CPublishedFileQueryFilesResponse, String> {
        Ok(CPublishedFileQueryFilesResponse {
            total: Some(total),
            publishedfiledetails,
            ..Default::default()
        })
    }

    fn check_query_trace(
        app_id: AppId,
        cursor: Option<CommunityCursor>,
        steps: Vec<(QueryMode, u32, Result<CPublishedFileQueryFilesResponse, String>)>,
    ) -> Result<CommunityPage, String> {
        use std::future::{Future, ready};
        use std::task::{Context, Poll, Waker};

        let mut steps = steps.into_iter();
        let result = {
            let mut query = std::pin::pin!(query_pages(app_id, cursor, |mode, page| {
                let (expected_mode, expected_page, response) =
                    steps.next().expect("unexpected extra request");
                assert_eq!((mode, page), (expected_mode, expected_page));
                ready(response)
            }));
            match query.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
                Poll::Ready(result) => result,
                Poll::Pending => panic!("synthetic responses must resolve in one poll"),
            }
        };
        assert!(steps.next().is_none(), "expected requests were not reached");
        result
    }

    #[test]
    fn community_empty_fallback_keeps_primary_mode_until_valid_items() {
        use QueryMode::*;
        let result = check_query_trace(41, None, vec![
            (KvApp, 1, synthetic_query_response(95, vec![synthetic_layout_detail(1, 42)])),
            (KvAppId, 1, synthetic_query_response(0, vec![])),
            (KvApp, 2, synthetic_query_response(95, vec![
                synthetic_layout_detail(2, 42),
                synthetic_layout_detail(3, 41),
                synthetic_layout_detail(3, 41),
            ])),
        ]).unwrap();
        assert_eq!(result.items.iter().map(|item| item.id).collect::<Vec<_>>(), vec![3]);
        let next = result.next.unwrap();
        assert_eq!((next.app_id, next.page, next.mode), (41, 3, KvApp));
    }

    #[test]
    fn community_visible_fallback_wins_and_owns_later_pages() {
        use QueryMode::*;
        let visible = check_query_trace(41, None, vec![
            (KvApp, 1, synthetic_query_response(70, vec![synthetic_layout_detail(1, 42)])),
            (KvAppId, 1, synthetic_query_response(70, vec![synthetic_layout_detail(2, 41)])),
        ]).unwrap();
        assert_eq!(visible.items[0].id, 2);
        let next = visible.next.unwrap();
        assert_eq!((next.app_id, next.page, next.mode), (41, 2, KvAppId));

        let last = check_query_trace(41, Some(next), vec![
            (KvAppId, 2, synthetic_query_response(70, vec![synthetic_layout_detail(3, 42)])),
            (KvAppId, 3, synthetic_query_response(70, vec![synthetic_layout_detail(4, 41)])),
        ]).unwrap();
        assert_eq!(last.items[0].id, 4);
        assert!(last.next.is_none());
    }

    #[test]
    fn community_filtered_streak_has_fixed_budget_and_keeps_unread_cursor() {
        use QueryMode::*;
        let dropped = || synthetic_query_response(200, vec![synthetic_layout_detail(1, 42)]);
        let result = check_query_trace(41, None, vec![
            (KvApp, 1, dropped()),
            (KvAppId, 1, dropped()),
            (KvApp, 2, dropped()),
            (KvApp, 3, dropped()),
        ]).unwrap();
        assert!(result.items.is_empty());
        let next = result.next.unwrap();
        assert_eq!((next.app_id, next.page, next.mode), (41, 4, KvApp));
        assert!(check_query_trace(42, Some(next.clone()), vec![]).is_err());

        let last = check_query_trace(41, Some(next), vec![
            (KvApp, 4, synthetic_query_response(120, vec![synthetic_layout_detail(2, 42)])),
        ]).unwrap();
        assert!(last.items.is_empty() && last.next.is_none(), "do not resurrect an exhausted cursor");
    }

    #[test]
    fn community_no_credible_next_or_transport_failure_does_not_forge_pages() {
        use QueryMode::*;
        let done = check_query_trace(41, None, vec![
            (KvApp, 1, synthetic_query_response(20, vec![synthetic_layout_detail(1, 42)])),
            (KvAppId, 1, synthetic_query_response(80, vec![])),
        ]).unwrap();
        assert!(done.items.is_empty() && done.next.is_none());

        let primary = check_query_trace(41, None, vec![
            (KvApp, 1, synthetic_query_response(80, vec![synthetic_layout_detail(2, 41)])),
        ]).unwrap();
        assert_eq!((primary.items[0].id, primary.next.unwrap().mode), (2, KvApp));

        let failed = check_query_trace(41, None, vec![
            (KvApp, 1, synthetic_query_response(70, vec![synthetic_layout_detail(1, 42)])),
            (KvAppId, 1, synthetic_query_response(0, vec![])),
            (KvApp, 2, Err("synthetic transport error".into())),
        ]).unwrap_err();
        assert_eq!(failed, "synthetic transport error");
    }

    #[test]
    fn workshop_urls_are_https_on_steam_content_hosts() {
        for (url, expected) in [
            ("https://images.steamusercontent.com/ugc/1/file", true),
            ("https://steamusercontent-a.akamaihd.net/ugc/1/file", true),
            ("http://images.steamusercontent.com/ugc/1/file", false),
            ("https://images.steamusercontent.com.evil.example/", false),
            ("https://user@images.steamusercontent.com/", false),
            ("https://images.steamusercontent.com:444/", false),
        ] {
            assert_eq!(trusted(&reqwest::Url::parse(url).unwrap()), expected, "{url}");
        }
    }

    #[test]
    fn query_request_uses_241100_bucket_filetype_15_and_app_kv_tag() {
        let req = QueryMode::KvApp.build_request(553850, 1);
        assert_eq!(req.appid, Some(CONTROLLER_CONFIGS_APP));
        assert_eq!(req.creator_appid, None);
        assert_eq!(req.filetype, Some(QUERY_CONTROLLER_BINDINGS));
        assert_eq!(req.page, Some(1));
        assert_eq!(req.required_kv_tags.len(), 1);
        assert_eq!(req.required_kv_tags[0].key.as_deref(), Some("app"));
        assert_eq!(req.required_kv_tags[0].value.as_deref(), Some("553850"));
    }

    #[test]
    fn accepts_workshop_controller_binding_file_type_12_not_query_enum_15() {
        let mut detail = PublishedFileDetails {
            publishedfileid: Some(123456),
            creator_appid: Some(CONTROLLER_CONFIGS_APP),
            consumer_appid: Some(CONTROLLER_CONFIGS_APP),
            file_type: Some(DETAIL_CONTROLLER_BINDING),
            banned: Some(false),
            ..Default::default()
        };
        detail.kvtags.push(published_file_details::KvTag {
            key: Some("app".into()),
            value: Some("553850".into()),
        });
        assert!(controller_file(&detail));
        assert!(belongs_to(&detail, 553850, true));
        assert!(!belongs_to(&detail, 440, true));

        // Request enum 15 is not a valid EWorkshopFileType response value.
        detail.file_type = Some(QUERY_CONTROLLER_BINDINGS);
        assert!(!controller_file(&detail));

        // Omitted file_type (0) still passes if consumer_appid == 241100.
        detail.file_type = None;
        assert!(controller_file(&detail));

        // Banned or non-241100 files are rejected.
        detail.file_type = Some(DETAIL_CONTROLLER_BINDING);
        detail.banned = Some(true);
        assert!(!controller_file(&detail));
        detail.banned = Some(false);
        detail.creator_appid = Some(553850);
        detail.consumer_appid = Some(553850);
        assert!(!controller_file(&detail));
    }

    #[test]
    fn belongs_to_checks_kvtags_tags_and_scoped_creator_app() {
        let mut detail = PublishedFileDetails {
            publishedfileid: Some(1744110334),
            creator_appid: Some(CONTROLLER_CONFIGS_APP),
            consumer_appid: Some(CONTROLLER_CONFIGS_APP),
            file_type: Some(DETAIL_CONTROLLER_BINDING),
            ..Default::default()
        };
        // No appid tag: accepted only when Steam already scoped the query to the app.
        assert!(belongs_to(&detail, 553850, true));
        assert!(!belongs_to(&detail, 553850, false));

        // Explicit kvtag ("app" or "appid") for a different app must be rejected even when scoped.
        detail.kvtags.push(published_file_details::KvTag {
            key: Some("app".into()),
            value: Some("440".into()),
        });
        assert!(!belongs_to(&detail, 553850, true));
        assert!(belongs_to(&detail, 440, false));

        // Matching tag works when kvtag is absent.
        detail.kvtags.clear();
        detail.tags.push(published_file_details::Tag {
            tag: Some("553850".into()),
            ..Default::default()
        });
        assert!(belongs_to(&detail, 553850, false));
    }

    #[test]
    fn w52_unscoped_getdetails_requires_unambiguous_game_evidence_and_unique_id() {
        let mut detail = PublishedFileDetails {
            publishedfileid: Some(9), result: Some(1),
            creator_appid: Some(CONTROLLER_CONFIGS_APP),
            consumer_appid: Some(CONTROLLER_CONFIGS_APP),
            file_type: Some(DETAIL_CONTROLLER_BINDING),
            ..Default::default()
        };
        let tag = |key: &str, value: &str| published_file_details::KvTag {
            key: Some(key.into()), value: Some(value.into()),
        };
        assert!(belongs_to(&detail, 41, true), "scoped catalogue may show an untagged row");
        assert!(download_detail(std::slice::from_ref(&detail), 9, Some(41)).is_none(),
            "bare ID details are not an app-scoped query");
        detail.kvtags.push(tag("app", "41"));
        assert!(download_detail(std::slice::from_ref(&detail), 9, Some(41)).is_some());
        assert!(download_detail(std::slice::from_ref(&detail), 9, Some(73)).is_none());
        assert!(download_detail(&[detail.clone(), detail.clone()], 9, Some(41)).is_none());
        detail.kvtags.push(tag("appid", "73"));
        assert!(!belongs_to(&detail, 41, true));
        assert!(download_detail(std::slice::from_ref(&detail), 9, Some(41)).is_none());
        detail.kvtags.pop();
        detail.kvtags.push(tag("APP_ID", "invalid"));
        assert!(download_detail(std::slice::from_ref(&detail), 9, Some(41)).is_none());
        detail.kvtags = vec![tag("app", "41")];
        detail.consumer_appid = Some(73);
        assert!(!belongs_to(&detail, 41, true), "contradictory consumer target is not proof");
    }

    #[test]
    fn m26w_reviewed_version_rejects_replacement_and_cancelled_receipt() {
        let key = LayoutRequest { account: 7, app_id: 41, request_id: 10 };
        let ticket = CommunityDownload {
            key, id: 9, owner: 7, login: 14, revision: 0, preferences: 17,
            source_version: (7, 700, Some(4)), retired: Arc::new(AtomicBool::new(false)),
            receipt: Arc::new(OnceLock::new()),
        };
        let row = PublishedFileDetails {
            publishedfileid: Some(9), creator: Some(7), hcontent_file: Some(700), time_updated: Some(4),
            title: Some("same name".into()), ..Default::default()
        };
        assert!(ticket.matches_detail(&row));
        for changed in [
            PublishedFileDetails { publishedfileid: Some(10), ..row.clone() },
            PublishedFileDetails { creator: Some(8), ..row.clone() },
            PublishedFileDetails { hcontent_file: Some(701), ..row.clone() },
            PublishedFileDetails { time_updated: Some(5), ..row.clone() },
            PublishedFileDetails { hcontent_file: None, ..row.clone() },
        ] {
            assert!(!ticket.matches_detail(&changed), "title cannot reauthorize a replacement");
        }
        assert_eq!(layout_from_detail(row.clone()).download_version(), Some((7, 700, Some(4))));
        assert!(layout_from_detail(PublishedFileDetails { hcontent_file: None, ..row }).download_version().is_none());
        let mut book = DownloadBook::default();
        let lease = DownloadLease { key, id: 9, stamp: book.begin(key, 9, (7, 14, 0)).unwrap() };
        assert!(ticket.may_start(&book, &lease));
        let callback = ticket.clone();
        // Check the shared invalidation on both the worker and the callback.
        callback.retire_preview();
        assert!(!ticket.may_start(&book, &lease));
        assert!(ticket.receipt.set(lease).is_ok());
        let mut selections = super::super::Selections::default();
        assert!(!callback.apply_in(7, key, &BindingChoice::Community(9), &book, &mut selections, 17));
        assert!(selections.choices.is_empty());
    }

    #[test]
    fn m49r_cross_game_and_adjacent_review_keep_existing_choice_until_fresh_receipt() {
        let owner = (1_u64 << 32) | 7;
        let scope = (owner, 14, 0);
        let preferences = 17;
        let key_a = LayoutRequest { account: 7, app_id: 41, request_id: 10 };
        let key_b = LayoutRequest { app_id: 73, request_id: 11, ..key_a };
        let key_next = LayoutRequest { request_id: 12, ..key_b };
        let key_retry = LayoutRequest { request_id: 13, ..key_b };
        let mut selections = super::super::Selections::default();
        let prior_a = BindingChoice::Community(100);
        let prior_b = BindingChoice::Community(200);
        super::super::update_selection(&mut selections, key_a.app_id, prior_a.clone());
        super::super::update_selection(&mut selections, key_b.app_id, prior_b.clone());

        let make_ticket = |key: LayoutRequest, id, handle| CommunityDownload {
            key, id, owner, login: scope.1, revision: 1, preferences,
            source_version: (7, handle, Some(4)),
            retired: Arc::new(AtomicBool::new(false)), receipt: Arc::new(OnceLock::new()),
        };
        let detail = |id, handle| PublishedFileDetails {
            publishedfileid: Some(id), creator: Some(7), hcontent_file: Some(handle),
            time_updated: Some(4), title: Some("Same title".into()), ..Default::default()
        };
        let mut book = DownloadBook::default();
        let a = make_ticket(key_a, 9, 700);
        let b = make_ticket(key_b, 9, 701);
        let neighbor = make_ticket(key_next, 10, 702);
        let old = detail(9, 700);
        let first = detail(9, 701);
        let next = detail(10, 702);
        assert!(a.matches_detail(&old) && b.matches_detail(&first) && neighbor.matches_detail(&next));
        assert!(!b.matches_detail(&old), "same public id and title do not make the old details current");
        assert!(!neighbor.matches_detail(&first), "adjacent card with the same title is not the reviewed card");

        // Only this test's synchronous actor fixture attaches successful receipts.
        // Use the actual reservations and keep the old game live in the book:
        // opening another game is not by itself a transport retirement.
        let stamp_a = book.begin(key_a, 9, scope).unwrap();
        let callback_a = a.clone();
        assert!(a.receipt.set(DownloadLease { key: key_a, id: 9, stamp: stamp_a.clone() }).is_ok());
        a.retire_preview();
        let stamp_b = book.begin(key_b, 9, scope).unwrap();
        assert!(book.current(key_a, &stamp_a));
        assert!(!callback_a.apply_in(owner, key_a, &BindingChoice::Community(9), &book, &mut selections, preferences),
            "explicitly cancelled first-game preview cannot apply even before its lease drops");
        assert!(!callback_a.apply_in(owner, key_b, &BindingChoice::Community(9), &book, &mut selections, preferences));
        assert!(b.receipt.set(DownloadLease { key: key_b, id: 9, stamp: stamp_b.clone() }).is_ok());

        let stamp_next = book.begin(key_next, 10, scope).unwrap();
        assert!(!b.apply_in(owner, key_b, &BindingChoice::Community(9), &book, &mut selections, preferences),
            "older success cannot replace the active game's previous choice after adjacent review");
        book.end(key_b, &stamp_b);
        assert!(book.current(key_next, &stamp_next), "old cleanup leaves the current review reserved");
        // A failed fetch/version review does not attach a success receipt. A
        // matching-looking confirmation must not update either choice/revision.
        assert!(!neighbor.apply_in(owner, key_next, &BindingChoice::Community(10), &book, &mut selections, preferences));
        assert_eq!(selections.choices[&key_a.app_id], prior_a);
        assert_eq!(selections.choices[&key_b.app_id], prior_b);
        assert_eq!(selections.revisions[&key_a.app_id], 1);
        assert_eq!(selections.revisions[&key_b.app_id], 1);

        let retry = make_ticket(key_retry, 10, 702);
        let stamp_retry = book.begin(key_retry, 10, scope).unwrap();
        assert!(retry.matches_detail(&next));
        assert!(retry.receipt.set(DownloadLease { key: key_retry, id: 10, stamp: stamp_retry }).is_ok());
        let choice = BindingChoice::Community(10);
        assert!(retry.apply_in(owner, key_retry, &choice, &book, &mut selections, preferences));
        assert!(!retry.apply_in(owner, key_retry, &choice, &book, &mut selections, preferences));
        assert_eq!(selections.choices[&key_a.app_id], prior_a);
        assert_eq!(selections.choices[&key_b.app_id], choice);
        assert_eq!(selections.revisions[&key_a.app_id], 1);
        assert_eq!(selections.revisions[&key_b.app_id], 2);
    }

    #[test]
    fn w52_first_poll_after_reconnect_never_reacquires_a_reused_request() {
        let key = LayoutRequest { account: 7, app_id: 41, request_id: 10 };
        let ticket = CommunityDownload {
            key, id: 9, owner: 7, login: 14, revision: 0, preferences: 17,
            source_version: (7, 700, Some(4)), retired: Arc::new(AtomicBool::new(false)),
            receipt: Arc::new(OnceLock::new()),
        };
        let mut book = DownloadBook::default();
        let old = DownloadLease { key, id: 9, stamp: book.begin(key, 9, (7, 14, 0)).unwrap() };
        assert!(ticket.may_start(&book, &old));
        book.retire((7, 14, 0));
        let new = DownloadLease { key, id: 9, stamp: book.begin(key, 9, (7, 15, 2)).unwrap() };
        assert!(!ticket.may_start(&book, &old));
        assert!(!ticket.may_start(&book, &new));
        assert!(book.current(key, &new.stamp));
        let fresh = CommunityDownload { login: 15, receipt: Arc::new(OnceLock::new()), ..ticket };
        assert!(fresh.may_start(&book, &new));
    }

    #[test]
    fn w52_click_before_dispatch_and_receipt_after_selection_aba_are_both_guarded() {
        let key = LayoutRequest { account: 7, app_id: 41, request_id: 10 };
        let ticket = CommunityDownload {
            key, id: 9, owner: 7, login: 14, revision: 0, preferences: 17,
            source_version: (7, 700, Some(4)), retired: Arc::new(AtomicBool::new(false)),
            receipt: Arc::new(OnceLock::new()),
        };
        assert!(ticket.valid_for(7, 14, 0, 17));
        assert!(!ticket.valid_for(7, 15, 0, 17));
        assert!(!ticket.valid_for((1u64 << 32) | 7, 14, 0, 17));
        assert!(!ticket.valid_for(8, 14, 0, 17));
        assert!(!ticket.valid_for(7, 14, 2, 17));
        assert!(!ticket.valid_for(7, 14, 0, 18));

        let mut book = DownloadBook::default();
        let stamp = book.begin(key, 9, (7, 14, 0)).unwrap();
        let mut state = super::super::Selections::default();
        let choice = BindingChoice::Community(9);
        assert!(!ticket.apply_in(7, key, &choice, &book, &mut state, 17), "bare success event");
        let callback = ticket.clone();
        assert!(ticket.receipt.set(DownloadLease { key, id: 9, stamp }).is_ok());
        assert!(!callback.apply_in(7, key, &choice, &book, &mut state, 18));
        assert!(!callback.apply_in(7, key, &BindingChoice::Community(8), &book, &mut state, 17));
        assert!(state.choices.is_empty() && state.revisions.is_empty());
        super::super::update_selection(&mut state, key.app_id, BindingChoice::Community(12));
        super::super::update_selection(&mut state, key.app_id, BindingChoice::Auto);
        assert!(!callback.apply_in(7, key, &choice, &book, &mut state, 17));
        assert!(state.choices.is_empty());
        assert_eq!(state.revisions[&key.app_id], 2);

        let mut unchanged = super::super::Selections::default();
        assert!(callback.apply_in(7, key, &choice, &book, &mut unchanged, 17));
        assert!(!callback.apply_in(7, key, &choice, &book, &mut unchanged, 17));
        assert_eq!(unchanged.choices[&key.app_id], choice);
        assert_eq!(unchanged.revisions[&key.app_id], 1);
        book.retire((7, 14, 0));
        let _new = book.begin(key, 9, (7, 15, 2)).unwrap();
        assert!(!callback.apply_in(7, key, &choice, &book, &mut Default::default(), 17));
    }

    #[test]
    fn w52_download_reservation_rejects_older_duplicate_and_retires_only_its_scope() {
        let mut book = DownloadBook::default();
        let a = LayoutRequest { account: 7, app_id: 41, request_id: 10 };
        let b = LayoutRequest { request_id: 11, ..a };
        let other = LayoutRequest { account: 8, ..a };
        let other_game = LayoutRequest { app_id: 73, ..a };
        let scope = (7, 13, 0);
        let old = book.begin(a, 9, scope).unwrap();
        assert!(book.begin(a, 10, scope).is_err(), "same request cannot be rebound to another id");
        let latest = book.begin(b, 9, scope).unwrap();
        assert!(!book.current(a, &old));
        assert!(book.begin(a, 9, scope).is_err());
        book.end(a, &old);
        assert!(book.current(b, &latest), "old worker drop cannot retire replacement");
        let other_stamp = book.begin(other, 9, (8, 13, 0)).unwrap();
        let game_stamp = book.begin(other_game, 9, scope).unwrap();
        book.retire(scope);
        assert!(!book.current(b, &latest) && !book.current(other_game, &game_stamp));
        assert!(book.current(other, &other_stamp));
        let fresh = book.begin(a, 9, (7, 14, 2)).unwrap();
        book.retire(scope);
        book.retire((7, 14, 1));
        book.end(a, &old);
        assert!(!book.current(a, &old) && book.current(a, &fresh));
        assert!(book.begin(LayoutRequest { request_id: 0, ..a }, 9, scope).is_err());
    }

    #[test]
    fn community_preview_uses_only_unambiguous_tags_without_changing_ids() {
        let mut d = PublishedFileDetails {
            publishedfileid: Some(42), creator: Some(7),
            title: Some("  Pad \r\n\u{202e} Layout ".into()),
            file_description: Some("Pad Layout\r\nTrackpad\n\nGyro".into()),
            short_description: Some("Alternate".into()),
            ..Default::default()
        };
        d.kvtags.push(published_file_details::KvTag { key: Some("controller_type".into()), value: Some(" ".into()) });
        let tag = |value: &str| published_file_details::Tag { tag: Some(value.into()), ..Default::default() };
        d.tags.extend([tag("controller_binding"), tag("Controller_Neptune")]);
        let row = layout_from_detail(d.clone());
        assert_eq!((row.id, row.author), (42, 7));
        assert_eq!(row.title, "Pad Layout");
        assert_eq!(row.description, "Trackpad\nGyro");
        assert_eq!(row.controller_type, "controller_neptune");
        d.file_description = Some("Pad Layout".into());
        d.tags.push(tag("controller_ps5"));
        let row = layout_from_detail(d);
        assert_eq!(row.description, "Alternate");
        assert!(row.controller_type.is_empty());
    }

    #[test]
    fn m48x_catalog_fallback_labels_do_not_select_a_same_named_or_revised_layout() {
        let mut row = synthetic_layout_detail(80, 42);
        row.title = Some("Twin layout".into());
        row.file_description = Some("Twin \t layout\n\u{200e}".into());
        row.short_description = Some("Camera \t controls".into());
        row.creator = Some(7);
        row.hcontent_file = Some(700);
        row.time_updated = Some(4);
        let twin = PublishedFileDetails { publishedfileid: Some(81), ..row.clone() };
        let revised = PublishedFileDetails { time_updated: Some(5), ..row.clone() };
        let unversioned = PublishedFileDetails { time_updated: None, ..row.clone() };

        let catalogue = page_items(vec![twin.clone(), row.clone()], 42);
        assert_eq!(catalogue.iter().map(|r| r.id).collect::<Vec<_>>(), [81, 80]);
        assert!(catalogue.iter().all(|r| r.title == "Twin layout" && r.description == "Camera controls"));
        let reviewed = catalogue.iter().find(|r| r.id == 80).unwrap();
        assert!(review_version_matches(reviewed, &row));
        assert!(!review_version_matches(reviewed, &twin));
        assert!(!review_version_matches(reviewed, &revised));
        assert!(!review_version_matches(reviewed, &unversioned));

        let refreshed = page_items(vec![revised.clone(), twin.clone()], 42);
        assert_eq!(refreshed[0].id, reviewed.id);
        assert_eq!(refreshed[0].title, reviewed.title);
        assert_eq!(refreshed[0].description, reviewed.description);
        assert!(review_version_matches(&refreshed[0], &revised));
        assert!(!review_version_matches(&refreshed[0], &row));
        assert!(review_version_matches(&refreshed[1], &twin));
    }

    #[test]
    fn m48x_catalog_fallback_cursor_keeps_the_committed_normalized_search_and_sort() {
        use std::future::{Future, ready};
        use std::task::{Context, Poll, Waker};
        fn resolve<T>(future: impl Future<Output = T>) -> T {
            match std::pin::pin!(future).as_mut().poll(&mut Context::from_waker(Waker::noop())) {
                Poll::Ready(value) => value,
                Poll::Pending => panic!("synthetic catalogue response must resolve immediately"),
            }
        }

        let committed = CommunityQuery::new("  gyro\u{0000} aim  ", CommunitySort::Recent);
        let normalized = CommunityQuery::new("gyro aim", CommunitySort::Recent);
        let primary = QueryMode::KvApp;
        let alternate = QueryMode::KvAppId;
        let mut trace = Vec::new();
        let first = resolve(query_pages_scoped(42, None, &committed, |mode, page| {
            trace.push((mode, page));
            let rows = match mode {
                QueryMode::KvApp => vec![synthetic_layout_detail(80, 73)],
                QueryMode::KvAppId => vec![synthetic_layout_detail(81, 42)],
            };
            ready(synthetic_query_response(120, rows))
        })).unwrap();
        assert_eq!(trace, [(primary, 1), (alternate, 1)]);
        assert_eq!(first.items[0].id, 81);
        let cursor = first.next.unwrap();
        for next in [
            CommunityQuery::new("gyro", CommunitySort::Recent),
            CommunityQuery::new("gyro aim", CommunitySort::Votes),
        ] {
            assert!(resolve(query_pages_scoped(42, Some(cursor.clone()), &next, |_, _| -> std::future::Ready<Result<CPublishedFileQueryFilesResponse, String>> {
                panic!("changed search or sort cannot dispatch the old fallback cursor");
            })).is_err());
        }

        trace.clear();
        let continued = resolve(query_pages_scoped(42, Some(cursor), &normalized, |mode, page| {
            trace.push((mode, page));
            let request = mode.build_scoped_request(42, page, &normalized);
            assert_eq!(request.search_text.as_deref(), Some("gyro aim"));
            assert_eq!(request.query_type, Some(1));
            assert_eq!(request.required_kv_tags[0].key.as_deref(), Some("appid"));
            let rows = if page == 2 {
                vec![synthetic_layout_detail(82, 73)]
            } else {
                vec![synthetic_layout_detail(83, 42)]
            };
            ready(synthetic_query_response(120, rows))
        })).unwrap();
        assert_eq!(trace, [(alternate, 2), (alternate, 3)]);
        assert_eq!(continued.items.iter().map(|r| r.id).collect::<Vec<_>>(), [83]);
        let next = continued.next.unwrap();
        assert_eq!((next.mode, next.page, next.query), (alternate, 4, normalized));
    }

    #[test]
    fn layout_falls_back_to_short_description() {
        let detail = PublishedFileDetails {
            publishedfileid: Some(42),
            title: Some("Gyro Aim".into()),
            short_description: Some("Flick stick + gyro".into()),
            ..Default::default()
        };
        let layout = layout_from_detail(detail);
        assert_eq!(layout.description, "Flick stick + gyro");
    }
}
