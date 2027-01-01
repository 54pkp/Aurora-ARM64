//! Game updates feed and the in-app post reader (no browser).

use super::Library;
use egui::{Align, Align2, Color32, CornerRadius, Layout, Margin, Rect, Sense, Stroke, Ui, vec2};
use extensions::Ctx;
use i18n::t;
use model::AppId;
use std::sync::{Arc, Mutex};
use store::events::{EventKind, EventRead, GameEvent};
use ui::{Theme, icons, widgets as w};

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const MAX_NEWS_IN_FLIGHT: usize = 4;
const MAX_NEWS_ATTEMPTS: u8 = 4;
const NEWS_TIMEOUT: Duration = Duration::from_secs(15);

// Bounded application freshness, including authoritative empty results.
const NEWS_TTL: Duration = Duration::from_secs(300);
static NEWS_SLOT_SERIAL: AtomicU64 = AtomicU64::new(1);
static NEWS_GENERATION: AtomicU64 = AtomicU64::new(1);

fn news_unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NewsRequest { attempt: u8, generation: u64 }

#[derive(Clone, Copy)]
enum EventPhase {
    Queued(u8),
    InFlight(NewsRequest),
    Ready,
    Failed { attempt: u8, generation: u64, retry_at: Option<Instant> },
}

// Last trusted data remain separate from its current authority. Keeping a
// stale row in memory does not give Home or its Reader a current GID.
#[derive(Clone)]
struct NewsSnapshot {
    generation: u64,
    events: Arc<Vec<GameEvent>>,
    tail_gids: Option<Arc<[String]>>,
    visibility_ends: Vec<(String, u64)>,
    boundary: Option<u64>,
    expires_at: Instant,
}

impl NewsSnapshot {
    // Share only identity evidence with the UI, never the retained article bodies.
    // Compute once per publication/prune rather than clone every GID every frame.
    fn tail_gids(events: &[GameEvent]) -> Option<Arc<[String]>> {
        events.iter().map(|e| (!e.gid.is_empty() && e.gid.len() <= 128
            && e.gid.trim() == e.gid && !e.gid.chars().any(char::is_control))
            .then(|| e.gid.clone())).collect::<Option<Vec<_>>>().map(Arc::from)
    }

    fn new(mut read: EventRead, generation: u64, now: Instant, unix: u64) -> Self {
        // The upstream rtime32_start_time is decoded into u64. A malformed
        // value outside its uint32 contract must not rank as a future post
        // in Home/Detail. Keep the verified body/GID for the direct reader,
        // but use the existing zero/unknown timestamp sentinel.
        for event in &mut read.events {
            if u32::try_from(event.time).is_err() { event.time = 0; }
        }
        let ttl = read.next_boundary.map_or(NEWS_TTL,
            |edge| NEWS_TTL.min(Duration::from_secs(edge.saturating_sub(unix))));
        Self {
            generation, tail_gids: Self::tail_gids(&read.events),
            events: Arc::new(read.events), visibility_ends: read.visibility_ends,
            boundary: read.next_boundary, expires_at: now + ttl,
        }
    }

    fn prune_ended(&mut self, unix: u64) {
        if self.visibility_ends.iter().any(|(_, end)| *end <= unix) {
            Arc::make_mut(&mut self.events).retain(|event|
                !self.visibility_ends.iter().any(|(gid, end)| gid == &event.gid && *end <= unix));
            self.visibility_ends.retain(|(_, end)| *end > unix);
            self.tail_gids = Self::tail_gids(&self.events);
        }
    }
}

#[derive(Clone)]
pub struct EventState {
    // Stable across reads of this slot, never across eviction/replacement.
    serial: u64,
    phase: EventPhase,
    last: Option<NewsSnapshot>,
}

impl Default for EventState {
    fn default() -> Self { Self { serial: NEWS_SLOT_SERIAL.fetch_add(1, Ordering::Relaxed), phase: EventPhase::Queued(1), last: None } }
}

impl EventState {
    fn begin(&mut self) -> Option<NewsRequest> {
        let EventPhase::Queued(attempt) = self.phase else { return None };
        let request = NewsRequest { attempt, generation: NEWS_GENERATION.fetch_add(1, Ordering::Relaxed) };
        self.phase = EventPhase::InFlight(request);
        Some(request)
    }

    fn finish(&mut self, request: NewsRequest, result: Option<EventRead>, now: Instant, unix: u64) {
        if !matches!(self.phase, EventPhase::InFlight(active) if active == request) { return; }
        match result {
            Some(read) if read.verified => {
                let mut snapshot = NewsSnapshot::new(read, request.generation, now, unix);
                snapshot.prune_ended(unix);
                self.last = Some(snapshot);
                self.phase = EventPhase::Ready;
            }
            _ => {
                // A disk fallback has no current publication rights, even
                // when cold. Never retain its body as an ordinal witness.
                if let Some(last) = &mut self.last { last.prune_ended(unix); }
                let attempt = request.attempt;
                self.phase = EventPhase::Failed {
                    attempt, generation: request.generation,
                    retry_at: (attempt < MAX_NEWS_ATTEMPTS).then(|| {
                        now + Duration::from_secs(match attempt { 1 => 2, 2 => 5, _ => 15 })
                    }),
                };
            }
        }
    }

    fn advance(&mut self, now: Instant, unix: u64) -> bool {
        if let Some(last) = &mut self.last {
            last.prune_ended(unix);
            if matches!(self.phase, EventPhase::Ready)
                && (now >= last.expires_at || last.boundary.is_some_and(|edge| unix >= edge))
            {
                self.phase = EventPhase::Queued(1);
                return true;
            }
        }
        if let EventPhase::Failed { attempt, retry_at: Some(at), .. } = self.phase
            && now >= at && attempt < MAX_NEWS_ATTEMPTS
        {
            self.phase = EventPhase::Queued(attempt + 1);
            return true;
        }
        false
    }

    fn current_snapshot(&self) -> Option<&NewsSnapshot> {
        if !matches!(self.phase, EventPhase::Ready) { return None; }
        self.last.as_ref()
    }

    fn current(&self) -> Option<Arc<Vec<GameEvent>>> {
        self.current_snapshot().map(|snapshot| snapshot.events.clone())
    }

    fn next_wake(&self, now: Instant, unix: u64) -> Option<Duration> {
        let retry = match self.phase {
            EventPhase::Ready => self.last.as_ref().map(|last|
                last.expires_at.saturating_duration_since(now)),
            EventPhase::Failed { retry_at, .. } => retry_at.map(|at| at.saturating_duration_since(now)),
            _ => None,
        };
        // Even a stale/failed row must expire at its known hard end.
        let end = self.last.as_ref().and_then(|last| last.visibility_ends.iter()
            .map(|(_, edge)| Duration::from_secs(edge.saturating_sub(unix))).min());
        retry.into_iter().chain(end).min()
    }

    fn failed(&self) -> bool { matches!(self.phase, EventPhase::Failed { .. }) }
    fn retryable(&self) -> bool { matches!(self.phase, EventPhase::Failed { retry_at: None, .. }) }

    #[cfg(test)]
    fn ready(events: Vec<GameEvent>) -> Self {
        let mut state = Self::default();
        let request = state.begin().unwrap();
        state.finish(request, Some(EventRead { events, verified: true, ..Default::default() }),
            Instant::now(), news_unix_now());
        state
    }

    #[cfg(test)]
    fn exhausted() -> Self {
        Self { phase: EventPhase::Failed { attempt: MAX_NEWS_ATTEMPTS,
            generation: NEWS_GENERATION.fetch_add(1, Ordering::Relaxed), retry_at: None }, ..Self::default() }
    }
}

// Reader state is deliberately not the aggregate Home feed's Option/booleans.
// In particular a known failure may wait for automatic retry, or may require
// a new explicit gesture. Missing/ambiguous GIDs and lost scope never retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenArticlePhase {
    Checking,
    Queued,
    InFlight,
    AutomaticRetry,
    Exhausted(u64),
    // A locale admission may retry a cold request without authorizing any body.
    ColdExhausted(Option<u64>),
    Missing,
    Stale,
    Ready,
}

pub(crate) struct OpenArticleRead {
    phase: OpenArticlePhase,
    pub(crate) article: Option<(usize, GameEvent)>,
}

impl OpenArticleRead {
    fn status(phase: OpenArticlePhase) -> Self { Self { phase, article: None } }

    pub(crate) fn retry_generation(&self) -> Option<u64> {
        match self.phase {
            OpenArticlePhase::Exhausted(generation) => Some(generation),
            OpenArticlePhase::ColdExhausted(generation) => generation,
            _ => None,
        }
    }

    pub(crate) fn retire_body(&self) -> bool {
        matches!(self.phase, OpenArticlePhase::Missing | OpenArticlePhase::Stale | OpenArticlePhase::ColdExhausted(_))
    }

    pub(crate) fn labels(&self) -> (&'static str, &'static str) {
        match self.phase {
            OpenArticlePhase::Checking => (t!("Checking…"), ""),
            OpenArticlePhase::Queued => (t!("Queued"), ""),
            OpenArticlePhase::InFlight => (t!("Loading…"), ""),
            OpenArticlePhase::AutomaticRetry => (t!("Couldn't load news"), t!("Retrying automatically…")),
            OpenArticlePhase::Exhausted(_) | OpenArticlePhase::ColdExhausted(_) =>
                (t!("Couldn't load news"), t!("Check back later.")),
            OpenArticlePhase::Missing => (t!("Article unavailable"), t!("Check back later.")),
            OpenArticlePhase::Stale => (t!("Article unavailable"), t!("Open the article again.")),
            OpenArticlePhase::Ready => (t!("Article unavailable"), ""),
        }
    }
}

impl EventState {
    fn open_article_read(&self, gid: &str) -> OpenArticleRead {
        // Retained bytes establish only which GID the current slot used to
        // authorize. Do not show them until Ready uniquely proves it again.
        let Some(last) = &self.last else { return OpenArticleRead::status(OpenArticlePhase::Stale); };
        let Some(index) = unique_reader_index(&last.events, gid) else {
            return OpenArticleRead::status(OpenArticlePhase::Missing);
        };
        match self.phase {
            EventPhase::Ready => OpenArticleRead {
                phase: OpenArticlePhase::Ready,
                article: Some((index, last.events[index].clone())),
            },
            EventPhase::Queued(_) => OpenArticleRead::status(OpenArticlePhase::Queued),
            EventPhase::InFlight(_) => OpenArticleRead::status(OpenArticlePhase::InFlight),
            EventPhase::Failed { retry_at: Some(_), .. } => OpenArticleRead::status(OpenArticlePhase::AutomaticRetry),
            EventPhase::Failed { generation, retry_at: None, .. } =>
                OpenArticleRead::status(OpenArticlePhase::Exhausted(generation)),
        }
    }

    fn localized_open_article_read(&self, gid: &str) -> OpenArticleRead {
        if self.last.is_some() { return self.open_article_read(gid); }
        // A cold locale has no body witness. Only a live, accepted
        // locale admission can use the terminal generation to retry metadata.
        OpenArticleRead::status(match self.phase {
            EventPhase::Queued(_) => OpenArticlePhase::Queued,
            EventPhase::InFlight(_) => OpenArticlePhase::InFlight,
            EventPhase::Failed { retry_at: Some(_), .. } => OpenArticlePhase::AutomaticRetry,
            EventPhase::Failed { attempt: MAX_NEWS_ATTEMPTS, generation, retry_at: None } =>
                OpenArticlePhase::ColdExhausted(Some(generation)),
            _ => OpenArticlePhase::Stale,
        })
    }

    fn retry_cold_locale(&mut self, generation: u64) -> bool {
        if self.last.is_some() || !matches!(self.phase,
            EventPhase::Failed { attempt: MAX_NEWS_ATTEMPTS, generation: failed, retry_at: None } if failed == generation) {
            return false;
        }
        self.phase = EventPhase::Queued(1);
        true
    }

    fn retry_open_article(&mut self, gid: &str, generation: u64) -> bool {
        if !matches!(self.phase, EventPhase::Failed { generation: failed, retry_at: None, .. } if failed == generation)
            || self.last.as_ref().is_none_or(|last| unique_reader_index(&last.events, gid).is_none()) {
            return false;
        }
        self.phase = EventPhase::Queued(1);
        true
    }
}

#[derive(Clone, Default)]
struct NewsLimit(Arc<AtomicUsize>);
struct NewsPermit(Arc<AtomicUsize>);

impl NewsLimit {
    fn acquire(&self) -> Option<NewsPermit> {
        self.0.fetch_update(Ordering::AcqRel, Ordering::Acquire,
            |n| (n < MAX_NEWS_IN_FLIGHT).then_some(n + 1)).ok()?;
        Some(NewsPermit(self.0.clone()))
    }
}
impl Drop for NewsPermit {
    fn drop(&mut self) { self.0.fetch_sub(1, Ordering::AcqRel); }
}

pub type EventsSlot = Arc<Mutex<EventState>>;

// Presentation evidence only. Ok is a verified publication generation;
// Err identifies an in-flight request (None: still queued). No fetch cursor.
type HomeTailSource = (AppId, u64, Result<u64, Option<u64>>, Option<Arc<[String]>>);
type HomeNewsObservation = (bool, bool, bool, bool, Vec<(AppId, usize, String)>, bool);

#[derive(Clone, Default)]
struct NewsFrameReads {
    frame: u64,
    scope: Option<(u64, String)>,
    language: &'static str,
    rows: Vec<(AppId, EventState)>,
    // Multiple reads of one app in a frame may straddle a worker replacement.
    // Ordinal-only legacy clickers cannot identify which list they saw.
    conflicted: Vec<AppId>,
}
fn news_reads_id() -> egui::Id { egui::Id::unique("aurora.library.news.frame-reads") }
fn news_limit_id() -> egui::Id { egui::Id::unique("aurora.library.news.in-flight-limit") }

#[derive(Clone, Default)]
struct DetailNewsVisit {
    app: AppId,
    generation: Option<u64>,
    frame: u64,
    serial: u64,
}

fn detail_news_card_visit(ctx: &egui::Context, app: AppId, generation: Option<u64>) -> u64 {
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|data| {
        let visit = data.get_temp_mut_or_default::<DetailNewsVisit>(
            egui::Id::unique("aurora.library.news.detail-card-visit"),
        );
        if visit.app != app || visit.generation != generation
            || !matches!(frame.checked_sub(visit.frame), Some(0 | 1))
        {
            visit.serial = visit.serial.wrapping_add(1);
        }
        visit.app = app;
        visit.generation = generation;
        visit.frame = frame;
        visit.serial
    })
}

// Positional egui IDs are reused between same-size news lists. The input ID
// must identify the rendered article and continuous visit, not its title/row.
fn detail_news_card(
    ui: &mut Ui,
    size: egui::Vec2,
    visit: u64,
    app: AppId,
    gid: &str,
    clickable: bool,
) -> (Rect, egui::Response) {
    let (slot, rect) = ui.allocate_space(size);
    let (id, sense) = if clickable {
        (ui.make_persistent_id(("library-news-card", visit, app, gid)), Sense::click())
    } else {
        (slot, Sense::hover())
    };
    (rect, ui.interact(rect, id, sense))
}
/// Separate desktop entrances. Game Mode, custom themed shelves and the
/// single-game Detail reader use their own existing interaction paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum AggregateNewsEntry { WhatsNew, UpdateNews }

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct AggregateNewsScope {
    entry: AggregateNewsEntry,
    owner: u64,
    login_epoch: u64,
    country: String,
    language: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct AggregateNewsPublication {
    app: AppId,
    gid: String,
    slot: u64,
    generation: u64,
}

/// Visit and one primary-contact lease contain only identity evidence, not
/// the article body, title, art, or a cached ordinal.
#[derive(Clone, Default)]
struct AggregateNewsVisitState {
    scope: Option<AggregateNewsScope>,
    serial: u64,
    frame: u64,
    press: AggregateNewsPress,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AggregateNewsVisit {
    key: egui::Id,
    scope: AggregateNewsScope,
    serial: u64,
}

#[derive(Clone, Default)]
struct AggregateNewsPress {
    armed: Option<(egui::Id, u64)>,
    claimed_frame: Option<u64>,
}

#[derive(Default)]
struct AggregateNewsEdges {
    eligible: bool,
    canceled: bool,
    primary_pressed: bool,
    press_on_card: bool,
    primary_released: bool,
    release_on_card: bool,
    same_frame_pair: bool,
    primary_down: bool,
    pointer_clicked: bool,
    non_pointer_clicked: bool,
}

impl AggregateNewsPress {
    fn activate(&mut self, frame: u64, card: egui::Id, edges: AggregateNewsEdges) -> bool {
        if self.armed.is_some_and(|(_, seen)| !matches!(frame.checked_sub(seen), Some(0 | 1))) {
            self.armed = None;
        }
        if self.claimed_frame == Some(frame) { return false; }
        if edges.canceled {
            self.armed = None;
            return false;
        }
        let owns_press = |armed: Option<(egui::Id, u64)>| armed.is_some_and(|(id, _)| id == card);
        if !edges.eligible {
            if owns_press(self.armed) { self.armed = None; }
            return false;
        }
        // egui's clicked() also reports keyboard/accessibility activation;
        // don't require a mouse contact for that legitimate exact widget.
        if edges.non_pointer_clicked && !edges.pointer_clicked {
            self.armed = None;
            self.claimed_frame = Some(frame);
            return true;
        }
        // Only a real new primary down on this registered card can arm it.
        if edges.primary_pressed {
            if owns_press(self.armed) { self.armed = None; }
            if edges.press_on_card { self.armed = Some((card, frame)); }
        }
        if !owns_press(self.armed) { return false; }
        self.armed = Some((card, frame));
        if edges.primary_released {
            self.armed = None;
            if edges.pointer_clicked && edges.release_on_card
                && (!edges.primary_pressed || edges.same_frame_pair)
            {
                self.claimed_frame = Some(frame);
                return true;
            }
        } else if !edges.primary_down {
            self.armed = None;
        }
        false
    }
}

fn aggregate_news_visit_id(ctx: &egui::Context) -> egui::Id {
    egui::Id::new(("aurora.library.desktop-aggregate-news-visit", ctx.viewport_id()))
}

fn observe_aggregate_news_visit(ctx: &egui::Context, scope: Option<AggregateNewsScope>) -> Option<AggregateNewsVisit> {
    let key = aggregate_news_visit_id(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|data| {
        let state = data.get_temp_mut_or_default::<AggregateNewsVisitState>(key);
        if state.scope != scope || !matches!(frame.checked_sub(state.frame), Some(0 | 1)) {
            state.serial = state.serial.wrapping_add(1);
            state.press = AggregateNewsPress::default();
        }
        state.scope = scope.clone();
        state.frame = frame;
        scope.map(|scope| AggregateNewsVisit { key, scope, serial: state.serial })
    })
}

fn aggregate_news_card(
    ui: &mut Ui,
    size: egui::Vec2,
    visit: Option<&AggregateNewsVisit>,
    publication: Option<&AggregateNewsPublication>,
) -> (Rect, egui::Response) {
    let (slot, rect) = ui.allocate_space(size);
    let (id, sense) = match (visit, publication) {
        (Some(visit), Some(publication)) => (
            ui.make_persistent_id(("library-aggregate-news-card", &visit.scope, visit.serial, publication)),
            Sense::click(),
        ),
        _ => (slot, Sense::hover()),
    };
    (rect, ui.interact(rect, id, sense))
}

fn aggregate_news_card_activated(
    ui: &Ui,
    response: &egui::Response,
    visit: &AggregateNewsVisit,
    current: bool,
) -> bool {
    // Read every context-dependent fact before locking the context data.
    let frame = ui.ctx().cumulative_frame_nr();
    let pointer_clicked = response.clicked_by(egui::PointerButton::Primary);
    let non_pointer_clicked = response.clicked() && !pointer_clicked;
    let rect = response.interact_rect.intersect(ui.clip_rect());
    let eligible = current && response.enabled() && ui.is_visible()
        && rect.is_positive() && !ui.is_sizing_pass() && !ui.ctx().will_discard();
    let native_down = response.is_pointer_button_down_on();
    let edges = ui.input(|i| {
        let mut e = AggregateNewsEdges {
            eligible: eligible && i.focused,
            canceled: !i.focused,
            primary_down: i.pointer.button_down(egui::PointerButton::Primary),
            pointer_clicked, non_pointer_clicked, ..Default::default()
        };
        for event in &i.events {
            match event {
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => {
                    if e.primary_pressed || e.primary_released { e.canceled = true; }
                    e.primary_pressed = true;
                    e.press_on_card = rect.contains(*pos) && (native_down || pointer_clicked);
                }
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, .. } => {
                    if e.primary_released { e.canceled = true; }
                    e.primary_released = true;
                    e.release_on_card = rect.contains(*pos);
                    e.same_frame_pair = e.primary_pressed;
                }
                // Touch-up may legitimately be followed by PointerGone.
                egui::Event::PointerGone if !e.primary_released => e.canceled = true,
                egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. } => e.canceled = true,
                _ => {}
            }
        }
        e
    });
    ui.ctx().data_mut(|data| {
        let state = data.get_temp_mut_or_default::<AggregateNewsVisitState>(visit.key);
        if state.serial != visit.serial || state.scope.as_ref() != Some(&visit.scope) || state.frame != frame {
            return false;
        }
        state.press.activate(frame, response.id, edges)
    })
}

/// People playing a game right now, once Steam has answered.
pub type PlayersSlot = Arc<Mutex<Option<u32>>>;

// Widgets request rows before the library's end-of-frame hook receives its Ctx.
// Batch those reads for that hook, rather than using a previous account's region.
#[derive(Clone, Default)]
struct NewsRequests {
    events: Vec<(AppId, EventsSlot)>,
    players: Vec<(AppId, PlayersSlot)>,
}
fn news_requests_id() -> egui::Id { egui::Id::unique("aurora.library.news.requests") }
fn news_scope_id() -> egui::Id { egui::Id::unique("aurora.library.news.account-region") }
fn reader_anchor_id() -> egui::Id { egui::Id::unique("aurora.library.news.reader-gid") }
fn locale_admission_id() -> egui::Id { egui::Id::unique("aurora.library.news.locale-admission") }

// The active NewsVisit is the only strong holder of this permission. The
// provider remembers the precise target slot and live scope, never a body.
#[derive(Clone)]
struct LocaleNewsAdmission {
    ticket: std::sync::Weak<()>,
    visit: egui::Id,
    owner: u64,
    login_epoch: u64,
    country: String,
    language: &'static str,
    app: AppId,
    gid: String,
    slot: std::sync::Weak<Mutex<EventState>>,
    cold_retried: bool,
}

impl LocaleNewsAdmission {
    fn matches(&self, state: &client::State, language: &'static str, app: AppId,
               gid: &str, visit: egui::Id, ticket: &Arc<()>, slot: &EventsSlot) -> bool {
        self.ticket.ptr_eq(&Arc::downgrade(ticket)) && self.visit == visit
            && self.owner == state.steam_id && self.login_epoch == state.launch_epoch
            && self.country == state.country && self.language == language
            && self.app == app && self.gid == gid
            && self.slot.ptr_eq(&Arc::downgrade(slot))
    }
}

fn same_news_snapshot(a: &EventState, b: &EventState) -> bool {
    match (a.current(), b.current()) {
        (Some(a), Some(b)) => Arc::ptr_eq(&a, &b),
        (None, None) => true,
        _ => false,
    }
}

impl NewsFrameReads {
    fn remember(&mut self, app: AppId, snapshot: EventState) {
        if let Some(row) = self.rows.iter_mut().find(|(id, _)| *id == app) {
            if row.1.current().is_some() && !same_news_snapshot(&row.1, &snapshot)
                && !self.conflicted.contains(&app) {
                self.conflicted.push(app);
            }
            row.1 = snapshot;
        } else {
            self.rows.push((app, snapshot));
        }
    }

    // None means no clickable frame witness; an empty Some is an explicit
    // ambiguous/invalid ordinal and must never select another article.
    fn reader_gid(&self, app: AppId, index: usize) -> Option<String> {
        if self.conflicted.contains(&app) { return Some(String::new()); }
        let events = self.rows.iter().find(|(id, _)| *id == app)?.1.current()?;
        Some(events.get(index).filter(|event| unique_reader_index(&events, &event.gid) == Some(index))
            .map(|event| event.gid.clone()).unwrap_or_default())
    }
}

fn unique_reader_index(events: &[GameEvent], gid: &str) -> Option<usize> {
    if gid.trim().is_empty() { return None; }
    let mut found = events.iter().enumerate().filter(|(_, event)| event.gid == gid);
    let (index, _) = found.next()?;
    found.next().is_none().then_some(index)
}

#[cfg(test)]
#[derive(Clone)]
struct TestNewsFlushBatch {
    account: u64,
    country: String,
    language: &'static str,
    events: Vec<(AppId, EventsSlot)>,
    players: Vec<(AppId, PlayersSlot)>,
}

#[cfg(test)]
type TestNewsFlushSink = Arc<Mutex<Vec<TestNewsFlushBatch>>>;

#[cfg(test)]
fn test_news_flush_sink_id() -> egui::Id {
    egui::Id::unique("aurora.library.news.test-flush-sink")
}

fn news_country(account_country: &str) -> &str {
    let value = account_country.trim();
    if value.is_empty() { "us" } else { value }
}

/// Which post is open in the reader.
pub struct Reader {
    pub app: AppId,
    pub index: usize,
}

pub fn kind_color(t: &Theme, k: EventKind) -> Color32 {
    match k {
        EventKind::MajorUpdate => t.accent_2,
        EventKind::SmallUpdate | EventKind::Update => t.accent,
        EventKind::InGameEvent => t.in_game,
        _ => t.text_dim,
    }
}

pub fn date(unix: u64) -> String {
    ui::date(unix)
}

fn event_date(unix: u64) -> String {
    if unix == 0 || u32::try_from(unix).is_err() { "—".into() } else { date(unix) }
}

fn display_title<'a>(title: &'a str, fallback: &'a str) -> &'a str {
    let trimmed = title.trim();
    if trimmed.is_empty() { fallback } else { trimmed }
}

impl Library {
    // A context menu can open news for another game without selecting it.
    // Only retire an existing reader on an actual page transition.
    fn sync_reader_selection(&mut self) {
        if self.news_selection != self.selected {
            self.news_selection = self.selected;
            if self.reader.as_ref().is_some_and(|r| Some(r.app) != self.selected) {
                self.reader = None;
            }
        }
    }

    pub(super) fn bind_news_language(&mut self, language: &'static str) {
        if self.news_language == language { return; }
        if !self.news_language.is_empty() {
            // A row number in a different localized feed may identify a different post.
            self.reader = None;
        }
        self.news_language = language;
        if let Some(ctx) = &self.egui { self.retire_desktop_aggregate_news(ctx); }
        // Old workers retain only their detached slot, including after A -> B -> A.
        // The frame witness and pending queue must retire even if the last
        // event slot has already been evicted. Otherwise a same-frame
        // A -> B -> A can revive the first A's ordinal/title binding.
        self.events.clear();
        if let Some(ctx) = &self.egui {
            ctx.data_mut(|d| {
                d.remove::<(AppId, usize, String)>(reader_anchor_id());
                d.remove::<NewsFrameReads>(news_reads_id());
                d.remove::<LocaleNewsAdmission>(locale_admission_id());
                d.get_temp_mut_or_default::<NewsRequests>(news_requests_id()).events.clear();
            });
            ctx.request_repaint();
        }
    }

    pub(super) fn retire_desktop_aggregate_news(&self, ctx: &egui::Context) {
        observe_aggregate_news_visit(ctx, None);
    }

    fn aggregate_news_scope(&self, state: &client::State, entry: AggregateNewsEntry) -> Option<AggregateNewsScope> {
        (self.reader.is_none() && self.live_news_scope(state)).then(|| AggregateNewsScope {
            entry, owner: state.steam_id, login_epoch: state.launch_epoch,
            country: state.country.clone(), language: self.news_language,
        })
    }

    pub(super) fn begin_desktop_aggregate_news(
        &self, ui: &Ui, state: &client::State, entry: AggregateNewsEntry,
    ) -> Option<AggregateNewsVisit> {
        if ui.is_sizing_pass() || ui.ctx().will_discard() { return None; }
        let scope = if ui.is_visible() && ui.input(|i| i.focused) {
            self.aggregate_news_scope(state, entry)
        } else { None };
        observe_aggregate_news_visit(ui.ctx(), scope)
    }

    /// Bind a projected card to the exact currently verified frame read.
    /// Use its existing raw index only to establish the unique GID in that
    /// publication, never as the input identity or a fallback destination.
    pub(super) fn aggregate_news_publication(
        &self, ctx: &egui::Context, state: &client::State, visit: &AggregateNewsVisit,
        app: AppId, index: usize, gid: &str,
    ) -> Option<AggregateNewsPublication> {
        if app == 0 || gid.is_empty() || gid.len() > 128 || gid.trim() != gid
            || gid.chars().any(char::is_control)
            || self.aggregate_news_scope(state, visit.scope.entry).as_ref() != Some(&visit.scope)
        { return None; }
        let frame = ctx.cumulative_frame_nr();
        let observed = ctx.data(|data| {
            let reads = data.get_temp::<NewsFrameReads>(news_reads_id())?;
            let scope = data.get_temp::<(u64, String)>(news_scope_id());
            if reads.frame != frame || reads.language != self.news_language
                || reads.scope != scope || reads.conflicted.contains(&app)
            { return None; }
            reads.rows.iter().find(|(id, _)| *id == app).map(|(_, row)| row.clone())
        })?;
        let snapshot = observed.current_snapshot()?;
        if unique_reader_index(&snapshot.events, gid) != Some(index) { return None; }
        let live = self.peek_news(app)?;
        if live.serial != observed.serial || live.current_snapshot()?.generation != snapshot.generation
            || !same_news_snapshot(&observed, &live)
        { return None; }
        Some(AggregateNewsPublication { app, gid: gid.to_owned(), slot: observed.serial, generation: snapshot.generation })
    }

    pub(super) fn desktop_aggregate_news_card(
        &self, ui: &mut Ui, size: egui::Vec2, visit: Option<&AggregateNewsVisit>,
        publication: Option<&AggregateNewsPublication>,
    ) -> (Rect, egui::Response) {
        aggregate_news_card(ui, size, visit, publication)
    }

    pub(super) fn open_desktop_aggregate_news(
        &mut self, ui: &Ui, state: &client::State, response: &egui::Response,
        visit: Option<&AggregateNewsVisit>, publication: Option<&AggregateNewsPublication>, index: usize,
    ) -> bool {
        let (Some(visit), Some(publication)) = (visit, publication) else { return false; };
        // Revalidate input against the current provider after drawing as well.
        // In particular, a same-GID republish is not the old press witness.
        let current = self.aggregate_news_publication(ui.ctx(), state, visit,
            publication.app, index, &publication.gid).as_ref() == Some(publication);
        if !aggregate_news_card_activated(ui, response, visit, current) { return false; }
        self.reader = Some(Reader { app: publication.app, index });
        ui.ctx().data_mut(|d| d.insert_temp(reader_anchor_id(), (publication.app, index, publication.gid.clone())));
        self.retire_desktop_aggregate_news(ui.ctx());
        true
    }

    /// A game's news, shared by existing callers. Only a successful API
    /// response may expose Ready(empty). Failures remain distinct for the
    /// typed UI projection; the old Option API cannot claim an empty result.
    pub(super) fn events(&mut self, id: AppId) -> Option<Arc<Vec<GameEvent>>> {
        let (observed, conflicted) = self.observe_news(id);
        self.current_news_cards(id, &observed, conflicted)
    }

    // Both Game Mode Detail and Home consume this provider. Never hand a
    // second publication of one app to a card in the same frame, or hand out
    // a list that was superseded between observation and projection.
    fn current_news_cards(
        &self,
        app: AppId,
        observed: &EventState,
        conflicted: bool,
    ) -> Option<Arc<Vec<GameEvent>>> {
        let events = observed.current()?;
        if conflicted || self.peek_news(app).is_none_or(|live| !same_news_snapshot(observed, &live)) {
            if let Some(ctx) = &self.egui { ctx.request_repaint(); }
            return None;
        }
        Some(events)
    }

    fn queue_news(&self, id: AppId, slot: &EventsSlot) {
        if let Some(ctx) = &self.egui {
            ctx.data_mut(|d| {
                let jobs = d.get_temp_mut_or_default::<NewsRequests>(news_requests_id());
                if !jobs.events.iter().any(|(app, out)| *app == id && Arc::ptr_eq(out, slot)) {
                    jobs.events.push((id, slot.clone()));
                }
            });
            ctx.request_repaint();
        }
    }

    fn observe_news(&mut self, id: AppId) -> (EventState, bool) {
        let language = i18n::language().steam_name();
        self.bind_news_language(language);
        if let Some(old) = self.recent.touch(id) {
            self.events.remove(&old);
            self.players.remove(&old);
            if let Some(ctx) = &self.egui {
                ctx.data_mut(|d| {
                    let jobs = d.get_temp_mut_or_default::<NewsRequests>(news_requests_id());
                    jobs.events.retain(|(app, _)| *app != old);
                    jobs.players.retain(|(app, _)| *app != old);
                });
            }
        }
        let slot = self.events.entry(id).or_default().clone();

        let now = Instant::now();
        // No renderer wait on a worker: the worker never holds this lock
        // across I/O, and a contended snapshot remains pending for one frame.
        let snapshot = if let Ok(mut current) = slot.try_lock() {
            let unix = news_unix_now();
            current.advance(now, unix);
            // Also queues an initially detached slot once an egui context
            // becomes available; enqueue is identity-deduplicated.
            if matches!(current.phase, EventPhase::Queued(_)) { self.queue_news(id, &slot); }
            if let Some(delay) = current.next_wake(now, unix)
                && let Some(ctx) = &self.egui
            {
                ctx.request_repaint_after(delay);
            }
            current.clone()
        } else {
            if let Some(ctx) = &self.egui { ctx.request_repaint_after(Duration::from_millis(16)); }
            EventState::default()
        };
        let conflicted = self.egui.as_ref().is_some_and(|ctx| {
            let frame = ctx.cumulative_frame_nr();
            ctx.data_mut(|d| {
                let scope = d.get_temp::<(u64, String)>(news_scope_id());
                let reads = d.get_temp_mut_or_default::<NewsFrameReads>(news_reads_id());
                if reads.frame != frame || reads.language != language || reads.scope != scope {
                    *reads = NewsFrameReads { frame, scope, language, ..Default::default() };
                }
                reads.remember(id, snapshot.clone());
                reads.conflicted.contains(&id)
            })
        });
        (snapshot, conflicted)
    }

    // Revalidate at the point of input, never wait for a worker or use a
    // cached frame clone as an authority after a replacement.
    fn peek_news(&self, id: AppId) -> Option<EventState> {
        let mut state = self.events.get(&id)?.try_lock().ok()?;
        state.advance(Instant::now(), news_unix_now());
        Some(state.clone())
    }

    fn frame_reader_gid(&self, ctx: &egui::Context, app: AppId, index: usize) -> Option<String> {
        let frame = ctx.cumulative_frame_nr();
        ctx.data(|d| {
            let reads = d.get_temp::<NewsFrameReads>(news_reads_id())?;
            let scope = d.get_temp::<(u64, String)>(news_scope_id());
            (reads.frame == frame && reads.language == self.news_language
                && reads.scope == scope).then_some(())?;
            reads.reader_gid(app, index)
        })
    }

    fn live_news_scope(&self, state: &client::State) -> bool {
        self.news_language == i18n::language().steam_name() && self.live_news_account(state)
    }

    fn live_news_account(&self, state: &client::State) -> bool {
        state.online()
            && crate::offline_ui::session_owner(state).is_some()
            && self.egui.as_ref().is_some_and(|ctx| ctx.data(|d| {
                d.get_temp::<(u64, String)>(news_scope_id()).is_some_and(|(owner, cc)|
                    owner == state.steam_id && cc.eq_ignore_ascii_case(news_country(&state.country)))
            }))
    }

    fn retire_active_news_scope(&mut self) {
        let ctx = self.egui.clone();
        if let Some(ctx) = &ctx { self.retire_desktop_aggregate_news(ctx); }
        let had_scope = ctx.as_ref().is_some_and(|ctx| ctx.data_mut(|d| {
            let had = d.remove_temp::<(u64, String)>(news_scope_id()).is_some();
            d.remove::<(AppId, usize, String)>(reader_anchor_id());
            d.remove::<NewsFrameReads>(news_reads_id());
            d.remove::<LocaleNewsAdmission>(locale_admission_id());
            d.remove_temp::<NewsRequests>(news_requests_id());
            had
        }));
        // Pending detached slots can precede the initial scope binding.
        // An offline observation retires these too, not only ready rows.
        if had_scope || !self.events.is_empty() || !self.players.is_empty() || self.reader.is_some() {
            self.reader = None;
            self.events.clear();
            self.players.clear();
            if let Some(ctx) = ctx { ctx.request_repaint(); }
        }
    }

    // Steam Home currently has a legacy Vec + loading bool model. Obtain the
    // exact same-frame read set (not every cached game's error) without
    // assigning a false empty feed or leaking a previous account's projection.
    // Return (scope_valid, pending, failed, exhausted, verified cards, origin_absent).
    // The last bit answers only the optional return bookmark's exact AppID/GID.
    #[cfg(test)]
    fn home_news_observation(&self, state: &client::State, return_origin: Option<(AppId, &str)>)
        -> HomeNewsObservation
    {
        self.home_news_readback(state, return_origin).0
    }

    pub(crate) fn home_news_readback(&self, state: &client::State, return_origin: Option<(AppId, &str)>)
        -> (HomeNewsObservation, Vec<HomeTailSource>)
    {
        if !self.live_news_scope(state) { return ((false, false, false, false, Vec::new(), false), Vec::new()); }
        let Some(ctx) = &self.egui else { return ((false, false, false, false, Vec::new(), false), Vec::new()); };
        let reads = ctx.data(|d| d.get_temp::<NewsFrameReads>(news_reads_id()));
        let Some(reads) = reads.filter(|reads| reads.frame == ctx.cumulative_frame_nr()
            && reads.language == self.news_language
            && reads.scope.as_ref().is_some_and(|(owner, cc)|
                *owner == state.steam_id && cc.eq_ignore_ascii_case(news_country(&state.country)))) else {
            return ((true, false, false, false, Vec::new(), false), Vec::new());
        };
        let mut pending = false;
        let mut failed = false;
        let mut exhausted = false;
        let mut articles = Vec::new();
        let mut origin_absent = false;
        let selected_count = reads.rows.len();
        let mut sources = Vec::with_capacity(selected_count);
        for (app, read) in reads.rows {
            // If a replacement or hard expiry crossed the model/input gap,
            // the existing card cannot authorize a click at its old ordinal.
            let Some(live) = self.peek_news(app) else {
                pending = true; ctx.request_repaint(); continue;
            };
            if reads.conflicted.contains(&app) || !same_news_snapshot(&read, &live) {
                pending = true; ctx.request_repaint(); continue;
            }
            // The caller renders current selected Home reads. Contention and a
            // slot replacement are not the pending half of a later success.
            if read.serial == live.serial {
                let phase = match (&read.phase, &live.phase) {
                    (EventPhase::Ready, EventPhase::Ready) => live.current_snapshot().and_then(|snap|
                        snap.tail_gids.as_ref().map(|gids| (Ok(snap.generation), Some(gids.clone())))),
                    (EventPhase::Queued(a), EventPhase::Queued(b)) if a == b => Some((Err(None), None)),
                    (EventPhase::Queued(a), EventPhase::InFlight(b)) if *a == b.attempt =>
                        Some((Err(Some(b.generation)), None)),
                    (EventPhase::InFlight(a), EventPhase::InFlight(b)) if a == b =>
                        Some((Err(Some(b.generation)), None)),
                    _ => None,
                };
                if let Some((publication, gids)) = phase { sources.push((app, live.serial, publication, gids)); }
            }
            if let Some(events) = live.current() {
                let origin_gid = return_origin.filter(|(source, _)| *source == app)
                    .map(|(_, gid)| gid);
                let mut complete_ids = true;
                for (index, event) in events.iter().enumerate() {
                    // Only current authoritative GIDs qualify, not retained stale bytes.
                    if !event.gid.is_empty() && events.iter().filter(|e| e.gid == event.gid).count() == 1 {
                        articles.push((app, index, event.gid.clone()));
                        if origin_gid.is_some() {
                            complete_ids &= event.gid.len() <= 128
                                && event.gid.trim() == event.gid
                                && !event.gid.chars().any(char::is_control);
                        }
                    } else {
                        complete_ids = false;
                    }
                }
                // A successful empty publication is evidence, unlike no row in
                // this frame, a conflicting snapshot, or a failed/pending read.
                if let Some(gid) = origin_gid
                    && !gid.is_empty() && complete_ids
                {
                    origin_absent = !events.iter().any(|event| event.gid == gid);
                }
            } else if live.failed() {
                failed = true;
                exhausted |= live.retryable();
            } else {
                pending = true;
            }
        }
        // A missing/failed/ambiguous selected source cannot prove the end.
        if sources.len() != selected_count { sources.clear(); }
        ((true, pending, failed, exhausted, articles, origin_absent), sources)
    }

    /// Detail uses its existing single-app scheduler only while online.
    /// An observed offline visit retires the provider's old publication and
    /// queued slots, including detached late workers, before reconnection.
    pub(crate) fn detail_news_current_posts(&mut self, state: &client::State, app: AppId)
        -> Vec<(AppId, usize, GameEvent)>
    {
        if !state.online() || crate::offline_ui::session_owner(state).is_none() {
            self.retire_active_news_scope();
            return Vec::new();
        }
        let (posts, _) = self.detail_news_posts(app);
        if matches!(self.detail_news_receipt(state, app), Ok(Some(count)) if count > 0) {
            posts
        } else {
            Vec::new()
        }
    }

    /// Passive Detail receipt of the current app's existing read. None in
    /// Ok means pending; Some(count) is a current verified publication,
    /// including zero; Err means unavailable (including offline). This read
    /// never enqueues, retries, or grants article/action authority.
    pub(crate) fn detail_news_receipt(&self, state: &client::State, app: AppId)
        -> Result<Option<usize>, ()>
    {
        if app == 0 || !state.online() || crate::offline_ui::session_owner(state).is_none() {
            return Err(());
        }
        // On entry/reconnect the normal provider first binds its scope.
        // Unbound, different, or changed locale cannot confirm empty or rows.
        if !self.live_news_scope(state) { return Ok(None); }
        let Some(ctx) = &self.egui else { return Err(()); };
        let reads = ctx.data(|d| d.get_temp::<NewsFrameReads>(news_reads_id()));
        let Some(reads) = reads.filter(|reads| reads.frame == ctx.cumulative_frame_nr()
            && reads.language == self.news_language
            && reads.scope.as_ref().is_some_and(|(owner, cc)|
                *owner == state.steam_id && cc.eq_ignore_ascii_case(news_country(&state.country)))) else {
            return Ok(None);
        };
        let Some((_, observed)) = reads.rows.iter().find(|(id, _)| *id == app) else {
            return Ok(None);
        };
        let Some(live) = self.peek_news(app) else {
            ctx.request_repaint();
            return Ok(None);
        };
        if reads.conflicted.contains(&app) || !same_news_snapshot(observed, &live) {
            ctx.request_repaint();
            return Ok(None);
        }
        if let Some(events) = live.current() {
            Ok(Some(events.len()))
        } else if live.failed() {
            Err(())
        } else {
            Ok(None)
        }
    }

    // This reader already has an exact visit/GID from a verified click. Read
    // only its existing app slot. No other Home/Detail read can authorize its
    // error or retry, and a missing/evicted slot must not silently start over.
    // The page separately binds login epoch, owner, country, locale and visit.
    pub(crate) fn begin_open_news_locale(&mut self, state: &client::State, app: AppId, gid: &str,
        visit: egui::Id, language: &'static str) -> Option<Arc<()>> {
        if !state.online() || !self.live_news_account(state) || state.launch_epoch == 0
            || app == 0 || gid.trim().is_empty() || language != i18n::language().steam_name() {
            return None;
        }
        // The active reader has vouched for the original GID, not for any
        // localized body. Observe exactly this existing provider's app; it
        // detaches the previous language and queues through the normal limit.
        self.observe_news(app);
        if !self.live_news_scope(state) { return None; }
        let slot = self.events.get(&app)?;
        let ctx = self.egui.as_ref()?;
        let ticket = Arc::new(());
        let admission = LocaleNewsAdmission {
            ticket: Arc::downgrade(&ticket), visit, owner: state.steam_id, login_epoch: state.launch_epoch,
            country: state.country.clone(), language, app, gid: gid.to_owned(),
            slot: Arc::downgrade(slot), cold_retried: false,
        };
        ctx.data_mut(|d| d.insert_temp(locale_admission_id(), admission));
        Some(ticket)
    }

    fn current_locale_admission(&self, state: &client::State, app: AppId, gid: &str,
        visit: egui::Id, ticket: &Arc<()>, slot: &EventsSlot) -> Option<LocaleNewsAdmission> {
        if !self.live_news_scope(state) { return None; }
        self.egui.as_ref()?.data(|d| d.get_temp::<LocaleNewsAdmission>(locale_admission_id()))
            .filter(|admission| admission.matches(state, self.news_language, app, gid, visit, ticket, slot))
    }

    pub(crate) fn read_open_news_article(&mut self, state: &client::State, app: AppId, gid: &str) -> OpenArticleRead {
        self.read_open_news_article_inner(state, app, gid, None)
    }

    pub(crate) fn read_localized_open_news_article(&mut self, state: &client::State, app: AppId,
        gid: &str, visit: egui::Id, ticket: &Arc<()>) -> OpenArticleRead {
        self.read_open_news_article_inner(state, app, gid, Some((visit, ticket)))
    }

    fn read_open_news_article_inner(&mut self, state: &client::State, app: AppId, gid: &str,
        locale_handoff: Option<(egui::Id, &Arc<()>)>) -> OpenArticleRead {
        if !state.online() || !self.live_news_scope(state) || app == 0 || gid.trim().is_empty() {
            return OpenArticleRead::status(OpenArticlePhase::Stale);
        }
        let Some(slot) = self.events.get(&app).cloned() else {
            return OpenArticleRead::status(OpenArticlePhase::Stale);
        };
        let admission = if let Some((visit, ticket)) = locale_handoff {
            let Some(admitted) = self.current_locale_admission(state, app, gid, visit, ticket, &slot) else {
                return OpenArticleRead::status(OpenArticlePhase::Stale);
            };
            Some(admitted)
        } else { None };
        let Ok(mut current) = slot.try_lock() else {
            if let Some(ctx) = &self.egui { ctx.request_repaint_after(Duration::from_millis(16)); }
            return OpenArticleRead::status(OpenArticlePhase::Checking);
        };
        let (now, unix) = (Instant::now(), news_unix_now());
        current.advance(now, unix);
        let read = if let Some(admission) = admission {
            let read = current.localized_open_article_read(gid);
            if admission.cold_retried && matches!(read.phase, OpenArticlePhase::ColdExhausted(_)) {
                OpenArticleRead::status(OpenArticlePhase::ColdExhausted(None))
            } else { read }
        } else { current.open_article_read(gid) };
        let queued = read.phase == OpenArticlePhase::Queued;
        let wake = current.next_wake(now, unix);
        drop(current);
        if queued { self.queue_news(app, &slot); }
        if let Some(delay) = wake && let Some(ctx) = &self.egui {
            ctx.request_repaint_after(delay);
        }
        read
    }

    // Reset only the exact exhausted request that this article's live visit
    // presented. No backoff bypass, implicit resends or fallback to another
    // app/GID; queued/in-flight/ready/superseded generations cannot pass.
    pub(crate) fn retry_open_news_article(&mut self, state: &client::State, app: AppId, gid: &str, generation: u64) -> bool {
        if !state.online() || !self.live_news_scope(state) || app == 0 || gid.trim().is_empty() { return false; }
        let Some(slot) = self.events.get(&app).cloned() else { return false; };
        let Ok(mut current) = slot.try_lock() else { return false; };
        current.advance(Instant::now(), news_unix_now());
        if !current.retry_open_article(gid, generation) { return false; }
        drop(current);
        self.queue_news(app, &slot);
        true
    }

    // A cold locale retry belongs to a single accepted visit and the exact
    // failed generation. It spends one new ordinary attempt budget; it does
    // not create an article witness, another slot, or a direct network request.
    pub(crate) fn retry_localized_open_news_article(&mut self, state: &client::State, app: AppId, gid: &str,
        visit: egui::Id, ticket: &Arc<()>, generation: u64) -> bool {
        let Some(slot) = self.events.get(&app).cloned() else { return false; };
        let Some(mut admission) = self.current_locale_admission(state, app, gid, visit, ticket, &slot) else {
            return false;
        };
        let Ok(mut current) = slot.try_lock() else { return false; };
        current.advance(Instant::now(), news_unix_now());
        let cold = current.last.is_none();
        let accepted = if cold {
            !admission.cold_retried && current.retry_cold_locale(generation)
        } else {
            current.retry_open_article(gid, generation)
        };
        if !accepted { return false; }
        drop(current);
        if cold {
            admission.cold_retried = true;
            if let Some(ctx) = &self.egui {
                ctx.data_mut(|d| d.insert_temp(locale_admission_id(), admission));
            }
        }
        self.queue_news(app, &slot);
        true
    }

    /// Explicit retry is bound to this current Home read set and owner.
    /// Backoff and automatic retry budgets are not bypassed by repeated clicks.
    pub(crate) fn retry_home_news(&mut self, state: &client::State) -> bool {
        if !state.online() || !self.live_news_scope(state) { return false; }
        let Some(ctx) = &self.egui else { return false; };
        let reads = ctx.data(|d| d.get_temp::<NewsFrameReads>(news_reads_id()));
        let Some(reads) = reads.filter(|r| r.frame == ctx.cumulative_frame_nr()
            && r.language == self.news_language
            && r.scope.as_ref().is_some_and(|(owner, cc)|
                *owner == state.steam_id && cc.eq_ignore_ascii_case(news_country(&state.country)))) else { return false; };
        let mut retried = false;
        for (app, observed) in reads.rows {
            if observed.retryable() { retried |= self.retry_news_slot(app); }
        }
        retried
    }

    fn retry_news_slot(&mut self, app: AppId) -> bool {
        let Some(slot) = self.events.get(&app).cloned() else { return false };
        let Ok(mut state) = slot.try_lock() else { return false };
        if !state.retryable() { return false; }
        state.phase = EventPhase::Queued(1);
        drop(state);
        self.queue_news(app, &slot);
        true
    }

    /// People in the game right now (Steam's count), asked again every
    /// minute while the page is open. The last number stays meanwhile.
    pub(super) fn current_players(&mut self, id: AppId) -> Option<u32> {
        const EVERY: std::time::Duration = std::time::Duration::from_secs(60);
        if id == 0 { return None; }
        let Some(ctx) = self.egui.clone() else { return None };
        if self.players.get(&id).is_none_or(|(asked, _)| asked.elapsed() >= EVERY) {
            let slot = self.players.get(&id).map(|(_, s)| s.clone()).unwrap_or_default();
            ctx.data_mut(|d| {
                let jobs = d.get_temp_mut_or_default::<NewsRequests>(news_requests_id());
                if !jobs.players.iter().any(|(app, out)| *app == id && Arc::ptr_eq(out, &slot)) {
                    jobs.players.push((id, slot.clone()));
                }
            });
            ctx.request_repaint();
            self.players.insert(id, (std::time::Instant::now(), slot));
        }
        ctx.request_repaint_after(EVERY);
        self.players[&id].1.try_lock().ok().and_then(|out| *out)
    }

    pub(super) fn flush_news_requests(&mut self, account: u64, account_country: &str) {
        if account == 0 {
            self.retire_active_news_scope();
            return;
        }
        let (Some(rt), Some(ctx)) = (self.rt.clone(), self.egui.clone()) else { return };
        let country = news_country(account_country);
        let (changed, jobs) = ctx.data_mut(|d| {
            let previous = d.get_temp::<(u64, String)>(news_scope_id());
            let changed = previous.as_ref().is_some_and(|(owner, cc)| *owner != account || !cc.eq_ignore_ascii_case(country));
            if previous.is_none() || changed { d.insert_temp(news_scope_id(), (account, country.to_owned())); }
            (changed, d.remove_temp::<NewsRequests>(news_requests_id()).unwrap_or_default())
        });
        if changed {
            self.retire_desktop_aggregate_news(&ctx);
            self.reader = None;
            ctx.data_mut(|d| {
                d.remove::<(AppId, usize, String)>(reader_anchor_id());
                d.remove::<NewsFrameReads>(news_reads_id());
                d.remove::<LocaleNewsAdmission>(locale_admission_id());
            });
            self.events.clear();
            self.players.clear();
            ctx.request_repaint();
            return;
        }
        if jobs.events.is_empty() && jobs.players.is_empty() { return; }
        let live_events: Vec<_> = jobs.events.into_iter()
            .filter(|(id, out)| self.events.get(id).is_some_and(|slot| Arc::ptr_eq(slot, out)))
            .collect();
        let live_players: Vec<_> = jobs.players.into_iter()
            .filter(|(id, out)| self.players.get(id).is_some_and(|(_, slot)| Arc::ptr_eq(slot, out)))
            .collect();
        if live_events.is_empty() && live_players.is_empty() { return; }
        #[cfg(test)]
        if let Some(sink) = ctx.data(|d| d.get_temp::<TestNewsFlushSink>(test_news_flush_sink_id())) {
            let live_events = live_events.into_iter().filter(|(_, out)| out.lock().unwrap().begin().is_some()).collect();
            sink.lock().unwrap().push(TestNewsFlushBatch {
                account,
                country: country.to_owned(),
                language: self.news_language,
                events: live_events,
                players: live_players,
            });
            return;
        }
        let limit = ctx.data_mut(|d| d.get_temp_mut_or_default::<NewsLimit>(news_limit_id()).clone());
        let mut deferred = NewsRequests::default();
        let language = self.news_language;
        for (id, out) in live_events {
            let Some(permit) = limit.acquire() else {
                deferred.events.push((id, out));
                continue;
            };
            let attempt = match out.try_lock() {
                Ok(mut current) => current.begin(),
                Err(_) => {
                    deferred.events.push((id, out.clone()));
                    continue;
                }
            };
            let Some(attempt) = attempt else { continue };
            let (country, repaint) = (country.to_owned(), ctx.clone());
            rt.spawn(async move {
                let api = store::StoreClient::new(&country, language);
                let result = tokio::time::timeout(NEWS_TIMEOUT, api.events_snapshot(account, id, 12)).await;
                let items = match result {
                    Ok(Ok(items)) => Some(items),
                    _ => {
                        tracing::warn!(app_id = id, "news request failed or timed out");
                        None
                    }
                };
                out.lock().unwrap_or_else(|e| e.into_inner()).finish(attempt, items, Instant::now(), news_unix_now());
                drop(permit);
                repaint.request_repaint();
            });
        }
        for (id, out) in live_players {
            let Some(permit) = limit.acquire() else {
                deferred.players.push((id, out));
                continue;
            };
            let (country, repaint) = (country.to_owned(), ctx.clone());
            rt.spawn(async move {
                let api = store::StoreClient::new(&country, language);
                match tokio::time::timeout(NEWS_TIMEOUT, api.current_players(id)).await {
                    Ok(Ok(n)) => *out.lock().unwrap_or_else(|e| e.into_inner()) = n,
                    _ => tracing::debug!(app_id = id, "player count request failed or timed out"),
                }
                drop(permit);
                repaint.request_repaint();
            });
        }
        if !deferred.events.is_empty() || !deferred.players.is_empty() {
            ctx.data_mut(|d| {
                let jobs = d.get_temp_mut_or_default::<NewsRequests>(news_requests_id());
                for (id, out) in deferred.events {
                    if !jobs.events.iter().any(|(app, slot)| *app == id && Arc::ptr_eq(slot, &out)) {
                        jobs.events.push((id, out));
                    }
                }
                for (id, out) in deferred.players {
                    if !jobs.players.iter().any(|(app, slot)| *app == id && Arc::ptr_eq(slot, &out)) {
                        jobs.players.push((id, out));
                    }
                }
            });
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    /// The updates feed on a game's page.
    pub(super) fn updates_feed(&mut self, ui: &mut Ui, t: &Theme, id: AppId) {
        ui.label(w::caption_text(&t, t!("UPDATES AND NEWS")));
        ui.add_space(6.0);
        let (observed, conflicted) = self.observe_news(id);
        let cards = self.current_news_cards(id, &observed, conflicted);
        let generation = cards.as_ref().and(observed.current_snapshot()).map(|s| s.generation);
        let visit = detail_news_card_visit(ui.ctx(), id, generation);
        let Some(events) = cards else {
            if observed.failed() {
                ui.label(w::text(t!("Unavailable"), 13.5, t.text_faint));
                if observed.retryable() && ui.button(t!("Retry")).clicked() {
                    self.retry_news_slot(id);
                }
            } else {
                for _ in 0..3 {
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 150.0), Sense::hover());
                    w::skeleton(ui, t, r, t.corner());
                    ui.add_space(10.0);
                }
            }
            return;
        };
        if events.is_empty() {
            ui.label(w::text(t!("No news for this game yet."), 13.5, t.text_faint));
            return;
        }
        for (index, e) in events.iter().enumerate() {
            if self.peek_news(id).is_none_or(|live| !same_news_snapshot(&observed, &live)) {
                ui.ctx().request_repaint();
                break;
            }
            ui.label(w::caption_text(&t, &event_date(e.time)));
            ui.add_space(4.0);
            let clickable = unique_reader_index(&events, &e.gid) == Some(index);
            let size = vec2(ui.available_width(), 160.0);
            let (rect, resp) = detail_news_card(ui, size, visit, id, &e.gid, clickable);
            let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
            ui.painter().rect_filled(rect, t.corner(), w::mix(t.surface, t.surface_hover, hover));
            ui.painter().rect_stroke(rect, t.corner(), Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
            let img = Rect::from_min_size(rect.min + vec2(12.0, 12.0), vec2(244.0, 136.0));
            match e.capsule.as_deref().or(e.header.as_deref()) {
                Some(u) => w::image_or_skeleton(ui, t, img, u, t.corner_small()),
                None => w::placeholder(ui, t, img, "", t.corner_small()),
            }
            let text = Rect::from_min_max(egui::pos2(img.right() + 16.0, rect.top() + 14.0), rect.max - vec2(14.0, 12.0));
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(text).layout(Layout::top_down(Align::Min)));
            c.label(w::text_bold(i18n::tr_dyn(e.kind.label()).to_uppercase(), 11.0, kind_color(t, e.kind)));
            c.add(egui::Label::new(w::text_bold(display_title(&e.title, &i18n::tr_dyn(e.kind.label())), 17.0, t.text)).truncate());
            c.add_space(2.0);
            let summary: String = e.summary.chars().take(260).collect();
            c.add(egui::Label::new(w::text(summary, 13.0, t.text_dim)).wrap());
            let foot = Rect::from_min_max(egui::pos2(text.left(), rect.bottom() - 26.0), egui::pos2(text.right(), rect.bottom() - 8.0));
            let mut f = ui.new_child(egui::UiBuilder::new().max_rect(foot).layout(Layout::right_to_left(Align::Center)));
            f.label(w::text(format!("{}  {}", icons::THUMBS_UP, e.votes_up), 12.5, t.text_faint));
            f.label(w::text(format!("{}  {}", icons::CHAT, e.comments), 12.5, t.text_faint));
            if clickable && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                if self.peek_news(id).is_some_and(|live| same_news_snapshot(&observed, &live)) {
                    self.reader = Some(Reader { app: id, index });
                    ui.ctx().data_mut(|d| d.insert_temp(reader_anchor_id(), (id, index, e.gid.clone())));
                } else { ui.ctx().request_repaint(); }
            }
            ui.add_space(14.0);
        }
    }

    /// Full-window post reader with up/down navigation, like Steam's.
    pub(super) fn reader(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        self.sync_reader_selection();
        self.bind_news_language(i18n::language().steam_name());
        if crate::offline_ui::session_owner(ctx.state).is_some() && ctx.state.online() {
            self.flush_news_requests(ctx.state.steam_id, &ctx.state.country);
        } else {
            self.retire_active_news_scope();
        }
        if !self.live_news_scope(ctx.state) {
            self.reader = None;
            ui.ctx().data_mut(|d| d.remove::<(AppId, usize, String)>(reader_anchor_id()));
            return;
        }
        let Some((app, wanted)) = self.reader.as_ref().map(|r| (r.app, r.index)) else {
            ui.ctx().data_mut(|d| d.remove::<(AppId, usize, String)>(reader_anchor_id()));
            return;
        };
        // Legacy Home/Detail clickers supply an ordinal. Resolve the actual
        // GID from the card's frame BEFORE a fresh observation can overwrite
        // it. A removed or ambiguous GID never falls back to a new ordinal.
        let anchor = ui.ctx().data(|d| d.get_temp::<(AppId, usize, String)>(reader_anchor_id()))
            .filter(|(a, i, _)| *a == app && *i == wanted)
            .map(|(_, _, gid)| gid)
            .or_else(|| self.frame_reader_gid(ui.ctx(), app, wanted));
        if let Some(gid) = &anchor {
            ui.ctx().data_mut(|d| d.insert_temp(reader_anchor_id(), (app, wanted, gid.clone())));
        }
        let (observed, _) = self.observe_news(app);
        let Some(events) = observed.current() else {
            // A known previous publication end invalidates the visit even
            // while refreshing. A transport failure alone never proves one.
            if let Some(gid) = &anchor
                && (gid.is_empty() || observed.last.as_ref().is_some_and(|last|
                    unique_reader_index(&last.events, gid).is_none())) {
                self.reader = None;
                ui.ctx().data_mut(|d| d.remove::<(AppId, usize, String)>(reader_anchor_id()));
                return;
            }
            // Keep the visit identity for recovery, rather than reading a
            // different ordinal or certifying an old body during refresh.
            if anchor.is_none() && observed.last.is_some() {
                // An ordinal with no current binding cannot survive a stale
                // list changing order (including a preceding hard expiry).
                ui.ctx().data_mut(|d| d.insert_temp(reader_anchor_id(), (app, wanted, String::new())));
            }
            ui.label(w::text(if observed.failed() { t!("Unavailable") } else { t!("Loading…") }, 13.5, t.text_faint));
            if observed.retryable() && ui.button(t!("Retry")).clicked() { self.retry_news_slot(app); }
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.reader = None;
                ui.ctx().data_mut(|d| d.remove::<(AppId, usize, String)>(reader_anchor_id()));
            }
            return;
        };
        let index = if let Some(gid) = anchor {
            unique_reader_index(&events, &gid)
        } else {
            // A direct "latest news" menu has no card witness. It can open
            // the current first row, not a guessed stale nonzero ordinal.
            events.first().filter(|event| wanted == 0
                && unique_reader_index(&events, &event.gid) == Some(0)).map(|_| 0)
        };
        let Some(index) = index else {
            self.reader = None;
            ui.ctx().data_mut(|d| d.remove::<(AppId, usize, String)>(reader_anchor_id()));
            return;
        };
        if let Some(r) = &mut self.reader {
            r.index = index;
        }
        let e = &events[index];
        ui.ctx().data_mut(|d| d.insert_temp(reader_anchor_id(), (app, index, e.gid.clone())));
        // Do not paint an already superseded snapshot. The anchor survives so
        // the next frame can resolve a reordered or withdrawn article exactly.
        if self.peek_news(app).is_none_or(|live| !same_news_snapshot(&observed, &live)) {
            ui.ctx().request_repaint();
            return;
        }
        let mut close = false;
        let mut step: i32 = 0;
        let screen = ui.ctx().content_rect();
        egui::Area::new(egui::Id::unique("news-reader"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ui.ctx(), |ui| {
                let bg = ui.allocate_rect(screen, Sense::click());
                ui.painter().rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(190));
                if bg.clicked() {
                    close = true;
                }
                let width = (screen.width() - 200.0).min(900.0);
                let panel = Rect::from_center_size(screen.center(), vec2(width, screen.height() - 60.0));
                ui.painter().rect_filled(panel, t.corner(), t.bg);
                ui.painter().rect_stroke(panel, t.corner(), Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
                let mut c = ui.new_child(egui::UiBuilder::new().max_rect(panel.shrink(14.0)).layout(Layout::top_down(Align::Min)));
                egui::Frame::new().fill(t.surface).corner_radius(t.corner_small()).inner_margin(Margin::same(16)).show(&mut c, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(w::text_bold(i18n::tr_dyn(e.kind.label()).to_uppercase(), 11.5, kind_color(t, e.kind)));
                        ui.label(w::caption_text(&t, t!("PUBLISHED")));
                        ui.label(w::text(event_date(e.time), 12.0, t.text_faint));
                    });
                    ui.add(egui::Label::new(w::text_bold(display_title(&e.title, &i18n::tr_dyn(e.kind.label())), 24.0, t.accent)).wrap());
                });
                c.add_space(10.0);
                egui::ScrollArea::vertical().id_salt(("reader", self.news_language, app, e.gid.as_str())).auto_shrink([false, false]).show(&mut c, |ui| {
                    let wdt = ui.available_width() - 20.0;
                    if let Some(h) = &e.header {
                        crate::builtin::store::article_image(ui, t, h, wdt, 0.3);
                        ui.add_space(10.0);
                    }
                    crate::builtin::store::blocks(ui, t, &e.body, wdt);
                    ui.add_space(30.0);
                });
                // Side buttons: close, previous, next.
                let x = panel.right() + 16.0;
                let buttons = [(icons::X, 0, 50.0), (icons::CARET_DOWN, 1, 30.0), (icons::CARET_DOWN, 2, 30.0)];
                let mut y = panel.top();
                for (icon, kind, h) in buttons {
                    let r = Rect::from_min_size(egui::pos2(x, y), vec2(50.0, h));
                    let resp = ui.interact(r, egui::Id::unique(("reader-btn", kind)), Sense::click());
                    let enabled = match kind {
                        1 => index > 0,
                        2 => index + 1 < events.len(),
                        _ => true,
                    };
                    let fill = if resp.hovered() && enabled { t.surface_hover } else { t.raised };
                    ui.painter().rect_filled(r, t.corner_small(), fill);
                    ui.painter().rect_stroke(r, t.corner_small(), Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
                    let glyph = if kind == 1 { icons::CARET_UP } else { icon };
                    ui.painter().text(r.center(), Align2::CENTER_CENTER, glyph, w::font(if kind == 0 { 24.0 } else { 16.0 }), if enabled { t.text } else { t.text_faint });
                    if resp.clicked() && enabled {
                        match kind {
                            0 => close = true,
                            1 => step = -1,
                            _ => step = 1,
                        }
                    }
                    y += h + 8.0;
                }
            });
        let keys = ui.input(|i| (i.key_pressed(egui::Key::Escape), i.key_pressed(egui::Key::ArrowUp), i.key_pressed(egui::Key::ArrowDown)));
        if keys.0 {
            close = true;
        }
        if keys.1 && index > 0 {
            step = -1;
        }
        if keys.2 && index + 1 < events.len() {
            step = 1;
        }
        if close {
            self.reader = None;
            ui.ctx().data_mut(|d| d.remove::<(AppId, usize, String)>(reader_anchor_id()));
        } else {
            // Recheck current GID and any navigation target after painting:
            // a concurrent refresh cannot consume the old list's ordinal.
            let live = self.peek_news(app).and_then(|state| state.current());
            if let Some(live) = live {
                if let Some(current) = unique_reader_index(&live, &e.gid) {
                    let target = (index as i32 + step).max(0) as usize;
                    let next = events.get(target).and_then(|event| unique_reader_index(&live, &event.gid))
                        .unwrap_or(current);
                    if let Some(r) = &mut self.reader { r.index = next; }
                    ui.ctx().data_mut(|d| d.insert_temp(reader_anchor_id(), (app, next, live[next].gid.clone())));
                } else {
                    self.reader = None;
                    ui.ctx().data_mut(|d| d.remove::<(AppId, usize, String)>(reader_anchor_id()));
                    ui.ctx().request_repaint();
                }
            } else {
                // Pending/backoff are not permission to use stale bytes.
                ui.ctx().request_repaint();
            }
        }
    }
}

#[test]
fn news_retry_budget_distinguishes_successful_empty_and_exhausted_errors() {
    let now = Instant::now();
    let mut state = EventState::default();
    for (attempt, wait) in [(1, 2), (2, 5), (3, 15), (4, 0)] {
        let request = state.begin().unwrap();
        assert_eq!(request.attempt, attempt);
        state.finish(request, None, now, 100);
        assert!(state.failed());
        if wait == 0 {
            assert!(state.retryable());
            assert!(!state.advance(now + Duration::from_secs(3600), 3700));
        } else {
            assert!(!state.retryable());
            assert!(!state.advance(now + Duration::from_secs(wait - 1), 100));
            assert!(state.advance(now + Duration::from_secs(wait), 100));
        }
    }
    state.phase = EventPhase::Queued(1);
    let active = state.begin().unwrap();
    state.finish(NewsRequest { generation: active.generation + 1, ..active },
        Some(EventRead { verified: true, ..Default::default() }), now, 100);
    assert!(matches!(state.phase, EventPhase::InFlight(request) if request == active));
    state.finish(active, Some(EventRead { verified: true, ..Default::default() }), now, 100);
    assert!(state.current().unwrap().is_empty());
    assert!(!state.advance(now + NEWS_TTL - Duration::from_secs(1), 100));
    assert!(state.advance(now + NEWS_TTL, 400));
    assert!(state.current().is_none());
}

#[test]
fn w27_news_refresh_keeps_old_on_fallback_and_accepts_new_generation_only() {
    let now = Instant::now();
    let mut state = EventState::default();
    let initial = state.begin().unwrap();
    assert!(state.begin().is_none());
    state.finish(initial, Some(EventRead { verified: true, ..Default::default() }), now, 100);
    assert!(state.current().unwrap().is_empty());
    assert!(state.advance(now + NEWS_TTL, 400));
    let refresh = state.begin().unwrap();
    assert_eq!(refresh.attempt, initial.attempt);
    assert_ne!(refresh.generation, initial.generation);
    let a = sample_news_event("101", "new", 400);
    state.finish(initial, Some(EventRead { verified: true, events: vec![a.clone()], ..Default::default() }), now, 400);
    assert!(state.current().is_none());
    assert!(state.last.as_ref().unwrap().events.is_empty());
    state.finish(refresh, Some(EventRead { verified: true, events: vec![a], visibility_ends: vec![("101".into(), 450)],
        next_boundary: Some(450), ..Default::default() }), now + NEWS_TTL, 400);
    assert_eq!(state.current().unwrap()[0].gid, "101");
    assert_eq!(state.next_wake(now + NEWS_TTL, 400), Some(Duration::from_secs(50)));
    assert!(state.advance(now + NEWS_TTL + Duration::from_secs(50), 450));
    assert!(state.last.as_ref().unwrap().events.is_empty(), "known hard end expires without I/O");
    let req = state.begin().unwrap();
    let expired = sample_news_event("101", "old disk", 400);
    state.finish(req, Some(EventRead { verified: false, events: vec![expired], ..Default::default() }),
        now + NEWS_TTL + Duration::from_secs(50), 450);
    assert!(state.failed() && state.current().is_none());
    assert!(state.last.as_ref().unwrap().events.is_empty(), "older disk cannot resurrect hard expiry");
    assert!(state.advance(now + NEWS_TTL + Duration::from_secs(52), 452));
    let req = state.begin().unwrap();
    state.finish(req, Some(EventRead { verified: true, events: vec![sample_news_event("101", "republished", 452)],
        ..Default::default() }), now + NEWS_TTL + Duration::from_secs(52), 452);
    assert_eq!(state.current().unwrap()[0].title, "republished");
}

#[test]
fn w27_news_malformed_or_stale_empty_cannot_withdraw_but_valid_empty_can() {
    let now = Instant::now();
    let a = sample_news_event("101", "trusted", 100);
    let mut state = EventState::default();
    let req = state.begin().unwrap();
    state.finish(req, Some(EventRead { verified: true, events: vec![a.clone()], ..Default::default() }), now, 100);
    assert!(state.advance(now + NEWS_TTL, 400));
    let req = state.begin().unwrap();
    state.finish(req, Some(EventRead::default()), now + NEWS_TTL, 400);
    assert!(state.current().is_none());
    assert_eq!(state.last.as_ref().unwrap().events[0].gid, "101");
    assert!(state.advance(now + NEWS_TTL + Duration::from_secs(2), 402));
    let req = state.begin().unwrap();
    state.finish(req, None, now + NEWS_TTL + Duration::from_secs(2), 402);
    assert_eq!(state.last.as_ref().unwrap().events[0].gid, "101");
    assert!(state.advance(now + NEWS_TTL + Duration::from_secs(7), 407));
    let req = state.begin().unwrap();
    state.finish(req, Some(EventRead { verified: true, ..Default::default() }),
        now + NEWS_TTL + Duration::from_secs(7), 407);
    assert!(state.current().unwrap().is_empty());
    assert!(state.last.as_ref().unwrap().events.is_empty());

    let second = sample_news_event("102", "other", 100);
    assert_eq!(unique_reader_index(&[second.clone(), a.clone()], "101"), Some(1));
    assert_eq!(unique_reader_index(&[second], "101"), None);
    assert_eq!(unique_reader_index(&[a.clone(), a], "101"), None);
}

#[test]
fn w29_frame_ordinal_witness_cannot_follow_reorder_or_withdrawal() {
    let now = Instant::now();
    let mut state = EventState::default();
    let request = state.begin().unwrap();
    let a = sample_news_event("71", "first", 100);
    let b = sample_news_event("72", "second", 101);
    state.finish(request, Some(EventRead { verified:true, events:vec![a.clone(),b.clone()], ..Default::default() }),now,100);
    let mut frame = NewsFrameReads::default();
    frame.remember(55,state.clone());
    assert_eq!(frame.reader_gid(55,0).as_deref(),Some("71"));
    assert!(state.advance(now+NEWS_TTL,400));
    let refresh = state.begin().unwrap();
    state.finish(refresh, Some(EventRead { verified:true, events:vec![b.clone(),a.clone()], ..Default::default() }),now+NEWS_TTL,400);
    assert!(!same_news_snapshot(&frame.rows[0].1,&state));
    assert_eq!(unique_reader_index(&state.current().unwrap(),"71"),Some(1));
    frame.remember(55,state.clone());
    assert_eq!(frame.reader_gid(55,0).as_deref(),Some(""));
    assert!(state.advance(now+NEWS_TTL+NEWS_TTL,700));
    let withdrawn = state.begin().unwrap();
    state.finish(withdrawn,Some(EventRead { verified:true,events:vec![b],..Default::default() }),now+NEWS_TTL+NEWS_TTL,700);
    assert_eq!(unique_reader_index(&state.current().unwrap(),"71"),None);
    // Late same-app older successful response must not resurrect the article.
    state.finish(refresh,Some(EventRead { verified:true,events:vec![a],..Default::default() }),now+NEWS_TTL+NEWS_TTL,700);
    assert_eq!(unique_reader_index(&state.current().unwrap(),"71"),None);
}

#[test]
fn w29_cold_disk_bytes_are_not_authority_or_reader_ordinal_witness() {
    let mut state = EventState::default();
    let now = Instant::now();
    let request = state.begin().unwrap();
    state.finish(request,Some(EventRead { verified:false,events:vec![sample_news_event("7","old disk",1)],..Default::default() }),now,100);
    assert!(state.failed());
    assert!(state.current().is_none());
    assert!(state.last.is_none());
    let mut frame=NewsFrameReads::default();
    frame.remember(5,state);
    assert_eq!(frame.reader_gid(5,0),None);
}

#[test]
fn w37_detail_news_provider_suppresses_same_frame_publication_swap_only_for_that_app() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut lib = Library { egui: Some(ctx.clone()), ..Default::default() };
    lib.bind_news_language(i18n::language().steam_name());
    let now = news_unix_now();
    let a = Arc::new(Mutex::new(EventState::ready(vec![sample_news_event("a-old", "Patch", now)])));
    let b = Arc::new(Mutex::new(EventState::ready(vec![sample_news_event("b", "Patch", now)])));
    lib.events.insert(71, a.clone());
    lib.events.insert(72, b);

    assert_eq!(lib.events(71).unwrap()[0].gid, "a-old");
    *a.lock().unwrap() = EventState::ready(vec![sample_news_event("a-new", "Patch", now)]);
    assert!(lib.events(71).is_none(), "the same frame cannot present two generations");
    assert_eq!(lib.events(72).unwrap()[0].gid, "b", "another title's exact slot is unaffected");

    let mut next = ctx.run_ui(egui::RawInput::default(), |_| {});
    textures.finish(&mut next);
    assert_eq!(lib.events(71).unwrap()[0].gid, "a-new");
}

#[test]
fn w37_detail_news_card_release_is_bound_to_game_article_generation_and_visit() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(600.0, 400.0));
    let mut draw = |app: AppId, gid: &str, generation, events| {
        let mut result = None;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), focused: true, events, ..Default::default()
        }, |ui| {
            let visit = detail_news_card_visit(ui.ctx(), app, Some(generation));
            let (rect, response) = detail_news_card(ui, vec2(320.0, 160.0), visit, app, gid, true);
            result = Some((rect, response.id, response.clicked()));
        });
        textures.finish(&mut out);
        result.unwrap()
    };
    let a = sample_news_event("shared-gid", "Same title", 100);
    let b = sample_news_event("shared-gid", "Same title", 100);
    let (rect, a_id, _) = draw(71, &a.gid, 7, vec![]);
    let point = rect.center();
    let button = |pressed| egui::Event::PointerButton {
        pos: point, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
    };
    let press = || vec![egui::Event::PointerMoved(point), button(true)];

    assert!(!draw(71, &a.gid, 7, press()).2);
    let (same_rect, b_id, stale) = draw(72, &b.gid, 7, vec![button(false)]);
    assert_eq!(rect, same_rect);
    assert_ne!(a_id, b_id);
    assert!(!stale, "same title, GID and placement still cannot reuse another app's press");

    assert!(!draw(72, &b.gid, 7, press()).2);
    draw(71, &a.gid, 7, vec![]);
    let (_, revisited, stale) = draw(72, &b.gid, 7, vec![button(false)]);
    assert_ne!(b_id, revisited);
    assert!(!stale, "away-and-back retires the previous visit");

    assert!(!draw(72, &b.gid, 7, press()).2);
    let (_, fresh, stale) = draw(72, &b.gid, 8, vec![button(false)]);
    assert_ne!(fresh, revisited);
    assert!(!stale, "publication replacement invalidates an old press even with the same GID");

    let revised = sample_news_event("replacement-gid", &b.title, 100);
    assert!(!draw(72, &b.gid, 8, press()).2);
    let (_, other_gid, stale) = draw(72, &revised.gid, 8, vec![button(false)]);
    assert_ne!(fresh, other_gid);
    assert!(!stale, "a same-title article cannot inherit the release");
    assert!(!draw(72, &revised.gid, 8, press()).2);
    assert!(draw(72, &revised.gid, 8, vec![button(false)]).2, "a new exact press still works");
}

#[test]
fn w53_desktop_aggregate_news_reorder_retires_old_press() {
    // Real provider projection + the same card, input and open helpers as both
    // desktop entrances. All publications and owner metadata are synthetic.
    fn draw(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        lib: &mut Library, state: &client::State, entry: AggregateNewsEntry, events: Vec<egui::Event>,
    ) -> Vec<(AppId, String, Rect, egui::Id, bool)> {
        let mut result = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 800.0))),
            focused: true, events, ..Default::default()
        }, |ui| {
            result.clear();
            let (posts, _) = lib.whats_new_posts_with_limit(&[71, 72], 4, 0);
            let visit = lib.begin_desktop_aggregate_news(ui, state, entry);
            for (app, index, post) in posts {
                let publication = visit.as_ref().and_then(|v|
                    lib.aggregate_news_publication(ui.ctx(), state, v, app, index, &post.gid));
                let (rect, response) = lib.desktop_aggregate_news_card(ui, vec2(300.0, 144.0),
                    visit.as_ref(), publication.as_ref());
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, &post.title,
                    egui::FontId::default(), Color32::WHITE);
                let opened = lib.open_desktop_aggregate_news(ui, state, &response,
                    visit.as_ref(), publication.as_ref(), index);
                result.push((app, post.gid, rect, response.id, opened));
            }
        });
        textures.finish(&mut out);
        result
    }
    for entry in [AggregateNewsEntry::WhatsNew, AggregateNewsEntry::UpdateNews] {
        for zoom in [1.0, 1.5] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(zoom);
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut state = client::State::default();
            state.apply(&client::Event::LoggedIn { steam_id: 76561198000000001, account: "fixture".into() });
            state.apply(&client::Event::LaunchEpoch { owner: 76561198000000001, epoch: 9 });
            state.apply(&client::Event::Link(client::Link::Online));
            state.country = "US".into();
            let mut lib = Library { egui: Some(ctx.clone()), ..Default::default() };
            lib.bind_news_language(i18n::language().steam_name());
            ctx.data_mut(|d| d.insert_temp(news_scope_id(), (state.steam_id, "US".to_owned())));
            let now = news_unix_now();
            let first = Arc::new(Mutex::new(EventState::ready(vec![sample_news_event("B", "Same synthetic", now - 20)])));
            let arriving = Arc::new(Mutex::new(EventState::ready(vec![])));
            lib.events.insert(71, first);
            lib.events.insert(72, arriving.clone());
            let initial = draw(&ctx, &mut textures, &mut lib, &state, entry, vec![]);
            assert_eq!((initial[0].0, initial[0].1.as_str()), (71, "B"));
            let point = initial[0].2.center();
            let button = |pressed| egui::Event::PointerButton {
                pos: point, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            let press = || vec![egui::Event::PointerMoved(point), button(true)];
            let any_open = |rows: &[(AppId, String, Rect, egui::Id, bool)]| rows.iter().any(|r| r.4);
            assert!(!any_open(&draw(&ctx, &mut textures, &mut lib, &state, entry, press())));
            assert!(!any_open(&draw(&ctx, &mut textures, &mut lib, &state, entry, vec![])));
            *arriving.lock().unwrap() = EventState::ready(vec![sample_news_event("A", "Same synthetic", now - 1)]);
            let reordered = draw(&ctx, &mut textures, &mut lib, &state, entry, vec![button(false)]);
            assert_eq!((reordered[0].0, reordered[0].1.as_str()), (72, "A"));
            assert_eq!(reordered[0].2, initial[0].2);
            assert_ne!(reordered[0].3, initial[0].3);
            assert!(!any_open(&reordered));
            assert!(lib.reader.is_none());

            assert!(!any_open(&draw(&ctx, &mut textures, &mut lib, &state, entry, press())));
            let opened = draw(&ctx, &mut textures, &mut lib, &state, entry, vec![button(false)]);
            assert_eq!(opened.iter().filter(|r| r.4).count(), 1);
            assert_eq!(opened[0].1, "A");
            assert_eq!(ctx.data(|d| d.get_temp::<(AppId, usize, String)>(reader_anchor_id())),
                Some((72, 0, "A".into())));
            lib.reader = None;
            lib.retire_desktop_aggregate_news(&ctx);
            draw(&ctx, &mut textures, &mut lib, &state, entry, vec![]);

            assert!(!any_open(&draw(&ctx, &mut textures, &mut lib, &state, entry, press())));
            *arriving.lock().unwrap() = EventState::ready(vec![sample_news_event("A", "Republished synthetic", now - 1)]);
            assert!(!any_open(&draw(&ctx, &mut textures, &mut lib, &state, entry, vec![button(false)])));
            assert!(lib.reader.is_none());
            // Same-publication Back/revisit is also distinct from the press.
            assert!(!any_open(&draw(&ctx, &mut textures, &mut lib, &state, entry, press())));
            lib.retire_desktop_aggregate_news(&ctx);
            assert!(!any_open(&draw(&ctx, &mut textures, &mut lib, &state, entry, vec![button(false)])));
            assert!(lib.reader.is_none());

            // Locale A -> B -> A must retire the old source even within the
            // same frame; old workers retain detached slots only.
            assert!(!any_open(&draw(&ctx, &mut textures, &mut lib, &state, entry, press())));
            let language = i18n::language().steam_name();
            lib.bind_news_language(if language == "english" { "french" } else { "english" });
            lib.bind_news_language(language);
            lib.events.insert(71, Arc::new(Mutex::new(EventState::ready(vec![]))));
            lib.events.insert(72, Arc::new(Mutex::new(EventState::ready(vec![sample_news_event("A", "Same synthetic", now - 1)]))));
            assert!(!any_open(&draw(&ctx, &mut textures, &mut lib, &state, entry, vec![button(false)])));
            assert!(lib.reader.is_none());
        }
    }
}

#[test]
fn w53_desktop_aggregate_news_press_matrix() {
    // Explicit locale inputs avoid mutating the application's global locale
    // during parallel tests. Real egui widget IDs and pointer/keyboard events,
    // with one persistent real texture consumer per context.
    fn draw(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        scope: Option<&AggregateNewsScope>, rows: &[Option<AggregateNewsPublication>],
        events: Vec<egui::Event>, focus: bool,
    ) -> Vec<(Rect, egui::Id, bool, bool)> {
        let mut result = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            focused: true, events, ..Default::default()
        }, |ui| {
            result.clear();
            let visit = observe_aggregate_news_visit(ui.ctx(), scope.cloned());
            for (index, publication) in rows.iter().enumerate() {
                let (rect, response) = aggregate_news_card(ui, vec2(300.0, 100.0), visit.as_ref(), publication.as_ref());
                let label = if scope.is_some_and(|s| s.language == "schinese") { "\u{5408}\u{6210}\u{65b0}\u{95fb}" } else { "Synthetic news" };
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, egui::FontId::default(), Color32::WHITE);
                if focus && index == 0 { response.request_focus(); }
                let opened = visit.as_ref().is_some_and(|visit| publication.is_some()
                    && aggregate_news_card_activated(ui, &response, visit, true));
                result.push((rect, response.id, opened, response.has_focus()));
            }
        });
        textures.finish(&mut out);
        result
    }
    for language in ["english", "schinese"] {
        for zoom in [1.0, 1.5] {
            for entry in [AggregateNewsEntry::WhatsNew, AggregateNewsEntry::UpdateNews] {
                let ctx = egui::Context::default();
                ctx.set_pixels_per_point(zoom);
                let mut textures = crate::test_textures::FrameTextures::default();
                let scope = AggregateNewsScope { entry, owner: 7, login_epoch: 9, country: "US".into(), language };
                let b = AggregateNewsPublication { app: 71, gid: "same-gid".into(), slot: 1, generation: 1 };
                let a = AggregateNewsPublication { app: 72, gid: "same-gid".into(), slot: 2, generation: 2 };
                let b_rows = [Some(b.clone())];
                let a_rows = [Some(a.clone()), Some(b.clone())];
                let frame = draw(&ctx, &mut textures, Some(&scope), &b_rows, vec![], false);
                let point = frame[0].0.center();
                let button = |pressed| egui::Event::PointerButton {
                    pos: point, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                };
                let press = || vec![egui::Event::PointerMoved(point), button(true)];
                let any = |rows: &[(Rect, egui::Id, bool, bool)]| rows.iter().any(|r| r.2);
                assert!(!any(&draw(&ctx, &mut textures, Some(&scope), &b_rows, press(), false)));
                let reordered = draw(&ctx, &mut textures, Some(&scope), &a_rows, vec![button(false)], false);
                assert_eq!(frame[0].0, reordered[0].0);
                assert_ne!(frame[0].1, reordered[0].1);
                assert!(!any(&reordered)); // same GID, different source and slot
                assert!(!any(&draw(&ctx, &mut textures, Some(&scope), &a_rows, press(), false)));
                for _ in 0..2 {
                    assert!(!any(&draw(&ctx, &mut textures, Some(&scope), &a_rows, vec![], false)));
                }
                let clicked = draw(&ctx, &mut textures, Some(&scope), &a_rows, vec![button(false)], false);
                assert!(clicked[0].2 && !clicked[1].2);
                // Same-frame down/up is still a legitimate exact click.
                draw(&ctx, &mut textures, Some(&scope), &a_rows, vec![], false);
                let same = draw(&ctx, &mut textures, Some(&scope), &a_rows,
                    vec![egui::Event::PointerMoved(point), button(true), button(false)], false);
                assert!(same[0].2 && !same[1].2);
                // Republish, locale switch, and explicit Back all create a new identity.
                let republished = [Some(AggregateNewsPublication { generation: 3, ..a.clone() })];
                assert!(!any(&draw(&ctx, &mut textures, Some(&scope), &a_rows, press(), false)));
                assert!(!any(&draw(&ctx, &mut textures, Some(&scope), &republished, vec![button(false)], false)));
                draw(&ctx, &mut textures, Some(&scope), &republished, vec![], false);
                assert!(!any(&draw(&ctx, &mut textures, Some(&scope), &republished, press(), false)));
                let switched = AggregateNewsScope { language: if language == "english" { "schinese" } else { "english" }, ..scope.clone() };
                assert!(!any(&draw(&ctx, &mut textures, Some(&switched), &republished, vec![button(false)], false)));
                draw(&ctx, &mut textures, Some(&scope), &republished, vec![], false);
                assert!(!any(&draw(&ctx, &mut textures, Some(&scope), &republished, press(), false)));
                observe_aggregate_news_visit(&ctx, None);
                assert!(!any(&draw(&ctx, &mut textures, Some(&scope), &republished, vec![button(false)], false)));
                // Missing/ambiguous publication: visible hover-only card, never position-opening.
                let missing = [None];
                draw(&ctx, &mut textures, Some(&scope), &missing, vec![], false);
                assert!(!any(&draw(&ctx, &mut textures, Some(&scope), &missing, press(), false)));
                assert!(!any(&draw(&ctx, &mut textures, Some(&scope), &missing, vec![button(false)], false)));
                // Legitimate focused Enter uses egui's non-pointer click, not a synthetic pointer lease.
                draw(&ctx, &mut textures, Some(&scope), &republished, vec![], true);
                let key = egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
                let clicked = draw(&ctx, &mut textures, Some(&scope), &republished, vec![key], false);
                assert!(clicked[0].2 && clicked[0].3);
            }
        }
    }
}

#[test]
fn news_limit_is_shared_and_releases_on_drop() {
    let limit = NewsLimit::default();
    let another_scope = limit.clone();
    let mut permits: Vec<_> = (0..MAX_NEWS_IN_FLIGHT).map(|_| limit.acquire().unwrap()).collect();
    assert!(another_scope.acquire().is_none());
    permits.pop();
    let permit = another_scope.acquire().unwrap();
    assert!(limit.acquire().is_none());
    drop(permit);
    drop(permits);
    assert_eq!(limit.0.load(Ordering::Acquire), 0);
}

// Real in-memory producer for the Home rail's multi-frame regression: use
// exactly the same selected feed / generation / finish path as native Home.
#[cfg(test)]
impl Library {
    pub(crate) fn m35s_news_tail_fixture(ctx: &egui::Context)
        -> (Self, client::State, impl FnOnce(Option<&str>) + 'static)
    {
        let mut lib = Self { egui: Some(ctx.clone()), ..Default::default() };
        lib.bind_news_language(i18n::language().steam_name());
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.account = "fixture".into();
        state.steam_id = 76561198000000001;
        state.country = "US".into();
        state.link = client::Link::Online;
        ctx.data_mut(|d| d.insert_temp(news_scope_id(), (state.steam_id, "us".to_owned())));
        let now = news_unix_now();
        let title = if i18n::language() == i18n::Lang::SimplifiedChinese {
            "仅用于合成回归的新闻标题：重复来源不应挤走末端卡片"
        } else { "A deliberately long synthetic headline about a cross-posted update in the narrow What's New rail" };
        lib.events.insert(10, Arc::new(Mutex::new(EventState::ready(vec![
            sample_news_event("first", "First", now), sample_news_event("tail", title, now - 1),
        ]))));
        let peer = Arc::new(Mutex::new(EventState::default()));
        let request = peer.lock().unwrap().begin().unwrap();
        lib.events.insert(20, peer.clone());
        (lib, state, move |gid: Option<&str>| {
            let result = gid.map(|g| EventRead {
                events: if g.is_empty() { Vec::new() }
                    else if g == "reorder-fixture" { vec![sample_news_event("tail", "Promoted duplicate", now + 3)] }
                    else { vec![sample_news_event(g, "Peer response", if g == "filtered" { 1 } else { now - 2 })] },
                verified: true, ..Default::default()
            });
            peer.lock().unwrap().finish(request, result, Instant::now(), now);
        })
    }
}

#[test]
fn news_home_observation_separates_empty_failed_and_scope_changes() {
    let ctx = egui::Context::default();
    let language = i18n::language().steam_name();
    let mut lib = Library { egui: Some(ctx.clone()), ..Default::default() };
    lib.bind_news_language(language);
    let mut state = client::State::default();
    state.phase = client::state::Phase::LoggedIn;
    state.account = "fixture".into();
    state.steam_id = 76561198000000001;
    state.country = "FR".into();
    state.link = client::Link::Online;
    ctx.data_mut(|d| d.insert_temp(news_scope_id(), (state.steam_id, "FR".to_owned())));
    lib.events.insert(11, Arc::new(Mutex::new(EventState::ready(vec![]))));
    lib.events.insert(12, Arc::new(Mutex::new(EventState::exhausted())));
    // Not in the current Home query: a failed unrelated Detail must not leak.
    lib.events.insert(13, Arc::new(Mutex::new(EventState::exhausted())));
    assert!(lib.events(11).unwrap().is_empty());
    assert_eq!(lib.home_news_observation(&state, Some((11, "old"))), (true, false, false, false, vec![], true));
    assert!(lib.events(12).is_none());
    assert_eq!(lib.home_news_observation(&state, Some((11, "old"))), (true, false, true, true, vec![], true));
    for source in [12, 13, 14] {
        assert_eq!(lib.home_news_observation(&state, Some((source, "old"))),
            (true, false, true, true, vec![], false), "failed and unread sources are not negative evidence");
    }
    lib.events.insert(14, Arc::new(Mutex::new(EventState::default())));
    assert!(lib.events(14).is_none());
    assert_eq!(lib.home_news_observation(&state, Some((11, "old"))), (true, true, true, true, vec![], true));
    assert!(!lib.home_news_observation(&state, Some((14, "old"))).5);
    let now = news_unix_now();
    lib.events.insert(15, Arc::new(Mutex::new(EventState::ready(vec![
        sample_news_event("old", "Current origin", now),
    ]))));
    assert!(lib.events(15).is_some());
    let current = lib.home_news_observation(&state, Some((15, "old")));
    assert!(!current.5);
    assert_eq!(current.4, vec![(15, 0, "old".to_owned())]);
    assert!(lib.home_news_observation(&state, Some((15, "other"))).5);
    lib.events.insert(15, Arc::new(Mutex::new(EventState::ready(vec![]))));
    assert!(!lib.home_news_observation(&state, Some((15, "old"))).5, "late replacement is not this frame's evidence");
    assert!(lib.events(15).is_none(), "same-frame conflicting reads cannot publish");
    assert!(!lib.home_news_observation(&state, Some((15, "old"))).5);
    lib.events.insert(16, Arc::new(Mutex::new(EventState::ready(vec![
        sample_news_event("old", "Duplicate one", now),
        sample_news_event("old", "Duplicate two", now),
    ]))));
    assert!(lib.events(16).is_some());
    assert!(!lib.home_news_observation(&state, Some((16, "old"))).5, "a filtered duplicate is not a missing GID");
    state.steam_id += 1;
    let other_owner = lib.home_news_observation(&state, Some((11, "old")));
    assert!(!other_owner.0);
    assert!(!other_owner.5);
    assert!(!lib.retry_home_news(&state));
    state.steam_id -= 1;
    state.country = "US".into();
    assert!(!lib.retry_home_news(&state));
    state.country = "fr".into();
    assert!(lib.retry_home_news(&state));
    assert!(matches!(lib.events[&12].lock().unwrap().phase, EventPhase::Queued(1)));
    assert!(lib.events[&13].lock().unwrap().failed());
    assert!(!lib.retry_home_news(&state)); // a double click cannot queue again
}

#[test]
fn w53_detail_publisher_receipt_fences_reconnect_and_late_other_app() {
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let sink: TestNewsFlushSink = Arc::new(Mutex::new(Vec::new()));
    ctx.data_mut(|d| d.insert_temp(test_news_flush_sink_id(), sink.clone()));
    let mut lib = Library { rt: Some(rt.handle().clone()), egui: Some(ctx.clone()), ..Default::default() };
    let mut state = client::State::default();
    state.phase = client::state::Phase::LoggedIn;
    state.account = "fixture".into();
    state.steam_id = 76561198000000001;
    state.country = "FR".into();
    state.link = client::Link::Online;
    const A: AppId = 71;
    const B: AppId = 72;
    let mut next_frame = || {
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        textures.finish(&mut out);
    };
    let now = news_unix_now();
    assert!(lib.detail_news_current_posts(&state, A).is_empty());
    assert_eq!(lib.detail_news_receipt(&state, A), Ok(None));
    lib.flush_news_requests(state.steam_id, &state.country);
    assert_eq!(sink.lock().unwrap().len(), 1);
    let old_a = lib.events[&A].clone();
    let request = match old_a.lock().unwrap().phase {
        EventPhase::InFlight(r) => r, _ => panic!("expected queued A request to start"),
    };

    next_frame();
    assert!(lib.detail_news_current_posts(&state, B).is_empty());
    assert_eq!(lib.detail_news_receipt(&state, B), Ok(None));
    // Complete A late and B empty in the exact provider slots, with no real I/O.
    old_a.lock().unwrap().finish(request, Some(EventRead {
        events: vec![sample_news_event("old-a", "Fixture A", now)],
        verified: true, ..Default::default()
    }), Instant::now(), now);
    assert_eq!(lib.detail_news_receipt(&state, B), Ok(None));
    lib.flush_news_requests(state.steam_id, &state.country);
    let b = lib.events[&B].clone();
    let request_b = match b.lock().unwrap().phase {
        EventPhase::InFlight(r) => r, _ => panic!("expected B request"),
    };
    b.lock().unwrap().finish(request_b, Some(EventRead {
        verified: true, ..Default::default()
    }), Instant::now(), now);
    // The observed pending frame cannot claim the newly published result.
    assert_eq!(lib.detail_news_receipt(&state, B), Ok(None));
    next_frame();
    assert!(lib.detail_news_current_posts(&state, B).is_empty());
    assert_eq!(lib.detail_news_receipt(&state, B), Ok(Some(0)));
    assert_eq!(lib.detail_news_receipt(&state, A), Ok(None)); // only B observed this frame
    assert_eq!(lib.detail_news_current_posts(&state, A)[0].2.gid, "old-a");
    assert_eq!(lib.detail_news_receipt(&state, A), Ok(Some(1)));
    *old_a.lock().unwrap() = EventState::exhausted();
    assert_eq!(lib.detail_news_receipt(&state, A), Ok(None)); // replacement during projection
    next_frame();
    assert!(lib.detail_news_current_posts(&state, A).is_empty());
    assert_eq!(lib.detail_news_receipt(&state, A), Err(()));
    *old_a.lock().unwrap() = EventState::ready(vec![sample_news_event("ready-a", "Before offline", now)]);
    next_frame();
    assert_eq!(lib.detail_news_current_posts(&state, A)[0].2.gid, "ready-a");
    state.link = client::Link::Offline;
    assert!(lib.detail_news_current_posts(&state, A).is_empty());
    assert_eq!(lib.detail_news_receipt(&state, A), Err(()));
    assert!(lib.events.is_empty());
    assert!(ctx.data(|d| d.get_temp::<NewsRequests>(news_requests_id())).is_none());
    assert!(lib.detail_news_current_posts(&state, B).is_empty());
    assert!(lib.events.is_empty());
    assert_eq!(sink.lock().unwrap().len(), 2);

    // Detached old publication cannot reappear on same-account reconnect.
    *old_a.lock().unwrap() = EventState::ready(vec![sample_news_event("late-old-a", "Detached", now)]);
    state.link = client::Link::Online;
    next_frame();
    assert!(lib.detail_news_current_posts(&state, A).is_empty());
    assert_eq!(lib.detail_news_receipt(&state, A), Ok(None));
    assert!(!Arc::ptr_eq(&old_a, &lib.events[&A]));
    assert!(lib.frame_reader_gid(&ctx, A, 0).is_none());
    lib.flush_news_requests(state.steam_id, &state.country);
    assert_eq!(sink.lock().unwrap().len(), 3);
    next_frame();
    assert!(lib.detail_news_current_posts(&state, A).is_empty());
    assert_eq!(lib.detail_news_receipt(&state, A), Ok(None));
}

#[test]
fn w52_open_news_article_discriminates_failures_and_retries_exact_generation() {
    let now = Instant::now();
    let mut state = EventState::default();
    let original = state.begin().unwrap();
    state.finish(original, Some(EventRead { events: vec![sample_news_event("known", "Original", 100)],
        verified: true, ..Default::default() }), now, 0);
    let gid = "known";
    assert_eq!(state.open_article_read(gid).phase, OpenArticlePhase::Ready);
    assert_eq!(state.open_article_read("other").phase, OpenArticlePhase::Missing);
    assert_eq!(EventState::default().open_article_read(gid).phase, OpenArticlePhase::Stale);
    // Expired authority retains a target witness, not a publishable body.
    state.advance(now + NEWS_TTL + Duration::from_secs(1), 0);
    assert_eq!(state.open_article_read(gid).phase, OpenArticlePhase::Queued);
    assert!(state.open_article_read(gid).article.is_none());
    let mut exhausted = 0;
    for attempt in 1..=MAX_NEWS_ATTEMPTS {
        let request = state.begin().unwrap();
        assert_eq!(request.attempt, attempt);
        assert_eq!(state.open_article_read(gid).phase, OpenArticlePhase::InFlight);
        assert!(!state.retry_open_article(gid, request.generation));
        state.finish(request, None, now, 0);
        if attempt < MAX_NEWS_ATTEMPTS {
            assert_eq!(state.open_article_read(gid).phase, OpenArticlePhase::AutomaticRetry);
            assert!(!state.retry_open_article(gid, request.generation));
            state.advance(now + Duration::from_secs(16), 0);
        } else { exhausted = request.generation; }
    }
    assert_eq!(state.open_article_read(gid).retry_generation(), Some(exhausted));
    assert!(state.open_article_read(gid).article.is_none());
    // A retained target that has reached its own visibility end cannot be
    // revived merely because the app's failure budget remains exhausted.
    let mut ended = state.clone();
    ended.last.as_mut().unwrap().visibility_ends.push((gid.to_owned(), 30));
    ended.advance(now, 30);
    assert_eq!(ended.open_article_read(gid).phase, OpenArticlePhase::Missing);
    assert!(!ended.retry_open_article(gid, exhausted));
    assert!(!state.retry_open_article("other", exhausted));
    assert!(!state.retry_open_article(gid, exhausted.wrapping_add(1)));
    assert!(state.retry_open_article(gid, exhausted));
    assert!(!state.retry_open_article(gid, exhausted));
    let retry = state.begin().unwrap();
    assert_eq!(retry.attempt, 1);
    assert_ne!(retry.generation, exhausted);
    state.finish(NewsRequest { attempt: MAX_NEWS_ATTEMPTS, generation: exhausted },
        Some(EventRead { events: vec![sample_news_event(gid, "Stale", 100)], verified: true, ..Default::default() }), now, 0);
    assert_eq!(state.open_article_read(gid).phase, OpenArticlePhase::InFlight);
    state.finish(retry, Some(EventRead { events: vec![sample_news_event("other", "Other", 101),
        sample_news_event(gid, "Fresh", 102)], verified: true, ..Default::default() }), now, 0);
    let (index, event) = state.open_article_read(gid).article.unwrap();
    assert_eq!((index, event.title.as_str()), (1, "Fresh"));
    for items in [vec![], vec![sample_news_event(gid, "A", 100), sample_news_event(gid, "B", 101)]] {
        let removed = EventState::ready(items);
        assert_eq!(removed.open_article_read(gid).phase, OpenArticlePhase::Missing);
        assert!(removed.open_article_read(gid).retry_generation().is_none());
    }
}

#[test]
fn w52_localized_open_article_waits_for_a_unique_verified_gid() {
    let mut slot = EventState::default();
    assert_eq!(slot.open_article_read("exact").phase, OpenArticlePhase::Stale);
    assert_eq!(slot.localized_open_article_read("exact").phase, OpenArticlePhase::Queued);
    let request = slot.begin().unwrap();
    let reading = slot.localized_open_article_read("exact");
    assert_eq!(reading.phase, OpenArticlePhase::InFlight);
    assert!(reading.article.is_none() && reading.retry_generation().is_none());
    let fixture = |gid| sample_news_event(gid, "Localized fixture", 900);
    let read = |events| EventRead { events, verified: true, ..Default::default() };
    let now = Instant::now();
    let mut duplicate = slot.clone();
    duplicate.finish(request, Some(read(vec![fixture("exact"), fixture("exact")])), now, 900);
    assert_eq!(duplicate.localized_open_article_read("exact").phase, OpenArticlePhase::Missing);
    let mut withdrawn = slot.clone();
    withdrawn.finish(request, Some(read(vec![fixture("replacement")])), now, 900);
    assert_eq!(withdrawn.localized_open_article_read("exact").phase, OpenArticlePhase::Missing);
    slot.finish(request, Some(read(vec![fixture("replacement"), fixture("exact")])), now, 900);
    let reading = slot.localized_open_article_read("exact");
    assert_eq!(reading.phase, OpenArticlePhase::Ready);
    assert_eq!(reading.article.map(|(ordinal, event)| (ordinal, event.gid)), Some((1, "exact".into())));
}

#[test]
fn w52_open_news_article_retry_does_not_touch_unrelated_or_stale_slots() {
    let ctx = egui::Context::default();
    let mut lib = Library { egui: Some(ctx.clone()), ..Default::default() };
    lib.bind_news_language(i18n::language().steam_name());
    let mut state = client::State::default();
    state.phase = client::state::Phase::LoggedIn;
    state.account = "fixture".into();
    state.steam_id = 76561198000000001;
    state.country = "FR".into();
    state.link = client::Link::Online;
    ctx.data_mut(|d| d.insert_temp(news_scope_id(), (state.steam_id, "FR".to_owned())));
    let mut failed = EventState::ready(vec![sample_news_event("gid", "Fixture", 100)]);
    failed.phase = EventPhase::Failed { attempt: MAX_NEWS_ATTEMPTS, generation: 900, retry_at: None };
    lib.events.insert(11, Arc::new(Mutex::new(failed.clone())));
    lib.events.insert(12, Arc::new(Mutex::new(EventState::exhausted())));
    assert_eq!(lib.read_open_news_article(&state, 11, "gid").retry_generation(), Some(900));
    assert_eq!(lib.read_open_news_article(&state, 12, "gid").phase, OpenArticlePhase::Stale);
    assert_eq!(lib.read_open_news_article(&state, 13, "gid").phase, OpenArticlePhase::Stale);
    assert!(!lib.events.contains_key(&13));
    assert!(!lib.retry_open_news_article(&state, 12, "gid", 900));
    assert!(!lib.retry_open_news_article(&state, 11, "wrong", 900));
    state.steam_id += 1;
    assert!(!lib.retry_open_news_article(&state, 11, "gid", 900));
    state.steam_id -= 1;
    state.country = "US".into();
    assert!(!lib.retry_open_news_article(&state, 11, "gid", 900));
    state.country = "FR".into();
    assert!(lib.retry_open_news_article(&state, 11, "gid", 900));
    assert!(!lib.retry_open_news_article(&state, 11, "gid", 900));
    assert!(lib.events[&12].lock().unwrap().retryable());
    let queued = ctx.data(|d| d.get_temp::<NewsRequests>(news_requests_id())).unwrap();
    assert_eq!(queued.events.len(), 1);
    assert_eq!(queued.events[0].0, 11);
    assert!(Arc::ptr_eq(&queued.events[0].1, &lib.events[&11]));
}

#[cfg(test)]
impl Library {
    pub(crate) fn m36v_news_locale_fixture(ctx: &egui::Context, state: &client::State) -> Self {
        let mut lib = Self { egui: Some(ctx.clone()), ..Default::default() };
        lib.bind_news_language(i18n::language().steam_name());
        ctx.data_mut(|d| d.insert_temp(news_scope_id(), (state.steam_id, news_country(&state.country).to_owned())));
        let unix = news_unix_now();
        let mut exact = sample_news_event("exact", "Original synthetic article", unix);
        exact.summary = "Original synthetic body".into();
        lib.events.insert(11, Arc::new(Mutex::new(EventState::ready(vec![
            sample_news_event("ordinal-zero", "Synthetic ordinal zero", unix),
            sample_news_event("ordinal-one", "Synthetic ordinal one", unix),
            exact,
        ]))));
        lib
    }

    // Simulate only the admitted queue/worker phase transitions with no runtime
    // or network. The same slot and begin/finish/advance production methods
    // produce real failure generations; the synthetic sink consumes only it.
    pub(crate) fn m36v_test_news_queue(&self) -> Vec<AppId> {
        self.egui.as_ref().and_then(|ctx| ctx.data(|d| d.get_temp::<NewsRequests>(news_requests_id())))
            .map_or_else(Vec::new, |jobs| jobs.events.iter().map(|(app, _)| *app).collect())
    }

    pub(crate) fn m36v_test_news_fail(&mut self, app: AppId) -> u64 {
        let slot = self.events.get(&app).unwrap().clone();
        self.egui.as_ref().unwrap().data_mut(|d| {
            let jobs = d.get_temp_mut_or_default::<NewsRequests>(news_requests_id());
            jobs.events.retain(|(id, queued)| !(*id == app && Arc::ptr_eq(queued, &slot)));
        });
        let mut current = slot.lock().unwrap();
        let now = Instant::now();
        let mut generation = 0;
        for attempt in 1..=MAX_NEWS_ATTEMPTS {
            let request = current.begin().unwrap();
            assert_eq!(request.attempt, attempt);
            generation = request.generation;
            current.finish(request, None, now, news_unix_now());
            if attempt < MAX_NEWS_ATTEMPTS {
                assert!(current.advance(now + Duration::from_secs(16), news_unix_now()));
            }
        }
        assert!(current.last.is_none() && current.retryable());
        generation
    }

    pub(crate) fn m36v_test_news_finish(&mut self, app: AppId, mode: u8) {
        let slot = self.events.get(&app).unwrap().clone();
        self.egui.as_ref().unwrap().data_mut(|d| {
            let jobs = d.get_temp_mut_or_default::<NewsRequests>(news_requests_id());
            jobs.events.retain(|(id, queued)| !(*id == app && Arc::ptr_eq(queued, &slot)));
        });
        let unix = news_unix_now();
        // The same ordinal now points at a different event; only exact GID
        // in the current app can release its body. A peer app cannot do so.
        self.events.insert(12, Arc::new(Mutex::new(EventState::ready(vec![
            sample_news_event("exact", "Wrong app synthetic article", unix),
        ]))));
        let events = match mode {
            0 => {
                let mut exact = sample_news_event("exact", "Localized synthetic article", unix);
                exact.summary = "Localized synthetic body".into();
                vec![exact, sample_news_event("other", "Synthetic middle", unix),
                     sample_news_event("replacement", "Wrong ordinal synthetic", unix)]
            }
            1 => vec![],
            2 => vec![sample_news_event("replacement", "Missing exact synthetic", unix)],
            _ => vec![sample_news_event("exact", "Duplicate A", unix),
                      sample_news_event("exact", "Duplicate B", unix)],
        };
        let mut current = slot.lock().unwrap();
        let request = current.begin().unwrap();
        current.finish(request, Some(EventRead { events, verified: true, ..Default::default() }), Instant::now(), unix);
    }
}

#[test]
fn w53_m36v_cold_locale_retry_requires_exact_live_admission_and_terminal_slot_generation() {
    let ctx = egui::Context::default();
    let mut state = client::State::default();
    state.apply(&client::Event::LoggedIn { steam_id: 76561198000000001, account: "fixture".into() });
    state.apply(&client::Event::LaunchEpoch { owner: 76561198000000001, epoch: 9 });
    state.apply(&client::Event::Link(client::Link::Online));
    state.country = "FR".into();
    let language = i18n::language().steam_name();
    let mut lib = Library::m36v_news_locale_fixture(&ctx, &state);
    let opposite = if language == "english" { "french" } else { "english" };
    lib.bind_news_language(opposite);
    let visit = egui::Id::new("current-locale-visit");
    let wrong_visit = egui::Id::new("retired-locale-visit");
    let stranger = Arc::new(());
    assert_eq!(lib.read_localized_open_news_article(&state, 11, "exact", visit, &stranger).phase, OpenArticlePhase::Stale);
    assert!(!lib.retry_localized_open_news_article(&state, 11, "exact", visit, &stranger, 1));
    assert!(lib.begin_open_news_locale(&state, 11, "exact", visit, opposite).is_none());
    let ticket = lib.begin_open_news_locale(&state, 11, "exact", visit, language).unwrap();
    assert_eq!(lib.m36v_test_news_queue(), vec![11]);
    let read = lib.read_localized_open_news_article(&state, 11, "exact", visit, &ticket);
    assert_eq!(read.phase, OpenArticlePhase::Queued);
    assert!(read.article.is_none() && read.retry_generation().is_none());
    // Real in-flight/backoff states must not offer or spend a retry.
    let slot = lib.events[&11].clone();
    let now = Instant::now();
    let request = slot.lock().unwrap().begin().unwrap();
    assert_eq!(lib.read_localized_open_news_article(&state, 11, "exact", visit, &ticket).phase, OpenArticlePhase::InFlight);
    assert!(!lib.retry_localized_open_news_article(&state, 11, "exact", visit, &ticket, request.generation));
    slot.lock().unwrap().finish(request, None, now, news_unix_now());
    assert_eq!(lib.read_localized_open_news_article(&state, 11, "exact", visit, &ticket).phase, OpenArticlePhase::AutomaticRetry);
    assert!(!lib.retry_localized_open_news_article(&state, 11, "exact", visit, &ticket, request.generation));
    let generation = {
        let mut current = slot.lock().unwrap();
        let mut last_generation = request.generation;
        for attempt in 2..=MAX_NEWS_ATTEMPTS {
            assert!(current.advance(now + Duration::from_secs(16), news_unix_now()));
            let next = current.begin().unwrap();
            assert_eq!(next.attempt, attempt);
            last_generation = next.generation;
            current.finish(next, None, now, news_unix_now());
        }
        last_generation
    };
    ctx.data_mut(|d| d.get_temp_mut_or_default::<NewsRequests>(news_requests_id()).events.clear());
    let read = lib.read_localized_open_news_article(&state, 11, "exact", visit, &ticket);
    assert_eq!(read.phase, OpenArticlePhase::ColdExhausted(Some(generation)));
    assert!(read.article.is_none());
    assert_eq!(read.retry_generation(), Some(generation));
    assert_eq!(lib.read_open_news_article(&state, 11, "exact").phase, OpenArticlePhase::Stale);
    assert!(!lib.retry_open_news_article(&state, 11, "exact", generation));
    assert!(!lib.retry_localized_open_news_article(&state, 11, "exact", wrong_visit, &ticket, generation));
    assert!(!lib.retry_localized_open_news_article(&state, 11, "other", visit, &ticket, generation));
    assert!(!lib.retry_localized_open_news_article(&state, 12, "exact", visit, &ticket, generation));
    assert!(!lib.retry_localized_open_news_article(&state, 11, "exact", visit, &ticket, request.generation));
    assert!(!lib.retry_localized_open_news_article(&state, 11, "exact", visit, &stranger, generation));
    state.launch_epoch += 1;
    assert!(!lib.retry_localized_open_news_article(&state, 11, "exact", visit, &ticket, generation));
    state.launch_epoch -= 1;
    state.steam_id += 1;
    assert!(!lib.retry_localized_open_news_article(&state, 11, "exact", visit, &ticket, generation));
    state.steam_id -= 1;
    state.country = "US".into();
    assert!(!lib.retry_localized_open_news_article(&state, 11, "exact", visit, &ticket, generation));
    state.country = "FR".into();
    state.link = client::Link::Offline;
    assert!(!lib.retry_localized_open_news_article(&state, 11, "exact", visit, &ticket, generation));
    state.link = client::Link::Online;
    assert!(lib.m36v_test_news_queue().is_empty());
    assert!(lib.retry_localized_open_news_article(&state, 11, "exact", visit, &ticket, generation));
    assert!(!lib.retry_localized_open_news_article(&state, 11, "exact", visit, &ticket, generation));
    assert_eq!(lib.m36v_test_news_queue(), vec![11]);
    assert!(matches!(slot.lock().unwrap().phase, EventPhase::Queued(1)));
    let second = lib.m36v_test_news_fail(11);
    let read = lib.read_localized_open_news_article(&state, 11, "exact", visit, &ticket);
    assert_eq!(read.phase, OpenArticlePhase::ColdExhausted(None));
    assert!(read.article.is_none() && read.retry_generation().is_none());
    assert!(!lib.retry_localized_open_news_article(&state, 11, "exact", visit, &ticket, second));
    assert!(lib.m36v_test_news_queue().is_empty());
    let replacement = Arc::new(Mutex::new(slot.lock().unwrap().clone()));
    lib.events.insert(11, replacement);
    assert_eq!(lib.read_localized_open_news_article(&state, 11, "exact", visit, &ticket).phase, OpenArticlePhase::Stale);
    assert!(!lib.retry_localized_open_news_article(&state, 11, "exact", visit, &ticket, second));
    lib.bind_news_language(opposite);
    lib.bind_news_language(language);
    assert_eq!(lib.read_localized_open_news_article(&state, 11, "exact", visit, &ticket).phase, OpenArticlePhase::Stale);
    assert!(!lib.retry_localized_open_news_article(&state, 11, "exact", visit, &ticket, generation));
}

#[test]
fn w53_m36v_cold_locale_retry_only_releases_unique_verified_current_gid() {
    let ctx = egui::Context::default();
    let mut state = client::State::default();
    state.apply(&client::Event::LoggedIn { steam_id: 76561198000000001, account: "fixture".into() });
    state.apply(&client::Event::LaunchEpoch { owner: 76561198000000001, epoch: 9 });
    state.apply(&client::Event::Link(client::Link::Online));
    state.country = "FR".into();
    let language = i18n::language().steam_name();
    let opposite = if language == "english" { "french" } else { "english" };
    for mode in 0..4 {
        let mut lib = Library::m36v_news_locale_fixture(&ctx, &state);
        lib.bind_news_language(opposite);
        let visit = egui::Id::new(("locale-fixture", mode));
        let ticket = lib.begin_open_news_locale(&state, 11, "exact", visit, language).unwrap();
        let generation = lib.m36v_test_news_fail(11);
        assert!(lib.retry_localized_open_news_article(&state, 11, "exact", visit, &ticket, generation));
        assert_eq!(lib.m36v_test_news_queue(), vec![11]);
        lib.m36v_test_news_finish(11, mode);
        let read = lib.read_localized_open_news_article(&state, 11, "exact", visit, &ticket);
        assert!(read.retry_generation().is_none());
        if mode == 0 {
            let (ordinal, article) = read.article.expect("verified exact GID, never old ordinal or other app");
            assert_eq!((ordinal, article.gid.as_str(), article.title.as_str()),
                (0, "exact", "Localized synthetic article"));
        } else {
            assert_eq!(read.phase, OpenArticlePhase::Missing);
            assert!(read.article.is_none());
        }
        assert!(!lib.retry_localized_open_news_article(&state, 11, "exact", visit, &ticket, generation));
        assert!(lib.m36v_test_news_queue().is_empty());
        let weak = Arc::downgrade(&ticket);
        drop(ticket);
        assert!(weak.upgrade().is_none(), "provider admission must not keep a retired visit alive");
    }
}

#[test]
fn news_prefers_live_account_country_over_us() {
    assert_eq!(news_country(" FR "), "FR");
    assert_eq!(news_country("cn"), "cn");
    assert_eq!(news_country(""), "us");
    assert_eq!(news_country("  "), "us");
}

#[test]
fn news_locale_switch_retires_pending_slots_and_reader() {
    let mut lib = Library::default();
    lib.bind_news_language("french");
    let old = EventsSlot::default();
    lib.events.insert(3, old.clone());
    lib.reader = Some(Reader { app: 3, index: 1 });
    lib.bind_news_language("french");
    assert!(lib.reader.is_some() && Arc::ptr_eq(&lib.events[&3], &old));
    lib.bind_news_language("schinese");
    assert!(lib.reader.is_none() && lib.events.is_empty());
    let zh = EventsSlot::default();
    lib.events.insert(3, zh.clone());
    *old.lock().unwrap() = EventState::ready(vec![]);
    assert!(matches!(lib.events[&3].lock().unwrap().phase, EventPhase::Queued(1)));
    lib.bind_news_language("french");
    lib.events.insert(3, EventsSlot::default());
    *zh.lock().unwrap() = EventState::ready(vec![]);
    assert!(matches!(lib.events[&3].lock().unwrap().phase, EventPhase::Queued(1)));
}

#[test]
fn w52_news_scope_roundtrip_retires_frame_witness_even_without_event_slots() {
    let ctx = egui::Context::default();
    let mut lib = Library { egui: Some(ctx.clone()), ..Default::default() };
    lib.bind_news_language("french");
    let frame = ctx.cumulative_frame_nr();
    let mut reads = NewsFrameReads { frame, language: "french", ..Default::default() };
    reads.remember(42, EventState::ready(vec![sample_news_event("41", "Old title", 100)]));
    ctx.data_mut(|d| d.insert_temp(news_reads_id(), reads));
    assert_eq!(lib.frame_reader_gid(&ctx, 42, 0).as_deref(), Some("41"));
    assert!(lib.events.is_empty(), "frame data may outlive an evicted slot");
    lib.bind_news_language("schinese");
    lib.bind_news_language("french");
    assert_eq!(lib.frame_reader_gid(&ctx, 42, 0), None);
    // A failing or delayed first publication cannot authorize an old title.
    let same_gid = EventState::ready(vec![sample_news_event("41", "New title", 101)]);
    let mut reads = NewsFrameReads { frame, language: "french", ..Default::default() };
    reads.remember(42, same_gid);
    ctx.data_mut(|d| d.insert_temp(news_reads_id(), reads));
    assert_eq!(lib.frame_reader_gid(&ctx, 42, 0).as_deref(), Some("41"));
}

#[test]
fn w52_news_bad_rtime32_is_unknown_not_a_future_rank_or_epoch_date() {
    let events = vec![
        sample_news_event("1", "Same title", u64::MAX),
        sample_news_event("2", "Same title", 100),
        sample_news_event("3", "Same title", u64::from(u32::MAX)),
        sample_news_event("4", "Unknown", 0),
    ];
    let state = EventState::ready(events);
    let rows = state.current().unwrap();
    assert_eq!(rows.iter().map(|e| e.time).collect::<Vec<_>>(), vec![0, 100, u64::from(u32::MAX), 0]);
    assert_eq!(rows.iter().map(|e| e.gid.as_str()).collect::<Vec<_>>(), vec!["1", "2", "3", "4"]);
    assert_eq!(unique_reader_index(&rows, "1"), Some(0), "body and GID are not lost");
    assert_eq!(event_date(0), "—");
    assert_eq!(event_date(u64::MAX), "—");
    assert_eq!(event_date(100), date(100));
}

#[test]
fn news_reader_tracks_page_changes_but_allows_other_titles() {
    let mut lib = Library::default();
    lib.selected = Some(10);
    lib.sync_reader_selection();
    lib.reader = Some(Reader { app: 20, index: 2 });
    lib.sync_reader_selection();
    assert_eq!(lib.reader.as_ref().map(|r| r.app), Some(20));
    lib.selected = Some(30);
    lib.sync_reader_selection();
    assert!(lib.reader.is_none());
    assert_eq!(display_title("  ", "更新"), "更新");
    assert_eq!(display_title("  Patch  ", "Update"), "Patch");
}

#[cfg(test)]
fn sample_news_event(gid: &str, title: &str, time: u64) -> GameEvent {
    GameEvent {
        gid: gid.to_owned(),
        title: title.to_owned(),
        kind: EventKind::MajorUpdate,
        time,
        capsule: None,
        header: None,
        body: Vec::new(),
        summary: String::new(),
        votes_up: 0,
        comments: 0,
    }
}

#[test]
fn library_news_tick_flushes_detail_requests_when_online_and_deduplicates() {
    use extensions::Extension;

    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let egui_ctx = egui::Context::default();
    let sink: TestNewsFlushSink = Arc::new(Mutex::new(Vec::new()));
    egui_ctx.data_mut(|d| d.insert_temp(test_news_flush_sink_id(), sink.clone()));

    let mut lib = Library {
        rt: Some(rt.handle().clone()),
        egui: Some(egui_ctx.clone()),
        ..Default::default()
    };

    // Game Mode queues single-app Detail news without ever rendering Desktop reader().
    let (posts, loading) = lib.detail_news_posts(553420);
    assert!(posts.is_empty() && loading);
    // Repeated reads for the same app while in-flight must not duplicate queued jobs.
    let (posts2, loading2) = lib.whats_new_posts(&[553420]);
    assert!(posts2.is_empty() && loading2);

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let client = client::Client::from_sender(tx);
    let local = local::LocalState::default();
    let theme = Theme::default();
    let mut registry = extensions::Registry::default();
    let mut actions = Vec::new();

    // Signed out, demo, and offline sessions must not flush network news jobs.
    let mut state = client::State::default();
    {
        let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        lib.tick(&mut ctx);
    }
    assert!(sink.lock().unwrap().is_empty(), "signed-out tick must not flush");

    state.phase = client::state::Phase::LoggedIn;
    state.steam_id = 76561198000000001;
    state.account = "demo".into();
    state.country = "CN".into();
    state.link = client::Link::Online;
    {
        let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        lib.tick(&mut ctx);
    }
    assert!(sink.lock().unwrap().is_empty(), "demo tick must not flush");

    state.account = "player".into();
    state.link = client::Link::Offline;
    {
        let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        lib.tick(&mut ctx);
    }
    assert!(sink.lock().unwrap().is_empty(), "offline tick must not flush");

    // Once signed in and online, Library::tick flushes the queued single-app Detail job once.
    state.link = client::Link::Online;
    {
        let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        lib.tick(&mut ctx);
    }
    {
        let batches = sink.lock().unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].account, state.steam_id);
        assert_eq!(batches[0].country, "CN");
        assert_eq!(batches[0].language, i18n::language().steam_name());
        assert_eq!(batches[0].events.len(), 1);
        assert_eq!(batches[0].events[0].0, 553420);
        assert!(batches[0].players.is_empty());
    }

    // Subsequent ticks must not re-flush or duplicate in-flight jobs.
    {
        let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        lib.tick(&mut ctx);
    }
    assert_eq!(sink.lock().unwrap().len(), 1);

    // Switching accounts clears cached slots without flushing stale jobs.
    state.steam_id = 76561198000000002;
    {
        let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        lib.tick(&mut ctx);
    }
    assert!(lib.events.is_empty());
    assert_eq!(sink.lock().unwrap().len(), 1);
}

#[test]
fn library_news_detail_lifts_age_cutoff_while_home_whats_new_preserves_it() {
    use extensions::Extension;

    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let egui_ctx = egui::Context::default();
    let sink: TestNewsFlushSink = Arc::new(Mutex::new(Vec::new()));
    egui_ctx.data_mut(|d| d.insert_temp(test_news_flush_sink_id(), sink.clone()));

    let mut lib = Library {
        rt: Some(rt.handle().clone()),
        egui: Some(egui_ctx),
        ..Default::default()
    };

    let _ = lib.detail_news_posts(553420);
    let _ = lib.detail_news_posts(440);

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let client = client::Client::from_sender(tx);
    let mut state = client::State::default();
    state.phase = client::state::Phase::LoggedIn;
    state.steam_id = 76561198000000009;
    state.account = "player".into();
    state.country = "US".into();
    state.link = client::Link::Online;
    let local = local::LocalState::default();
    let theme = Theme::default();
    let mut registry = extensions::Registry::default();
    let mut actions = Vec::new();
    {
        let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        lib.tick(&mut ctx);
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1_800_000_000);
    let old_time = now.saturating_sub(400 * 86_400);
    let fresh_time = now.saturating_sub(3_600);

    let batches = sink.lock().unwrap();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].events.len(), 2);
    for (app_id, slot) in &batches[0].events {
        let items = if *app_id == 553420 {
            vec![sample_news_event("gid-tunic-old", "Anniversary Update", old_time)]
        } else {
            vec![
                sample_news_event("gid-tf2-fresh", "Recent Patch", fresh_time),
                sample_news_event("gid-tf2-old", "Legacy Update", old_time),
            ]
        };
        *slot.lock().unwrap() = EventState::ready(items);
    }
    drop(batches);

    // Single-app Detail queries retain announcements older than 45 days.
    let (detail_posts, detail_loading) = lib.detail_news_posts(553420);
    assert!(!detail_loading);
    assert_eq!(detail_posts.len(), 1);
    assert_eq!(detail_posts[0].2.gid, "gid-tunic-old");

    // The compatibility What's New alias is Home even for one candidate.
    // The explicit Detail path above still retains the old announcement.
    let (single_posts, single_loading) = lib.whats_new_posts(&[553420]);
    assert!(!single_loading);
    assert!(single_posts.is_empty());
    let (fresh_single, fresh_loading) = lib.whats_new_posts(&[440]);
    assert!(!fresh_loading);
    assert_eq!(fresh_single.len(), 1);
    assert_eq!(fresh_single[0].2.gid, "gid-tf2-fresh");

    // Multi-app What's New home feed still enforces the 45-day DEFAULT_MAX_AGE_SECS cutoff.
    let (home_posts, home_loading) = lib.whats_new_posts(&[553420, 440]);
    assert!(!home_loading);
    assert_eq!(home_posts.len(), 1);
    assert_eq!(home_posts[0].0, 440);
    assert_eq!(home_posts[0].2.gid, "gid-tf2-fresh");

    // Home explicitly preserves the 45-day cutoff even for one app.
    let (desktop_home, desktop_loading) = lib.home_whats_new_posts(&[553420]);
    assert!(!desktop_loading);
    assert!(desktop_home.is_empty());
}

#[test]
fn w53_news_offline_switch_retires_scope_and_cross_account_cache() {
    let ctx = egui::Context::default();
    let language = i18n::language().steam_name();
    let mut lib = Library { egui: Some(ctx.clone()), ..Default::default() };
    lib.bind_news_language(language);

    let mut state = client::State::default();
    state.phase = client::state::Phase::LoggedIn;
    state.account = "player_a".into();
    state.steam_id = 76561198000000101;
    state.country = "US".into();
    state.link = client::Link::Online;
    ctx.data_mut(|d| d.insert_temp(news_scope_id(), (state.steam_id, "US".to_owned())));

    let now = news_unix_now();
    lib.events.insert(553420, Arc::new(Mutex::new(EventState::ready(vec![
        sample_news_event("gid-a", "Account A News", now),
    ]))));
    lib.players.insert(553420, (Instant::now(), Arc::new(Mutex::new(Some(4321)))));
    lib.reader = Some(Reader { app: 553420, index: 0 });
    ctx.data_mut(|d| d.insert_temp(reader_anchor_id(), (553420u32, 0usize, "gid-a".to_owned())));

    assert!(lib.live_news_scope(&state));
    assert_eq!(lib.events(553420).unwrap()[0].gid, "gid-a");
    assert_eq!(lib.current_players(553420), Some(4321));
    // Switching to another app while pending must never inherit the previous app's player count or news.
    assert_eq!(lib.current_players(440), None);
    assert_eq!(lib.current_players(0), None);
    assert!(lib.events(440).is_none());
    let (valid, _, _, _, articles, _) = lib.home_news_observation(&state, None);
    assert!(valid && articles.iter().any(|(app, _, gid)| *app == 553420 && gid == "gid-a"));

    // Transitioning offline immediately invalidates live scope and Home observation.
    state.link = client::Link::Offline;
    assert!(!lib.live_news_scope(&state));
    assert_eq!(lib.home_news_observation(&state, Some((553420, "old"))), (false, false, false, false, vec![], false));

    // Retiring the active scope clears cached news, player counts, reader, and pending requests
    // so an offline or switched account cannot observe Account A's cached data.
    lib.retire_active_news_scope();
    assert!(lib.reader.is_none());
    assert!(lib.events.is_empty());
    assert!(lib.players.is_empty());
    assert!(ctx.data(|d| d.get_temp::<(u64, String)>(news_scope_id())).is_none());
    assert!(ctx.data(|d| d.get_temp::<NewsFrameReads>(news_reads_id())).is_none());
    assert!(ctx.data(|d| d.get_temp::<(AppId, usize, String)>(reader_anchor_id())).is_none());
    assert!(ctx.data(|d| d.get_temp::<NewsRequests>(news_requests_id())).is_none());

    // Account B offline sees no leaked events or player count from Account A.
    state.account = "player_b".into();
    state.steam_id = 76561198000000202;
    assert!(!lib.live_news_scope(&state));
    assert!(lib.events(553420).is_none());
    assert_eq!(lib.current_players(553420), None);
}
