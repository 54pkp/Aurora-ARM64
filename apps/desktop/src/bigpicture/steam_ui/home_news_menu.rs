//! Home news card context. No store recommendation/server priority mutations.
use super::*;
use crate::app::SteamApp;
use crate::bigpicture::{Page, Tab};
use crate::bigpicture::focus::{Dir, Scroller};
use std::{collections::BTreeSet, io::{self, Read, Write}, path::{Path, PathBuf}, sync::Arc};

const MAX_HIDDEN: usize = 2048;
const MAX_BYTES: u64 = 512 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
struct NewsKey(AppId, String);

impl NewsKey {
    fn valid(&self) -> bool {
        self.0 != 0 && !self.1.is_empty() && self.1.len() <= 128
            && self.1.trim() == self.1 && !self.1.chars().any(char::is_control)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Hidden {
    owner: SteamId,
    entries: BTreeSet<NewsKey>,
}
impl Hidden {
    fn empty(owner: SteamId) -> Self { Self { owner, entries: BTreeSet::new() } }
    fn valid(&self, owner: SteamId) -> bool {
        owner != 0 && self.owner == owner && self.entries.len() <= MAX_HIDDEN
            && self.entries.iter().all(NewsKey::valid)
    }
    fn edited(&self, edit: &Edit) -> Option<Self> {
        let mut next = self.clone();
        match edit {
            Edit::Hide(key) if key.valid() && next.entries.len() < MAX_HIDDEN =>
                if !next.entries.insert(key.clone()) { return None; },
            Edit::RestoreAll if !next.entries.is_empty() => next.entries.clear(),
            _ => return None,
        }
        Some(next)
    }
}

fn invalid() -> io::Error { io::ErrorKind::InvalidData.into() }
fn pref_path(root: &Path, owner: SteamId) -> PathBuf {
    root.join(format!("home-news-hidden-v1-{owner}.json"))
}
fn read_hidden(root: &Path, owner: SteamId) -> io::Result<Hidden> {
    let path = pref_path(root, owner);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Hidden::empty(owner)),
        Err(e) => return Err(e),
    };
    if !meta.file_type().is_file() || meta.len() > MAX_BYTES { return Err(invalid()); }
    let mut raw = Vec::new();
    std::fs::File::open(path)?.take(MAX_BYTES + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_BYTES { return Err(invalid()); }
    let value: Hidden = serde_json::from_slice(&raw).map_err(|_| invalid())?;
    if !value.valid(owner) { return Err(invalid()); }
    Ok(value)
}

// Explicit edits only. Strict current read, atomic persist and readback;
// malformed/unreadable preferences never become an empty overwrite.
fn persist_edit(root: &Path, expected: &Hidden, edit: &Edit) -> io::Result<Hidden> {
    if !expected.valid(expected.owner) { return Err(invalid()); }
    let next = expected.edited(edit).ok_or_else(invalid)?;
    let path = pref_path(root, expected.owner);
    let lock_path = root.join(format!("home-news-hidden-v1-{}.lock", expected.owner));
    match std::fs::symlink_metadata(&lock_path) {
        Ok(meta) if !meta.file_type().is_file() => return Err(invalid()),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(lock_path)?;
    lock.try_lock().map_err(|_| io::ErrorKind::WouldBlock)?;
    if read_hidden(root, expected.owner)? != *expected { return Err(invalid()); }
    let bytes = serde_json::to_vec(&next).map_err(|_| invalid())?;
    if bytes.len() as u64 > MAX_BYTES { return Err(invalid()); }
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    std::fs::File::open(root)?.sync_all()?;
    if read_hidden(root, expected.owner)? != next { return Err(invalid()); }
    Ok(next)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Scope {
    owner: SteamId,
    login: u64,
    launch: u64,
    visit: u64,
    country: String,
    language: &'static str,
}
fn home_scope(bp: &BigPicture, app: &SteamApp) -> Option<Scope> {
    let owner = crate::offline_ui::session_owner(&app.state)?;
    let login = app.qam_identity_epochs().0;
    let launch = app.state.launch_epoch;
    if app.demo || app.exiting || login == 0 || launch == 0 || !bp.is_steam_skin()
        || bp.page() != Page::Tab(Tab::Home)
    { return None; }
    let country = match app.state.country.trim() {
        "" => "us".to_owned(), cc => cc.to_ascii_lowercase(),
    };
    Some(Scope { owner, login, launch, visit: bp.page_focus_epoch, country,
        language: i18n::language().steam_name() })
}

fn menu_allowed(bp: &BigPicture) -> bool {
    bp.steam_home_tab == HomeTab::WhatsNew && !home_covered(bp) && !home_under_drawer(bp)
        && !bp.launch_dialog && bp.shortcut_picker.is_none()
}
fn scope(bp: &BigPicture, app: &SteamApp) -> Option<Scope> {
    home_scope(bp, app).filter(|_| menu_allowed(bp))
}

fn live_matches(scope: &Scope, live: &HomeNewsLive) -> bool {
    scope.owner == live.owner && scope.login == live.login_epoch
        && scope.country == live.country && scope.language == live.language
}
fn card_key(live: &HomeNewsLive, card: &HomeNewsCard) -> Option<NewsKey> {
    let gid = verified_news_gid(live, card)?;
    if live.articles.iter().filter(|(app, _, candidate)| *app == card.app_id && candidate == gid).count() != 1 {
        return None;
    }
    let key = NewsKey(card.app_id, gid.to_owned());
    key.valid().then_some(key)
}

#[derive(Clone, PartialEq)]
struct Witness {
    key: NewsKey,
    id: Id,
    order: usize,
    index: usize,
    rect: Rect,
}
#[derive(Clone, PartialEq)]
struct MenuPaint {
    panel: Rect,
    rows: [Rect; 3],
    view: Rect,
    presentation: Id,
}
#[derive(Clone)]
struct Menu {
    card: Witness,
    selection: usize,
    opened: u64,
    painted: u64,
    paint: Option<MenuPaint>,
    page_scroll: Scroller,
    rail_scroll: Scroller,
}
#[derive(Clone)]
enum Edit { Hide(NewsKey), RestoreAll }
#[derive(Clone)]
struct PendingEdit {
    scope: Scope,
    edit: Edit,
    expected: Arc<Hidden>,
    order: Option<usize>,
}
#[derive(Clone)]
struct Preference { root: PathBuf, value: Option<Arc<Hidden>> }
// Read-only presentation belongs to the authenticated Home visit, not to
// the interactive sheet or to a locale/feed refresh. Menu State below only
// borrows a snapshot for its guarded compare-and-persist operation.
#[derive(Clone)]
struct Projection {
    session: (SteamId, u64, u64),
    visit: u64,
    prefs: Preference,
    hidden_in_feed: bool,
    retry_at: Option<f64>,
    read_frame: u64,
}
const HIDDEN_RETRY_SECONDS: f64 = 2.0;

fn projection_id(ctx: &egui::Context) -> Id { state_id(ctx).with("projection") }
fn sync_projection(ctx: &egui::Context, current: Option<&Scope>, root: PathBuf, model: &HomeModel,
    read: impl FnOnce(&Path, SteamId) -> io::Result<Hidden>) -> Option<Preference> {
    let id = projection_id(ctx);
    let Some(scope) = current else {
        ctx.data_mut(|d| d.remove::<Projection>(id));
        return None;
    };
    let session = (scope.owner, scope.login, scope.launch);
    let now = ctx.input(|i| i.time);
    let old = ctx.data(|d| d.get_temp::<Projection>(id));
    let mut projected = old.filter(|p| p.session == session && p.visit == scope.visit && p.prefs.root == root)
        .unwrap_or_else(|| Projection { session, visit: scope.visit,
            prefs: Preference { root, value: None }, hidden_in_feed: false, retry_at: Some(now), read_frame: 0 });
    if projected.retry_at.is_some_and(|due| now >= due) {
        // A failed read is unknown, not empty. Read outside the Context lock;
        // known snapshots (including a missing preference file) stay cached.
        projected.prefs.value = read(&projected.prefs.root, scope.owner).ok()
            .filter(|value| value.valid(scope.owner)).map(Arc::new);
        projected.retry_at = projected.prefs.value.is_none().then_some(now + HIDDEN_RETRY_SECONDS);
        projected.read_frame = ctx.cumulative_frame_nr();
    }
    if let Some(due) = projected.retry_at {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64((due - now).max(0.0)));
    }
    projected.hidden_in_feed = projected.prefs.value.as_ref().is_some_and(|v| model.news.iter().any(|c|
        v.entries.contains(&NewsKey(c.app_id, c.gid.clone()))));
    let prefs = projected.prefs.clone();
    ctx.data_mut(|d| d.insert_temp(id, projected));
    Some(prefs)
}

#[derive(Clone)]
struct State {
    scope: Scope,
    frame: u64,
    observed_frame: u64,
    prior: Vec<Witness>,
    drawn: Vec<Witness>,
    secondary: Option<Witness>,
    menu: Option<Menu>,
    back_restore: Option<(u64, Menu)>,
    back_fence: Option<u64>,
    prefs: Preference,
    pending: Option<PendingEdit>,
    restore: Option<(Rect, u64)>,
    previous_restore: Option<Rect>,
    start: bool,
    fresh: bool,
    retired: bool,
}
impl State {
    fn new(scope: Scope, frame: u64, prefs: Preference) -> Self {
        Self { scope, frame, observed_frame: frame, prior: Vec::new(), drawn: Vec::new(), secondary: None, menu: None, back_restore: None,
            back_fence: None, prefs, pending: None, restore: None, previous_restore: None,
            start: false, fresh: false, retired: false }
    }
    fn advance(&mut self, frame: u64, start: bool, fresh: bool) {
        if self.frame != frame {
            self.prior = std::mem::take(&mut self.drawn);
            if self.secondary.as_ref().is_some_and(|down| !self.prior.contains(down)) {
                self.secondary = None;
            }
            self.previous_restore = self.restore.take().map(|(rect, _)| rect);
            self.frame = frame;
            self.pending = None;
            self.retired = false;
        }
        self.observed_frame = frame;
        self.start = start;
        self.fresh = fresh;
    }
}

fn state_id(ctx: &egui::Context) -> Id { Id::unique(("home-news-menu-v1", ctx.viewport_id())) }
fn restore_id((owner, login, launch): (SteamId, u64, u64)) -> Id {
    Id::unique(("home-news-restore", owner, login, launch))
}
fn row_id(menu: &Menu, row: usize) -> Id { menu.card.id.with(("news-context-row", row)) }

fn menu_input_pass(ctx: &egui::Context) -> bool {
    ctx.current_pass_index() == 0 && !ctx.will_discard()
}

#[derive(Clone)]
struct MenuObservation { scope: Scope, frame: u64 }

fn menu_observation_id(ctx: &egui::Context) -> Id {
    state_id(ctx).with("pass-observation")
}

fn observed_through(ctx: &egui::Context, current: &Scope, frame: u64) -> Option<u64> {
    let id = menu_observation_id(ctx);
    ctx.data(|data| data.get_temp::<MenuObservation>(id))
        .filter(|seen| &seen.scope == current && seen.frame <= frame && frame - seen.frame <= 1)
        .map(|seen| seen.frame)
}

fn mark_menu_observed(ctx: &egui::Context, current: &Scope, frame: u64) {
    let id = menu_observation_id(ctx);
    ctx.data_mut(|data| data.insert_temp(id, MenuObservation { scope: current.clone(), frame }));
}

fn observe_skipped_menu_pass(ctx: &egui::Context, current: Option<&Scope>) {
    let frame = ctx.cumulative_frame_nr();
    // Preserve continuity of the same visit without taking or cloning the
    // menu, changing focus, or advancing its painted input witness.
    if let Some(current) = current && observed_through(ctx, current, frame).is_some() {
        mark_menu_observed(ctx, current, frame);
    }
}

fn visible_menu_card<'a>(
    news: &'a [HomeNewsCard], hidden: Option<&Hidden>, live: &HomeNewsLive, witness: &Witness,
) -> Option<(usize, &'a HomeNewsCard)> {
    let mut candidates = news.iter()
        .filter(|card| !hidden.is_some_and(|h| h.entries.contains(&NewsKey(card.app_id, card.gid.clone()))))
        .enumerate()
        // This is a return binding, not the old input witness. A same-app
        // refresh may give the same GID a new post_index; card_key below
        // still requires the *current* index/GID pair to be unique and live.
        .filter(|(_, card)| card.app_id == witness.key.0 && card.gid == witness.key.1);
    let (order, card) = candidates.next()?;
    if candidates.next().is_some() || card_key(live, card).as_ref() != Some(&witness.key)
        || news_card_id(Some(live), card) != witness.id
    { return None; }
    Some((order, card))
}

fn close_menu(bp: &mut BigPicture, menu: &Menu, current: bool) {
    bp.focus.take_press();
    bp.focus.suppress_drawer_pointer();
    bp.focus.current = Some(if current { menu.card.id } else { HomeTab::WhatsNew.id() });
    bp.focus.by_pointer = false;
    // An open menu does not move the opener's page or news rail.
    if current {
        *bp.scroller("page") = menu.page_scroll;
        *bp.scroller("steam-home-news") = menu.rail_scroll;
    }
    bp.focus.moved = false;
}

// This bookmark exists only between a witnessed What's New card activation,
// a successful push of its exact article and the Back to that Home visit,
// possibly through the article's children. No feed text or action is retained.
#[derive(Clone)]
struct ArticleReturn {
    session: Id,
    owner_launch: (SteamId, u64),
    home_visit: u64,
    frame: u64,
    key: NewsKey,
    post_index: usize,
    order: usize,
    old: Vec<Option<Id>>,
    old_focus: Id,
    gap_columns: f32,
    gap_y: f32,
    sealed: bool,
    first_back: Option<u64>,
}
fn article_return_id(ctx: &egui::Context) -> Id {
    Id::unique(("home-news-article-return", ctx.viewport_id()))
}

// Only unique, newly authenticated stories are eligible. Prefer the opener,
// then its closest surviving old neighbor (right before left on a tie). If
// the entire old set disappeared, use the nearest real row in the new order.
fn article_return_index<T: Copy + Eq>(old: &[Option<T>], current: &[Option<T>], at: usize) -> Option<usize> {
    let origin = old.get(at).copied().flatten()?;
    if old.iter().filter(|id| **id == Some(origin)).count() != 1 { return None; }
    let visible = |id| {
        let mut matches = current.iter().enumerate().filter(|(_, value)| **value == Some(id));
        let (index, _) = matches.next()?;
        matches.next().is_none().then_some(index)
    };
    (0..old.len()).filter_map(|i| {
        let id = old[i]?;
        if old.iter().filter(|v| **v == Some(id)).count() != 1 { return None; }
        Some(((at.abs_diff(i), i < at), visible(id)?))
    }).min_by_key(|(rank, _)| *rank).map(|(_, i)| i).or_else(|| {
        current.iter().enumerate().filter_map(|(i, id)| {
            (visible((*id)?) == Some(i)).then_some(i)
        }).min_by_key(|&i| (at.abs_diff(i), i < at))
    })
}

// Keep a partially visible opener at its original offset. If a smaller new
// viewport would put it entirely outside, bring it to the nearer visible edge.
fn article_return_gap(offset: f32, extent: f32, view: f32) -> Option<f32> {
    if !offset.is_finite() || !extent.is_finite() || extent <= 0.0 || !view.is_finite() || view <= 0.0 {
        return None;
    }
    Some(if offset >= view { (view - extent).max(0.0) }
        else if offset + extent <= 0.0 { 0.0 } else { offset })
}

// A return anchor identifies the story, not a localized card or its input
// ticket. Resolve it only from a fresh observation in the active language;
// the actual focus ID below is still the current language-scoped card ID.
fn article_anchor_ids(live: &HomeNewsLive, model: &HomeModel) -> Vec<Option<Id>> {
    model.news.iter().map(|card| {
        let key = card_key(live, card)?;
        Some(Id::unique(("home-news-return-anchor", key.0, &key.1)))
    }).collect()
}

fn article_return_session(live: &HomeNewsLive, launch: u64) -> Id {
    Id::unique(("article-return-scope", live.owner, launch, live.login_epoch, &live.country))
}
fn home_article_frame(ui: &Ui) -> Option<(HomeOpenScope, bool, bool)> {
    let key = home_open_state_id(ui);
    let frame = ui.ctx().cumulative_frame_nr();
    ui.ctx().data_mut(|d| {
        let h = d.get_temp_mut_or_default::<HomeOpenState>(key);
        (h.frame == Some(frame)).then_some((h.scope?, h.active, h.manual))
    })
}

fn article_frame(ui: &Ui, live: &HomeNewsLive) -> Option<(HomeOpenScope, Id, bool, bool)> {
    let (scope, active, manual) = home_article_frame(ui)?;
    let (owner, launch) = scope.account?;
    if scope.tab != HomeTab::WhatsNew || owner == 0 || owner != live.owner || launch == 0
        || live.login_epoch == 0 || !scope.scale.is_finite() || scope.scale <= 0.0
        || !scope.view.is_finite() || !scope.view.is_positive() { return None; }
    let session = article_return_session(live, launch);
    Some((scope, session, active, manual))
}

pub(super) fn remember_article(ui: &Ui, live: &HomeNewsLive, model: &HomeModel, order: usize,
    rect: Rect, clip: Rect, left: f32, stride: f32) {
    let Some((home, session, true, false)) = article_frame(ui, live) else { return; };
    let Some(owner_launch) = home.account else { return; };
    let Some(card) = model.news.get(order) else { return; };
    let Some(key) = card_key(live, card) else { return; };
    if !rect.is_finite() || !rect.is_positive() || !left.is_finite() || !stride.is_finite() || stride <= 0.0 { return; }
    let body = clip.intersect(home.view);
    if !body.is_finite() || !body.is_positive() || !rect.intersect(body).is_positive() { return; }
    let origin = ArticleReturn { session, owner_launch, home_visit: home.visit, frame: ui.ctx().cumulative_frame_nr(),
        key, post_index: card.post_index, order, old: article_anchor_ids(live, model),
        old_focus: news_card_id(Some(live), card),
        gap_columns: (rect.left() - left) / stride, gap_y: (rect.top() - body.top()) / home.scale,
        sealed: false, first_back: None };
    let key = article_return_id(ui.ctx());
    ui.ctx().data_mut(|d| d.insert_temp(key, origin));
}

pub(in crate::bigpicture) fn seal_article(ctx: &egui::Context, visit: u64, app: AppId, index: usize, gid: &str) {
    let key = article_return_id(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        if let Some(mut r) = take_home_temp::<ArticleReturn>(d, key)
            && r.frame == frame && r.home_visit.wrapping_add(1) == visit
            && r.key.0 == app && r.key.1 == gid && r.post_index == index {
            r.sealed = true;
            d.insert_temp(key, r);
        }
    });
}

// Request negative evidence only for a sealed bookmark in the matching
// return visit; the UI still rechecks login, country, focus, and geometry.
pub(super) fn article_return_origin(bp: &BigPicture, ctx: &egui::Context, owner_launch: (SteamId, u64))
    -> Option<(AppId, String)>
{
    let key = article_return_id(ctx);
    let r = ctx.data(|d| d.get_temp::<ArticleReturn>(key))?;
    (r.sealed && r.owner_launch == owner_launch
        && bp.returned_from_home_news(r.home_visit.wrapping_add(1))).then_some((r.key.0, r.key.1))
}

pub(super) fn restore_article(bp: &mut BigPicture, ui: &Ui, live: Option<&HomeNewsLive>, model: &HomeModel,
    rail: NewsRail, row_top: f32, clip: Rect) -> bool {
    let ctx = ui.ctx();
    if ctx.current_pass_index() != 0 || ctx.will_discard() { return false; }
    let key = article_return_id(ctx);
    let Some(mut r) = ctx.data_mut(|d| take_home_temp::<ArticleReturn>(d, key)) else { return false; };
    let Some((home, active, manual)) = home_article_frame(ui) else { return false; };
    if !r.sealed || !bp.returned_from_home_news(r.home_visit.wrapping_add(1))
        || home.visit != bp.page_focus_epoch || home.account != Some(r.owner_launch)
        || home.tab != HomeTab::WhatsNew || !model.show_whats_new || model.active_tab != HomeTab::WhatsNew
    { return false; }
    if live.is_some_and(|live| live.owner != r.owner_launch.0 || live.login_epoch == 0
        || article_return_session(live, r.owner_launch.1) != r.session)
    { return false; }
    let frame = ctx.cumulative_frame_nr();
    let delayed = r.first_back.is_some();
    let first = *r.first_back.get_or_insert(frame);
    if frame.saturating_sub(first) > 120 { return false; }
    // A Home paint under a drawer can observe the drawer's focus and input.
    // They cannot abandon the article return of this exact Home visit.
    if !active || !ui.is_enabled() || !ui.is_visible() {
        ctx.data_mut(|d| d.insert_temp(key, r));
        return false;
    }
    let old_focus = Some(r.old_focus);
    // sync_news_focus legitimately retires a missing card to the tab.
    // Don't take focus back from a subsequent manual selection.
    if manual || bp.focus.last_dir.is_some()
        || (bp.focus.current != old_focus && bp.focus.current != Some(HomeTab::WhatsNew.id()))
        || bp.recording_fresh_a
        || delayed && ui.input(|i| i.pointer.any_released()
            || i.events.iter().any(|event| matches!(event, egui::Event::Touch { .. })))
        || ui.input(|i| i.pointer.any_pressed() || i.pointer.any_down()) {
        return false;
    }
    // An uncovered frame with input already abandoned the bookmark above.
    // With no observation there is no authority to pick a replacement card.
    let Some(live) = live else {
        ctx.data_mut(|d| d.insert_temp(key, r));
        return false;
    };
    let ids = article_anchor_ids(live, model);
    let origin_ready = r.old.get(r.order).copied().flatten().is_some_and(|origin| {
        ids.iter().filter(|id| **id == Some(origin)).count() == 1
    });
    let origin_absent = live.missing_return_origin.as_ref().is_some_and(|(app, gid)|
        *app == r.key.0 && gid == &r.key.1);
    if !live.scope_valid || !live.online || (!origin_ready && !origin_absent) {
        // Aggregate pending/failed (or no card) does not say what happened to
        // this app. Retain the same-visit receipt until the original is proven.
        ctx.data_mut(|d| d.insert_temp(key, r));
        return false;
    }
    let Some(i) = article_return_index(&r.old, &ids, r.order) else {
        ctx.data_mut(|d| d.insert_temp(key, r));
        return false;
    };
    if !origin_ready && (live.pending || live.failed || model.news_loading)
        && !r.old.contains(&ids[i])
    {
        // A partial feed can restore a verified old neighbor, not a new
        // ordinal substitute that would preempt an unobserved old neighbor.
        ctx.data_mut(|d| d.insert_temp(key, r));
        return false;
    }
    let target = news_card_id(Some(live), &model.news[i]);
    let stride = rail.card_w + rail.gap;
    if !stride.is_finite() || stride <= 0.0 { return false; }
    let body = clip.intersect(home.view).intersect(ui.clip_rect());
    let rail_clip = body.intersect(Rect::from_min_max(
        pos2(rail.left, body.top()), pos2(rail.left + rail.width, body.bottom()),
    ));
    if !home.scale.is_finite() || home.scale <= 0.0 || !rail_clip.is_finite() || !rail_clip.is_positive() {
        // Zoom or layout can temporarily clip the returning rail entirely.
        // Wait for real geometry without spending the same-visit receipt.
        ctx.data_mut(|d| d.insert_temp(key, r));
        return false;
    }
    // Keep the saved rail-relative offset whenever it still intersects the
    // actual clip. A partially clipped rail can otherwise defer forever even
    // though the verified card can be reached within its visible portion.
    let inset = rail_clip.left() - rail.left;
    let Some(dx) = article_return_gap(r.gap_columns * stride - inset, rail.card_w, rail_clip.width()) else {
        return false;
    };
    let Some(dy) = article_return_gap(r.gap_y * home.scale, rail.img_h + rail.meta_h, body.height()) else { return false; };
    let x = i as f32 * stride - (inset + dx);
    let page_pos = bp.scroller("page").pos;
    let y = page_pos + row_top - body.top() - dy;
    if !x.is_finite() || !y.is_finite() { return false; }
    let content_w = (model.news.len() as f32 * stride - rail.gap).max(0.0);
    if !content_w.is_finite() { return false; }
    let restored_x = x.clamp(0.0, (content_w - rail.width).max(0.0));
    let restored_rect = Rect::from_min_size(
        pos2(rail.left + i as f32 * stride - restored_x, row_top + page_pos - y.max(0.0)),
        egui::vec2(rail.card_w, rail.img_h + rail.meta_h),
    );
    if !restored_rect.is_finite() || !restored_rect.intersect(rail_clip).is_positive() {
        ctx.data_mut(|d| d.insert_temp(key, r));
        return false;
    }
    let rail_scroll = bp.scroller("steam-home-news");
    rail_scroll.pos = restored_x;
    rail_scroll.target = restored_x;
    let page = bp.scroller("page");
    page.pos = y.max(0.0);
    page.target = page.pos;
    bp.focus.take_press();
    bp.focus.suppress_drawer_pointer();
    bp.focus.current = Some(target);
    bp.focus.by_pointer = false;
    bp.focus.moved = false;
    bp.preferred = Some(target);
    // The page top is already computed for this paint. A newly positioned
    // story must not reuse the previous hit geometry or an old press.
    let open_state = home_open_state_id(ui);
    let rail_press = HomeRailInput::pointer_id(ui, "steam-home-news");
    ctx.data_mut(|d| {
        let h = d.get_temp_mut_or_default::<HomeOpenState>(open_state);
        h.manual = true;
        h.pointer = None;
        d.remove::<(Id, u64)>(rail_press);
    });
    ctx.request_repaint();
    true
}


#[cfg(test)]
mod article_return_tests {
    use super::{article_return_index, article_return_gap};

    #[test]
    fn w52_home_article_return_tracks_original_or_nearest_trusted_neighbor() {
        let old = [Some(7), Some(8), Some(9), Some(10), Some(11)];
        assert_eq!(article_return_index(&old, &[Some(20), Some(11), Some(7), Some(9)], 2), Some(3));
        // Equal-distance neighbors: take the succeeding old card, not the same ordinal.
        assert_eq!(article_return_index(&old, &[Some(10), Some(20), Some(8)], 2), Some(0));
        assert_eq!(article_return_index(&old, &[Some(7), Some(8), None], 2), Some(1));
        assert_eq!(article_return_index(&old, &[Some(20), Some(21), None], 2), Some(1));
        assert_eq!(article_return_index(&old, &[Some(20), Some(20), None], 2), None);
        assert_eq!(article_return_index(&old, &[Some(9), Some(9), Some(8)], 2), Some(2));
        assert_eq!(article_return_index(&[Some(9), Some(9)], &[Some(9)], 1), None);
        assert_eq!(article_return_index(&old, &[], 2), None);
        assert_eq!(article_return_index(&old, &[Some(7)], 5), None);
    }


    #[test]
    fn w53_m46a_news_back_reveals_exact_survivor_inside_partially_clipped_rail() {
        use super::*;
        let view = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 650.0));
        let rail = NewsRail::calibrated(40.0, 520.0, 1.0);
        let stride = rail.card_w + rail.gap;
        for (saved_x, left_clip, right_clip, ui_only) in [
            (180.0, 0.0, 140.0, false),
            (20.0, 390.0, 520.0, false),
            (180.0, 0.0, 140.0, true),
            (80.0, 0.0, 520.0, false),
        ] {
            let ctx = egui::Context::default();
            let card = |post_index, gid: &str| HomeNewsCard {
                app_id: 7, post_index, gid: gid.into(), title: "Duplicate title".into(),
                summary: String::new(), source_label: String::new(), date_label: String::new(),
                image_urls: vec![],
            };
            let mut model = HomeModel {
                installed_ready: true, carousel: vec![], active_tab: HomeTab::WhatsNew,
                show_whats_new: true, news_loading: false,
                news: vec![card(0, "old-neighbor"), card(1, "opened"), card(2, "old-tail")],
                updates: vec![], popular: vec![], specials: HomeSpecials::Inactive,
                online_friends_count: 0, friends: vec![], friend_owner: None, friend_favorites: vec![],
                friend_activity: HomeFriendActivity::Inactive, recommended: vec![],
                store_scope: None, store_unconfirmed: false,
            };
            let observe = |news: &[HomeNewsCard], missing: bool| HomeNewsLive {
                scope_valid: true, online: true, pending: false, failed: false, exhausted: false,
                owner: 42, login_epoch: 9, country: "us".into(), language: "english",
                articles: news.iter().map(|c| (c.app_id, c.post_index, c.gid.clone())).collect(),
                missing_return_origin: missing.then(|| (7, "opened".into())),
            };
            let old = observe(&model.news, false);
            let mut bp = BigPicture::default();
            bp.tab = Tab::Home;
            bp.page_focus_epoch = 20;
            bp.focus.current = Some(news_card_id(Some(&old), &model.news[1]));
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), focused: true, ..Default::default()
            }, |ui| {
                begin_home_open_frame(&bp, ui, view, HomeTab::WhatsNew, Some((42, 7)), 1.0, false, false);
                let rect = Rect::from_min_size(pos2(rail.left + saved_x, 160.0),
                    egui::vec2(rail.card_w, rail.img_h + rail.meta_h));
                remember_article(ui, &old, &model, 1, rect, view, rail.left, stride);
                seal_article(ui.ctx(), 21, 7, 1, "opened");
            });
            crate::test_textures::finish_frame(&ctx, &mut out);

            bp.page_focus_epoch = 22;
            bp.home_news_back = Some((21, 22));
            bp.focus.current = Some(HomeTab::WhatsNew.id());
            model.news = vec![card(1, "old-slot-replacement"), card(4, "old-neighbor"),
                card(0, "latest"), card(8, "new-tail")];
            let live = observe(&model.news, true);
            let exact = news_card_id(Some(&live), &model.news[1]);
            let clip = Rect::from_min_max(pos2(rail.left + left_clip, 30.0),
                pos2(rail.left + right_clip, view.bottom()));
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), focused: true, ..Default::default()
            }, |ui| {
                let supplied = if ui_only { ui.set_clip_rect(clip); view } else { clip };
                begin_home_open_frame(&bp, ui, view, HomeTab::WhatsNew, Some((42, 7)), 1.0, false, false);
                let stale_hit = HomeRailInput::pointer_id(ui, "steam-home-news");
                ui.ctx().data_mut(|d| d.insert_temp(stale_hit, (Id::unique("old-card"), 1_u64)));
                assert!(restore_article(&mut bp, ui, Some(&live), &model, rail, 230.0, supplied),
                    "valid visible rail must restore exact surviving GID (saved_x={saved_x}, clip={clip:?}, ui_only={ui_only})");
                assert_eq!(bp.focus.current, Some(exact));
                let scroll = bp.scroller("steam-home-news");
                assert_eq!(scroll.pos, scroll.target);
                let x = rail.left + stride - scroll.pos;
                assert!(x < clip.right() && x + rail.card_w > clip.left());
                if right_clip == rail.width && left_clip == 0.0 {
                    assert_eq!(x, rail.left + saved_x, "unclipped offset must not change");
                }
                assert!(ui.ctx().data(|d| d.get_temp::<(Id, u64)>(stale_hit).is_none()));
                assert!(!restore_article(&mut bp, ui, Some(&live), &model, rail, 230.0, supplied));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }

    #[test]
    fn w52_home_news_locale_return_waits_for_verified_current_card() {
        use super::*;
        for (withdrawn, new_login, old_release, missing_cause) in [
            (false, false, false, 0), (true, false, false, 0), (false, true, false, 0),
            (false, false, true, 0), (false, false, false, 1), (false, false, false, 2),
        ]
        {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let open_view = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 650.0));
            let open_rail = NewsRail::calibrated(32.0, 440.0, 1.0);
            let close_view = Rect::from_min_size(Pos2::ZERO, egui::vec2(720.0, 575.0));
            let close_rail = NewsRail::calibrated(36.0, 500.0, 1.5);
            let card = |post_index, gid: &str| HomeNewsCard {
                app_id: 7, post_index, gid: gid.into(), title: "Synthetic article".into(),
                summary: String::new(), source_label: String::new(), date_label: String::new(), image_urls: vec![],
            };
            let mut model = HomeModel {
                installed_ready: true, carousel: vec![], active_tab: HomeTab::WhatsNew,
                show_whats_new: true, news_loading: false,
                news: vec![card(0, "neighbor"), card(1, "opened")],
                updates: vec![], popular: vec![], specials: HomeSpecials::Inactive,
                online_friends_count: 0, friends: vec![], friend_owner: None, friend_favorites: vec![],
                friend_activity: HomeFriendActivity::Inactive, recommended: vec![],
                store_scope: None, store_unconfirmed: false,
            };
            let mut bp = BigPicture::default();
            bp.tab = Tab::Home;
            bp.page_focus_epoch = 20;
            let observation = |news: &[HomeNewsCard], language, pending| HomeNewsLive {
                scope_valid: true, online: true, pending, failed: false, exhausted: false,
                owner: 42, login_epoch: 9, country: "us".into(), language,
                articles: news.iter().map(|c| (c.app_id, c.post_index, c.gid.clone())).collect(),
                missing_return_origin: None,
            };
            let old = observation(&model.news, "english", false);
            let old_id = news_card_id(Some(&old), &model.news[1]);
            bp.focus.current = Some(old_id);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(open_view), focused: true, ..Default::default()
            }, |ui| {
                begin_home_open_frame(&bp, ui, open_view, HomeTab::WhatsNew, Some((42, 7)), 1.0, false, false);
                let rect = Rect::from_min_size(pos2(56.0, 140.0),
                    egui::vec2(open_rail.card_w, open_rail.img_h + open_rail.meta_h));
                remember_article(ui, &old, &model, 1, rect, open_view, open_rail.left, open_rail.card_w + open_rail.gap);
                seal_article(ui.ctx(), 21, 7, 1, "opened");
            });
            textures.finish(&mut out);

            bp.page_focus_epoch = 22;
            bp.home_news_back = Some((21, 22)); // navigation proof tested in w20_news_visits
            bp.focus.current = Some(HomeTab::WhatsNew.id());
            model.news = vec![card(0, "replacement"), card(3, "neighbor")];
            let bookmark_id = article_return_id(&ctx);
            if missing_cause != 0 {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(close_view), focused: true, ..Default::default()
                }, |ui| {
                    begin_home_open_frame(&bp, ui, close_view, HomeTab::WhatsNew,
                        Some((42, 7)), 1.5, missing_cause == 2, false);
                    let before = (bp.scroller("page").pos, bp.scroller("steam-home-news").pos);
                    assert!(!restore_article(&mut bp, ui, None, &model, close_rail, 180.0, close_view));
                    assert_eq!((bp.scroller("page").pos, bp.scroller("steam-home-news").pos), before);
                    assert_eq!(bp.focus.current, Some(HomeTab::WhatsNew.id()));
                    assert_eq!(ui.ctx().data(|d| d.get_temp::<ArticleReturn>(bookmark_id).is_some()),
                        missing_cause == 1, "temporary observation gap waits; manual input cancels");
                });
                textures.finish(&mut out);
                if missing_cause == 2 {
                    continue;
                }
            }
            // A drawer can temporarily own focus and generate motion while
            // the return visit paints beneath it. Neither is Home intent.
            let covered_focus = Id::new("synthetic-drawer-focus");
            bp.focus.current = Some(covered_focus);
            let covered = observation(&model.news, "french", true);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(close_view), focused: true, ..Default::default()
            }, |ui| {
                ui.disable();
                begin_home_open_frame(&bp, ui, close_view, HomeTab::WhatsNew, Some((42, 7)), 1.5, true, false);
                assert!(!restore_article(&mut bp, ui, Some(&covered), &model, close_rail, 180.0, close_view));
                assert_eq!(bp.focus.current, Some(covered_focus));
            });
            textures.finish(&mut out);
            bp.focus.current = Some(HomeTab::WhatsNew.id());
            for bound in [false, true] {
                let mut pending = observation(&model.news, "french", bound);
                pending.scope_valid = bound;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(close_view), focused: true, ..Default::default()
                }, |ui| {
                    begin_home_open_frame(&bp, ui, close_view, HomeTab::WhatsNew, Some((42, 7)), 1.5, false, false);
                    assert!(!restore_article(&mut bp, ui, Some(&pending), &model, close_rail, 180.0, close_view));
                    assert_eq!(bp.focus.current, Some(HomeTab::WhatsNew.id()),
                        "never use a substitute from an unbound or pending localized feed");
                });
                textures.finish(&mut out);
            }

            if !withdrawn { model.news.push(card(4, "opened")); }
            let mut current = observation(&model.news, "french", withdrawn);
            if withdrawn {
                current.missing_return_origin = Some((7, "opened".into()));
            }
            if new_login { current.login_epoch += 1; }
            let target = news_card_id(Some(&current), model.news.last().unwrap());
            assert_ne!(old_id, target, "focus is still bound to the live language");
            if !new_login {
                // Even a ready, reordered feed can have a fully clipped
                // first paint during a viewport/layout transition.
                let empty_clip = if withdrawn {
                    // Positive body clip, but none of the rail can be visible.
                    Rect::from_min_max(pos2(close_rail.left + close_rail.width + 1.0, 0.0), close_view.max)
                } else {
                    Rect::from_min_max(close_view.min, close_view.min)
                };
                let before = bp.scroller("page").pos;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(close_view), focused: true, ..Default::default()
                }, |ui| {
                    begin_home_open_frame(&bp, ui, close_view, HomeTab::WhatsNew, Some((42, 7)), 1.5, false, false);
                    assert!(!restore_article(&mut bp, ui, Some(&current), &model, close_rail, 180.0, empty_clip));
                    assert_eq!(bp.focus.current, Some(HomeTab::WhatsNew.id()));
                    assert_eq!(bp.scroller("page").pos, before);
                    assert!(ui.ctx().data(|d| d.get_temp::<ArticleReturn>(bookmark_id).is_some()));
                });
                textures.finish(&mut out);
            }
            let events = if old_release {
                vec![egui::Event::PointerButton { pos: pos2(80.0, 205.0),
                    button: egui::PointerButton::Primary, pressed: false,
                    modifiers: egui::Modifiers::NONE }]
            } else { vec![] };
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(close_view), focused: true, events, ..Default::default()
            }, |ui| {
                begin_home_open_frame(&bp, ui, close_view, HomeTab::WhatsNew, Some((42, 7)), 1.5, false, false);
                let restored = restore_article(&mut bp, ui, Some(&current), &model, close_rail, 180.0, close_view);
                assert_eq!(restored, !new_login && !old_release);
                if restored {
                    assert_eq!(bp.focus.current, Some(target));
                    let stride = close_rail.card_w + close_rail.gap;
                    let x = close_rail.left + (model.news.len() - 1) as f32 * stride
                        - bp.scroller("steam-home-news").pos;
                    assert!(x < close_rail.left + close_rail.width && x + close_rail.card_w > close_rail.left);
                    assert!(!restore_article(&mut bp, ui, Some(&current), &model, close_rail, 180.0, close_view));
                } else {
                    assert_eq!(bp.focus.current, Some(HomeTab::WhatsNew.id()));
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m57g_home_article_back_waits_for_same_app_gid_after_folded_projection() {
        use super::*;

        for replace_login in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let view = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 650.0));
            let rail = NewsRail::calibrated(36.0, 480.0, 1.42);
            let card = |app_id, post_index, gid: &str| HomeNewsCard {
                app_id,
                post_index,
                gid: gid.into(),
                title: "Same title".into(),
                summary: String::new(),
                source_label: String::new(),
                date_label: String::new(),
                image_urls: vec![],
            };
            let mut model = HomeModel {
                installed_ready: true,
                carousel: vec![],
                active_tab: HomeTab::WhatsNew,
                show_whats_new: true,
                news_loading: false,
                news: vec![
                    card(13, 0, "shared-gid"),
                    card(7, 2, "shared-gid"),
                    card(7, 3, "adjacent"),
                ],
                updates: vec![],
                popular: vec![],
                specials: HomeSpecials::Inactive,
                online_friends_count: 0,
                friends: vec![],
                friend_owner: None,
                friend_favorites: vec![],
                friend_activity: HomeFriendActivity::Inactive,
                recommended: vec![],
                store_scope: None,
                store_unconfirmed: false,
            };
            let observe = |cards: &[HomeNewsCard], login_epoch, pending, missing_return_origin| {
                HomeNewsLive {
                    scope_valid: true,
                    online: true,
                    pending,
                    failed: false,
                    exhausted: false,
                    owner: 42,
                    login_epoch,
                    country: "us".into(),
                    language: "english",
                    articles: cards
                        .iter()
                        .map(|c| (c.app_id, c.post_index, c.gid.clone()))
                        .collect(),
                    missing_return_origin,
                }
            };
            let mut bp = BigPicture::default();
            bp.tab = Tab::Home;
            bp.page_focus_epoch = 20;
            let original = observe(&model.news, 9, false, None);
            bp.focus.current = Some(news_card_id(Some(&original), &model.news[1]));
            let raw = || egui::RawInput {
                screen_rect: Some(view),
                focused: true,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw(), |ui| {
                begin_home_open_frame(
                    &bp,
                    ui,
                    view,
                    HomeTab::WhatsNew,
                    Some((42, 7)),
                    1.42,
                    false,
                    false,
                );
                let rect = Rect::from_min_size(
                    pos2(64.0, 100.0),
                    egui::vec2(rail.card_w, rail.img_h + rail.meta_h),
                );
                remember_article(
                    ui,
                    &original,
                    &model,
                    1,
                    rect,
                    view,
                    rail.left,
                    rail.card_w + rail.gap,
                );
                seal_article(ui.ctx(), 21, 7, 2, "shared-gid");
            });
            textures.finish(&mut out);

            // Exact root Back receipt after the reader; the cached old ordinal
            // is now occupied by another story. Neither it, the same GID from
            // another app, nor a missing receipt from that app may take focus.
            bp.page_focus_epoch = 24;
            bp.home_news_back = Some((21, 24));
            bp.focus.current = Some(HomeTab::WhatsNew.id());
            model.news = vec![
                card(7, 2, "replacement"),
                card(13, 0, "shared-gid"),
                card(7, 3, "adjacent"),
            ];
            model.news_loading = true;
            let incomplete = observe(&model.news, 9, true, Some((13, "shared-gid".into())));
            let mut out = ctx.run_ui(raw(), |ui| {
                begin_home_open_frame(
                    &bp,
                    ui,
                    view,
                    HomeTab::WhatsNew,
                    Some((42, 7)),
                    1.42,
                    false,
                    false,
                );
                assert!(!restore_article(
                    &mut bp,
                    ui,
                    Some(&incomplete),
                    &model,
                    rail,
                    144.0,
                    view
                ));
                assert_eq!(bp.focus.current, Some(HomeTab::WhatsNew.id()));
                assert_eq!(bp.scroller("page").pos, 0.0);
                assert_eq!(
                    article_return_origin(&bp, ui.ctx(), (42, 7)),
                    Some((7, "shared-gid".into()))
                );
            });
            textures.finish(&mut out);

            model.news.push(card(7, 9, "shared-gid"));
            model.news_loading = false;
            let current = observe(&model.news, if replace_login { 10 } else { 9 }, false, None);
            let expected = news_card_id(Some(&current), &model.news[3]);
            let mut out = ctx.run_ui(raw(), |ui| {
                begin_home_open_frame(
                    &bp,
                    ui,
                    view,
                    HomeTab::WhatsNew,
                    Some((42, 7)),
                    1.42,
                    false,
                    false,
                );
                assert_eq!(
                    restore_article(&mut bp, ui, Some(&current), &model, rail, 144.0, view),
                    !replace_login
                );
                assert_eq!(
                    bp.focus.current,
                    Some(if replace_login {
                        HomeTab::WhatsNew.id()
                    } else {
                        expected
                    })
                );
                assert_eq!(
                    article_return_origin(&bp, ui.ctx(), (42, 7)),
                    None,
                    "a restored or retired visit cannot fire a second time"
                );
                if !replace_login {
                    let x = rail.left + 3.0 * (rail.card_w + rail.gap)
                        - bp.scroller("steam-home-news").pos;
                    assert!(x < rail.left + rail.width && x + rail.card_w > rail.left);
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_home_article_return_preserves_partial_card_but_reveals_when_resized_offscreen() {
        for scale in [0.85, 1.0, 1.42, 1.5, 2.0] {
            let (extent, view) = (300.0 * scale, 540.0 * scale);
            for gap in [-140.0 * scale, 0.0, 180.0 * scale, 360.0 * scale] {
                assert_eq!(article_return_gap(gap, extent, view), Some(gap));
            }
            assert_eq!(article_return_gap(view + 15.0, extent, view), Some(view - extent));
            assert_eq!(article_return_gap(-extent, extent, view), Some(0.0));
            assert_eq!(article_return_gap(view, extent * 2.0, view), Some(0.0));
        }
        assert_eq!(article_return_gap(f32::NAN, 60.0, 200.0), None);
        assert_eq!(article_return_gap(10.0, 60.0, 0.0), None);
    }
}

fn back_matches(state: &State, current: Option<&Scope>, frame: u64) -> bool {
    current == Some(&state.scope) && frame >= state.observed_frame && frame - state.observed_frame <= 1
        && state.menu.as_ref().is_some_and(|m| m.painted <= state.frame && m.paint.is_some())
}

fn back_fence_blocks(state: &State, current: Option<&Scope>, frame: u64, repeat_escape: bool) -> bool {
    let Some(fence) = state.back_fence else { return false; };
    current == Some(&state.scope) && state.menu.is_none() && frame >= fence
        && (frame == fence || (frame - fence <= 1 && repeat_escape))
}

pub(in crate::bigpicture) fn consume_back(bp: &mut BigPicture, ctx: &egui::Context, app: &SteamApp) -> bool {
    let current = scope(bp, app);
    consume_scoped_back(bp, ctx, current.as_ref())
}

fn consume_scoped_back(bp: &mut BigPicture, ctx: &egui::Context, current: Option<&Scope>) -> bool {
    let id = state_id(ctx);
    let Some(mut state) = ctx.data_mut(|d| take_home_temp::<State>(d, id)) else { return false; };
    let frame = ctx.cumulative_frame_nr();
    if !super::super::super::handoff::focused(ctx) {
        return false;
    }
    let repeat_escape = ctx.input(|i| i.raw.events.iter().any(|e| matches!(e,
        egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: true, .. })));
    if back_fence_blocks(&state, current, frame, repeat_escape) {
        // Swallow held/repeated Back after closing the context menu so it does
        // not fall through to consume_steam_home_back or trigger an old action.
        bp.focus.take_press();
        bp.recording_fresh_a = false;
        state.back_fence = Some(frame);
        state.frame = frame;
        state.retired = true;
        ctx.data_mut(|d| d.insert_temp(id, state));
        ctx.request_repaint();
        return true;
    }
    if let Some(current) = current && let Some(observed) = observed_through(ctx, current, frame) {
        state.observed_frame = state.observed_frame.max(observed);
    }
    if !back_matches(&state, current, frame) { return false; }
    let menu = state.menu.take().expect("checked menu");
    // The model for this frame has not been seen yet. Quarantine input now,
    // but only restore the original card once begin() rechecks its witness.
    close_menu(bp, &menu, false);
    bp.recording_fresh_a = false;
    state.back_restore = Some((frame, menu));
    state.back_fence = Some(frame);
    state.retired = true;
    // B is handled before Home's draw; keep this retirement through the pass.
    state.frame = frame;
    state.observed_frame = frame;
    state.drawn.clear();
    state.prior.clear();
    ctx.data_mut(|d| d.insert_temp(id, state));
    ctx.request_repaint();
    true
}

pub(super) fn begin(bp: &mut BigPicture, ui: &Ui, f: &Frame, model: &HomeModel, live: Option<&HomeNewsLive>) {
    let current = home_scope(bp, f.app);
    let start = f.start && !f.lb && !f.rb && !f.x && !f.y && !f.lt && !f.rt && f.stick_scroll == 0.0;
    let root = if cfg!(test) { PathBuf::new() } else { client::store::config_dir_for_read() };
    begin_scoped(bp, ui, model, live, current, start, f.lb || f.rb, root);
}

fn begin_scoped(bp: &mut BigPicture, ui: &Ui, model: &HomeModel, live: Option<&HomeNewsLive>,
    current: Option<Scope>, start: bool, switching_tab: bool, root: PathBuf) {
    begin_scoped_with_reader(bp, ui, model, live, current, start, switching_tab, root, |root, owner| {
        if cfg!(test) && root.as_os_str().is_empty() { Ok(Hidden::empty(owner)) }
        else { read_hidden(root, owner) }
    });
}

fn begin_scoped_with_reader(bp: &mut BigPicture, ui: &Ui, model: &HomeModel, live: Option<&HomeNewsLive>,
    current: Option<Scope>, start: bool, switching_tab: bool, root: PathBuf,
    read: impl FnOnce(&Path, SteamId) -> io::Result<Hidden>) {
    let ctx = ui.ctx();
    let prefs = sync_projection(ctx, current.as_ref(), root, model, read);
    let current = current.filter(|s| menu_allowed(bp) && model.show_whats_new && model.active_tab == HomeTab::WhatsNew
        && home_art_interaction_allowed(bp, ui) && live.is_some_and(|live| live_matches(s, live)));
    if !menu_input_pass(ctx) {
        observe_skipped_menu_pass(ctx, current.as_ref());
        return;
    }
    let id = state_id(ctx);
    let frame = ctx.cumulative_frame_nr();
    if model.active_tab != HomeTab::WhatsNew {
        let return_id = article_return_id(ctx);
        ctx.data_mut(|d| d.remove::<ArticleReturn>(return_id));
    }
    let previous = ctx.data_mut(|d| take_home_temp::<State>(d, id));
    let Some(current) = current else {
        if let Some(menu) = previous.and_then(|s| s.menu) {
            if bp.page() == Page::Tab(Tab::Home) && bp.steam_home_tab == HomeTab::WhatsNew
                && home_art_interaction_allowed(bp, ui) {
                close_menu(bp, &menu, false);
            }
        }
        return;
    };
    let observed = observed_through(ctx, &current, frame);
    mark_menu_observed(ctx, &current, frame);
    let Some(prefs) = prefs else { return; };
    let mut state = match previous {
        Some(state) if state.scope == current && state.prefs.root == prefs.root
            && (frame.saturating_sub(state.observed_frame) <= 1
                || observed.is_some_and(|seen| seen >= state.observed_frame)) => state,
        previous => {
            if let Some(menu) = previous.and_then(|s| s.menu) { close_menu(bp, &menu, false); }
            State::new(current, frame, prefs.clone())
        }
    };
    state.prefs = prefs;
    let back_observed = observed.unwrap_or(state.observed_frame);
    state.advance(frame, start, bp.recording_fresh_a);
    if secondary_down(ctx).is_some() {
        state.secondary = None;
    }
    let binding = |witness: &Witness| {
        visible_menu_card(&model.news, state.prefs.value.as_deref(), live?, witness)
            .map(|(order, card)| (order, card.post_index))
    };
    if let Some((back_frame, menu)) = state.back_restore.take() {
        let current = (back_frame == frame || (back_frame <= back_observed && back_observed < frame))
            && !switching_tab && binding(&menu.card).is_some();
        close_menu(bp, &menu, current);
        state.retired = true;
        state.secondary = None;
    }
    if let Some(mut menu) = state.menu.take() {
        let current_binding = binding(&menu.card);
        if let Some((order, index)) = current_binding.filter(|_| !switching_tab) {
            menu.card.order = order;
            menu.card.index = index;
            state.menu = Some(menu);
        } else {
            close_menu(bp, &menu, current_binding.is_some());
            state.retired = true;
        }
    }
    ctx.data_mut(|d| d.insert_temp(id, state));
}

pub(super) fn hidden_projection(ctx: &egui::Context, model: &HomeModel) -> Option<HomeModel> {
    let id = projection_id(ctx);
    let hidden = ctx.data(|d| d.get_temp::<Projection>(id))?.prefs.value?;
    let is_hidden = |card: &HomeNewsCard| hidden.entries.contains(&NewsKey(card.app_id, card.gid.clone()));
    if !model.news.iter().any(is_hidden) { return None; }
    let mut projected = model.clone();
    projected.news.retain(|card| !is_hidden(card));
    Some(projected)
}
pub(super) fn hidden_in_feed(ctx: &egui::Context) -> bool {
    let id = projection_id(ctx);
    ctx.data(|d| d.get_temp::<Projection>(id)).is_some_and(|p| p.hidden_in_feed)
}
pub(super) fn restore_focus(ctx: &egui::Context) -> Option<Id> {
    let id = projection_id(ctx);
    let p = ctx.data(|d| d.get_temp::<Projection>(id))?;
    p.prefs.value.as_ref().is_some_and(|v| !v.entries.is_empty())
        .then(|| restore_id(p.session))
}
pub(super) fn blocking(ctx: &egui::Context) -> bool {
    let id = state_id(ctx);
    ctx.data(|d| d.get_temp::<State>(id)).is_some_and(|s| s.menu.is_some() || s.retired)
}

fn secondary_down(ctx: &egui::Context) -> Option<Pos2> {
    ctx.input(|input| input.raw.events.iter().rev().find_map(|event| match event {
        egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary,
            pressed: true, .. } => Some(*pos),
        _ => None,
    }))
}

// Independently witness a settled, fully visible card on consecutive passes.
// The ordinary A witness treats Options as alternate input, so it must not
// be used to authorize this different action.
pub(super) fn offer(bp: &mut BigPicture, ui: &Ui, live: Option<&HomeNewsLive>,
    card: &HomeNewsCard, order: usize, id: Id, rect: Rect, clip: Rect,
    settled: bool, hit: &Hit) -> bool {
    let Some(key) = live.and_then(|live| card_key(live, card)) else { return false; };
    if !settled || !home_art_interaction_allowed(bp, ui) || !ui.is_visible()
        || ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard()
        || !rect.is_positive() || !rect.is_finite() || rect.intersect(clip).intersect(ui.clip_rect()) != rect {
        return false;
    }
    let frame = ui.ctx().cumulative_frame_nr();
    let witness = Witness { key, id, order, index: card.post_index, rect };
    let secondary = hit.response.as_ref().is_some_and(|r| r.enabled() && r.secondary_clicked());
    let pressed_here = secondary_down(ui.ctx()).is_some_and(|point| rect.contains(point))
        && hit.response.as_ref().is_some_and(|r| r.enabled()
            && (r.is_pointer_button_down_on() || r.secondary_clicked()));
    let scroll = *bp.scroller("page");
    let rail = *bp.scroller("steam-home-news");
    // viewport_id() itself reads egui's Context lock. Derive the menu key
    // before data_mut, and keep it distinct from the exact card focus id.
    let menu_state_id = state_id(ui.ctx());
    let opened = ui.ctx().data_mut(|d| {
        let Some(mut state) = take_home_temp::<State>(d, menu_state_id) else { return false; };
        let mut opened = false;
        if state.frame == frame && state.menu.is_none() && !state.retired {
            let previous = state.prior.contains(&witness);
            state.drawn.push(witness.clone());
            if previous && pressed_here {
                state.secondary = Some(witness.clone());
            }
            // Consecutive release frames are not a press witness: a held
            // secondary button may span a reflow which has already settled.
            let exact_secondary = secondary && state.secondary.as_ref() == Some(&witness);
            if previous && bp.focus.last_dir.is_none()
                && ((state.start && hit.focused && !bp.focus.moved) || exact_secondary) {
                state.secondary = None;
                state.menu = Some(Menu { card: witness, selection: 0, opened: frame,
                    painted: 0, paint: None, page_scroll: scroll, rail_scroll: rail });
                opened = true;
            }
        }
        d.insert_temp(menu_state_id, state);
        opened
    });
    if opened {
        bp.focus.take_press();
        bp.focus.suppress_drawer_pointer();
        bp.focus.current = Some(id.with(("news-context-row", 0usize)));
        bp.focus.by_pointer = false;
        bp.focus.moved = false;
        ui.ctx().request_repaint();
    }
    opened
}

pub(super) fn option_focus(ctx: &egui::Context, focus: Option<Id>) -> Option<Id> {
    let menu_state_id = state_id(ctx);
    let state = ctx.data(|d| d.get_temp::<State>(menu_state_id))?;
    let id = focus?;
    (!state.retired && state.menu.is_none() && state.drawn.iter().any(|w| w.id == id)).then_some(id)
}

// A separate explicit restore control remains available even when the last
// article was hidden. The operation is clearly local and scoped to this owner.
pub(super) fn restore_row(bp: &mut BigPicture, ui: &Ui, left: f32, top: f32, width: f32,
    clip: Rect, scale: f32) -> f32 {
    let ctx = ui.ctx();
    let menu_state_id = state_id(ctx);
    let projected = projection_id(ctx);
    let Some(p) = ctx.data(|d| d.get_temp::<Projection>(projected)) else { return 0.0; };
    let Some(value) = p.prefs.value.filter(|v| !v.entries.is_empty()) else { return 0.0; };
    let id = restore_id(p.session);
    let state = ctx.data(|d| d.get_temp::<State>(menu_state_id));
    let active = ui.is_enabled() && menu_allowed(bp) && home_art_interaction_allowed(bp, ui)
        && state.as_ref().is_some_and(|s| !s.retired && s.menu.is_none()
            && (s.scope.owner, s.scope.login, s.scope.launch) == p.session
            && s.scope.visit == p.visit && s.prefs.root == p.prefs.root);
    let rect = Rect::from_min_size(pos2(left, top + 8.0*scale), vec2(width, (44.0*scale).max(32.0)));
    let complete = rect.is_finite() && rect.is_positive() && rect.intersect(clip).intersect(ui.clip_rect()) == rect;
    let controller = bp.focus.controller_press_on(id);
    if active { home_pane_observe_row(ui, id, rect, clip); }
    let hit = active.then(|| bp.focus.item(ui, id, rect, clip, Place::Page));
    let label = t!("Restore hidden news on this device");
    let painter = ui.painter().with_clip_rect(clip);
    painter.rect_filled(rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_7);
    paint::line(&painter, rect.center(), Align2::CENTER_CENTER, label, w::font(18.0*scale),
        SpPalette::HIGH_EMPHASIS, rect.width()-12.0*scale);
    if let Some(r) = hit.as_ref().and_then(|h| h.response.as_ref()) {
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    }
    if active && complete && home_art_interaction_allowed(bp, ui) && ctx.current_pass_index() == 0 && !ctx.will_discard() {
        // Restore needs a fresh contact against the current snapshot and Home
        // visit, not just a click on the same geometry when a read recovers.
        let presentation = id.with((p.visit, &p.prefs.root, p.read_frame));
        let accepted = hit.as_ref().is_some_and(|h| {
            super::super::detail::thread_action_card::home_reader_control(ui, presentation, 0,
                id, rect, clip, h, bp.focus.last_dir.is_none(), controller && state.is_some_and(|s| s.fresh))
        });
        ctx.data_mut(|d| {
            if let Some(mut s) = take_home_temp::<State>(d, menu_state_id) {
                s.restore = Some((rect, s.frame));
                if accepted && s.previous_restore == Some(rect) {
                    s.pending = Some(PendingEdit { scope: s.scope.clone(), edit: Edit::RestoreAll, expected: value, order: None });
                    s.retired = true;
                }
                d.insert_temp(menu_state_id, s);
            }
        });
    }
    rect.bottom() - top
}

struct NewsMenuLayout {
    panel: Rect,
    heading: Rect,
    rows: [Rect; 3],
    labels: [Arc<egui::Galley>; 3],
    pad: f32,
    icon: f32,
}

fn news_menu_layout(painter: &egui::Painter, view: Rect, s: f32, title: &str, text: [&str; 3],
    available: [bool; 3]) -> Option<NewsMenuLayout>
{
    let width = (620.0 * s).min(view.width());
    if !view.is_finite() || !view.is_positive() || width < paint::MIN_HIT_TARGET_PX {
        return None;
    }
    let pad = (12.0 * s).min(width / 8.0);
    let icon = (16.0 * s).min(width / 6.0);
    let labels: [_; 3] = std::array::from_fn(|i| {
        let color = if available[i] { SpPalette::HIGH_EMPHASIS } else { SpPalette::LABEL_SUBTEXT };
        let icon_gutter = if i == 0 { icon + pad } else { 0.0 };
        let mut job = egui::text::LayoutJob::simple(text[i].to_owned(), w::font(18.0 * s),
            color, width - 2.0 * pad - icon_gutter);
        job.wrap.break_anywhere = true;
        painter.layout_job(job)
    });
    let normal = labels.each_ref().map(|galley| (52.0 * s)
        .max(paint::MIN_HIT_TARGET_PX).max(galley.size().y + 12.0 * s).ceil());
    let heights = if normal.iter().sum::<f32>() + 24.0 * s <= view.height() { normal } else {
        labels.each_ref().map(|galley| paint::MIN_HIT_TARGET_PX.max(galley.size().y + 8.0 * s).ceil())
    };
    let controls: f32 = heights.iter().sum();
    if controls > view.height() {
        // Do not register clipped actions with different visual semantics.
        return None;
    }
    let mut title_job = egui::text::LayoutJob::simple(title.to_owned(), w::font_semibold(17.0 * s),
        SpPalette::HIGH_EMPHASIS, width - 2.0 * pad);
    title_job.wrap.break_anywhere = true;
    title_job.wrap.max_rows = 2;
    let heading_budget = view.height() - controls;
    let heading_height = (painter.layout_job(title_job).size().y + 12.0 * s).min(heading_budget);
    let fills_height = heading_height == heading_budget;
    // Keep the measured view endpoints on saturated axes. Reconstructing
    // min/max from a center can exceed the clip even for a full-width panel.
    let left = view.left() + (view.width() - width) * 0.5;
    let right = if width == view.width() { view.right() }
        else { (left + width).min(view.right()) };
    let top = if fills_height { view.top() }
        else { view.top() + (heading_budget - heading_height) * 0.5 };
    let bottom = if fills_height { view.bottom() }
        else { (top + controls + heading_height).min(view.bottom()) };
    // Work back from the actual lower edge so a fractional heading cannot
    // accumulate a rounding shortfall in the last minimum-height action.
    let mut y = bottom;
    let mut rows = std::array::from_fn(|rev| {
        let end = y;
        y = (end - heights[2 - rev]).max(top);
        Rect::from_min_max(pos2(left, y), pos2(right, end))
    });
    rows.reverse();
    if rows.iter().any(|row| row.height() < paint::MIN_HIT_TARGET_PX) {
        return None;
    }
    let heading = Rect::from_min_max(pos2(left, top), pos2(right, y));
    let panel = Rect::from_min_max(heading.min, pos2(right, bottom));
    Some(NewsMenuLayout { panel, heading, rows, labels, pad, icon })
}

#[cfg(test)]
#[test]
fn w52_m24s_home_news_layout_wraps_actions_and_reserves_icon_at_150_percent() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let strings = ["Spieldetails in der Bibliothek anzeigen",
        "Diesen Beitrag auf diesem Gerät ausblenden",
        "Abbrechen"];
    let mut exercised = 0;
    for (width, height) in [(310.0, 390.0), (430.0, 300.0)] {
        let view = Rect::from_min_size(pos2(9.0, 13.0), vec2(width, height));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            if ui.ctx().current_pass_index() != 0 { return; }
            let layout = news_menu_layout(ui.painter(), view, 1.5,
                "Ein besonders langer Titel für die Nachricht", strings, [true; 3]).unwrap();
            assert!(view.contains_rect(layout.panel));
            assert!(layout.labels[0].rows.len() > 1);
            assert!(layout.labels[1].rows.len() > 1);
            assert!(layout.rows.windows(2).all(|pair| pair[0].bottom() == pair[1].top()));
            for (i, (row, galley)) in layout.rows.iter().zip(&layout.labels).enumerate() {
                assert!(view.contains_rect(*row));
                assert!(!galley.elided && galley.size().y < row.height());
                assert!(row.height() >= paint::MIN_HIT_TARGET_PX);
                let content_right = row.left() + layout.pad + galley.size().x;
                let reserved = if i == 0 { layout.icon + layout.pad } else { 0.0 };
                assert!(content_right <= row.right() - layout.pad - reserved + 0.5);
            }
            let too_short = Rect::from_min_size(view.min, vec2(width, 70.0));
            assert!(news_menu_layout(ui.painter(), too_short, 1.5, "Fixture", strings, [true; 3]).is_none());
            exercised += 1;
        });
        textures.finish(&mut out);
    }
    assert_eq!(exercised, 2);
}

#[cfg(test)]
#[test]
fn w53_m42h_news_layout_preserves_fractional_clip_edges_at_all_scales() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let screen = Rect::from_min_max(Pos2::ZERO, pos2(500.0, 650.0));
    // A full-width panel centered with f32 arithmetic used to overshoot
    // this measured right edge by one ULP before any nav or scroll input.
    let full = Rect::from_min_max(pos2(104.958_14, 76.331), pos2(407.199_25, 463.599));
    for (frame, (scale, text)) in [
        (1.0, ["View game details", "Hide this news on this device", "Cancel"]),
        (1.42, ["Afficher les détails de ce jeu dans la bibliothèque",
            "Masquer cette actualité sur cet appareil", "Annuler"]),
        (1.50, ["Spieldetails in der Bibliothek anzeigen",
            "Diesen Beitrag auf diesem Gerät ausblenden", "Abbrechen"]),
        (1.0, ["View game details", "Hide this news on this device", "Cancel"]),
    ].into_iter().enumerate() {
        let clip = if frame == 3 {
            Rect::from_min_max(full.min, pos2(full.right(), full.top() + 157.083))
        } else { full };
        let mut measured = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
            time: Some(frame as f64 * 0.06), ..Default::default() }, |ui| {
            if ui.ctx().current_pass_index() != 0 { return; }
            ui.set_clip_rect(clip);
            let Some(layout) = news_menu_layout(ui.painter(), ui.clip_rect(), scale,
                "A long synthetic news title spans multiple measured rows", text, [true; 3])
                else { return; };
            measured = Some((layout.panel, layout.heading, layout.rows,
                layout.labels.each_ref().map(|label| label.size().y)));
            for row in layout.rows {
                ui.painter().rect_filled(row, CornerRadius::ZERO, Color32::WHITE);
            }
        });
        textures.finish(&mut out);
        let (panel, heading, rows, label_heights) = measured.expect("real layout drawn");
        assert_eq!(panel.left(), clip.left());
        assert_eq!(panel.right(), clip.right());
        assert!(clip.contains_rect(panel));
        assert_eq!(panel.top(), heading.top());
        assert_eq!(heading.bottom(), rows[0].top());
        assert_eq!(panel.bottom(), rows[2].bottom());
        if frame == 3 {
            assert_eq!(panel.top(), clip.top(), "short viewport uses the measured top");
            assert_eq!(panel.bottom(), clip.bottom(), "short viewport uses the measured bottom");
        }
        assert!(rows.windows(2).all(|pair| pair[0].bottom() == pair[1].top()));
        for (row, label_height) in rows.into_iter().zip(label_heights) {
            assert!(panel.contains_rect(row) && clip.contains_rect(row));
            assert!(row.height() >= paint::MIN_HIT_TARGET_PX && row.height() > label_height);
        }
    }
}

#[cfg(test)]
#[test]
fn w52_m24s_home_news_row_retires_touch_across_presentation_and_geometry() {
    use egui::{Event, Modifiers, PointerButton, RawInput, Sense};
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let view = Rect::from_min_size(Pos2::ZERO, vec2(420.0, 320.0));
    let before = Rect::from_min_size(pos2(10.0, 10.0), vec2(360.0, 70.0));
    let after = before.translate(vec2(0.0, 1.0));
    let point = before.center();
    let pointer = |pressed| Event::PointerButton {
        pos: point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
    };
    let down = || vec![Event::PointerMoved(point), pointer(true)];
    let up = || vec![pointer(false)];
    let id = Id::unique("exact-menu-row");
    for (frame, (rect, presentation, events, controller, accepted)) in [
        (before, 1, vec![], false, false),
        (before, 1, down(), false, false),
        (before, 2, up(), false, false),
        (before, 2, vec![], false, false),
        (before, 2, down(), false, false),
        (after, 2, up(), false, false),
        (after, 2, vec![], false, false),
        (after, 2, down(), false, false),
        (after, 2, up(), false, true),
        (after, 2, vec![], true, true),
    ].into_iter().enumerate() {
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(view), events, focused: true,
            time: Some(frame as f64 * 0.06), ..Default::default() }, |ui| {
            if ui.ctx().current_pass_index() != 0 { return; }
            ui.set_clip_rect(view);
            let response = ui.interact(rect, id, Sense::click());
            let hit = Hit { focused: true, glow: 0.0,
                activated: response.clicked() || controller, response: Some(response) };
            assert_eq!(super::super::detail::thread_action_card::home_reader_control(
                ui, Id::unique(presentation), 0, id, rect, view, &hit, true, controller),
                accepted, "frame {frame}");
        });
        textures.finish(&mut out);
    }
}

pub(super) fn draw_menu(bp: &mut BigPicture, ui: &Ui, f: &Frame, model: &HomeModel) -> Option<HomeAction> {
    let current = scope(bp, f.app);
    draw_scoped_menu(bp, ui, model, current.as_ref(), f.view, f.s, |app_id| {
        f.app.state.apps.as_ref().is_some_and(|apps| apps.contains_key(&app_id))
            || f.app.local.games.iter().any(|game| game.app_id == app_id)
    })
}

fn draw_scoped_menu(bp: &mut BigPicture, ui: &Ui, model: &HomeModel, current: Option<&Scope>,
    view: Rect, scale: f32, can_open_game: impl FnOnce(AppId) -> bool) -> Option<HomeAction> {
    let ctx = ui.ctx();
    if !menu_input_pass(ctx) {
        return None;
    }
    let id = state_id(ctx);
    let mut state = ctx.data_mut(|d| take_home_temp::<State>(d, id))?;
    let Some(mut menu) = state.menu.take() else {
        ctx.data_mut(|d| d.insert_temp(id, state)); return None;
    };
    if current != Some(&state.scope) || !home_art_interaction_allowed(bp, ui) {
        close_menu(bp, &menu, false);
        return None;
    }
    // Draw receives the already-filtered feed; re-bind the current title
    // and ordinal, never the card that replaced the old slot.
    let live = home_news_live(ctx).filter(|live| live_matches(&state.scope, live));
    let Some((order, card)) = live.as_ref().and_then(|live| visible_menu_card(&model.news, None, live, &menu.card))
        else { close_menu(bp, &menu, false); return None; };
    menu.card.order = order;
    menu.card.index = card.post_index;
    let can_hide = state.prefs.value.as_ref().is_some_and(|v|
        v.entries.len() < MAX_HIDDEN && !v.entries.contains(&menu.card.key));
    let can_detail = can_open_game(menu.card.key.0);
    let available = [can_detail, can_hide, true];
    let labels = [
        if can_detail { t!("View game details") } else { t!("Game details unavailable") },
        if can_hide { t!("Hide this news on this device") }
            else if state.prefs.value.as_ref().is_some_and(|v| v.entries.len() >= MAX_HIDDEN) {
                t!("Hidden news limit reached")
            } else { t!("Local news preferences unavailable") },
        t!("Cancel"),
    ];
    let view = view.intersect(ui.clip_rect());
    let scale = primitives::sanitize_scale(scale);
    let p = ui.painter().with_clip_rect(view);
    let Some(layout) = news_menu_layout(&p, view, scale, &card.title, labels, available) else {
        close_menu(bp, &menu, true);
        state.retired = true;
        ctx.data_mut(|d| d.insert_temp(id, state));
        return None;
    };
    let rect = layout.panel;
    // Bind both controller and pointer activation to the exact previous
    // drawing, including a reordered or reindexed opener even when the sheet didn't move.
    let edges = |r: Rect| [r.left().to_bits(), r.top().to_bits(), r.right().to_bits(), r.bottom().to_bits()];
    let presentation = crate::bigpicture::screens::private_ui_id(("home-news-context", menu.card.id, menu.opened,
        menu.card.order, menu.card.index, &card.title, labels, available, scale.to_bits(), edges(view), layout.rows.map(edges)));
    let paint = MenuPaint { panel: rect, rows: layout.rows, view, presentation };
    let current = menu.opened != state.frame && menu.painted.saturating_add(1) == state.frame
        && menu.paint.as_ref() == Some(&paint);
    if current && let Some(dir) = bp.focus.last_dir {
        let step = match dir { Dir::Up => -1, Dir::Down => 1, _ => 0 };
        if step != 0 {
            let mut next = menu.selection as isize;
            for _ in 0..3 {
                next = (next + step).clamp(0, 2);
                if available[next as usize] { menu.selection = next as usize; break; }
            }
        }
    }
    if !available[menu.selection] { menu.selection = available.iter().position(|x| *x).unwrap_or(2); }
    bp.focus.current = Some(row_id(&menu, menu.selection));
    bp.focus.by_pointer = false;
    bp.focus.moved = false;
    if !current || bp.focus.last_dir.is_some() { bp.focus.take_press(); }
    p.rect_filled(view, CornerRadius::ZERO, Color32::from_black_alpha(170));
    p.rect_filled(rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
    let header = layout.heading;
    if header.height() >= 24.0 * scale {
        paint::wrapped(&p.with_clip_rect(header), pos2(header.left()+layout.pad, header.top()+6.0*scale),
            &card.title, w::font_semibold(17.0*scale), SpPalette::HIGH_EMPHASIS,
            (header.width()-2.0*layout.pad).max(1.0), 2);
    }
    let mut chosen = None;
    // The gesture guard also checks the current row and bounds against the
    // captured press; a new presentation never borrows the old down event.
    for (i, ((row, galley), text)) in layout.rows.into_iter().zip(layout.labels).zip(labels).enumerate() {
        let id = row_id(&menu, i);
        let controller = bp.focus.controller_press_on(id);
        let hit = bp.focus.item(ui, id, row, if available[i] { view } else { Rect::NOTHING }, Place::Bar);
        if hit.focused && available[i] { menu.selection = i; }
        if hit.focused && available[i] { p.rect_filled(row, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_8); }
        let ink = if available[i] { SpPalette::HIGH_EMPHASIS } else { SpPalette::LABEL_SUBTEXT };
        paint::line_galley(&p, pos2(row.left()+layout.pad, row.center().y), Align2::LEFT_CENTER,
            text, galley, ink);
        if i == 0 {
            // This marks navigation, not another hit target over the label.
            let center = pos2(row.right() - layout.pad - 0.5 * layout.icon, row.center().y);
            let r = layout.icon * 0.28;
            let stroke = egui::Stroke::new((1.5 * scale).max(1.0), ink);
            p.line_segment([center + vec2(-r, -r), center + vec2(r, 0.0)], stroke);
            p.line_segment([center + vec2(r, 0.0), center + vec2(-r, r)], stroke);
        }
        if let Some(r) = &hit.response { r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, available[i], text)); }
        let stable = available[i] && bp.focus.last_dir.is_none();
        let accepted = super::super::detail::thread_action_card::home_reader_control(ui, presentation,
            0, id, row, view, &hit, stable, controller && state.fresh);
        if current && accepted && chosen.is_none() { chosen = Some(i); }
    }
    let mut action = None;
    if let Some(i) = chosen {
        close_menu(bp, &menu, true);
        state.retired = true;
        match i {
            0 => action = Some(HomeAction::OpenGame(menu.card.key.0)),
            1 => if let Some(expected) = state.prefs.value.clone() {
                state.pending = Some(PendingEdit { scope: state.scope.clone(), edit: Edit::Hide(menu.card.key.clone()), expected,
                    order: Some(menu.card.order) });
            },
            _ => {}
        }
        ctx.request_repaint();
    } else {
        menu.painted = state.frame;
        menu.paint = Some(paint);
        *bp.scroller("page") = menu.page_scroll;
        *bp.scroller("steam-home-news") = menu.rail_scroll;
        state.menu = Some(menu);
    }
    ctx.data_mut(|d| d.insert_temp(id, state));
    action
}

pub(super) fn commit_pending(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, model: &HomeModel) {
    let ctx = ui.ctx();
    let id = state_id(ctx);
    let Some(mut state) = ctx.data_mut(|d| take_home_temp::<State>(d, id)) else { return; };
    if let Some(pending) = state.pending.take() {
        if scope(bp, f.app).as_ref() == Some(&pending.scope) && pending.scope == state.scope
            && state.prefs.value.as_ref().is_some_and(|value| Arc::ptr_eq(value, &pending.expected))
            && home_art_interaction_allowed(bp, ui) && ctx.current_pass_index() == 0 && !ctx.will_discard()
            && !cfg!(test) {
            // Never route a local preference to a different config root.
            let outcome = if client::store::config_dir_for_read() == state.prefs.root
                && client::store::config_dir() == state.prefs.root {
                persist_edit(&state.prefs.root, &pending.expected, &pending.edit)
            } else { Err(invalid()) };
            match outcome {
                Ok(next) => {
                    let live = home_news_live(ctx);
                    let remaining: Vec<_> = model.news.iter().filter(|card|
                        !next.entries.contains(&NewsKey(card.app_id, card.gid.clone()))).collect();
                    bp.focus.current = Some(pending.order.and_then(|order| remaining.get(order.min(remaining.len().saturating_sub(1))))
                        .map_or(HomeTab::WhatsNew.id(), |card| news_card_id(live.as_ref(), card)));
                    state.prefs.value = Some(Arc::new(next));
                    bp.focus.by_pointer = false;
                    bp.focus.moved = true;
                }
                Err(_) => {
                    state.prefs.value = if client::store::config_dir_for_read() == state.prefs.root {
                        read_hidden(&state.prefs.root, state.scope.owner).ok().map(Arc::new)
                    } else { None };
                    f.app.toast(f.now, t!("What's New"), t!("Couldn't save local news preferences"));
                }
            }
            // A successful write or a failed compare/readback replaces the
            // presentation snapshot too; never apply it to another session.
            let projected = projection_id(ctx);
            let read_frame = ctx.cumulative_frame_nr();
            let now = ctx.input(|i| i.time);
            ctx.data_mut(|d| {
                if let Some(mut p) = d.get_temp::<Projection>(projected)
                    && p.session == (state.scope.owner, state.scope.login, state.scope.launch)
                    && p.visit == state.scope.visit && p.prefs.root == state.prefs.root
                {
                    p.prefs = state.prefs.clone();
                    p.retry_at = p.prefs.value.is_none().then_some(now + HIDDEN_RETRY_SECONDS);
                    p.read_frame = read_frame;
                    d.insert_temp(projected, p);
                }
            });
            ctx.request_repaint();
        }
    }
    ctx.data_mut(|d| d.insert_temp(id, state));
}

#[cfg(test)]
pub(super) fn with_synthetic_hidden(ctx: &egui::Context, model: &HomeModel, card: &HomeNewsCard) {
    let scope = Scope { owner: 42, login: 9, launch: 1, visit: 1,
        country: "us".into(), language: i18n::language().steam_name() };
    sync_projection(ctx, Some(&scope), PathBuf::new(), model, |_, owner|
        Hidden::empty(owner).edited(&Edit::Hide(NewsKey(card.app_id, card.gid.clone()))).ok_or_else(invalid));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w53_hidden_news_projection_survives_tab_switch_and_drawer_without_false_dot() {
        let root = tempfile::tempdir().unwrap();
        let other_root = tempfile::tempdir().unwrap();
        let mut model = super::super::tests::sample_home_model(HomeTab::WhatsNew);
        model.news[0].gid = "fixture-hidden".into();
        let a = model.news[0].clone();
        let key = NewsKey(a.app_id, a.gid.clone());
        let mut scope = Scope { owner: 42, login: 3, launch: 7, visit: 11, country: "us".into(), language: "english" };
        persist_edit(root.path(), &Hidden::empty(scope.owner), &Edit::Hide(key.clone())).unwrap();
        let mut live = HomeNewsLive { scope_valid: true, online: true, pending: false, failed: false,
            exhausted: false, owner: scope.owner, login_epoch: scope.login, country: scope.country.clone(),
            language: scope.language, articles: vec![(a.app_id, a.post_index, a.gid.clone())], missing_return_origin: None };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.tab = Tab::Home;
        let view = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0));
        for step in 0..16 {
            model.active_tab = match step { 1 => HomeTab::Friends, 2 => HomeTab::Recommended, _ => HomeTab::WhatsNew };
            bp.steam_home_tab = model.active_tab;
            bp.menu = (step == 3).then(|| crate::bigpicture::menu::Menu::new(1.0));
            bp.quick_access = (step == 4).then(|| crate::bigpicture::quick_access::QuickAccess::new(1.0, Default::default()));
            bp.launch_dialog = step == 5;
            if step == 7 {
                scope.language = "french";
                live.language = scope.language;
                let mut b = a.clone();
                b.app_id += 1; // Same gid is a different game's real event.
                live.articles.insert(0, (b.app_id, b.post_index, b.gid.clone()));
                model.news.insert(0, b);
            }
            live.online = step != 8;
            // Seed a disk change after the cached read. Relocalization, overlays
            // and offline return do not reload, but a new login/launch/visit does.
            if step == 1 {
                let hidden = read_hidden(root.path(), scope.owner).unwrap();
                persist_edit(root.path(), &hidden, &Edit::RestoreAll).unwrap();
            }
            if step == 10 { scope.login += 1; live.login_epoch = scope.login; }
            if step == 11 {
                persist_edit(root.path(), &Hidden::empty(scope.owner), &Edit::Hide(key.clone())).unwrap();
                scope.launch += 1;
            }
            if step == 13 { scope.owner += 1; live.owner = scope.owner; }
            if step == 15 { scope.owner = 42; live.owner = 42; scope.visit += 1; }
            let dir = if step == 12 { other_root.path() } else { root.path() };
            let mut sample = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: step != 6,
                time: Some(step as f64), ..Default::default() }, |ui| {
                begin_scoped(&mut bp, ui, &model, Some(&live), (step != 14).then(|| scope.clone()),
                    false, false, dir.to_owned());
                let filtered = hidden_projection(ui.ctx(), &model);
                let visible = filtered.as_ref().unwrap_or(&model);
                let menu_key = state_id(ui.ctx());
                let has_menu_state = ui.ctx().data(|d| d.get_temp::<State>(menu_key).is_some());
                sample = Some((visible.news.len(), visible.news.iter().any(|c| c.app_id == a.app_id),
                    hidden_in_feed(ui.ctx()), has_menu_state, blocking(ui.ctx())));
            });
            textures.finish(&mut out);
            let hidden = step < 10 || step == 11 || step == 15;
            let menu_enabled = !matches!(step, 1..=6 | 14);
            assert_eq!(sample, Some((model.news.len() - usize::from(hidden), !hidden, hidden, menu_enabled, false)),
                "Home step {step}: hidden rows and menu authorization have independent lifetimes");
        }
    }

    #[test]
    fn w53_hidden_news_permission_retry_requires_current_snapshot_and_fresh_restore() {
        let root = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let mut model = super::super::tests::sample_home_model(HomeTab::WhatsNew);
        model.news[0].gid = "retry-fixture-a".into();
        let a = model.news[0].clone();
        let key = NewsKey(a.app_id, a.gid.clone());
        let scope = Scope { owner: 42, login: 3, launch: 7, visit: 11, country: "us".into(), language: "english" };
        let mut live = HomeNewsLive { scope_valid: true, online: true, pending: false, failed: false,
            exhausted: false, owner: scope.owner, login_epoch: scope.login, country: scope.country.clone(),
            language: scope.language, articles: vec![(a.app_id, a.post_index, a.gid.clone())], missing_return_origin: None };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.tab = Tab::Home;
        bp.steam_home_tab = HomeTab::WhatsNew;
        let view = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0));
        let point = pos2(100.0, 48.0);
        let mut reads = 0;
        persist_edit(root.path(), &Hidden::empty(scope.owner), &Edit::Hide(key.clone())).unwrap();
        for (step, time) in [0.0, 0.05, 0.1, 2.05, 4.1, 4.2, 4.3, 4.4, 4.5, 6.7, 8.8, 10.9, 13.0, 15.1].into_iter().enumerate() {
            let mut current = scope.clone();
            if step == 8 { current.login += 1; }
            if step == 9 { current.launch += 1; }
            if step == 10 { current.visit += 1; }
            if step == 11 { current.owner += 1; }
            let dir = if step >= 12 || step == 7 { empty.path() } else { root.path() };
            live.login_epoch = current.login;
            live.owner = current.owner;
            let events = if matches!(step, 1 | 4) {
                vec![egui::Event::PointerMoved(point), egui::Event::PointerButton {
                    pos: point, button: egui::PointerButton::Primary, pressed: step == 1,
                    modifiers: egui::Modifiers::NONE,
                }]
            } else { vec![] };
            let press = matches!(step, 5 | 6 | 8..=12);
            let mut observed = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), focused: true, time: Some(time), events, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, press);
                bp.focus.current = Some(restore_id((current.owner, current.login, current.launch)));
                bp.focus.by_pointer = false;
                bp.recording_fresh_a = press && step != 5;
                begin_scoped_with_reader(&mut bp, ui, &model, Some(&live), Some(current.clone()),
                    false, false, dir.to_owned(), |root, owner| {
                        reads += 1;
                        if step < 4 || matches!(step, 8..=11) { Err(io::ErrorKind::PermissionDenied.into()) }
                        else { read_hidden(root, owner) }
                    });
                let hidden = hidden_projection(ui.ctx(), &model)
                    .is_some_and(|filtered| !filtered.news.iter().any(|c| c.app_id == a.app_id && c.gid == a.gid));
                let restore = restore_row(&mut bp, ui, 30.0, 20.0, 280.0, view, 1.0) > 0.0;
                let id = state_id(ui.ctx());
                let pending = ui.ctx().data(|d| d.get_temp::<State>(id))
                    .and_then(|s| s.pending)
                    .is_some_and(|p| matches!(p.edit, Edit::RestoreAll) && p.expected.entries.contains(&key));
                observed = Some((hidden, restore, pending));
            });
            textures.finish(&mut out);
            let recovered = matches!(step, 4..=6);
            assert_eq!(observed, Some((recovered, recovered, step == 6)), "step {step}");
            assert_eq!(reads, [1, 1, 1, 2, 3, 3, 3, 4, 5, 6, 7, 8, 9, 9][step], "step {step}");
            assert!(read_hidden(root.path(), scope.owner).unwrap().entries.contains(&key), "fixture is not mutated");
        }
    }

    #[test]
    fn w52_news_local_hidden_is_single_event_and_account_scoped() {
        let a = NewsKey(7, "fixture-a".into());
        let b = NewsKey(7, "fixture-b".into());
        let c = NewsKey(8, "fixture-a".into());
        let hidden = Hidden::empty(42).edited(&Edit::Hide(a.clone())).unwrap();
        assert!(hidden.entries.contains(&a));
        assert!(!hidden.entries.contains(&b) && !hidden.entries.contains(&c));
        assert!(!hidden.valid(43));
        assert_eq!(hidden.edited(&Edit::RestoreAll).unwrap(), Hidden::empty(42));
        assert!(hidden.edited(&Edit::Hide(a)).is_none());
    }
    #[test]
    fn w52_news_prefs_write_readback_and_reject_damaged_or_changed_fixture() {
        // Isolated synthetic root; never select the machine's real config.
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let a = NewsKey(7, "fixture-a".into());
        let b = NewsKey(7, "fixture-b".into());
        let empty = read_hidden(root, 42).unwrap();
        let first = persist_edit(root, &empty, &Edit::Hide(a.clone())).unwrap();
        assert_eq!(read_hidden(root, 42).unwrap(), first);
        assert_eq!(read_hidden(root, 43).unwrap(), Hidden::empty(43));
        assert!(persist_edit(root, &empty, &Edit::Hide(b.clone())).is_err());
        assert_eq!(read_hidden(root, 42).unwrap(), first);
        let path = pref_path(root, 42);
        std::fs::write(&path, b"not-json").unwrap();
        assert!(read_hidden(root, 42).is_err());
        assert!(persist_edit(root, &first, &Edit::Hide(b)).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"not-json");
        std::fs::write(&path, serde_json::to_vec(&first).unwrap()).unwrap();
        assert_eq!(persist_edit(root, &first, &Edit::RestoreAll).unwrap(), empty);
    }
    #[test]
    fn w52_news_exact_witness_rejects_duplicate_and_stale_ordinal() {
        let mut live = HomeNewsLive { scope_valid: true, online: true, pending: false, failed: false,
            exhausted: false, owner: 42, login_epoch: 9, country: "us".into(), language: "english",
            articles: vec![(7, 1, "fixture-a".into())], missing_return_origin: None };
        let mut card = HomeNewsCard { app_id: 7, post_index: 1, gid: "fixture-a".into(), title: "fixture".into(),
            summary: String::new(), source_label: String::new(), date_label: String::new(), image_urls: vec![] };
        let key = card_key(&live, &card).unwrap();
        live.articles.push((7, 2, "fixture-a".into()));
        assert!(card_key(&live, &card).is_none());
        live.articles.remove(0);
        assert!(card_key(&live, &card).is_none());
        card.post_index = 2;
        assert_eq!(card_key(&live, &card), Some(key));
        live.scope_valid = false;
        assert!(card_key(&live, &card).is_none());
    }

    #[test]
    fn m17f_home_news_menu_take_preserves_real_witness_and_retirement() {
        let ctx = egui::Context::default();
        let id = state_id(&ctx);
        let scope = Scope { owner: 42, login: 1, launch: 2, visit: 3, country: "us".into(), language: "english" };
        let rect = Rect::from_min_size(pos2(2.0, 4.0), vec2(128.0, 96.0));
        let witness = Witness { key: NewsKey(7, "fixture-a".into()), id: Id::unique("fixture-news"), order: 0, index: 1, rect };
        let expected = Arc::new(Hidden::empty(scope.owner));
        ctx.data_mut(|d| {
            assert!(take_home_temp::<State>(d, id).is_none());
            let mut state = State::new(scope.clone(), 12, Preference { root: PathBuf::new(), value: Some(expected.clone()) });
            state.prior.push(witness.clone());
            state.pending = Some(PendingEdit { scope: scope.clone(), edit: Edit::Hide(witness.key.clone()),
                expected: expected.clone(), order: Some(0) });
            state.menu = Some(Menu { card: witness.clone(), selection: 0, opened: 11, painted: 12,
                paint: Some(MenuPaint { panel: rect, rows: [rect; 3], view: rect, presentation: Id::NULL }), page_scroll: Scroller::default(), rail_scroll: Scroller::default() });
            state.retired = true;
            let prior_allocation = state.prior.as_ptr();
            d.insert_temp(id, state);
            let state = take_home_temp::<State>(d, id).unwrap();
            assert_eq!(state.prior.as_ptr(), prior_allocation); // one-shot move, not a feed clone
            assert!(state.retired && state.prior.contains(&witness));
            assert!(back_matches(&state, Some(&scope), 13));
            assert!(!back_matches(&state, None, 13));
            assert!(Arc::ptr_eq(state.prefs.value.as_ref().unwrap(), &expected));
            assert!(Arc::ptr_eq(&state.pending.as_ref().unwrap().expected, &expected));
            assert!(take_home_temp::<State>(d, id).is_none());
            d.insert_temp(id, state);
            assert!(take_home_temp::<State>(d, id).is_some());
            assert!(take_home_temp::<State>(d, id).is_none());
        });
    }

    #[test]
    fn w52_m17h_news_menu_context_access_and_exact_card_key_do_not_reenter() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let rect = Rect::from_min_size(pos2(30.0, 90.0), vec2(128.0, 96.0));
        let card_id = Id::unique("fixture-visible-news-card");
        let menu_id = state_id(&ctx);
        assert_ne!(card_id, menu_id);
        let scope = Scope { owner: 42, login: 9, launch: 2, visit: 3,
            country: "us".into(), language: "english" };
        let live = HomeNewsLive { scope_valid: true, online: true, pending: false, failed: false,
            exhausted: false, owner: 42, login_epoch: 9, country: "us".into(), language: "english",
            articles: vec![(7, 1, "fixture-visible".into()), (7, 2, "fixture-hidden".into())], missing_return_origin: None };
        let card = |post_index, gid: &str| HomeNewsCard {
            app_id: 7, post_index, gid: gid.into(), title: "fixture".into(),
            summary: String::new(), source_label: String::new(), date_label: String::new(), image_urls: vec![],
        };
        let model = HomeModel {
            installed_ready: true, carousel: vec![], active_tab: HomeTab::WhatsNew,
            show_whats_new: true, news_loading: false,
            news: vec![card(1,"fixture-visible"), card(2,"fixture-hidden")],
            updates: vec![], popular: vec![], specials: HomeSpecials::Inactive,
            online_friends_count: 0, friends: vec![], friend_owner: None, friend_favorites: vec![],
            friend_activity: HomeFriendActivity::Inactive, recommended: vec![],
            store_scope: None, store_unconfirmed: false,
        };
        let hidden = Arc::new(Hidden::empty(scope.owner)
            .edited(&Edit::Hide(NewsKey(7, "fixture-hidden".into()))).unwrap());
        let hit = Hit { focused: true, activated: false, glow: 0.0, response: None };
        for step in 0..2 {
            let mut exercised = false;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(clip), focused: true, time: Some(1.0 + f64::from(step)), ..Default::default()
            }, |ui| {
                if ui.ctx().current_pass_index() != 0 { return; }
                ui.set_clip_rect(clip);
                assert!(home_art_interaction_allowed(&bp, ui));
                bp.focus.begin(ui, None, false);
                bp.focus.moved = false;
                bp.focus.last_dir = None;
                let frame = ui.ctx().cumulative_frame_nr();
                let menu_id = state_id(ui.ctx());
                let mut state = if step == 0 {
                    State::new(scope.clone(), frame, Preference { root: PathBuf::new(), value: Some(hidden.clone()) })
                } else {
                    ui.ctx().data_mut(|d| take_home_temp::<State>(d, menu_id)).unwrap()
                };
                sync_projection(ui.ctx(), Some(&scope), PathBuf::new(), &model,
                    |_, _| Ok((*hidden).clone()));
                state.advance(frame, step == 1, true);
                ui.ctx().data_mut(|d| d.insert_temp(menu_id, state));
                assert!(hidden_in_feed(ui.ctx()));
                let projected = hidden_projection(ui.ctx(), &model).unwrap();
                assert_eq!(projected.news.len(), 1);
                assert_eq!(projected.news[0].gid, "fixture-visible");
                assert_eq!(restore_focus(ui.ctx()), Some(restore_id((scope.owner, scope.login, scope.launch))));
                assert!(!blocking(ui.ctx()));
                if step == 0 {
                    let height = restore_row(&mut bp, ui, 30.0, 250.0, 280.0, clip, 1.0);
                    assert!(height > 0.0);
                    let saved = ui.ctx().data(|d| d.get_temp::<State>(menu_id)).unwrap();
                    assert!(saved.restore.is_some() && saved.pending.is_none());
                }
                assert_eq!(offer(&mut bp, ui, Some(&live), &model.news[0], 0, card_id,
                    rect, clip, true, &hit), step == 1);
                assert_eq!(blocking(ui.ctx()), step == 1);
                assert_eq!(option_focus(ui.ctx(), Some(card_id)), (step == 0).then_some(card_id));
                let saved = ui.ctx().data(|d| d.get_temp::<State>(menu_id)).unwrap();
                assert_eq!(saved.drawn.len(), 1);
                assert_eq!(saved.drawn[0].id, card_id);
                assert!(saved.pending.is_none());
                if step == 1 {
                    let menu = saved.menu.as_ref().unwrap();
                    assert_eq!(menu.card.id, card_id);
                    assert_eq!(bp.focus.current, Some(card_id.with(("news-context-row", 0usize))));
                }
                exercised = true;
            });
            textures.finish(&mut out);
            assert!(exercised);
        }
    }

    #[test]
    fn w53_open_news_menu_survives_other_app_sync_shift_and_discard_pass() {
        let scope = Scope { owner: 42, login: 9, launch: 2, visit: 3,
            country: "us".into(), language: "english" };
        let card = |app_id, post_index, gid: &str| HomeNewsCard {
            app_id, post_index, gid: gid.into(), title: format!("Fixture article {gid}"),
            summary: String::new(), source_label: String::new(), date_label: String::new(), image_urls: vec![],
        };
        let a = card(7, 1, "a");
        let older = card(7, 2, "older");
        let b = card(8, 1, "b");
        let c = card(9, 1, "c");
        let new_same_app = card(7, 1, "new-same-app");
        let reindexed = card(7, 3, "a");
        for scale in [1.0, 1.42, 1.5] {
            // Keep, remove, duplicate, relocalize, change owner, switch tab,
            // reindex within one app, or lose the feed while offline.
            for scenario in 0..8 {
                let ctx = egui::Context::default();
                ctx.options_mut(|opt| opt.max_passes = std::num::NonZeroUsize::new(2).unwrap());
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                let view = Rect::from_min_size(Pos2::ZERO, vec2(840.0, 660.0));
                let rect = Rect::from_min_size(pos2(30.0, 90.0), vec2(128.0, 96.0));
                let mut model = HomeModel {
                    installed_ready: true, carousel: vec![], active_tab: HomeTab::WhatsNew,
                    show_whats_new: true, news_loading: false, news: vec![],
                    updates: vec![], popular: vec![], specials: HomeSpecials::Inactive,
                    online_friends_count: 0, friends: vec![], friend_owner: None, friend_favorites: vec![],
                    friend_activity: HomeFriendActivity::Inactive, recommended: vec![],
                    store_scope: None, store_unconfirmed: false,
                };
                let mut live = HomeNewsLive { scope_valid: true, online: true, pending: false, failed: false,
                    exhausted: false, owner: scope.owner, login_epoch: scope.login,
                    country: scope.country.clone(), language: scope.language,
                    articles: vec![(7, 1, "a".into()), (7, 2, "older".into())], missing_return_origin: None };
                let target = news_card_id(Some(&live), &a);
                let menu_focus = target.with(("news-context-row", 0usize));
                let menu_id = state_id(&ctx);
                let mut original_presentation = None;
                for step in 0..match scenario { 0 => 5, 6 => 6, _ => 4 } {
                    let mut current = scope.clone();
                    model.news = match (step, scenario) {
                        (0 | 1, _) => vec![a.clone(), older.clone()],
                        (2, _) | (3, 1) => vec![b.clone(), older.clone()],
                        (3, 2) => vec![b.clone(), a.clone(), a.clone(), older.clone()],
                        (3, 6) => vec![reindexed.clone(), new_same_app.clone(), older.clone()],
                        (3, 7) => vec![],
                        (3, _) => vec![b.clone(), a.clone(), older.clone()],
                        (4 | 5, 6) => vec![c.clone(), new_same_app.clone(), reindexed.clone(), older.clone()],
                        _ => vec![c.clone(), b.clone(), a.clone(), older.clone()],
                    };
                    if step >= 2 && live.articles.len() == 2 {
                        live.articles.extend([(8, 1, "b".into()), (9, 1, "c".into())]);
                    }
                    if step == 3 && scenario == 6 {
                        live.articles[0] = (7, 1, "new-same-app".into());
                        live.articles.push((7, 3, "a".into()));
                    }
                    if step == 3 && scenario == 7 {
                        live.online = false;
                        live.articles.clear();
                    }
                    if step == 3 && scenario == 3 { current.language = "french"; }
                    if step == 3 && scenario == 4 { current.owner += 1; current.login += 1; }
                    live.language = current.language;
                    live.owner = current.owner;
                    live.login_epoch = current.login;
                    let mut events = Vec::new();
                    if scenario == 6 {
                        let point = rect.center();
                        if matches!(step, 3 | 4) {
                            if step == 3 { events.push(egui::Event::PointerMoved(point)); }
                            events.push(egui::Event::PointerButton { pos: point,
                                button: egui::PointerButton::Primary, pressed: step == 3,
                                modifiers: egui::Modifiers::NONE });
                        }
                        if matches!(step, 4 | 5) {
                            events.push(egui::Event::Key { key: egui::Key::Escape, physical_key: None,
                                pressed: true, repeat: step == 5, modifiers: egui::Modifiers::NONE });
                        }
                    }
                    let mut samples = Vec::new();
                    let mut out = ctx.run_ui(egui::RawInput {
                        events, screen_rect: Some(view), focused: true, time: Some(step as f64 * 0.06),
                        ..Default::default()
                    }, |ui| {
                        let pass = ui.ctx().current_pass_index();
                        if step == 2 && pass == 0 {
                            ui.ctx().request_discard("synthetic Home news viewport refit");
                        }
                        ui.set_clip_rect(view);
                        if step != 2 { bp.focus.begin(ui, None, false); }
                        let back = (step == 4 || (step == 5 && scenario == 6))
                            && consume_scoped_back(&mut bp, ui.ctx(), Some(&current));
                        begin_scoped(&mut bp, ui, &model, Some(&live), Some(current.clone()),
                            step == 1, step == 3 && scenario == 5, PathBuf::new());
                        ui.ctx().data_mut(|d| d.insert_temp(home_news_live_id(), live.clone()));
                        if step < 2 {
                            let hit = Hit { focused: true, activated: false, glow: 0.0, response: None };
                            offer(&mut bp, ui, Some(&live), &a, 0, target, rect, view, true, &hit);
                        }
                        if scenario == 6 && matches!(step, 4 | 5) {
                            assert!(blocking(ui.ctx()), "Back shields the underlying card from the same-frame input");
                            assert!(option_focus(ui.ctx(), Some(target)).is_none(), "cancel cannot reopen the menu");
                        }
                        let action = draw_scoped_menu(&mut bp, ui, &model, Some(&current), view, scale, |_| true);
                        let (order, restoring, index, presentation, pending) = ui.ctx()
                            .data(|d| d.get_temp::<State>(menu_id))
                            .map_or((None, false, None, None, false), |s| (
                                s.menu.as_ref().map(|m| m.card.order),
                                s.back_restore.is_some(),
                                s.menu.as_ref().map(|m| m.card.index),
                                s.menu.as_ref().and_then(|m| m.paint.as_ref()).map(|p| p.presentation),
                                s.pending.is_some(),
                            ));
                        samples.push((pass, order, restoring, bp.focus.current, back, action.is_some(),
                            index, presentation, pending));
                    });
                    textures.finish(&mut out);
                    assert!(samples.iter().all(|sample| !sample.5 && !sample.8),
                        "navigation alone must not dispatch or queue a preference edit");
                    match (step, scenario) {
                        (1, _) => {
                            assert_eq!(samples[0].1, Some(0), "actual two-pass witness opens");
                            original_presentation = samples[0].7;
                        }
                        (2, _) => {
                            assert!(samples.len() > 1, "must actually run a secondary egui pass");
                            assert!(samples.iter().all(|sample| sample.1 == Some(0)
                                && sample.3 == Some(menu_focus)), "discarded/secondary passes are non-destructive");
                        }
                        (3, 0) => {
                            assert_eq!(samples[0].1, Some(1));
                            assert_eq!(samples[0].3, Some(menu_focus));
                            assert!(!out.shapes.is_empty(), "exact same menu is painted on the reordered card");
                        }
                        (3, 6) => {
                            assert_eq!(samples[0].1, Some(0), "same visible order");
                            assert_eq!(samples[0].3, Some(menu_focus));
                            assert_eq!(samples[0].6, Some(3), "current index is rebound, never old slot");
                            assert!(samples[0].7.is_some() && samples[0].7 != original_presentation,
                                "the old press cannot authorize a newly indexed presentation");
                        }
                        (3, 1..=4 | 7) => {
                            assert_eq!(samples[0].1, None);
                            assert_eq!(samples[0].3, Some(HomeTab::WhatsNew.id()));
                        }
                        (3, 5) => assert_eq!(samples[0].1, None, "shoulder input still closes"),
                        (4, 0 | 6) => assert_eq!(samples[0],
                            (0, None, false, Some(target), true, false, None, None, false),
                            "B must return to the authentic article after another insertion"),
                        (5, 6) => assert_eq!(samples[0],
                            (0, None, false, Some(target), true, false, None, None, false),
                            "held keyboard Back cannot escape Home or displace the exact focus"),
                        _ => {}
                    }
                }
            }
        }
    }

    #[test]
    fn w53_m42h_news_secondary_down_does_not_follow_a_settled_reorder() {
        use egui::{Event, Modifiers, PointerButton, RawInput, Sense};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.tab = Tab::Home;
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(420.0, 350.0));
        let rect = Rect::from_min_size(pos2(52.0, 78.0), vec2(230.0, 145.0));
        let point = rect.center();
        let pointer = |pressed| Event::PointerButton { pos: point, button: PointerButton::Secondary,
            pressed, modifiers: Modifiers::NONE };
        let scope = Scope { owner: 42, login: 9, launch: 2, visit: 3,
            country: "us".into(), language: "english" };
        let mk = |app_id, gid: &str| HomeNewsCard { app_id, post_index: 1, gid: gid.into(),
            title: format!("Synthetic article {gid}"), summary: String::new(), source_label: String::new(),
            date_label: String::new(), image_urls: vec![] };
        let a = mk(7, "same-card");
        let preceding = mk(8, "new-card");
        let live = HomeNewsLive { scope_valid: true, online: true, pending: false, failed: false,
            exhausted: false, owner: scope.owner, login_epoch: scope.login, country: scope.country.clone(),
            language: scope.language, articles: vec![(7, 1, a.gid.clone()), (8, 1, preceding.gid.clone())],
            missing_return_origin: None };
        let id = news_card_id(Some(&live), &a);
        let mut model = super::super::tests::sample_home_model(HomeTab::WhatsNew);
        for (step, events) in [
            vec![],
            vec![Event::PointerMoved(point), pointer(true)],
            vec![],
            vec![pointer(false)],
            vec![Event::PointerMoved(point), pointer(true)],
            vec![pointer(false)],
            vec![],
        ].into_iter().enumerate() {
            let order = usize::from(step >= 2);
            model.news = if order == 0 { vec![a.clone()] } else { vec![preceding.clone(), a.clone()] };
            let mut sampled = None;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(clip), events, focused: true,
                time: Some(step as f64 * 0.06), ..Default::default() }, |ui| {
                if ui.ctx().current_pass_index() != 0 { return; }
                ui.set_clip_rect(clip);
                bp.focus.begin(ui, None, false);
                let back = step == 6 && consume_scoped_back(&mut bp, ui.ctx(), Some(&scope));
                begin_scoped(&mut bp, ui, &model, Some(&live), Some(scope.clone()),
                    false, false, PathBuf::new());
                let response = ui.interact(rect, id, Sense::click());
                let released = response.secondary_clicked();
                let hit = Hit { focused: false, activated: false, glow: 0.0, response: Some(response) };
                let opened = offer(&mut bp, ui, Some(&live), &a, order, id, rect, clip, true, &hit);
                ui.ctx().data_mut(|d| d.insert_temp(home_news_live_id(), live.clone()));
                if step == 5 { draw_scoped_menu(&mut bp, ui, &model, Some(&scope), clip, 1.0, |_| true); }
                sampled = Some((released, opened, back, bp.focus.current));
            });
            textures.finish(&mut out);
            let (released, opened, back, focused) = sampled.expect("real input pass");
            if step == 3 || step == 5 {
                assert!(released, "egui itself reports both exact-ID releases");
            }
            assert_eq!(opened, step == 5, "only a new down in the settled order may open, step {step}");
            if step == 6 {
                assert!(back);
                assert_eq!(focused, Some(id), "B restores the exact original article, never its previous ordinal");
            }
        }
    }

    #[test]
    fn w52_news_menu_scope_and_geometry_are_not_replaceable() {
        let scope = Scope { owner: 42, login: 1, launch: 2, visit: 3, country: "us".into(), language: "english" };
        let mut other = scope.clone();
        other.login += 1;
        assert_ne!(scope, other);
        other = scope.clone(); other.visit += 1;
        assert_ne!(scope, other);
        let rect = Rect::from_min_size(pos2(2.0, 4.0), vec2(128.0, 96.0));
        let witness = Witness { key: NewsKey(7, "fixture-a".into()), id: Id::unique("fixture-news"), order: 0, index: 1, rect };
        for changed in [Witness { order: 1, ..witness.clone() },
            Witness { index: 2, ..witness.clone() },
            Witness { rect: rect.translate(vec2(1.0, 0.0)), ..witness.clone() }] {
            assert!(changed != witness);
        }
        let mut state = State::new(scope, 10, Preference { root: PathBuf::new(), value: None });
        state.drawn.push(witness.clone());
        state.advance(11, true, false);
        assert!(state.prior.contains(&witness));
        state.advance(12, true, false);
        assert!(!state.prior.contains(&witness));
        let current = state.scope.clone();
        state.menu = Some(Menu { card: witness, selection: 0, opened: 11, painted: 12,
            paint: Some(MenuPaint { panel: rect, rows: [rect; 3], view: rect, presentation: Id::NULL }), page_scroll: Scroller::default(), rail_scroll: Scroller::default() });
        assert!(back_matches(&state, Some(&current), 13));
        assert!(!back_matches(&state, Some(&other), 13));
        assert!(!back_matches(&state, Some(&current), 14));
        assert!(!back_matches(&state, None, 13));
    }

    #[test]
    fn w52_m27y_news_menu_held_back_fence_blocks_repeat_without_old_action() {
        let scope = Scope { owner: 42, login: 1, launch: 2, visit: 3, country: "us".into(), language: "english" };
        let other = Scope { visit: 4, ..scope.clone() };
        let mut state = State::new(scope.clone(), 20, Preference { root: PathBuf::new(), value: None });
        assert!(!back_fence_blocks(&state, Some(&scope), 20, true));
        state.back_fence = Some(20);
        // Same-frame duplicate B or next-frame held Escape repeat is fenced.
        assert!(back_fence_blocks(&state, Some(&scope), 20, false));
        assert!(back_fence_blocks(&state, Some(&scope), 21, true));
        // Fresh non-repeat Escape on next frame, later frame, or different scope is not fenced.
        assert!(!back_fence_blocks(&state, Some(&scope), 21, false));
        assert!(!back_fence_blocks(&state, Some(&scope), 22, true));
        assert!(!back_fence_blocks(&state, Some(&other), 21, true));
        assert!(!back_fence_blocks(&state, None, 21, true));
    }

    fn m54y_fixture_card(app_id: AppId, post_index: usize, gid: &str) -> HomeNewsCard {
        HomeNewsCard {
            app_id,
            post_index,
            gid: gid.into(),
            title: "Identical display title".into(),
            summary: String::new(),
            source_label: String::new(),
            date_label: String::new(),
            image_urls: vec![],
        }
    }

    fn m54y_fixture_feed(cards: &[HomeNewsCard]) -> (Scope, HomeNewsLive, HomeModel) {
        let scope = Scope {
            owner: 42,
            login: 9,
            launch: 2,
            visit: 3,
            country: "us".into(),
            language: "english",
        };
        let live = HomeNewsLive {
            scope_valid: true,
            online: true,
            pending: false,
            failed: false,
            exhausted: false,
            owner: scope.owner,
            login_epoch: scope.login,
            country: scope.country.clone(),
            language: scope.language,
            articles: cards.iter().map(|c| (c.app_id, c.post_index, c.gid.clone())).collect(),
            missing_return_origin: None,
        };
        let model = HomeModel {
            installed_ready: true,
            carousel: vec![],
            active_tab: HomeTab::WhatsNew,
            show_whats_new: true,
            news_loading: false,
            news: cards.to_vec(),
            updates: vec![],
            popular: vec![],
            specials: HomeSpecials::Inactive,
            online_friends_count: 0,
            friends: vec![],
            friend_owner: None,
            friend_favorites: vec![],
            friend_activity: HomeFriendActivity::Inactive,
            recommended: vec![],
            store_scope: None,
            store_unconfirmed: false,
        };
        (scope, live, model)
    }

    #[test]
    fn m54y_news_rebound_key_round_trips_without_hiding_same_title_siblings() {
        let root = tempfile::tempdir().unwrap();
        let a = m54y_fixture_card(7, 1, "original");
        let same_app = m54y_fixture_card(7, 1, "replacement");
        let same_gid = m54y_fixture_card(8, 1, "original");
        let (_, old_live, _) = m54y_fixture_feed(std::slice::from_ref(&a));
        let opener = Witness {
            key: card_key(&old_live, &a).unwrap(),
            id: news_card_id(Some(&old_live), &a),
            order: 0,
            index: 1,
            rect: Rect::from_min_size(pos2(20.0, 40.0), vec2(160.0, 96.0)),
        };
        let a = HomeNewsCard { post_index: 3, ..a };
        let (scope, new_live, model) = m54y_fixture_feed(&[same_app, same_gid, a]);
        let baseline = read_hidden(root.path(), scope.owner).unwrap();
        let (order, current) = visible_menu_card(&model.news, Some(&baseline), &new_live, &opener)
            .expect("retains the authenticated story rather than its old ordinal");
        assert_eq!((order, current.app_id, current.post_index), (2, 7, 3));
        let key = card_key(&new_live, current).unwrap();
        assert_eq!(key, opener.key);
        let saved = persist_edit(root.path(), &baseline, &Edit::Hide(key.clone())).unwrap();
        assert_eq!(read_hidden(root.path(), scope.owner).unwrap(), saved);
        assert_eq!(read_hidden(root.path(), scope.owner + 1).unwrap(), Hidden::empty(scope.owner + 1));

        // Reopening reads the actual synthetic file; projection is not a
        // mutation, and sibling records may share either component of the key.
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            sync_projection(ui.ctx(), Some(&scope), root.path().to_owned(), &model, read_hidden);
            let projected = hidden_projection(ui.ctx(), &model).unwrap();
            assert_eq!(
                projected.news.iter().map(|c| (c.app_id, c.gid.as_str())).collect::<Vec<_>>(),
                vec![(7, "replacement"), (8, "original")],
            );
            assert!(visible_menu_card(&model.news, Some(&saved), &new_live, &opener).is_none());
            assert!(restore_focus(ui.ctx()).is_some());
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert_eq!(saved.entries.into_iter().collect::<Vec<_>>(), vec![key]);
    }

    #[test]
    fn m54y_news_back_on_empty_refresh_retires_menu_without_reusing_card_focus() {
        let card = m54y_fixture_card(7, 1, "only-story");
        let (scope, live, mut model) = m54y_fixture_feed(std::slice::from_ref(&card));
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.tab = Tab::Home;
        bp.steam_home_tab = HomeTab::WhatsNew;
        let id = news_card_id(Some(&live), &card);
        let view = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 400.0));
        let rect = Rect::from_min_size(pos2(30.0, 64.0), vec2(160.0, 96.0));

        for step in 0..4 {
            if step == 2 {
                // Back is routed before the freshly emptied feed is painted.
                model.news.clear();
            }
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view),
                focused: true,
                time: Some(step as f64 * 0.06),
                ..Default::default()
            }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, false);
                if step >= 2 {
                    assert_eq!(consume_scoped_back(&mut bp, ui.ctx(), Some(&scope)), step == 2);
                }
                begin_scoped(&mut bp, ui, &model, Some(&live), Some(scope.clone()),
                    step == 1, false, PathBuf::new());
                if step < 2 {
                    let hit = Hit { focused: true, activated: false, glow: 0.0, response: None };
                    assert_eq!(offer(&mut bp, ui, Some(&live), &card, 0, id, rect, view, true, &hit), step == 1);
                }
                if step == 1 {
                    // Seed the paint receipt at this test boundary. The press,
                    // Back dispatch, rebind, and retirement are the real code.
                    let state_key = state_id(ui.ctx());
                    let frame = ui.ctx().cumulative_frame_nr();
                    ui.ctx().data_mut(|d| {
                        let mut state = take_home_temp::<State>(d, state_key).unwrap();
                        let menu = state.menu.as_mut().unwrap();
                        menu.painted = frame;
                        menu.paint = Some(MenuPaint {
                            panel: view, rows: [rect; 3], view, presentation: id,
                        });
                        d.insert_temp(state_key, state);
                    });
                }
                if step >= 2 {
                    let state_key = state_id(ui.ctx());
                    let state = ui.ctx().data(|d| d.get_temp::<State>(state_key));
                    assert!(state.is_some_and(|s| s.menu.is_none() && s.pending.is_none() && s.back_restore.is_none()));
                    assert_eq!(bp.focus.current, Some(HomeTab::WhatsNew.id()));
                    assert_eq!(blocking(ui.ctx()), step == 2, "only the retiring input frame stays shielded");
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }
}
