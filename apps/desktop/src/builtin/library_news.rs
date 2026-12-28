//! Game updates feed and the in-app post reader (no browser).

use super::Library;
use egui::{Align, Align2, Color32, CornerRadius, Layout, Margin, Rect, Sense, Stroke, Ui, vec2};
use extensions::Ctx;
use i18n::t;
use model::AppId;
use std::sync::{Arc, Mutex};
use store::events::{EventKind, GameEvent};
use ui::{Theme, icons, widgets as w};

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const MAX_NEWS_IN_FLIGHT: usize = 4;
const MAX_NEWS_ATTEMPTS: u8 = 4;
const NEWS_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub enum EventState {
    Queued(u8),
    InFlight(u8),
    Ready(Arc<Vec<GameEvent>>),
    Failed { attempt: u8, retry_at: Option<Instant> },
}

impl Default for EventState {
    fn default() -> Self { Self::Queued(1) }
}

impl EventState {
    fn begin(&mut self) -> Option<u8> {
        let Self::Queued(attempt) = self else { return None };
        let attempt = *attempt;
        *self = Self::InFlight(attempt);
        Some(attempt)
    }

    fn finish(&mut self, attempt: u8, result: Option<Vec<GameEvent>>, now: Instant) {
        if !matches!(self, Self::InFlight(active) if *active == attempt) { return; }
        *self = match result {
            Some(events) => Self::Ready(Arc::new(events)),
            None => Self::Failed {
                attempt,
                retry_at: (attempt < MAX_NEWS_ATTEMPTS).then(|| {
                    now + Duration::from_secs(match attempt { 1 => 2, 2 => 5, _ => 15 })
                }),
            },
        };
    }

    fn due_retry(&mut self, now: Instant) -> bool {
        if let Self::Failed { attempt, retry_at: Some(at) } = self
            && now >= *at && *attempt < MAX_NEWS_ATTEMPTS
        {
            *self = Self::Queued(*attempt + 1);
            return true;
        }
        false
    }

    fn failed(&self) -> bool { matches!(self, Self::Failed { .. }) }

    fn retryable(&self) -> bool { matches!(self, Self::Failed { retry_at: None, .. }) }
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

#[derive(Clone, Default)]
struct NewsFrameReads {
    frame: u64,
    scope: Option<(u64, String)>,
    language: &'static str,
    rows: Vec<(AppId, EventState)>,
}
fn news_reads_id() -> egui::Id { egui::Id::unique("aurora.library.news.frame-reads") }
fn news_limit_id() -> egui::Id { egui::Id::unique("aurora.library.news.in-flight-limit") }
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

fn display_title<'a>(title: &'a str, fallback: &'a str) -> &'a str {
    let trimmed = title.trim();
    if trimmed.is_empty() { fallback } else { trimmed }
}

impl Library {
    /// Home must preserve its recency window even when just one game supplies news.
    pub(crate) fn home_whats_new_posts(&mut self, ids: &[AppId]) -> (Vec<(AppId, usize, GameEvent)>, bool) {
        self.whats_new_posts_with_limit(ids, super::whats_new::DEFAULT_PER_APP, super::whats_new::DEFAULT_MAX_AGE_SECS)
    }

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
        // Old workers retain only their detached slot, including after A -> B -> A.
        if !self.events.is_empty() {
            self.events.clear();
            if let Some(ctx) = &self.egui {
                ctx.data_mut(|d| d.get_temp_mut_or_default::<NewsRequests>(news_requests_id()).events.clear());
                ctx.request_repaint();
            }
        }
    }

    /// A game's news, shared by existing callers. Only a successful API
    /// response may expose Ready(empty). Failures remain distinct for the
    /// typed UI projection; the old Option API cannot claim an empty result.
    pub(super) fn events(&mut self, id: AppId) -> Option<Arc<Vec<GameEvent>>> {
        let observed = self.observe_news(id);
        match observed {
            EventState::Ready(events) => Some(events),
            _ => None,
        }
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

    fn observe_news(&mut self, id: AppId) -> EventState {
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
            current.due_retry(now);
            // Also queues an initially detached slot once an egui context
            // becomes available; enqueue is identity-deduplicated.
            if matches!(*current, EventState::Queued(_)) { self.queue_news(id, &slot); }
            if let EventState::Failed { retry_at: Some(at), .. } = &*current
                && let Some(ctx) = &self.egui
            {
                ctx.request_repaint_after(at.saturating_duration_since(now));
            }
            current.clone()
        } else {
            if let Some(ctx) = &self.egui { ctx.request_repaint_after(Duration::from_millis(16)); }
            EventState::InFlight(0)
        };
        if let Some(ctx) = &self.egui {
            let frame = ctx.cumulative_frame_nr();
            ctx.data_mut(|d| {
                let scope = d.get_temp::<(u64, String)>(news_scope_id());
                let reads = d.get_temp_mut_or_default::<NewsFrameReads>(news_reads_id());
                if reads.frame != frame || reads.language != language || reads.scope != scope {
                    *reads = NewsFrameReads { frame, scope, language, rows: Vec::new() };
                }
                if let Some(row) = reads.rows.iter_mut().find(|(app, _)| *app == id) {
                    row.1 = snapshot.clone();
                } else {
                    reads.rows.push((id, snapshot.clone()));
                }
            });
        }
        snapshot
    }

    fn live_news_scope(&self, state: &client::State) -> bool {
        crate::offline_ui::session_owner(state).is_some()
            && self.news_language == i18n::language().steam_name()
            && self.egui.as_ref().is_some_and(|ctx| ctx.data(|d| {
                d.get_temp::<(u64, String)>(news_scope_id()).is_some_and(|(owner, cc)|
                    owner == state.steam_id && cc.eq_ignore_ascii_case(news_country(&state.country)))
            }))
    }

    // Steam Home currently has a legacy Vec + loading bool model. Obtain the
    // exact same-frame read set (not every cached game's error) without
    // assigning a false empty feed or leaking a previous account's projection.
    // Return (scope_valid, pending, failed, exhausted, (app, index, gid)).
    pub(crate) fn home_news_observation(&self, state: &client::State) -> (bool, bool, bool, bool, Vec<(AppId, usize, String)>) {
        if !self.live_news_scope(state) { return (false, false, false, false, Vec::new()); }
        let Some(ctx) = &self.egui else { return (false, false, false, false, Vec::new()); };
        let reads = ctx.data(|d| d.get_temp::<NewsFrameReads>(news_reads_id()));
        let Some(reads) = reads.filter(|reads| reads.frame == ctx.cumulative_frame_nr()
            && reads.language == self.news_language
            && reads.scope.as_ref().is_some_and(|(owner, cc)|
                *owner == state.steam_id && cc.eq_ignore_ascii_case(news_country(&state.country)))) else {
            return (true, false, false, false, Vec::new());
        };
        let mut pending = false;
        let mut failed = false;
        let mut exhausted = false;
        let mut articles = Vec::new();
        for (app, read) in reads.rows {
            match read {
                EventState::Ready(events) => {
                    for (index, event) in events.iter().enumerate() {
                        // A server that repeats GIDs must not create a shared focus target.
                        if !event.gid.is_empty() && events.iter().filter(|e| e.gid == event.gid).count() == 1 {
                            articles.push((app, index, event.gid.clone()));
                        }
                    }
                }
                EventState::Failed { retry_at, .. } => {
                    failed = true;
                    exhausted |= retry_at.is_none();
                }
                _ => pending = true,
            }
        }
        (true, pending, failed, exhausted, articles)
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
        *state = EventState::Queued(1);
        drop(state);
        self.queue_news(app, &slot);
        true
    }

    /// People in the game right now (Steam's count), asked again every
    /// minute while the page is open. The last number stays meanwhile.
    pub(super) fn current_players(&mut self, id: AppId) -> Option<u32> {
        const EVERY: std::time::Duration = std::time::Duration::from_secs(60);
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
        let (Some(rt), Some(ctx)) = (self.rt.clone(), self.egui.clone()) else { return };
        let country = news_country(account_country);
        let (changed, jobs) = ctx.data_mut(|d| {
            let previous = d.get_temp::<(u64, String)>(news_scope_id());
            let changed = previous.as_ref().is_some_and(|(owner, cc)| *owner != account || !cc.eq_ignore_ascii_case(country));
            if previous.is_none() || changed { d.insert_temp(news_scope_id(), (account, country.to_owned())); }
            (changed, d.remove_temp::<NewsRequests>(news_requests_id()).unwrap_or_default())
        });
        if changed {
            self.reader = None;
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
                let result = tokio::time::timeout(NEWS_TIMEOUT, api.events(id, 12)).await;
                let items = match result {
                    Ok(Ok(items)) => Some(items),
                    _ => {
                        tracing::warn!(app_id = id, "news request failed or timed out");
                        None
                    }
                };
                out.lock().unwrap_or_else(|e| e.into_inner()).finish(attempt, items, Instant::now());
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
        let events = match self.observe_news(id) {
            EventState::Ready(events) => events,
            EventState::Failed { retry_at, .. } => {
                ui.label(w::text(t!("Unavailable"), 13.5, t.text_faint));
                if retry_at.is_none() && ui.button(t!("Retry")).clicked() {
                    self.retry_news_slot(id);
                }
                return;
            }
            _ => {
            for _ in 0..3 {
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 150.0), Sense::hover());
                w::skeleton(ui, t, r, t.corner());
                ui.add_space(10.0);
            }
            return;
            }
        };
        if events.is_empty() {
            ui.label(w::text(t!("No news for this game yet."), 13.5, t.text_faint));
            return;
        }
        for (i, e) in events.iter().enumerate() {
            ui.label(w::caption_text(&t, &date(e.time)));
            ui.add_space(4.0);
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 160.0), Sense::click());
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
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.reader = Some(Reader { app: id, index: i });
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
        }
        if !self.live_news_scope(ctx.state) {
            self.reader = None;
            return;
        }
        let Some((app, wanted)) = self.reader.as_ref().map(|r| (r.app, r.index)) else { return };
        let events = match self.observe_news(app) {
            EventState::Ready(events) => events,
            EventState::Failed { .. } => { self.reader = None; return; }
            _ => {
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) { self.reader = None; }
                return;
            }
        };
        if events.is_empty() {
            self.reader = None;
            return;
        }
        let index = wanted.min(events.len() - 1);
        if let Some(r) = &mut self.reader {
            r.index = index;
        }
        let e = &events[index];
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
                        ui.label(w::text(date(e.time), 12.0, t.text_faint));
                    });
                    ui.add(egui::Label::new(w::text_bold(display_title(&e.title, &i18n::tr_dyn(e.kind.label())), 24.0, t.accent)).wrap());
                });
                c.add_space(10.0);
                egui::ScrollArea::vertical().id_salt(("reader", app, index)).auto_shrink([false, false]).show(&mut c, |ui| {
                    let wdt = ui.available_width() - 20.0;
                    if let Some(h) = &e.header {
                        let hgt = wdt * 0.3;
                        let (r, _) = ui.allocate_exact_size(vec2(wdt, hgt), Sense::hover());
                        if !w::paint_contain(ui, r, h, Align2::CENTER_CENTER) {
                            w::skeleton(ui, t, r, t.corner_small());
                        }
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
        } else if let Some(r) = &mut self.reader {
            r.index = (index as i32 + step).max(0) as usize;
        }
    }
}

#[test]
fn news_retry_budget_distinguishes_successful_empty_and_exhausted_errors() {
    let now = Instant::now();
    let mut state = EventState::default();
    for (attempt, wait) in [(1, 2), (2, 5), (3, 15), (4, 0)] {
        assert_eq!(state.begin(), Some(attempt));
        state.finish(attempt, None, now);
        assert!(state.failed());
        if wait == 0 {
            assert!(state.retryable());
            assert!(!state.due_retry(now + Duration::from_secs(3600)));
        } else {
            assert!(!state.retryable());
            assert!(!state.due_retry(now + Duration::from_secs(wait - 1)));
            assert!(state.due_retry(now + Duration::from_secs(wait)));
        }
    }
    state = EventState::Queued(1);
    assert_eq!(state.begin(), Some(1));
    state.finish(2, Some(vec![]), now); // stale completion may not publish
    assert!(matches!(state, EventState::InFlight(1)));
    state.finish(1, Some(vec![]), now);
    assert!(matches!(state, EventState::Ready(ref events) if events.is_empty()));
    assert!(!state.due_retry(now + Duration::from_secs(3600)));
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
    lib.events.insert(11, Arc::new(Mutex::new(EventState::Ready(Arc::new(vec![])))));
    lib.events.insert(12, Arc::new(Mutex::new(EventState::Failed { attempt: MAX_NEWS_ATTEMPTS, retry_at: None })));
    // Not in the current Home query: a failed unrelated Detail must not leak.
    lib.events.insert(13, Arc::new(Mutex::new(EventState::Failed { attempt: MAX_NEWS_ATTEMPTS, retry_at: None })));
    assert!(lib.events(11).unwrap().is_empty());
    assert_eq!(lib.home_news_observation(&state), (true, false, false, false, vec![]));
    assert!(lib.events(12).is_none());
    assert_eq!(lib.home_news_observation(&state), (true, false, true, true, vec![]));
    state.steam_id += 1;
    assert!(!lib.home_news_observation(&state).0);
    assert!(!lib.retry_home_news(&state));
    state.steam_id -= 1;
    state.country = "US".into();
    assert!(!lib.retry_home_news(&state));
    state.country = "fr".into();
    assert!(lib.retry_home_news(&state));
    assert!(matches!(*lib.events[&12].lock().unwrap(), EventState::Queued(1)));
    assert!(matches!(*lib.events[&13].lock().unwrap(), EventState::Failed { .. }));
    assert!(!lib.retry_home_news(&state)); // a double click cannot queue again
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
    *old.lock().unwrap() = EventState::Ready(Arc::new(vec![]));
    assert!(matches!(*lib.events[&3].lock().unwrap(), EventState::Queued(1)));
    lib.bind_news_language("french");
    lib.events.insert(3, EventsSlot::default());
    *zh.lock().unwrap() = EventState::Ready(Arc::new(vec![]));
    assert!(matches!(*lib.events[&3].lock().unwrap(), EventState::Queued(1)));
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
        *slot.lock().unwrap() = EventState::Ready(Arc::new(items));
    }
    drop(batches);

    // Single-app Detail queries retain announcements older than 45 days.
    let (detail_posts, detail_loading) = lib.detail_news_posts(553420);
    assert!(!detail_loading);
    assert_eq!(detail_posts.len(), 1);
    assert_eq!(detail_posts[0].2.gid, "gid-tunic-old");

    let (single_posts, single_loading) = lib.whats_new_posts(&[553420]);
    assert!(!single_loading);
    assert_eq!(single_posts.len(), 1);
    assert_eq!(single_posts[0].2.gid, "gid-tunic-old");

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
