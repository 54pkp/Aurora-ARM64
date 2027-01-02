//! Controller reader for Steam Community game news. The library's What's
//! New shelf uses a different data source and its indices are not news IDs.
use super::*;
use super::super::steam_skin::SpPalette;
use crate::builtin::hub::rich::{self, Block};
use client::hub::News;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use client::hub::NEWS_LIST;
use egui::{Pos2, Stroke, StrokeKind};
use model::SteamId;
use std::sync::Arc;

#[derive(Clone, PartialEq)]
pub(crate) enum View {
    Games(Arc<[(AppId, String)]>),
    // A friend feed occurrence is not a news gid or a Workshop file.
    // Store only its opaque event identity and visit scope; never keep
    // an obsolete private text snapshot when the scoped feed is retired.
    Feed {event:Id,origin:Id,launch:u64,login:u64,language:&'static str},
    Headlines(AppId),
    // Freeze the selected text once. A late cache replacement must not
    // replace the article under the reader or cause a reparse per frame.
    // The inactive title/body are a pair from this same frozen snapshot.
    Article { app: AppId, gid: u64, title: Arc<str>, text: Arc<str>, alternate: Option<(Arc<str>, Arc<str>)>, revealed: bool,
        login: u64, news_scope: u64, time: u64, language: Arc<str> },
}

impl std::fmt::Debug for View {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.key())
    }
}

impl View {
    pub(crate) fn key(&self) -> String {
        match self {
            Self::Games(_) => "games".into(),
            Self::Feed {event,..} => format!("feed/{event:?}"),
            Self::Headlines(app) => format!("list/{app}"),
            Self::Article { app, gid, .. } => format!("post/{app}/{gid}"),
        }
    }

    pub(super) fn feed(event:Id,origin:Id,launch:u64,login:u64,language:&'static str)->Self{
        Self::Feed{event,origin,launch,login,language}
    }

    fn article(app: AppId, gid: u64, news: &News, login: u64, news_scope: u64, language: &str) -> Self {
        let (hidden_title, shown_title) = article_title_versions(&news.title, true);
        let title: Arc<str> = hidden_title.into();
        let (source, truncated) = article_body_source(&news.contents);
        let doc = rich::parse(source);
        let (hidden_text, body_spoilers) = body(&doc.blocks, &doc.links, false);
        let text: Arc<str> = mark_article_end(hidden_text, truncated).into();
        // The existing alternate.is_some() footer and A action cover spoilers
        // in either section. Share the unchanged section rather than reparse
        // the source on toggle; both sections always switch together.
        let alternate = (shown_title.is_some() || body_spoilers).then(|| (
            shown_title.map(Arc::from).unwrap_or_else(|| title.clone()),
            if body_spoilers {
                mark_article_end(body(&doc.blocks, &doc.links, true).0, truncated).into()
            } else {
                text.clone()
            },
        ));
        Self::Article { app, gid, title, text, alternate, revealed: false,
            login, news_scope, time: news.time, language: language.into() }
    }

    pub(crate) fn is_current_article(&self, login: u64, news_scope: u64, language: &str) -> bool {
        matches!(self, Self::Article { login: opened_login, news_scope: opened_scope, language: opened, .. }
            if *opened_login == login && *opened_scope == news_scope && opened.as_ref() == language)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn locale_retry_target(
        &self, app: &crate::app::SteamApp, owner: SteamId, visit: u64, viewport: egui::ViewportId,
    ) -> Option<Id> {
        let Self::Article { app: game, gid, login, news_scope, language: opened, .. } = self else {
            return None;
        };
        let language = i18n::language().steam_name();
        if *login == 0 || *login != app.qam_identity_epochs().0
            || *news_scope != app.state.hub.news_scope() || opened.as_ref() == language
            || app.demo || app.exiting || app.state.playing.is_some() || !app.state.online()
            || super::super::identity::viewer(&app.state) != Some(owner)
        {
            return None;
        }
        let read = app.state.hub.news_read(owner, *game, language, NEWS_LIST, false);
        can_retry_article_locale(&read).then(|| article_retry_id(
            article_route(owner, *game, *gid, *login, *news_scope, visit, viewport), language))
    }

    pub(crate) fn toggle(&mut self) {
        if let Self::Article { title, text, alternate: Some((other_title, other_text)), revealed, .. } = self {
            std::mem::swap(title, other_title);
            std::mem::swap(text, other_text);
            *revealed = !*revealed;
        }
    }
}

fn session_key() -> Id {
    Id::unique("bp-community-news-session")
}

fn game_row_id(owner: SteamId, app: AppId) -> Id {
    Id::unique(("news-game", owner, app))
}

fn post_row_id(owner: SteamId, app: AppId, gid: u64) -> Id {
    Id::unique(("news-post", owner, app, gid))
}

fn anchor_game(bp: &mut BigPicture, owner: SteamId, app: AppId) {
    bp.focus.current = Some(game_row_id(owner, app));
    bp.focus.by_pointer = false;
}

fn anchor_post(bp: &mut BigPicture, owner: SteamId, app: AppId, gid: u64) {
    bp.focus.current = Some(post_row_id(owner, app, gid));
    bp.focus.by_pointer = false;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SessionTransition {
    purge_all: bool,
    purge_errors: bool,
}

/// Tracks account, connection, and active app transitions so stale requests
/// from a prior account, offline session, or abandoned game never keep the
/// current view stuck loading or displaying foreign data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NewsSession {
    owner: SteamId,
    login: u64,
    news_scope: u64,
    language: &'static str,
    online: bool,
    in_flight: Option<(SteamId, AppId)>,
    stale_wait: bool,
    post_anchor: Option<(SteamId, AppId, u64, PostNeighbors)>,
    pending_return_focus: Option<(SteamId, u64, Id)>,
    post_return: Option<(SteamId, AppId, u64, u64, PostNeighbors)>,
    // Last explicitly opened headline, measured in the real viewport.
    // Keep no article text or ordinal; the surrounding session binds login,
    // book generation and language. Store float bits for exact Eq semantics.
    post_position: Option<(SteamId, AppId, u64, u32)>,
    list_visit: Option<(SteamId,AppId,u64)>,
    auto_started: Option<(SteamId, AppId, u64)>,
    headline_window: Option<(AppId, HeadlineWindow)>,
}

impl NewsSession {
    fn observe(&mut self, owner: SteamId, online: bool) -> SessionTransition {
        if self.owner != 0 && self.owner != owner {
            *self = Self { owner, online, stale_wait: true, ..Default::default() };
            return SessionTransition { purge_all: true, purge_errors: true };
        }
        if !online {
            let had_flight = self.in_flight.take().is_some();
            if had_flight || self.online {
                self.stale_wait = true;
            }
            self.owner = owner;
            self.online = false;
            return SessionTransition { purge_all: false, purge_errors: false };
        }
        if self.owner == owner && !self.online && online {
            self.in_flight = None;
            self.stale_wait = true;
            self.online = true;
            return SessionTransition { purge_all: false, purge_errors: true };
        }
        self.owner = owner;
        self.online = online;
        SessionTransition { purge_all: false, purge_errors: false }
    }

    fn sync_active_app(&mut self, owner: SteamId, app: Option<AppId>) {
        if let Some((req_owner, req_app)) = self.in_flight {
            if req_owner != owner || Some(req_app) != app {
                self.in_flight = None;
                self.stale_wait = true;
            }
        }
    }

    fn retain_post_return(&mut self, owner: SteamId, app: AppId, visit: u64,
        current: Option<Id>, abandon: bool, active: bool) {
        // A covered or discarded visit can have no opener on its focus
        // rail yet. It cannot erase the saved return before the live draw.
        if !active {
            return;
        }
        let key=Some((owner,app,visit));
        let entered=self.list_visit!=key;
        self.list_visit=key;
        if abandon || self.post_return.is_some_and(|(o,a,v,..)| (o,a,v)!=(owner,app,visit)) {
            self.post_return=None;
            self.post_position=None;
        }
        if entered && !abandon && self.post_return.is_none()
            && let Some((o,a,gid,neighbor))=self.post_anchor
            && (o,a)==(owner,app) && current==Some(post_row_id(owner,app,gid))
        {
            self.post_return=Some((owner,app,visit,gid,neighbor));
        }
        if entered && self.post_return.is_none() {
            self.post_position=None;
        }
    }

    fn remember_post_position(&mut self, owner:SteamId, app:AppId, gid:u64, gap:f32) {
        self.post_position = gap.is_finite().then_some((owner,app,gid,gap.to_bits()));
    }

    fn take_return_position(&mut self, owner:SteamId, app:AppId, target:Id) -> Option<f32> {
        let (o,a,gid,gap)=self.post_position.take()?;
        ((o,a)==(owner,app) && target==post_row_id(owner,app,gid)).then(||f32::from_bits(gap))
    }

    fn resolve_return(&mut self, owner: SteamId, app: AppId, visit:u64, gids:&[u64], refreshing:bool) -> Option<Id> {
        let (o,a,v,gid,neighbor)=self.post_return?;
        if (o,a,v)!=(owner,app,visit) {
            self.post_return=None;
            self.post_position=None;
            return None;
        }
        // A scoped reread can still expose the prior list. An exact opener
        // can be restored immediately, but a provisional absence is not
        // evidence to spend the receipt on another row. Offline the cache
        // is the only available answer, so it can use the normal fallback.
        if refreshing && !gids.contains(&gid) {
            return None;
        }
        let target=resolve_post_focus(owner, app, gids, Some((o,a,gid,neighbor)))?;
        self.post_return=None;
        Some(target)
    }

    fn take_visible_return(
        &mut self,
        owner: SteamId,
        app: AppId,
        visit: u64,
        gids: &[u64],
        refreshing: bool,
        viewport: Rect,
    ) -> Option<(Id, Option<f32>)> {
        // A resize or transition may leave the page active but its clipped
        // viewport empty. Geometry will be available on a later draw.
        if !viewport.is_finite() || !viewport.is_positive() {
            return None;
        }
        let target = self.resolve_return(owner, app, visit, gids, refreshing)?;
        Some((target, self.take_return_position(owner, app, target)))
    }

    fn headline_window(&self, app: AppId) -> HeadlineWindow {
        self.headline_window.filter(|(current, _)| *current == app)
            .map_or(HeadlineWindow::All, |(_, window)| window)
    }

    fn auto_request(&mut self, owner: SteamId, app: AppId, visit: u64, read: &client::hub::NewsRead) -> bool {
        let key = Some((owner, app, visit));
        if self.auto_started == key {
            return false;
        }
        self.auto_started = key;
        read.result.is_none() && read.can_retry()
    }

    fn start_request(&mut self, owner: SteamId, app: AppId) {
        self.in_flight = Some((owner, app));
        self.stale_wait = false;
    }

    fn finish_request(&mut self, owner: SteamId, app: AppId) {
        if self.in_flight == Some((owner, app)) {
            self.in_flight = None;
        }
    }

    fn allows_wait(&self, owner: SteamId, app: AppId) -> bool {
        self.online
            && !self.stale_wait
            && (self.in_flight.is_none() || self.in_flight == Some((owner, app)))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum HeadlineWindow {
    #[default]
    All,
    Week,
    Month,
}

impl HeadlineWindow {
    fn next(self) -> Self {
        match self { Self::All => Self::Week, Self::Week => Self::Month, Self::Month => Self::All }
    }

    fn label(self) -> &'static str {
        match self { Self::All => t!("All time"), Self::Week => t!("Week"), Self::Month => t!("Month") }
    }

    fn seconds(self) -> Option<u64> {
        match self { Self::All => None, Self::Week => Some(7 * 86_400), Self::Month => Some(30 * 86_400) }
    }

    fn contains(self, now: u64, publication: u64) -> bool {
        self.seconds().is_none_or(|seconds| valid_publication(publication)
            && now.checked_sub(publication).is_some_and(|age| age <= seconds))
    }

    fn next_boundary(self, now: u64, publication: u64) -> Option<u64> {
        let seconds = self.seconds()?;
        if now == 0 || !valid_publication(publication) { return None; }
        if publication > now { return Some(publication - now); }
        (seconds + 1).checked_sub(now - publication).filter(|delay| *delay != 0)
    }
}

fn valid_publication(unix: u64) -> bool {
    // The source is Steam rtime32. Missing or out-of-domain dates are not
    // displayed or counted as recent, but remain readable in All time.
    unix != 0 && u32::try_from(unix).is_ok()
}

fn publication_date(unix: u64) -> Option<String> {
    valid_publication(unix).then(|| ui::date(unix))
}

fn can_retry_article_locale(read: &client::hub::NewsRead) -> bool {
    read.can_retry() && read.result.as_deref().is_some_and(Result::is_err)
        && !region_denied(read.result.as_deref())
}

fn article_retry_id(route: Id, language: &str) -> Id {
    route.with(("retry-locale", language))
}

fn article_route(owner: SteamId, app: AppId, gid: u64, login: u64, news_scope: u64,
    visit: u64, viewport: egui::ViewportId) -> Id {
    Id::new(("community-article-flow", owner, app, gid, login, news_scope, visit, viewport))
}

fn article_position_hold(
    ctx: &egui::Context,
    key: Id,
    unavailable: Option<(f32, f32)>,
) -> Option<(f32, f32)> {
    ctx.data_mut(|data| {
        if let Some(position) = unavailable {
            return Some(*data.get_temp_mut_or_insert_with(key, || position));
        }
        let held = data.get_temp::<(f32, f32)>(key);
        data.remove::<(f32, f32)>(key);
        held
    })
}

fn reader_action(
    ctx: &egui::Context, key: Id, scope: Id, id: Id, rect: Rect, visible: bool, hit: &Hit,
    moving: bool,
) -> bool {
    // Use the same two-frame geometry/contact fence as the actual headline
    // rows. A newly exposed control cannot inherit press/release from its old
    // rectangle, language, viewport or reader visit.
    if !visible { return false; }
    let prior = ctx.data(|d| d.get_temp::<ReaderRowsPaint>(key));
    let mut painted = ReaderRowsPaint::new(scope, ctx.cumulative_frame_nr());
    let (down, held, released) = reader_pointer_edges(ctx);
    let (stable, pointer) = painted.record(prior.as_ref(), id, rect, down, held, released);
    ctx.data_mut(|d| d.insert_temp(key, painted));
    hit.activated && stable && !moving
        && (hit.response.as_ref().is_none_or(|response| !response.clicked()) || pointer)
}

fn offline_title(link: &client::Link) -> &'static str {
    match link {
        client::Link::Reconnecting { .. } => t!("Reconnecting…"),
        _ => t!("Steam offline"),
    }
}

fn headline_empty_state(
    online: bool,
    link: &client::Link,
    cached: Option<&Result<Vec<News>, String>>,
    has_valid_items: bool,
) -> Option<(&'static str, &'static str, bool)> {
    if has_valid_items {
        return None;
    }
    if !online {
        return Some((offline_title(link), t!("This page needs a connection to Steam."), false));
    }
    match cached {
        Some(Err(err)) if regional_error(err) => Some((t!("Article unavailable"), t!("Steam reports that this content is restricted in your region."), false)),
        None | Some(Err(_)) => Some((t!("Couldn't load news"), t!("Check back later."), true)),
        Some(Ok(list)) if list.is_empty() => {
            Some((t!("No news yet"), t!("This game hasn't posted any news."), true))
        }
        Some(Ok(_)) => Some((t!("Article unavailable"), t!("Check back later."), true)),
    }
}

// Bound parsing work before passing untrusted news markup to the text-only renderer.
fn bounded(raw: &str, max_bytes: usize) -> &str {
    let mut end = raw.len().min(max_bytes);
    while !raw.is_char_boundary(end) { end -= 1; }
    &raw[..end]
}

const ARTICLE_BODY_LIMIT: usize = 32 * 1024;

fn article_body_source(raw: &str) -> (&str, bool) {
    let prefix = bounded(raw, ARTICLE_BODY_LIMIT);
    if prefix.len() == raw.len() {
        return (prefix, false);
    }
    // The rich parser would render an unfinished tag as literal text. Drop
    // the partial token before interpreting the bounded prefix. Never search
    // the unbounded remainder for its terminator or expose a sliced URL.
    let mut end = prefix.len();
    for (open, close) in [('[', ']'), ('<', '>')] {
        let tail = prefix.rfind(close).map_or(0, |i| i + 1);
        if let Some((i, _)) = prefix[tail..].match_indices(open).find(|(i, _)| {
            raw.as_bytes().get(tail + *i + 1).is_some_and(|b| {
                b.is_ascii_alphanumeric() || matches!(*b, b'/' | b'!' | b'*')
            })
        }) {
            end = end.min(tail + i);
        }
    }
    (&prefix[..end], true)
}

fn mark_article_end(mut text: String, truncated: bool) -> String {
    if truncated {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        // A separate continuation mark, independent of markup and locale.
        text.push('…');
    }
    text
}

fn regional_error(error: &str) -> bool {
    let message = bounded(error, 512).to_ascii_lowercase();
    ["not available in your region", "not available in your country", "region restricted", "region-restricted",
        "restrictedcountry", "restricted in your region", "unavailable for legal reasons", "http 451"].iter().any(|marker| message.contains(*marker))
}

fn region_denied(cached: Option<&Result<Vec<News>, String>>) -> bool {
    matches!(cached, Some(Err(error)) if regional_error(error))
}

fn article_title(raw: &str) -> String {
    // The headline list always projects the concealed title, regardless of
    // any reader state. It does not even construct a revealed version.
    article_title_versions(raw, false).0
}

fn article_title_versions(raw: &str, prepare_reveal: bool) -> (String, Option<String>) {
    let src = bounded(raw, 1024);
    // The full reader scrolls. A row-preview character limit must not
    // discard the end of the actual article title.
    if !src.contains(['<', '[']) {
        return (clean_article_heading(src), None);
    }
    let doc = rich::parse(src);
    // Headings remain plain text without link destinations, as before.
    let (hidden, spoilers) = body(&doc.blocks, &[], false);
    let revealed = (prepare_reveal && spoilers)
        .then(|| clean_article_heading(&body(&doc.blocks, &[], true).0));
    (clean_article_heading(&hidden), revealed)
}

fn safe_body_char(c: char) -> bool {
    (matches!(c, '\n' | '\t') || !c.is_control())
        && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

// Keep author line breaks for the scrolling article. Normalize CRLF once,
// strip controls/bidi overrides, and do not let a run of empty lines swallow
// the reading viewport. Previews deliberately fold the same text to spaces.
fn clean_article_heading(raw: &str) -> String {
    raw.split(['\r', '\n', '\u{2028}', '\u{2029}'])
        .filter_map(|line| {
            let safe: String = line.chars().filter(|&c| safe_body_char(c)).collect();
            let line = safe.split_whitespace().collect::<Vec<_>>().join(" ");
            (!line.is_empty()).then_some(line)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn sanitize_title(raw: &str) -> String {
    let preview = clean_article_heading(raw).replace('\n', " ");
    preview.chars().take(96).collect::<String>().trim_end().to_owned()
}

type PostNeighbors = [Option<u64>; 2];

fn adjacent_gids(gids: &[u64], target: u64) -> PostNeighbors {
    let Some(pos) = gids.iter().position(|&g| g == target) else {
        return [None, None];
    };
    [
        gids.get(pos + 1).copied(),
        pos.checked_sub(1).map(|i| gids[i]),
    ]
}

fn resolve_post_focus(
    owner: SteamId,
    app: AppId,
    gids: &[u64],
    anchor: Option<(SteamId, AppId, u64, PostNeighbors)>,
) -> Option<Id> {
    let (a_owner, a_app, gid, neighbors) = anchor?;
    if a_owner != owner || a_app != app {
        return None;
    }
    if gids.contains(&gid) {
        return Some(post_row_id(owner, app, gid));
    }
    neighbors
        .into_iter()
        .flatten()
        .find(|n| gids.contains(n))
        .or_else(|| gids.first().copied())
        .map(|id| post_row_id(owner, app, id))
}

// A restored/fallback focus is not a confirm for the row that now occupies
// the old slot. A fresh controller edge or touch is required on a later pass.
fn reveal_news_anchor(bp: &mut BigPicture, target: Id) {
    bp.focus.take_press();
    bp.focus.current = Some(target);
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
    bp.preferred = Some(target);
}

fn news_row_fully_visible(row: Rect, clip: Rect) -> bool {
    row.is_finite() && row.is_positive() && clip.is_finite() && clip.contains_rect(row)
}

// Keep the same live card at its old position inside the viewport, even
// when refreshed row heights/order moved its content coordinate. Clamp the
// visible gap for a changed viewport/row height; ordinary page bounds still
// clamp the returned scroll after the real content height is known.
fn return_scroll(gap:f32, row:Rect, view:Rect, old_scroll:f32)->Option<f32> {
    if !gap.is_finite() || !row.is_finite() || !row.is_positive()
        || !view.is_finite() || !view.is_positive() || !old_scroll.is_finite() {
        return None;
    }
    let relative=gap.clamp(0.0,(view.height()-row.height()).max(0.0));
    let target=old_scroll+row.top()-view.top()-relative;
    target.is_finite().then_some(target.max(0.0))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn request(f: &mut Frame, owner: SteamId, app: AppId, retry: bool) -> bool {
    match super::broadcasts::with_home(f, |home, ctx| home.pad_news(ctx, owner, app, retry)) {
        Some(accepted) => accepted,
        None => {
            f.actions.push(Action::Toast(t!("This page isn't available").into()));
            false
        }
    }
}

// These are reader text, not a navigation target. Reject URL forms which
// could expose credentials or spoof the visible text, even if a URL parser
// normalizes them. Keep the exact accepted URL (including path/query/fragment).
fn inline_readout_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.chars().any(|c| c.is_whitespace() || !safe_body_char(c)) {
        return None;
    }
    let checked = store::html::valid_http_url(raw)?;
    let (_, rest) = checked.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    (!authority.contains('@')).then_some(checked)
}

// One parsed link ID can span multiple styled text runs or paragraphs. Do
// not expose its destination if any of those runs are still behind a spoiler.
fn concealed_links(blocks: &[Block]) -> std::collections::HashSet<usize> {
    let mut ids = std::collections::HashSet::new();
    let mut stack: Vec<_> = blocks.iter().collect();
    while let Some(block) = stack.pop() {
        match block {
            Block::Para(spans) => ids.extend(
                spans.iter().filter(|span| span.style.spoiler).filter_map(|span| span.style.link),
            ),
            Block::Quote(nested) => stack.extend(nested),
            _ => {}
        }
    }
    ids
}

// Only render the text, including validated inline destinations. No link
// handlers, remote images or embedded players are created by this reader.
fn body(blocks: &[Block], links: &[String], reveal: bool) -> (String, bool) {
    let concealed = if !reveal && !links.is_empty() {
        concealed_links(blocks)
    } else {
        Default::default()
    };
    let mut emitted = std::collections::HashSet::new();
    let mut spoilers = false;
    let mut result = String::new();
    let mut stack: Vec<_> = blocks.iter().rev().collect();
    while let Some(block) = stack.pop() {
        match block {
            Block::Para(spans) => {
                let mut hidden = false;
                for group in spans.chunk_by(|a, b| a.style.link == b.style.link) {
                    let start = result.len();
                    for span in group {
                        if reveal || !span.style.spoiler {
                            result.extend(span.text.chars().filter(|&c| safe_body_char(c)));
                        } else if !hidden {
                            spoilers = true;
                            result.push_str(&format!("[{}]", t!("Spoiler")));
                        }
                        hidden = span.style.spoiler;
                    }
                    if let Some(id) = group[0].style.link
                        && !concealed.contains(&id)
                        && !result[start..].trim().is_empty()
                        && !emitted.contains(&id)
                        && let Some(url) = links.get(id).and_then(|raw| inline_readout_url(raw))
                    {
                        if result[start..].trim() != url {
                            result.push_str(" (");
                            result.push_str(&url);
                            result.push(')');
                        }
                        emitted.insert(id);
                    }
                }
            }
            Block::Code(text) => result.extend(text.chars().filter(|&c| safe_body_char(c))),
            Block::Quote(nested) => {
                stack.extend(nested.iter().rev());
                continue;
            }
            Block::Image(_) => result.push_str(t!("[Image]")),
            Block::Video(_) => result.push_str(&format!("[{}]", t!("Video"))),
            Block::Hr => result.push_str("——"),
        }
        result.push_str("\n\n");
    }
    (result.trim().to_owned(), spoilers)
}

fn items(list: &[News]) -> impl Iterator<Item = (u64, &News)> {
    items_preferring(list, None)
}

fn repost_key(news: &News) -> Option<(&str, u64, &str)> {
    // Only collapse a repost when we have the full matching body and
    // a known feed for each row. A reader preview is not identity evidence.
    let title = news.title.trim();
    let contents = news.contents.as_str();
    if title.is_empty() || news.time == 0 || news.feed.trim().is_empty()
        || contents.len() > ARTICLE_BODY_LIMIT || contents.trim().is_empty()
    {
        return None;
    }
    Some((title, news.time, contents))
}

fn items_preferring(list: &[News], preferred: Option<u64>) -> impl Iterator<Item = (u64, &News)> {
    // When a verified alias remains in the list, keep the exact opener
    // instead of letting the first matching repost take its row on return.
    let preferred = preferred.filter(|&gid| gid != 0).and_then(|gid| {
        list.iter()
            .find(|post| post.id.parse::<u64>().ok() == Some(gid))
            .and_then(repost_key)
            .map(|key| (gid, key))
    });
    let mut seen = std::collections::HashSet::new();
    // The feed has at most NEWS_LIST rows. Comparing the title and time
    // first avoids hashing every full body on each paint.
    let mut reposts = Vec::new();
    list.iter().filter_map(move |news| {
        let gid = news.id.parse::<u64>().ok()?;
        if gid == 0 || !seen.insert(gid) {
            return None;
        }
        if let Some(key) = repost_key(news) {
            if preferred.is_some_and(|(selected, selected_key)| gid != selected && key == selected_key)
                || reposts.contains(&key)
            {
                return None;
            }
            reposts.push(key);
        }
        Some((gid, news))
    })
}

fn current_article(rows: &[News], gid: u64) -> Option<&News> {
    let mut matches = rows.iter().filter(|row| gid != 0 && row.id.parse::<u64>().ok() == Some(gid));
    let answer = matches.next()?;
    matches.next().is_none().then_some(answer)
}

fn headline_rows(read: &client::hub::NewsRead) -> Vec<(u64, &News)> {
    headline_rows_preferring(read,None)
}
fn headline_rows_preferring(read:&client::hub::NewsRead,preferred:Option<u64>)->Vec<(u64,&News)> {
    // A scoped refresh leaves its preceding answer in the same read book.
    // Keep real rows (and their focus/scroll range) until the book replaces them.
    match read.result.as_deref() {
        Some(Ok(rows)) if !read.region => items_preferring(rows,preferred).collect(),
        _ => Vec::new(),
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn paint_headline_wait(painter: &egui::Painter, origin: Pos2, width: f32, scale: f32, color: Color32) -> f32 {
    let text = paint::wrapped(painter, origin, t!("Loading…"), w::font(19.0 * scale), color, width, 2);
    // A cold or empty refresh paints status only: no preferred row, hit,
    // or paint witness that can lend a pending gesture to a real headline.
    text.bottom().max(origin.y + (62.0 * scale).max(44.0)) + (10.0 * scale).max(6.0)
}
#[cfg(test)]
#[test]
fn w53_m44a_headlines_cold_wait_does_not_lend_an_input_witness() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 240.0));
    let bounds = Rect::from_min_size(pos2(20.0, 50.0), vec2(300.0, 62.0));
    let scope = Id::new(("news-list", 7, 42, "english"));
    let id = scope.with(31);
    let mut prior = None;
    // First contact starts before the read settles; the fresh one begins
    // on a row already painted in this exact read scope.
    for (n, (waiting, edge)) in [(true, None), (true, Some(true)), (false, Some(false)),
        (false, None), (false, Some(true)), (false, Some(false))]
        .into_iter().enumerate()
    {
        let events = edge.map(|pressed| vec![
            egui::Event::PointerMoved(bounds.center()),
            egui::Event::PointerButton {
                pos: bounds.center(), button: egui::PointerButton::Primary,
                pressed, modifiers: egui::Modifiers::NONE,
            },
        ]).unwrap_or_default();
        let mut observed = None;
        let mut current = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
            if ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard() {
                return;
            }
            let mut rows = ReaderRowsPaint::new(scope, ui.ctx().cumulative_frame_nr());
            if waiting {
                let bottom = paint_headline_wait(ui.painter(), bounds.min, bounds.width(), 1.0, Color32::WHITE);
                observed = Some((bottom >= bounds.bottom(), false));
            } else {
                let hit = ui.interact(bounds, id, egui::Sense::click());
                let (down, held, released) = reader_pointer_edges(ui.ctx());
                let (stable, pointer) = rows.record(prior.as_ref(), id, bounds, down, held, released);
                observed = Some((stable, hit.clicked() && pointer));
            }
            current = Some(rows);
        });
        textures.finish(&mut out);
        if waiting {
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.job.text == t!("Loading…"))));
        }
        let rows = current.unwrap();
        assert_eq!(rows.rows.len(), usize::from(!waiting));
        assert_eq!(observed, Some((waiting || n >= 3, n == 5)));
        prior = Some(rows);
    }
}


// The waiting/failure surface has no navigable headline. A gesture
// aimed at Retry (or at reaching it by controller) is not a new row
// choice and must not spend the previous opener's return receipt.
fn headline_navigation_has_rows(read: &client::hub::NewsRead) -> bool {
    !read.region && read.result.as_deref().is_some_and(|answer| match answer {
        Ok(rows) => items(rows).next().is_some(),
        Err(_) => false,
    })
}

fn steam_row_colors(focused: bool) -> (Color32, Color32, Color32, Color32, Color32) {
    if focused {
        (
            SpPalette::FOCUS_BG,
            SpPalette::FOCUS_INK,
            SpPalette::GREYNEUTRAL_6,
            SpPalette::FOCUS_BG,
            SpPalette::FOCUS_INK,
        )
    } else {
        (
            SpPalette::GREYNEUTRAL_6,
            SpPalette::HIGH_EMPHASIS,
            SpPalette::GREYNEUTRAL_11,
            SpPalette::GREYNEUTRAL_8,
            SpPalette::BLUE_8,
        )
    }
}

fn suppress_outer_ring_if_steam(bp: &mut BigPicture, steam_skin: bool, focused: bool) {
    if steam_skin && focused {
        bp.focus.hide_ring();
    }
}

#[derive(Clone, Debug)]
pub(super) struct ReaderRowsPaint {
    pub(super) scope: Id,
    pub(super) frame:u64,
    pub(super) rows:Vec<(Id,Rect)>,
    pub(super) contact:Option<(Id,Rect)>,
}
impl ReaderRowsPaint {
    pub(super) fn new(scope:Id,frame:u64)->Self{
        Self{scope,frame,rows:Vec::new(),contact:None}
    }
    pub(super) fn follows(&self,old:&Self)->bool {
        old.scope==self.scope && old.frame.checked_add(1)==Some(self.frame)
    }
    pub(super) fn stable(&self,old:Option<&Self>,id:Id,rect:Rect)->bool{
        old.is_some_and(|old|self.follows(old)&&old.rows.contains(&(id,rect)))
    }
    pub(super) fn record(&mut self,old:Option<&Self>,id:Id,rect:Rect,
        pressed:Option<Pos2>,held:bool,release:bool) -> (bool,bool) {
        let stable=self.stable(old,id,rect);
        let began=stable && pressed.is_some_and(|p|rect.contains(p));
        let continued=stable && old.is_some_and(|old|old.contact==Some((id,rect)));
        let pointer=release && (began || continued);
        if held && (began || continued) {self.contact=Some((id,rect));}
        self.rows.push((id,rect));
        (stable,pointer)
    }
}

pub(super) fn reader_pointer_edges(ctx:&egui::Context)->(Option<Pos2>,bool,bool){
    ctx.input(|i| {
        let pressed=i.events.iter().rev().find_map(|e|match e {
            egui::Event::PointerButton {pos,button:egui::PointerButton::Primary,pressed:true,..}=>Some(*pos),
            _=>None,
        });
        (pressed,i.pointer.primary_down(),i.pointer.button_released(egui::PointerButton::Primary))
    })
}

#[derive(Clone)]
struct FlowBlock {
    id:Id,start:f32,end:f32,galley:Option<Arc<egui::Galley>>,
    relative:bool, parallel: Option<Id>,
}

impl FlowBlock {
    fn same_reading_anchor(&self, other: &Self) -> bool {
        self.id == other.id && self.relative == other.relative
            && match (&self.galley, &other.galley) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a.job.text == b.job.text,
                (None, None) => true,
                _ => false,
            }
    }
}

#[derive(Clone)]
pub(super) struct ArticleFlow {
    scope:Id,frame:u64,blocks:Vec<FlowBlock>,
    // When the positional index is full, retain only the actual last
    // measured block separately. The capped index is not an end witness.
    overflow_tail: Option<FlowBlock>,
    scroll_end: Option<f32>,
    forward_end: bool,
    language: Option<&'static str>,
}
impl ArticleFlow {
    pub(super) fn new(scope:Id,frame:u64)->Self{Self{scope,frame,blocks:Vec::new(),overflow_tail:None,scroll_end:None,forward_end:false,language:None}}
    pub(super) fn reader_language(&mut self, language: &'static str) {
        self.language = Some(language);
    }
    pub(super) fn set_view_end(&mut self, measured_height: f32, viewport_height: f32) {
        self.scroll_end = (measured_height.is_finite() && measured_height > 0.0
            && viewport_height.is_finite() && viewport_height > 0.0)
            .then(|| (measured_height - viewport_height).max(0.0));
    }
    pub(super) fn set_home_view_end(&mut self, measured_height: f32, viewport_height: f32) {
        self.set_view_end(measured_height, viewport_height);
        self.forward_end = true;
    }
    fn locale_changed(&self, old: &Self) -> bool {
        self.language.is_some() && old.language.is_some() && self.language != old.language
    }
    fn matching_end(&self, old: &Self) -> Option<(f32, f32)> {
        if self.scope != old.scope || self.frame <= old.frame {
            return None;
        }
        let (last, previous_last) = (
            self.overflow_tail.as_ref().or_else(|| self.blocks.last())?,
            old.overflow_tail.as_ref().or_else(|| old.blocks.last())?,
        );
        let same_end = if self.locale_changed(old) {
            // This also checks that the last block is the same parallel slot
            // (or the same non-text resource), not merely the same last words.
            self.parallel_locale(old)
        } else {
            last.same_reading_anchor(previous_last)
        };
        if !same_end {
            return None;
        }
        Some((old.scroll_end?, self.scroll_end?))
    }
    fn settled_end(&self, old: &Self, pos: f32, target: f32) -> Option<f32> {
        let previous_end = old.scroll_end?;
        if previous_end <= 0.0 || pos != previous_end || target != previous_end {
            return None;
        }
        self.matching_end(old).map(|(_, end)| end)
    }
    fn forward_end(&self, old: &Self, pos: f32, target: f32) -> Option<(f32, f32)> {
        if !self.forward_end || !old.forward_end || target <= pos {
            return None;
        }
        let previous_end = old.scroll_end?;
        // D-pad Down queues its target before the host clamps it. A target
        // at/past the old end means go to the end, not a stale pixel, while a
        // smaller move (or an Up from the end) still follows its own anchor.
        if !(previous_end > 0.0 && target >= previous_end) {
            return None;
        }
        self.matching_end(old)
    }
    pub(super) fn text(&mut self,id:Id,start:f32,galley:Arc<egui::Galley>){
        self.parallel_text(id, id, start, galley);
    }
    fn parallel_text(&mut self,id:Id,role:Id,start:f32,galley:Arc<egui::Galley>){
        let end=start+galley.size().y;
        if start.is_finite() && end.is_finite() && end>start {
            self.record_block(FlowBlock{id,start,end,galley:Some(galley),relative:false,parallel:Some(role)});
        }
    }
    pub(super) fn extent(&mut self,id:Id,start:f32,end:f32){
        self.extent_kind(id,start,end,false);
    }
    pub(super) fn image_extent(&mut self,id:Id,start:f32,end:f32){
        self.extent_kind(id,start,end,true);
    }
    pub(super) fn card_extent(&mut self,id:Id,start:f32,end:f32){
        self.extent_kind(id,start,end,true);
    }
    fn extent_kind(&mut self,id:Id,start:f32,end:f32,relative:bool){
        if start.is_finite() && end.is_finite() && end>start {
            self.record_block(FlowBlock{id,start,end,galley:None,relative,parallel:None});
        }
    }
    fn record_block(&mut self, block: FlowBlock) {
        if self.blocks.len() < 1024 {
            self.blocks.push(block);
        } else {
            self.overflow_tail = Some(block);
        }
    }
    pub(super) fn delta(&self,old:&Self,scroll:f32)->Option<f32> {
        if old.scope!=self.scope || old.frame>=self.frame || !scroll.is_finite() || scroll<=0.0{return None;}
        // Exact same block only; never remap an old article into a different
        // item or a new text revision. Prefer the row containing the first
        // visible character, not the old absolute pixel offset.
        let Some(from) = old.blocks.iter().find(|b| scroll >= b.start && scroll < b.end) else {
            // Headline/date spacers and paragraph padding are real scroll
            // positions too. Keep their relative position only between the
            // same, still-adjacent blocks with the same reading content.
            let old_pair = old.blocks.windows(2)
                .find(|pair| pair[0].end <= scroll && scroll < pair[1].start)?;
            let new_pair = self.blocks.windows(2).find(|pair| {
                pair[0].same_reading_anchor(&old_pair[0])
                    && pair[1].same_reading_anchor(&old_pair[1])
            })?;
            return Self::gap_delta(old_pair, new_pair, scroll);
        };
        let to=self.blocks.iter().find(|b|b.id==from.id && b.relative==from.relative)?;
        let offset=scroll-from.start;
        let target=match (&from.galley,&to.galley) {
            (Some(a),Some(b)) if Arc::ptr_eq(a, b) => to.start + offset,
            (Some(a),Some(b)) if a.job.text==b.job.text=>{
                let mut index=0usize;
                let mut anchor=None;
                for row in &a.rows {
                    if offset<row.max_y() {
                        let ratio=((offset-row.min_y())/row.rect().height().max(1.0)).clamp(0.0,1.0);
                        anchor=Some((index,ratio));break;
                    }
                    index=index.saturating_add(row.char_count_including_newline().0);
                }
                let (character,ratio)=anchor?;
                let mut at=0usize;
                let row=b.rows.iter().find(|row|{
                    let end=at.saturating_add(row.char_count_including_newline().0);
                    let contains=character<end || (end==at && character==at);
                    at=end;contains
                }).or_else(||b.rows.last())?;
                to.start+row.min_y()+ratio*row.rect().height()
            }
            // Keep the relative position inside the same resized image/card.
            // Old pixels may hit its exclusive end and adopt the next block.
            (None,None) if from.relative=>{
                let ratio=(offset/(from.end-from.start)).clamp(0.0,1.0);
                // MSRV 1.85: the predecessor of a finite end keeps this
                // anchor inside the half-open range even after float rounding.
                let last=if to.end>0.0 {f32::from_bits(to.end.to_bits()-1)}
                    else if to.end==0.0 {-f32::from_bits(1)}
                    else {f32::from_bits(to.end.to_bits()+1)};
                (to.start+ratio*(to.end-to.start)).min(last).max(to.start)
            }
            (None,None)=>to.start+offset.clamp(0.0,to.end-to.start),
            _=>return None,
        };
        (target.is_finite()).then_some(target-scroll)
    }
    fn gap_delta(old_pair: &[FlowBlock], new_pair: &[FlowBlock], scroll: f32) -> Option<f32> {
        let old_gap = old_pair[1].start - old_pair[0].end;
        let new_gap = new_pair[1].start - new_pair[0].end;
        if !old_gap.is_finite() || old_gap <= 0.0 || !new_gap.is_finite() || new_gap < 0.0 {
            return None;
        }
        let fraction = (scroll - old_pair[0].end) / old_gap;
        let delta = new_pair[0].end + fraction * new_gap - scroll;
        delta.is_finite().then_some(delta)
    }
    fn parallel_locale(&self, old: &Self) -> bool {
        if self.scope != old.scope || self.frame <= old.frame || !self.locale_changed(old)
            || self.blocks.len() != old.blocks.len() || self.blocks.len() >= 1024
        { return false; }
        let mut fixed_text = std::collections::HashMap::new();
        for (i, block) in old.blocks.iter().enumerate() {
            if let Some(g) = &block.galley {
                fixed_text.entry(g.job.text.as_str()).and_modify(|p| *p = None).or_insert(Some(i));
            }
        }
        self.blocks.iter().zip(&old.blocks).enumerate().all(|(i, (a, b))| {
            match (&a.galley, &b.galley) {
                (Some(g),Some(_)) => a.parallel.is_some() && a.parallel == b.parallel
                    && fixed_text.get(g.job.text.as_str()).and_then(|p| *p).is_none_or(|p| p == i),
                (None,None) => a.same_reading_anchor(b),
                _ => false,
            }
        })
    }
    fn translated_delta(&self, old: &Self, scroll: f32) -> Option<f32> {
        // Different words cannot be matched by character offset. On the same
        // provider article/version, a still-parallel block structure proves
        // the paragraph slot; keep progress within it. A changed/reordered
        // structure gets no guessed translation anchor.
        if let Some(i) = old.blocks.iter().position(|b| scroll >= b.start && scroll < b.end) {
            let (from, to) = (&old.blocks[i], self.blocks.get(i)?);
            from.galley.as_ref()?;
            let fraction = (scroll - from.start) / (from.end - from.start);
            let delta = to.start + fraction * (to.end - to.start) - scroll;
            return delta.is_finite().then_some(delta);
        }
        // parallel_locale already checked both neighbors at these indices, so
        // even when their words changed we can preserve the intervening gap.
        let i = old.blocks.windows(2)
            .position(|pair| pair[0].end <= scroll && scroll < pair[1].start)?;
        Self::gap_delta(&old.blocks[i..=i + 1], self.blocks.get(i..=i + 1)?, scroll)
    }
    fn reflow_scroll(&self, old: &Self, pos: f32, target: f32) -> Option<(f32, f32)> {
        if !pos.is_finite() || !target.is_finite() {
            return None;
        }
        let parallel = self.parallel_locale(old);
        // During a locale change, even identical individual words do not
        // prove that the rest of a revised or reordered article is parallel.
        if self.locale_changed(old) && !parallel {
            return None;
        }
        if let Some(end) = self.settled_end(old, pos, target) {
            return (end != pos).then_some((end, end));
        }
        let mapped = |point| self.delta(old, point)
            .or_else(|| parallel.then(|| self.translated_delta(old, point)).flatten());
        let shift = mapped(pos).filter(|d| d.abs() > 0.5).unwrap_or(0.0);
        if let Some((previous_end, end)) = self.forward_end(old, pos, target) {
            if previous_end != end || shift != 0.0 {
                let next_pos = if pos == previous_end {
                    end
                } else {
                    (pos + shift).clamp(0.0, end)
                };
                return Some((next_pos, end));
            }
            // With unchanged bounds the host will clamp the original press.
            return None;
        }
        // A queued page/drag scroll can target a different paragraph than the
        // current one. The reflow between them need not be the same (e.g. a
        // resized inline image). Map both coordinates against the drawn flow.
        let goal_shift = (target != pos).then(|| mapped(target)).flatten();
        if shift == 0.0 && goal_shift.is_none_or(|d| d.abs() <= 0.5) {
            return None;
        }
        let next_pos = (pos + shift).max(0.0);
        let next_target = if target == pos {
            next_pos
        } else if target <= 0.0 {
            0.0
        } else {
            let mapped = (target + goal_shift.unwrap_or(shift)).max(0.0);
            if (target > pos && mapped < next_pos) || (target < pos && mapped > next_pos) {
                // Reordered blocks cannot turn a pending scroll around.
                (target + shift).max(0.0)
            } else {
                mapped
            }
        };
        Some((next_pos, next_target))
    }

    pub(super) fn apply(self,bp:&mut BigPicture,ctx:&egui::Context,key:Id,active:bool){
        if !active || ctx.current_pass_index()!=0 || ctx.will_discard(){return;}
        let previous=ctx.data(|d|d.get_temp::<Self>(key));
        if let Some(old)=previous.as_ref() {
            let scroll=bp.scroller("page");
            if let Some((pos, target)) = self.reflow_scroll(old, scroll.pos, scroll.target) {
                scroll.pos = pos;
                scroll.target = target;
                ctx.request_repaint();
            }
        }
        ctx.data_mut(|d|d.insert_temp(key,self));
    }
}

fn reader_galley(p:&egui::Painter,text:&str,font:egui::FontId,ink:Color32,width:f32)->Arc<egui::Galley>{
    let mut job=egui::text::LayoutJob::simple(text.to_owned(),font,ink,width.max(1.0));
    job.wrap.break_anywhere=true;
    job.wrap.max_rows=usize::MAX;
    job.wrap.overflow_character=None;
    p.layout_job(job)
}

fn article_paragraph_layout(origin: Pos2, size: egui::Vec2, clip: Rect) -> (f32, bool) {
    let bounds = Rect::from_min_size(origin, size);
    // Height and the ArticleFlow record do not depend on the transient clip.
    let paint = bounds.is_finite() && clip.is_finite() && bounds.intersect(clip).is_positive();
    (bounds.bottom(), paint)
}

// Layout width is tied to the actual reserved page viewport, not the
// scrolling y origin or a transient clip. At very narrow widths give the
// text priority over side padding, then clip paint to this same body lane.
pub(super) fn article_column(view: Rect, pad: f32, scale: f32) -> Option<Rect> {
    if !view.is_finite() || !view.is_positive() || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let min_width = (120.0 * scale).min(view.width());
    let inset = pad.max(0.0).min((view.width() - min_width) * 0.5);
    let left = view.left() + inset;
    let right = (left + (view.width() - inset * 2.0).min(1100.0 * scale)).min(view.right());
    Some(Rect::from_min_max(pos2(left, view.top()), pos2(right, view.bottom())))
}

fn feed_plain_text(raw:&str)->String{
    let limited=bounded(raw,32*1024);
    let mut text:String=limited.chars().filter(|&c|{
        (!c.is_control()||matches!(c,'\n'|'\t'))&&!matches!(c,'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
    }).collect();
    if limited.len()<raw.len(){text.push('…');}
    text
}
fn feed_read_stop(bp:&mut BigPicture,ui:&Ui,id:Id,rect:Rect){
    if !rect.is_positive()||!rect.is_finite(){return;}
    if bp.focus.current==Some(id){bp.focus.take_press();}
    // Same real reading-focus mechanism as the detail timeline. No pointer
    // hit, no A action, no pretend link. Generic page focus reveals the row.
    if bp.focus.item(ui,id,rect,Rect::NOTHING,super::super::focus::Place::Page).focused{
        bp.focus.hide_ring();
    }
}
fn feed_attachments(event: Id, origin: Id, post: &client::feed::Post) -> Option<Vec<(Id, String)>> {
    let images = super::home_feed_images(event, post);
    // Keep canonical attachment order. The gallery separately chooses the
    // exact clicked object rather than rotating the order under Next/Previous.
    if images.iter().any(|(id, _)| *id == origin) {
        return Some(images);
    } else if post.file_id != 0 {
        if origin != Id::unique((event, "file", post.file_id)) { return None; }
    } else if !images.is_empty() || origin != Id::unique((event, "read-post")) {
        return None;
    }
    Some(images)
}

fn feed_image_fit(rect: Rect, size: egui::Vec2) -> Option<Rect> {
    if !rect.is_finite() || !rect.is_positive() || !size.is_finite() || size.x <= 0.0 || size.y <= 0.0 { return None; }
    let aspect = size.x / size.y;
    let fitted = if aspect >= rect.width() / rect.height() {
        vec2(rect.width(), rect.width() / aspect)
    } else {
        vec2(rect.height() * aspect, rect.height())
    };
    Some(Rect::from_center_size(rect.center(), fitted))
}

const FEED_ZOOM: [u32; 4] = [100, 125, 150, 200];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FeedGalleryAction { Previous, Next, Smaller, Larger }

#[derive(Clone)]
struct FeedGallery {
    scope: Id,
    selected: Id,
    zoom: usize,
    paint: Option<ReaderRowsPaint>,
}

impl FeedGallery {
    fn current(old: Option<Self>, scope: Id, origin: Id, images: &[(Id, String)]) -> Option<Self> {
        if let Some(old) = old.filter(|old| old.scope == scope) {
            // Never replace a missing selected identity with a neighboring ordinal.
            return images.iter().any(|(id, _)| *id == old.selected).then_some(old);
        }
        let selected = images.iter().find(|(id, _)| *id == origin).or_else(|| images.first())?.0;
        Some(Self { scope, selected, zoom: 0, paint: None })
    }
    fn index(&self, images: &[(Id, String)]) -> Option<usize> {
        images.iter().position(|(id, _)| *id == self.selected)
    }
    fn enabled(&self, action: FeedGalleryAction, images: &[(Id, String)], ready: bool) -> bool {
        let Some(index) = self.index(images) else { return false };
        match action {
            FeedGalleryAction::Previous => index > 0,
            FeedGalleryAction::Next => index + 1 < images.len(),
            FeedGalleryAction::Smaller => ready && self.zoom > 0,
            FeedGalleryAction::Larger => ready && self.zoom + 1 < FEED_ZOOM.len(),
        }
    }
    fn apply(&mut self, action: FeedGalleryAction, images: &[(Id, String)], ready: bool) -> bool {
        if !self.enabled(action, images, ready) { return false; }
        let index = self.index(images).expect("current attachment");
        match action {
            FeedGalleryAction::Previous => { self.selected = images[index - 1].0; self.zoom = 0; }
            FeedGalleryAction::Next => { self.selected = images[index + 1].0; self.zoom = 0; }
            FeedGalleryAction::Smaller => self.zoom -= 1,
            FeedGalleryAction::Larger => self.zoom += 1,
        }
        self.paint = None;
        true
    }
}

fn feed_zoom_rect(view: Rect, size: egui::Vec2, zoom: usize) -> Option<Rect> {
    let fit = feed_image_fit(view, size)?;
    let factor = *FEED_ZOOM.get(zoom)? as f32 / 100.0;
    Some(Rect::from_center_size(fit.center(), fit.size() * factor))
}

fn feed_gallery_in_view(active: bool, clip: Rect, image: Rect, mut controls: impl Iterator<Item = Rect>) -> bool {
    active && clip.is_positive() && clip.is_finite()
        && (image.intersect(clip).is_positive()
            || controls.any(|button| button.intersect(clip).is_positive()))
}

// The cached-art capability is already scoped to a current, validated
// attachment. Zoom a decoded texture in the same clipped viewport; never
// fetch or manufacture a texture, and never report zoom when not ready.
fn feed_picture(ui: &Ui, f: &Frame, rect: Rect, clip: Rect, uri: &str, zoom: usize) -> bool {
    use egui::load::TexturePoll;
    let visible = rect.intersect(clip);
    let painter = visible.is_positive().then(|| ui.painter_at(visible));
    if let Some(p) = &painter {
        p.rect_filled(rect, paint::radius(4.0 * f.s), SpPalette::GREYNEUTRAL_5);
    }
    if uri.starts_with(crate::image_cache::CACHED_ART_PREFIX) {
        match egui::Image::new(uri).load_for_size(ui.ctx(), rect.size()) {
            Ok(TexturePoll::Ready { texture }) => {
                if let Some(fit) = feed_zoom_rect(rect, texture.size, zoom) {
                    if let Some(p) = &painter {
                        p.image(texture.id, fit, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                    }
                    return true;
                }
            }
            Ok(TexturePoll::Pending { .. }) => {
                if painter.is_some() {
                    paint::skeleton(ui, &f.t, rect, paint::radius(4.0 * f.s));
                }
                return false;
            }
            Err(_) => {}
        }
    }
    if let Some(p) = &painter {
        paint::line(p, rect.center(), Align2::CENTER_CENTER, t!("Image unavailable"),
            w::font(15.0 * f.s), f.t.text_dim, (rect.width() - 16.0 * f.s).max(1.0));
    }
    false
}

fn feed_gallery(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32, y: f32, column: Rect,
    flow: &mut ArticleFlow, state: &mut FeedGallery, images: &[(Id, String)], active: bool,
) -> (Id, f32) {
    use FeedGalleryAction::*;
    let Some(index) = state.index(images) else { return (state.scope.with("missing-image"), y) };
    let scope = state.scope;
    let photo = scope.with(("image", state.selected));
    let width = column.width();
    let left = column.left();
    let s = f.s;
    let clip = ui.clip_rect().intersect(f.view).intersect(ui.ctx().content_rect()).intersect(column);
    let p = ui.painter().with_clip_rect(clip);
    let labels = [
        (Previous, t!("Previous").to_owned()),
        (Next, t!("Next").to_owned()),
        (Smaller, format!("- {}%", FEED_ZOOM[state.zoom.saturating_sub(1)])),
        (Larger, format!("+ {}%", FEED_ZOOM[(state.zoom + 1).min(FEED_ZOOM.len() - 1)])),
    ];
    let gap = (8.0 * s).max(4.0);
    let columns = if width >= 440.0 * s { 4 } else if width >= 88.0 + gap { 2 } else { 1 };
    let button_w = ((width - (columns - 1) as f32 * gap) / columns as f32).max(1.0);
    let status = format!("{} {}/{}", i18n::tr_dyn("Image"), index + 1, images.len());
    let status = reader_galley(&p, &status, w::font_semibold(17.0 * s), SpPalette::HIGH_EMPHASIS, width);
    p.galley(pos2(left, y), status.clone(), SpPalette::HIGH_EMPHASIS);
    let mut next_y = y + status.size().y + gap;
    let mut buttons = Vec::new();
    for row in labels.chunks(columns) {
        let galleys: Vec<_> = row.iter().map(|(_, label)| reader_galley(&p, label,
            w::font_semibold(16.0 * s), SpPalette::HIGH_EMPHASIS, (button_w - 12.0 * s).max(1.0))).collect();
        let h = galleys.iter().map(|g| g.size().y + 12.0 * s).fold(44.0_f32.max(38.0 * s), f32::max);
        for (col, ((action, label), galley)) in row.iter().zip(galleys).enumerate() {
            let rect = Rect::from_min_size(pos2(left + col as f32 * (button_w + gap), next_y), vec2(button_w, h));
            buttons.push((*action, label, galley, rect));
        }
        next_y += h + gap;
    }
    let height = (width * 0.75).min(f.view.height() * 0.76).max(1.0);
    let rect = Rect::from_min_size(pos2(left, next_y), vec2(width, height));
    // At large text sizes the control rows and photo can occupy separate
    // viewports. Check this attachment's cache as soon as any gallery
    // control is visible, so a controller can move to the final zoom row
    // before the photo itself enters view. Never paint the offscreen photo.
    let controls = buttons.iter().map(|(_, _, _, bounds)| *bounds);
    let ready = feed_gallery_in_view(active, clip, rect, controls)
        && feed_picture(ui, f, rect, clip, &images[index].1, state.zoom);
    let paint_scope = scope.with(("gallery-current", state.selected, state.zoom, ready));
    let mut painted = ReaderRowsPaint::new(paint_scope, ui.ctx().cumulative_frame_nr());
    let (down, held, release) = reader_pointer_edges(ui.ctx());
    let mut action = None;
    for (control, label, galley, bounds) in buttons {
        let id = scope.with(("gallery-control", control));
        let enabled = state.enabled(control, images, ready);
        let hit = (active && enabled).then(|| bp.focus.item(ui, id, bounds, clip, Place::Page));
        let focused = hit.as_ref().is_some_and(|h| h.focused);
        if focused { bp.focus.hide_ring(); }
        if bounds.intersects(clip) {
            let (fill, ink, _, border, _) = steam_row_colors(focused);
            let ink = if enabled { ink } else { SpPalette::FIELD_LABEL };
            let b = p.with_clip_rect(bounds.intersect(clip));
            b.rect_filled(bounds, paint::radius(3.0 * s), fill);
            b.rect_stroke(bounds, paint::radius(3.0 * s), Stroke::new(1.0, border), StrokeKind::Inside);
            b.galley(bounds.center() - galley.size() * 0.5, galley, ink);
        }
        if let Some(hit) = hit {
            if let Some(response) = &hit.response {
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
            }
            let shown = bounds.is_positive() && clip.contains_rect(bounds);
            let (stable, pointer) = if shown {
                painted.record(state.paint.as_ref(), id, bounds, down, held, release)
            } else { (false, false) };
            let pointer_hit = hit.response.as_ref().is_some_and(|r| r.clicked());
            if hit.activated && shown && stable && !bp.focus.moved && bp.focus.last_dir.is_none()
                && (!pointer_hit || pointer) && action.is_none() {
                action = Some(control);
            } else if hit.activated && !shown {
                bp.scroller("page").reveal(bounds.top() - top, bounds.bottom() - top, f.view.height(), gap);
                ui.ctx().request_repaint();
            }
        }
    }
    state.paint = active.then_some(painted);
    if active && let Some(control) = action && state.apply(control, images, ready) {
        // Preserve the stable button focus where possible. A newly disabled
        // boundary moves to its opposite live control, not a different post.
        if !state.enabled(control, images, ready) {
            let alternate = match control { Previous => Next, Next => Previous, Smaller => Larger, Larger => Smaller };
            bp.focus.current = Some(scope.with(("gallery-control", alternate)));
            bp.focus.by_pointer = false;
        }
        ui.ctx().request_repaint();
    }
    flow.card_extent(scope.with("gallery-controls"), y - top, next_y - top);
    flow.image_extent(photo, next_y - top, rect.bottom() - top);
    feed_read_stop(bp, ui, photo, rect);
    (photo, rect.bottom() + 16.0 * s)
}

pub(super) fn feed_page(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame,top:f32,owner:SteamId,event:Id,origin:Id,
    launch:u64,login:u64,language:&str)->f32{
    let active=bp.active&&ui.is_enabled()&&ui.is_visible()
        &&ui.ctx().current_pass_index()==0&&!ui.ctx().will_discard()
        &&bp.menu.is_none()&&bp.quick_access.is_none()&&!bp.launch_dialog
        &&!super::super::reader_frame_marked(ui.ctx(),"covered")
        &&super::super::handoff::focused(ui.ctx());
    let current=if !f.app.demo&&!f.app.exiting&&!bp.in_game()&&f.app.state.playing.is_none()
        &&super::super::identity::viewer(&f.app.state)==Some(owner)
        &&login!=0&&login==f.app.qam_identity_epochs().0&&language==i18n::language().steam_name(){
        super::current_home_shared_post(&f.app.state,owner,launch,language,event)
    }else{None};
    let Some((post, images)) = current.and_then(|post|
        feed_attachments(event, origin, post).map(|images| (post, images))) else {
        // Revoke the reader and its input before exposing the original Home.
        // A deleted row may not be replaced by a neighboring ordinal.
        bp.focus.take_press();
        if active {
            super::super::steam_ui::home::observe_friend_reader(ui.ctx(),owner,launch,login,language,event,origin,bp.page_focus_epoch,false);
            bp.back(f.now);
            bp.focus.current=None;
            bp.preferred=None;
            bp.focus.pause_frame();
            ui.ctx().request_repaint();
        }
        return paint::wrapped(ui.painter(),pos2(f.view.left()+f.pad,top+20.0*f.s),t!("Unavailable"),
            w::font(22.0*f.s),f.t.text_dim,(f.view.width()-2.0*f.pad).max(1.0),usize::MAX).bottom()-top;
    };
    if let Some(wake)=f.app.state.hub.home_activity_wake(owner,language){
        ui.ctx().request_repaint_after(wake);
    }
    super::paint_steam_viewport_bg(ui,f,top);
    let Some(column)=article_column(f.view,f.pad,f.s)else{return 0.0;};
    let s=f.s;let width=column.width();let left=column.left();
    let painter=ui.painter().with_clip_rect(ui.clip_rect().intersect(column));
    let scope=Id::new(("friend-feed-reader",owner,event,origin,launch,login,language,bp.page_focus_epoch,ui.ctx().viewport_id()));
    let mut flow=ArticleFlow::new(scope,ui.ctx().cumulative_frame_nr());
    let mut y=top+20.0*s;
    let mut first = None;
    let gallery_key = Id::new("friend-feed-gallery");
    let old_gallery = ui.ctx().data(|d| d.get_temp::<FeedGallery>(gallery_key));
    let mut gallery = FeedGallery::current(old_gallery, scope, origin, &images);
    if !images.is_empty() && gallery.is_none() {
        // Do not turn an invalid selected image into the first item on a
        // later repaint. Return only to the currently verified original card.
        bp.focus.take_press();
        if active {
            super::super::steam_ui::home::observe_friend_reader(ui.ctx(),owner,launch,login,language,event,origin,bp.page_focus_epoch,false);
            bp.back(f.now);
            bp.focus.pause_frame();
            ui.ctx().request_repaint();
        }
        return paint::wrapped(&painter, pos2(left, y), t!("Image unavailable"),
            w::font(22.0 * s), f.t.text_dim, width, usize::MAX).bottom() - top;
    }
    if active {
        super::super::steam_ui::home::observe_friend_reader(ui.ctx(),owner,launch,login,language,event,origin,bp.page_focus_epoch,true);
    }
    let attachment_first = images.iter().any(|image| image.0 == origin);
    if attachment_first && let Some(state) = gallery.as_mut() {
        let (id, bottom) = feed_gallery(bp, ui, f, top, y, column, &mut flow, state, &images, active);
        first = Some(id);
        y = bottom;
    }
    let action=post.action.trim();let title=post.title.trim();let text=post.text.trim();
    let header = if !title.is_empty() { title } else if !action.is_empty() { action } else {
        match post.kind {
            client::feed::PostKind::Artwork => t!("Artwork"),
            client::feed::PostKind::Screenshot => t!("Screenshot"),
            _ => t!("Activity"),
        }
    };
    let heading=feed_plain_text(header);
    let mut sections: Vec<(&str, String, egui::FontId, Color32)> = Vec::new();
    if post.file_id != 0 {
        sections.push(("file", format!("{} #{}", i18n::tr_dyn("Shared file"), post.file_id),
            w::font_medium(18.0 * s), SpPalette::HIGH_EMPHASIS));
    }
    let name = f.app.state.personas.get(&post.author).map(|p| p.name.trim())
        .filter(|name| !name.is_empty()).unwrap_or_else(|| post.author_name.trim());
    let date = if post.time == 0 { feed_plain_text(post.when.trim()) }
        else { ui::date(super::news_local_wall_time(post.time).unwrap_or(post.time)) };
    let meta = [feed_plain_text(name), date, feed_plain_text(post.game.trim())]
        .into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
    sections.push(("meta", meta, w::font(17.0 * s), SpPalette::GREYNEUTRAL_12));
    sections.push(("title", heading, w::font_bold(30.0 * s), SpPalette::HIGH_EMPHASIS));
    if !action.is_empty()&&action!=header{sections.push(("action",feed_plain_text(action),w::font(18.0*s),SpPalette::GREYNEUTRAL_12));}
    if !text.is_empty()&&text!=header&&text!=action{sections.push(("body",feed_plain_text(text),w::font(22.0*s),SpPalette::HIGH_EMPHASIS));}
    if let Some(comments) = post.comment_count() {
        sections.push(("comments", super::super::steam_ui::home::activity_comment_label(comments),
            w::font(17.0 * s), SpPalette::GREYNEUTRAL_12));
    }
    if let Some(likes) = super::home_feed_likes(post) {
        sections.push(("likes", likes, w::font(17.0 * s), SpPalette::GREYNEUTRAL_12));
    }
    if images.is_empty() && post.images.iter().any(|raw| !raw.trim().is_empty()) {
        sections.push(("missing", t!("Image unavailable").into(), w::font(17.0 * s), SpPalette::GREYNEUTRAL_12));
    }
    for (label,text,font,ink) in sections{
        if text.trim().is_empty(){continue;}
        let galley=reader_galley(&painter,&text,font,ink,width);
        flow.text(scope.with(label),y-top,galley.clone());
        painter.galley(pos2(left,y),galley.clone(),ink);
        let step=(f.view.height()*0.45).max(48.0*s);
        let mut at=0.0;let mut n=0usize;
        while at<galley.size().y{
            let h=(galley.size().y-at).min(step);
            let id=scope.with((label,n));
            first.get_or_insert(id);
            feed_read_stop(bp,ui,id,Rect::from_min_size(pos2(left,y+at),vec2(width,h)));
            at+=h;n+=1;
        }
        y+=galley.size().y+16.0*s;
    }
    if !attachment_first && let Some(state) = gallery.as_mut() {
        let (id, bottom) = feed_gallery(bp, ui, f, top, y, column, &mut flow, state, &images, active);
        first.get_or_insert(id);
        y = bottom;
    }
    if active {
        if let Some(state) = gallery { ui.ctx().data_mut(|d| d.insert_temp(gallery_key, state)); }
        else { ui.ctx().data_mut(|d| d.remove::<FeedGallery>(gallery_key)); }
    }
    if let Some(id)=first {bp.preferred=Some(id);}
    let height = (y-top+36.0*s).max(f.view.height());
    flow.set_home_view_end(height, f.view.height());
    flow.apply(bp,ui.ctx(),Id::new("friend-feed-reader-flow"),active);
    height
}

#[cfg(test)]
#[test]
fn w52_friend_attachment_reader_starts_on_selected_photo_and_returns_to_origin() {
    let post = client::feed::Post {
        kind: client::feed::PostKind::Artwork, file_id: 123, time: 100, author: 9,
        images: (1..=3).map(|n| format!("https://images.steamusercontent.com/ugc/{n}")).collect(),
        text: "Multilingual text 中文 ".repeat(500), ..Default::default()
    };
    let event = super::home_activity_event_id(7, "english", &post);
    let objects = super::home_activity_objects(event, &post, true);
    let file = objects[0].focus_id;
    let selected = objects[2].focus_id;
    let gallery = feed_attachments(event, selected, &post).unwrap();
    let mut state = FeedGallery::current(None, Id::new("synthetic-reader"), selected, &gallery).unwrap();
    assert_eq!(state.selected, selected);
    assert!(gallery[state.index(&gallery).unwrap()].1.ends_with("/ugc/2"));
    assert_eq!(gallery[0].0, objects[1].focus_id);
    assert_eq!(gallery[2].0, objects[3].focus_id);
    assert!(state.apply(FeedGalleryAction::Next, &gallery, false));
    assert_eq!(state.selected, objects[3].focus_id);
    assert!(state.apply(FeedGalleryAction::Previous, &gallery, false));
    assert_eq!(state.selected, selected);
    assert_eq!(feed_attachments(event, file, &post).unwrap()[0].0, objects[1].focus_id);
    assert!(feed_attachments(event, Id::unique("wrong-origin"), &post).is_none());
    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 240.0));
    for size in [vec2(100.0, 400.0), vec2(640.0, 160.0)] {
        let fit = feed_image_fit(view, size).unwrap();
        assert!(view.contains_rect(fit));
        assert_eq!(fit.width() / fit.height(), size.x / size.y);
    }
    assert!(feed_image_fit(view, egui::Vec2::ZERO).is_none());
    let mut bp = BigPicture::default();
    bp.steam_home_tab = super::super::steam_ui::home::HomeTab::Friends;
    let before = bp.page();
    bp.focus.current = Some(selected);
    bp.scroller("page").pos = 220.0;
    bp.open(Page::CommunityNews(7, View::feed(event, selected, 3, 4, "english")), 1.0);
    assert!(matches!(bp.page(), Page::CommunityNews(7, View::Feed { origin, .. }) if origin == selected));
    bp.back(2.0);
    assert_eq!(bp.page(), before);
    assert_eq!(bp.focus.current, Some(selected));
    assert_eq!(bp.scroller("page").pos, 220.0);
}

#[cfg(test)]
#[test]
fn w52_import_feed_image_only_zoom_and_scope_are_exact() {
    use FeedGalleryAction::*;
    let post = client::feed::Post {
        kind: client::feed::PostKind::Screenshot, time: 200, author: 3,
        images: (1..=3).map(|n| format!("https://images.steamusercontent.com/ugc/synthetic-{n}")).collect(),
        ..Default::default()
    };
    let event = super::home_activity_event_id(7, "english", &post);
    let objects = super::home_activity_objects(event, &post, true);
    assert_eq!(objects.len(), 3);
    let selected = objects[1].focus_id;
    let images = feed_attachments(event, selected, &post).unwrap();
    let scope = Id::new("scope-one");
    let mut gallery = FeedGallery::current(None, scope, selected, &images).unwrap();
    assert_eq!(gallery.index(&images), Some(1));
    assert!(!gallery.apply(Larger, &images, false));
    for _ in 0..8 { gallery.apply(Larger, &images, true); }
    assert_eq!(FEED_ZOOM[gallery.zoom], 200);
    let viewport = Rect::from_min_size(pos2(20.0, 40.0), vec2(320.0, 240.0));
    let zoomed = feed_zoom_rect(viewport, vec2(640.0, 480.0), gallery.zoom).unwrap();
    assert_eq!(zoomed.center(), viewport.center());
    assert_eq!(zoomed.size(), viewport.size() * 2.0);
    assert!(zoomed.contains_rect(viewport));
    assert!(gallery.apply(Smaller, &images, true));
    assert_eq!(FEED_ZOOM[gallery.zoom], 150);
    let same_visit = FeedGallery::current(Some(gallery.clone()), scope, selected, &images).unwrap();
    assert_eq!(same_visit.selected, selected);
    assert_eq!(same_visit.zoom, gallery.zoom);
    let control = scope.with(("gallery-control", Next));
    let old_scope = scope.with(("gallery-current", gallery.selected, gallery.zoom, true));
    let mut old_paint = ReaderRowsPaint::new(old_scope, 12);
    old_paint.rows.push((control, viewport));
    old_paint.contact = Some((control, viewport));
    gallery.paint = Some(old_paint.clone());
    assert!(gallery.apply(Next, &images, false));
    assert!(gallery.paint.is_none());
    let current = ReaderRowsPaint::new(scope.with(("gallery-current", gallery.selected, gallery.zoom, true)), 13);
    assert!(!current.stable(Some(&old_paint), control, viewport));
    assert_eq!(gallery.index(&images), Some(2));
    assert_eq!(gallery.zoom, 0);
    assert!(!gallery.apply(Next, &images, false));
    assert!(FeedGallery::current(Some(gallery.clone()), scope, selected, &images[..2]).is_none());
    let reopened = FeedGallery::current(Some(gallery), Id::new("new-visit"), selected, &images).unwrap();
    assert_eq!(reopened.selected, selected);
    assert_eq!(reopened.zoom, 0);
}

#[cfg(test)]
#[test]
fn w52_feed_gallery_keeps_zoom_available_before_the_photo_enters_view() {
    use FeedGalleryAction::Larger;
    let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(220.0, 160.0));
    let zoom = Rect::from_min_size(pos2(12.0, 102.0), vec2(196.0, 56.0));
    let image = Rect::from_min_size(pos2(12.0, 166.0), vec2(196.0, 120.0));
    assert!(!viewport.intersects(image));
    let scope = Id::new("synthetic-gallery");
    let photo = scope.with("photo");
    let images = [(photo, String::new())];
    let mut state = FeedGallery::current(None, scope, photo, &images).unwrap();
    assert!(!feed_gallery_in_view(false, viewport, image, std::iter::once(zoom)));
    assert!(!feed_gallery_in_view(true, viewport, image, std::iter::empty()));
    let consult = feed_gallery_in_view(true, viewport, image, std::iter::once(zoom));
    assert!(consult && state.enabled(Larger, &images, consult));
    assert!(state.apply(Larger, &images, consult));
    assert!(!state.enabled(Larger, &images, false));
}


#[cfg(test)]
#[test]
fn m52d_news_tail_receipt_uses_actual_final_block_beyond_anchor_budget() {
    let ctx = egui::Context::default();
    let view = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 280.0));
    let scope = Id::new(("synthetic-home-news", 42_u64, 7_u32, "gid", 123_u64));
    let mut observed = None;
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
        let draw = |frame, width: f32, size: f32, tail: &str, other: bool| {
            let key = if other { scope.with("different-visit") } else { scope };
            let mut flow = ArticleFlow::new(key, frame);
            flow.reader_language("english");
            let font = egui::FontId::proportional(size);
            let mut y = 12.0;
            // The production external reader uses (block type, ordinal)
            // in the exact article/visit scope for each measured paragraph.
            for ordinal in 0..1024 {
                let galley = reader_galley(ui.painter(), "Prelude.", font.clone(), Color32::WHITE, width);
                flow.text(key.with(("paragraph", ordinal, false)), y, galley.clone());
                y += galley.size().y + 16.0;
            }
            if !tail.is_empty() {
                let galley = reader_galley(ui.painter(), tail, font.clone(), Color32::WHITE, width);
                flow.text(key.with(("paragraph", 1024, false)), y, galley.clone());
                y += galley.size().y + 16.0;
            }
            flow.set_home_view_end(y + 40.0, view.height());
            flow
        };
        let old = draw(1, 480.0, 18.0, "", false);
        let added = draw(2, 480.0, 18.0, &"Unread new paragraph. ".repeat(300), false);
        let old_end = old.scroll_end.unwrap();
        let new_end = added.scroll_end.unwrap();
        let same_layout = draw(3, 480.0, 18.0, "", false);
        let resized = draw(4, 240.0, 27.0, &"Unread new paragraph. ".repeat(300), false);
        let changed = draw(5, 240.0, 27.0, &"Different final paragraph. ".repeat(250), false);
        let other = draw(6, 240.0, 27.0, &"Unread new paragraph. ".repeat(300), true);
        observed = Some((
            old_end, new_end, added.settled_end(&old, old_end, old_end),
            added.forward_end(&old, old_end - 12.0, old_end + 20.0),
            added.reflow_scroll(&old, old_end, old_end),
            same_layout.settled_end(&old, old_end, old_end),
            resized.settled_end(&added, new_end, new_end), resized.scroll_end.unwrap(),
            changed.settled_end(&added, new_end, new_end),
            changed.forward_end(&added, new_end - 12.0, new_end + 20.0),
            other.settled_end(&added, new_end, new_end),
            old.blocks.len(), added.blocks.len(), resized.blocks.len(),
        ));
    });
    crate::test_textures::finish_frame(&ctx, &mut out);
    let (old_end, new_end, stale_settled, stale_forward, mapped, same, resized, resized_end,
        replaced_tail, replaced_pending, wrong_visit, old_len, added_len, resized_len) = observed.unwrap();
    assert!(new_end > old_end && resized_end > new_end);
    assert_eq!((old_len, added_len, resized_len), (1024, 1024, 1024),
        "the positional anchor budget remains bounded");
    assert_eq!(stale_settled, None, "appending unread paragraphs above the cap must not finish the new article");
    assert_eq!(stale_forward, None, "queued Down is not the new article's end proof");
    assert_eq!(mapped, None, "unchanged earlier position stays put, not a jump over unread text");
    assert_eq!(same, Some(old_end), "exactly 1024 blocks is a valid terminal witness");
    assert_eq!(resized, Some(resized_end), "same true tail still follows real reflow beyond the cap");
    assert_eq!(replaced_tail, None);
    assert_eq!(replaced_pending, None);
    assert_eq!(wrong_visit, None);
}

#[cfg(test)]
#[test]
fn m52d_news_bounded_index_keeps_actual_final_media_witness() {
    let scope = Id::new(("synthetic-home-reader", 42_u64, 12_u32, "same-gid", 81_u64));
    let draw = |frame, scale: f32, video: &str, appended: bool| {
        let mut flow = ArticleFlow::new(scope, frame);
        for ordinal in 0..1024 {
            let y = ordinal as f32 * 40.0 * scale;
            flow.extent(scope.with(("paragraph", ordinal)), y, y + 32.0 * scale);
        }
        let y = 1024.0 * 40.0 * scale;
        flow.card_extent(scope.with(("video", 1024, video)), y, y + 400.0 * scale);
        let mut end = y + 400.0 * scale;
        if appended {
            flow.image_extent(scope.with(("image", 1025, "new-image")), end + 20.0, end + 900.0);
            end += 900.0;
        }
        flow.set_home_view_end(end + 40.0, 280.0);
        flow
    };
    let old = draw(1, 1.0, "original", false);
    let old_end = old.scroll_end.unwrap();
    let resized = draw(2, 1.5, "original", false);
    let new_end = resized.scroll_end.unwrap();
    assert_eq!(resized.reflow_scroll(&old, old_end, old_end), Some((new_end, new_end)));
    let different = draw(3, 1.5, "replacement", false);
    let appended = draw(4, 1.5, "original", true);
    for wrong in [&different, &appended] {
        assert_eq!(wrong.settled_end(&old, old_end, old_end), None);
        assert_eq!(wrong.forward_end(&old, old_end - 60.0, old_end + 20.0), None);
    }
}


#[cfg(test)]
#[test]
fn w52_feed_gallery_reflow_retains_control_region_and_true_tail() {
    let scope = Id::new("synthetic-feed-visit");
    let controls = scope.with("gallery-controls");
    let picture = scope.with("same-attachment");
    let mut old = ArticleFlow::new(scope, 5);
    old.card_extent(controls, 20.0, 120.0);
    old.image_extent(picture, 120.0, 300.0);
    old.set_home_view_end(336.0, 128.0);
    let mut resized = ArticleFlow::new(scope, 6);
    resized.card_extent(controls, 30.0, 230.0);
    resized.image_extent(picture, 230.0, 420.0);
    resized.set_home_view_end(474.0, 128.0);
    assert_eq!(resized.reflow_scroll(&old, 70.0, 208.0), Some((130.0, 346.0)));
    assert_eq!(resized.reflow_scroll(&old, 208.0, 208.0), Some((346.0, 346.0)));
    resized.scope = scope.with("another-visit");
    assert_eq!(resized.reflow_scroll(&old, 70.0, 208.0), None);
}

#[cfg(test)]
#[test]
fn w52_friend_reader_wraps_exact_comment_counts() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        for s in [1.0, 1.25, 1.42, 1.5, 2.0] {
            for width in [110.0, 240.0, 720.0] {
                let body = "汉字longword".repeat(20);
                let long = reader_galley(ui.painter(), &body, w::font(22.0 * s), SpPalette::HIGH_EMPHASIS, width);
                assert!(!long.elided && long.size().x <= width + 1.0);
                assert_eq!(long.text(), body.as_str());
                for count in [0, 1, u32::MAX] {
                    let label = super::super::steam_ui::home::activity_comment_label(count);
                    let g = reader_galley(ui.painter(), &label, w::font(17.0 * s), SpPalette::GREYNEUTRAL_12, width);
                    assert_eq!(g.text(), format!("{}: {count}", t!("Comments")));
                    assert!(!g.elided && g.size().x <= width + 1.0);
                }
            }
        }
    });
    textures.finish(&mut out);
}

#[cfg(test)]
#[test]
fn w52_friend_feed_reader_images_never_request_external_or_tokenized_urls(){
    assert_eq!(feed_cached_image("https://images.steamusercontent.com/ugc/synthetic"),
        Some("aurora-cached-art:https://images.steamusercontent.com/ugc/synthetic".into()));
    for url in ["http://images.steamusercontent.com/ugc/a","https://example.invalid/a",
        "https://images.steamusercontent.com.evil.invalid/a","https://user@images.steamusercontent.com/a",
        "https://images.steamusercontent.com/a?token=synthetic","https://images.steamusercontent.com/a#hash"]{
        assert!(feed_cached_image(url).is_none(),"{url}");
    }
    assert_eq!(feed_plain_text("one\nsecond\u{202e}"),"one\nsecond");
    let huge="字".repeat(15000);
    assert!(feed_plain_text(&huge).ends_with('…'));
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, owner: SteamId, view: View) -> f32 {
    if let View::Feed{event,origin,launch,login,language}=&view{
        return feed_page(bp,ui,f,top,owner,*event,*origin,*launch,*login,language);
    }
    if f.app.demo || f.app.exiting || bp.in_game() || f.app.state.playing.is_some()
        || super::super::identity::viewer(&f.app.state) != Some(owner)
    {
        ui.ctx().data_mut(|d| d.remove_temp::<NewsSession>(session_key()));
        bp.back(f.now);
        return 0.0;
    }
    let online = f.app.state.online();
    // qam_login_generation is the signed App event generation, not a game
    // launch epoch or a SteamId comparison. Both it and the news book must match.
    let login = f.app.qam_identity_epochs().0;
    if login == 0 {
        bp.back(f.now);
        return 0.0;
    }
    let news_scope = f.app.state.hub.news_scope();
    let language = i18n::language().steam_name();
    let mut session = ui.ctx().data(|d| d.get_temp::<NewsSession>(session_key())).unwrap_or_default();
    if session.owner != owner || session.login != login || session.news_scope != news_scope {
        session = NewsSession { owner, login, news_scope, language, online, ..Default::default() };
    } else if session.language != language {
        // Keep same-viewer navigation only, never text, gestures or requests.
        session = NewsSession { owner, login, news_scope, language, online,
            post_anchor: session.post_anchor, post_position: session.post_position,
            post_return: session.post_return, list_visit: session.list_visit,
            headline_window: session.headline_window,
            ..Default::default() };
    }
    session.observe(owner, online);
    let active_app = match &view {
        View::Headlines(app) => Some(*app),
        View::Article { app, .. } => Some(*app),
        View::Games(_) | View::Feed {..} => None,
    };
    session.sync_active_app(owner, active_app);
    let s = f.s;
    super::paint_steam_viewport_bg(ui, f, top);
    let steam_skin = super::is_steam_skin(ui.ctx());
    let (c_text, c_dim) = if steam_skin {
        (SpPalette::HIGH_EMPHASIS, SpPalette::GREYNEUTRAL_12)
    } else {
        (f.t.text, f.t.text_dim)
    };
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).max(1.0);
    let height = f.view.height();
    let mut y = top + 20.0 * s;
    let active = bp.active
        && ui.ctx().current_pass_index() == 0
        && !ui.ctx().will_discard()
        && !super::super::reader_frame_marked(ui.ctx(),"covered")
        && !bp.launch_dialog
        && ui.is_enabled() && ui.is_visible()
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && super::super::handoff::focused(ui.ctx());
    if active && session.headline_window.is_some_and(|(app, _)| Some(app) != active_app) {
        session.headline_window = None;
    }
    if let View::Article { app, gid, login: opened_login, news_scope: opened_scope, language: opened_lang, .. } = &view {
        if *opened_login != login || *opened_scope != news_scope {
            // This is not a language-only transition. Retire the old reader.
            ui.ctx().data_mut(|d| d.insert_temp(session_key(), session));
            bp.back(f.now);
            ui.ctx().request_repaint();
            return 0.0;
        }
        if active {
            session.list_visit = None;
            session.post_return = None;
        }
        let Some(column) = article_column(f.view, f.pad, s) else {
            return 0.0;
        };
        let left = column.left();
        let width = column.width();
        let painter = ui.painter().with_clip_rect(ui.clip_rect().intersect(column));
        let route = article_route(owner, *app, *gid, login, news_scope,
            bp.page_focus_epoch, ui.ctx().viewport_id());
        let pause_key = route.with("unavailable-read-position");
        let changing_language = opened_lang.as_ref() != language;
        let mut read = f.app.state.hub.news_read(owner, *app, language, NEWS_LIST, false);
        if changing_language && online && active
            && session.auto_request(owner, *app, bp.page_focus_epoch, &read)
        {
            session.start_request(owner, *app);
            if !request(f, owner, *app, false) { session.finish_request(owner, *app); }
            read = f.app.state.hub.news_read(owner, *app, language, NEWS_LIST, false);
        }
        if let Some(wait) = read.wait {
            ui.ctx().request_repaint_after(wait);
        } else {
            session.finish_request(owner, *app);
        }
        let region = read.region || region_denied(read.result.as_deref());
        let published = read.result.as_deref().and_then(|answer| answer.as_ref().ok());
        let current = published.and_then(|rows| current_article(rows, *gid));
        let localized = (changing_language && !region).then(|| current
            .map(|post| View::article(*app, *gid, post, login, news_scope, language))).flatten();
        if region || (changing_language && localized.is_none())
            || (published.is_some() && current.is_none())
        {
            bp.news_body_unavailable = true;
            let label = if region {
                t!("Steam reports that this content is restricted in your region.")
            } else if read.wait.is_some() {
                t!("Loading…")
            } else {
                t!("Article unavailable")
            };
            let status = paint::wrapped(&painter, pos2(left, f.view.top() + 20.0 * s), label,
                w::font(22.0 * s), c_text, width, usize::MAX);
            if online && changing_language && !region {
                if active && let Some(delay) = read.retry_wait {
                    ui.ctx().request_repaint_after(delay.min(std::time::Duration::from_secs(60)));
                }
                if can_retry_article_locale(&read) {
                    let id = article_retry_id(route, language);
                    let key = Id::new("community-article-retry-paint");
                    let rect = Rect::from_min_size(pos2(left, status.bottom() + 14.0 * s),
                        vec2(width, (56.0 * s).max(44.0)));
                    let shown = active && news_row_fully_visible(rect,
                        painter.clip_rect().intersect(ui.ctx().content_rect()));
                    if shown {
                        let fresh = ui.ctx().data(|d| d.get_temp::<ReaderRowsPaint>(key))
                            .is_none_or(|old| old.scope != id
                                || old.frame.checked_add(1) != Some(ui.ctx().cumulative_frame_nr()));
                        bp.preferred = Some(id);
                        if fresh && bp.focus.last_dir.is_none() {
                            reveal_news_anchor(bp, id);
                        }
                    }
                    let hit = compact_row(bp, ui, f, id, rect, icons::REFRESH, t!("Retry"), "");
                    let moving = bp.focus.moved || bp.focus.last_dir.is_some();
                    if reader_action(ui.ctx(), key, id, id, rect, shown, &hit, moving) {
                        session.start_request(owner, *app);
                        if request(f, owner, *app, true) {
                            ui.ctx().request_repaint();
                        } else {
                            session.finish_request(owner, *app);
                        }
                    }
                } else {
                    bp.focus.hide_ring();
                }
            } else {
                bp.focus.hide_ring();
            }
            ui.ctx().data_mut(|d| d.insert_temp(session_key(), session));
            // Status is pinned to the viewport; its short height must not
            // clamp a genuine position. Do not apply new gestures to hidden text.
            let scroll = bp.scroller("page");
            if active
                && let Some(held) = article_position_hold(
                    ui.ctx(), pause_key, Some((scroll.pos, scroll.target)))
            {
                (scroll.pos, scroll.target) = held;
            }
            return f.view.height() + scroll.pos.max(scroll.target).max(0.0);
        }
        // The body contains no selectable links, including after recovery.
        bp.focus.hide_ring();
        ui.ctx().data_mut(|d| d.insert_temp(session_key(), session));
        let article = localized.as_ref().unwrap_or(&view);
        if active {
            if let Some(held) = article_position_hold(ui.ctx(), pause_key, None) {
                let scroll = bp.scroller("page");
                (scroll.pos, scroll.target) = held;
            }
            if let Some(localized) = localized.as_ref()
                && let Some(Page::CommunityNews(current_owner, current_view)) = bp.stack.last_mut()
                && *current_owner == owner && *current_view == view
            {
                // Same history entry and visit; never revive a different row.
                *current_view = localized.clone();
                bp.focus.take_press();
                ui.ctx().request_repaint();
            }
        }
        let View::Article { title, text, time, .. } = article else { unreachable!() };
        let scope = route.with(time);
        let mut flow=ArticleFlow::new(scope,ui.ctx().cumulative_frame_nr());
        flow.reader_language(language);
        let title = if title.is_empty() { t!("News") } else { title.as_ref() };
        let title_g=reader_galley(&painter,title,w::font_bold(32.0*s),c_text,width);
        flow.text(scope.with("title"),y-top,title_g.clone());
        painter.galley(pos2(left,y),title_g.clone(),c_text);
        y += title_g.size().y;
        if let Some(date) = publication_date(*time) {
            y += 6.0 * s;
            let g = reader_galley(&painter, &date, w::font(18.0 * s), c_dim, width);
            flow.parallel_text(scope.with(("publication-date", date.as_str())),
                scope.with("publication-date"), y - top, g.clone());
            painter.galley(pos2(left, y), g.clone(), c_dim);
            y += g.size().y;
        }
        y += 24.0 * s;
        if !online {
            let g=reader_galley(&painter,t!("Offline. Showing cached news only."),w::font(19.0*s),c_dim,width);
            flow.text(scope.with("offline"),y-top,g.clone());
            painter.galley(pos2(left,y),g.clone(),c_dim);
            y+=g.size().y+10.0*s;
        }
        let text = if text.is_empty() { t!("Article unavailable") } else { text.as_ref() };
        // Full measured Unicode rows, including long unbroken links and
        // CJK/Latin words, with no per-line overflow ellipsis. The paragraph
        // cull only limits paint, not measurement or the reading anchors.
        let font = w::font(22.0 * s);
        let line = reader_galley(&painter, " ", font.clone(), c_dim, width).size().y;
        let mut occurrences = std::collections::HashMap::new();
        for (i, paragraph) in text.split("\n\n").enumerate() {
            if i > 0 { y += line; }
            if paragraph.is_empty() { y += line; continue; }
            let occurrence = occurrences.entry(paragraph).or_insert(0_u32);
            let id = scope.with(("body-paragraph", paragraph, *occurrence));
            *occurrence += 1;
            let g = reader_galley(&painter, paragraph, font.clone(), c_dim, width);
            let origin = pos2(left, y);
            let (next_y, visible) = article_paragraph_layout(origin, g.size(), painter.clip_rect());
            flow.parallel_text(id, scope.with(("body-paragraph-slot", i)), y - top, g.clone());
            if visible {
                painter.galley(origin, g, c_dim);
            }
            y = next_y;
        }
        let content_height = y - top + 36.0 * s;
        // Use the same measured content and reserved viewport as the host
        // clamp, not the transient painter clip or the bottom paragraph alone.
        flow.set_home_view_end(content_height, f.view.height());
        flow.apply(bp,ui.ctx(),Id::new("community-article-flow-paint"),active);
        return content_height;
    }
    if let View::Headlines(id) = &view {
        let game = bp
            .stack
            .iter()
            .rev()
            .find_map(|page| match page {
                Page::CommunityNews(who, View::Games(games)) if *who == owner => {
                    games.iter().find(|(app, _)| app == id).map(|(_, name)| name.as_str())
                }
                _ => None,
            })
            .or_else(|| f.app.state.app_name(*id))
            .map(sanitize_title)
            .unwrap_or_default();
        let heading = if game.is_empty() {
            format!("{} · #{id}", t!("News"))
        } else {
            format!("{} · {game}  #{id}", t!("News"))
        };
        paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, &heading, w::font_bold(30.0 * s), c_text, width);
        y += 54.0 * s;
    } else {
        heading(ui, f, &mut y, t!("News"));
    }
    if !online {
        let banner = match &view {
            View::Headlines(app) if f.app.state.hub.news_read(owner, *app, language, NEWS_LIST, false)
                .result.as_deref().is_some_and(Result::is_ok) => {
                t!("Offline. Showing cached news only.")
            }
            View::Games(_) => offline_title(&f.app.state.link),
            _ => "",
        };
        if !banner.is_empty() {
            let r = paint::wrapped(ui.painter(), pos2(left, y), banner, w::font(19.0 * s), c_dim, width, 2);
            y = r.bottom() + 14.0 * s;
        }
    }
    // Navigation has already arrived at the list. A declined request must
    // leave this visit on its real failure/retry UI, not strand it in Games.
    let headline_read = if let View::Headlines(app) = &view {
        let mut read = f.app.state.hub.news_read(owner, *app, language, NEWS_LIST, false);
        if active && online && session.auto_request(owner, *app, bp.page_focus_epoch, &read) {
            session.start_request(owner, *app);
            if !request(f, owner, *app, false) {
                session.finish_request(owner, *app);
            }
            read = f.app.state.hub.news_read(owner, *app, language, NEWS_LIST, false);
        }
        Some(read)
    } else {
        None
    };
    let mut reveal_return = active && bp.slide < 0.0 && bp.page_since == f.now;
    if active && let Some((who, visit, target)) = session.pending_return_focus.take() {
        if who == owner && visit==bp.page_focus_epoch && matches!(view, View::Games(_)) {
            reveal_news_anchor(bp, target);
            reveal_return = true;
        }
    }

    let visit=bp.page_focus_epoch;
    let headline_window = active_app.map_or(HeadlineWindow::All, |app| session.headline_window(app));
    let row_scope=Id::new(("community-news-rows",owner,login,news_scope,language,visit,ui.ctx().viewport_id(),headline_window));
    let mut window_id = None;
    let mut window_changed = false;
    if let View::Headlines(app) = &view
        && headline_read.as_ref().is_some_and(|read| !read.region
            && read.result.as_deref().is_some_and(Result::is_ok))
    {
        let id = Id::new(("community-headline-window", owner, *app, login, news_scope, visit, ui.ctx().viewport_id()));
        window_id = Some(id);
        let rect = Rect::from_min_size(pos2(left,y), vec2(width,(56.0*s).max(44.0)));
        let shown = active && news_row_fully_visible(rect,ui.clip_rect().intersect(f.view).intersect(ui.ctx().content_rect()));
        let hit = compact_row(bp,ui,f,id,rect,icons::REFRESH,t!("Change filter"),headline_window.label());
        let moving = bp.focus.moved || bp.focus.last_dir.is_some();
        // The control's geometry survives changes to the list. Its witness
        // still changes with language or the actual rendered option.
        let scope = id.with((language,headline_window));
        if reader_action(ui.ctx(),Id::new("community-headline-window-paint"),scope,id,rect,shown,&hit,moving) {
            session.headline_window = Some((*app,headline_window.next()));
            session.post_return = None;
            session.post_position = None;
            window_changed = true;
            ui.ctx().request_repaint();
        }
        y = rect.bottom() + (10.0*s).max(6.0);
    }
    let first = y;
    let rows_key=Id::new("community-news-rows-paint");
    let prior=ui.ctx().data(|d|d.get_temp::<ReaderRowsPaint>(rows_key));
    let mut painted=ReaderRowsPaint::new(row_scope,ui.ctx().cumulative_frame_nr());
    let (pointer_down,held,release)=reader_pointer_edges(ui.ctx());
    let abandon = active
        && (bp.focus.last_dir.is_some() || pointer_down.is_some()
            || f.stick_scroll != 0.0 || ui.input(|i| i.smooth_scroll_delta != egui::Vec2::ZERO))
        && headline_read.as_ref().is_some_and(headline_navigation_has_rows);
    if let View::Headlines(app)=&view {
        session.retain_post_return(owner,*app,visit,bp.focus.current,abandon,active);
    } else if active {
        session.post_return=None;
        session.post_position=None;
        session.list_visit=None;
    }
    let mut return_filtered_height = None;
    let mut next: Option<(View, Option<AppId>, Option<u64>)> = None;
    let mut fetch = None;
    let mut go_back_for: Option<AppId> = None;
    let mut focused_post: Option<(AppId, u64, PostNeighbors)> = None;
    let mut row = |bp: &mut BigPicture, id, title: &str, value: &str, reveal_now: bool, return_gap:Option<f32>| {
        if y == first && bp.preferred.is_none() {
            bp.preferred = Some(id);
        }
        let date_width = if value.is_empty() { 0.0 } else {
            paint::text_width(ui.painter(), value, w::font_semibold(15.0 * s)).min(width * 0.35) + 24.0 * s
        };
        let label_width = (width - 64.0 * s - date_width).max(1.0);
        let wrap_title = f.is_steam_skin()
            && paint::text_width(ui.painter(), title, w::font_semibold(18.0 * s)) > label_width;
        let row_h = ((if wrap_title { 74.0 } else { 62.0 }) * s).max(44.0);
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        let hit = if f.is_steam_skin() {
            let hit = bp.focus.item(ui, id, rect, ui.clip_rect(), Place::Page);
            suppress_outer_ring_if_steam(bp, true, hit.focused);
            let p = ui.painter();
            let r = paint::radius(2.0 * s);
            let (fill, ink, sub_ink, border, icon_color) = steam_row_colors(hit.focused);
            p.rect_filled(rect, r, fill);
            p.rect_stroke(rect, r, Stroke::new(1.0, border), StrokeKind::Inside);
            let cy = rect.center().y;
            let icon_x = rect.left() + 18.0 * s;
            p.text(
                pos2(icon_x, cy),
                Align2::LEFT_CENTER,
                icons::NOTE,
                w::font(19.0 * s),
                icon_color,
            );
            if !value.is_empty() {
                paint::line(
                    p,
                    pos2(rect.right() - 16.0 * s, cy),
                    Align2::RIGHT_CENTER,
                    value,
                    w::font_semibold(15.0 * s),
                    sub_ink,
                    (rect.width() * 0.35).max(1.0),
                );
            }
            let text_x = icon_x + 30.0 * s;
            if wrap_title {
                let lane = p.with_clip_rect(p.clip_rect().intersect(rect));
                paint::wrapped(&lane, pos2(text_x, rect.top() + 11.0 * s), title,
                    w::font_semibold(18.0 * s), ink, label_width, 2);
            } else {
                paint::line(p, pos2(text_x, cy), Align2::LEFT_CENTER, title,
                    w::font_semibold(18.0 * s), ink, label_width);
            }
            hit
        } else {
            compact_row(bp, ui, f, id, rect, icons::NOTE, title, value)
        };
        // Back normally restores the exact scroll offset. If a feed refresh
        // moved this item outside the viewport, reveal it once on return.
        let view=f.view.intersect(ui.clip_rect());
        let visible = news_row_fully_visible(rect, view);
        let restored=active && hit.focused && return_gap.is_some_and(|gap| {
            let old_scroll=bp.scroller("page").pos;
            let Some(target)=return_scroll(gap,rect,view,old_scroll) else {return false};
            // This pass's rect was computed with the old position. Quarantine
            // its activation and generic focus reveal; the next real layout
            // uses our corrected position, not a guessed neighboring card.
            bp.focus.take_press();
            bp.focus.moved=false;
            let scroll=bp.scroller("page");
            if scroll.pos != target || scroll.target != target {
                scroll.pos=target;
                scroll.target=target;
                ui.ctx().request_repaint();
            }
            true
        });
        if active && !restored && hit.focused && (reveal_now || hit.activated) && !visible {
            bp.scroller("page").reveal(y - top, y - top + rect.height(), height, 12.0 * s);
            ui.ctx().request_repaint();
        }
        let clip=ui.clip_rect().intersect(f.view).intersect(ui.ctx().content_rect());
        let shown=active && rect.is_positive() && clip.contains_rect(rect);
        let (stable,pointer)=if shown {
            painted.record(prior.as_ref(),id,rect,pointer_down,held,release)
        } else {(false,false)};
        let pointer_hit=hit.response.as_ref().is_some_and(|r|r.clicked());
        let accepted=!restored && hit.activated && stable && !bp.focus.moved && bp.focus.last_dir.is_none()
            && (!pointer_hit || pointer);
        if !restored && active && hit.activated && !shown {
            bp.scroller("page").reveal(y-top,y-top+rect.height(),height,12.0*s);
            ui.ctx().request_repaint();
        }
        y += row_h + (10.0 * s).max(6.0);
        (hit.focused, accepted && active && visible, rect.top()-view.top())
    };
    match (view, headline_read) {
        (View::Games(games), _) => {
            if games.is_empty() {
                let title = t!("No games yet");
                bp.preferred = Some(Id::unique(("bp-empty", title)));
                if empty(
                    bp,
                    ui,
                    f,
                    first,
                    icons::NOTE,
                    title,
                    t!("News from the developers of your games shows here."),
                    Some((icons::CARET_LEFT, t!("Back"))),
                ) == Some(true)
                    && active
                    && !bp.focus.moved
                {
                    go_back_for = Some(0);
                }
            }
            for (app, game) in games.iter() {
                let (_, activated, _) = row(bp, game_row_id(owner, *app), game, &format!("#{app}"), reveal_return,None);
                if activated {
                    next = Some((View::Headlines(*app), Some(*app), None));
                    break;
                }
            }
        }
        (View::Headlines(app), Some(read)) => {
            // Use one authoritative snapshot for rows and waiting. An unrelated
            // completion cannot clear a real pending request for this list.
            let wait = read.wait.filter(|_| online && !read.region);
            if let Some(delay) = wait {
                ui.ctx().request_repaint_after(delay);
            } else {
                session.finish_request(owner, app);
            }
            if let Some(delay) = read.retry_wait {
                ui.ctx().request_repaint_after(delay.min(std::time::Duration::from_secs(60)));
            }
            let cached = read.result.as_deref();
            let preferred=session.post_return.filter(|(o,a,v,..)|(*o,*a,*v)==(owner,app,visit))
                .map(|(_,_,_,gid,_)|gid).or_else(||session.post_anchor
                    .filter(|(o,a,gid,_)|(*o,*a)==(owner,app)&&bp.focus.current==Some(post_row_id(owner,app,*gid)))
                    .map(|(_,_,gid,_)|gid));
            let mut posts = headline_rows_preferring(&read,preferred);
            let has_source = !posts.is_empty();
            if headline_window != HeadlineWindow::All {
                let clock = super::now_unix();
                if active && let Some(delay) = posts.iter()
                    .filter_map(|(_, post)| headline_window.next_boundary(clock, post.time)).min()
                {
                    ui.ctx().request_repaint_after(std::time::Duration::from_secs(delay));
                }
                posts.retain(|(_, post)| headline_window.contains(clock, post.time));
            }
            let has_valid = !posts.is_empty();
            let filtered_empty = has_source && !has_valid;
            if !has_valid && !filtered_empty && wait.is_some() {
                y = paint_headline_wait(ui.painter(), pos2(left, first), width, s, c_dim);
            } else {
                if has_valid {
                    let gids: Vec<u64> = posts.iter().map(|&(gid, _)| gid).collect();
                    let focused_vanished = session.post_anchor.is_some_and(|(o, a, gid, _)| {
                        o == owner && a == app
                            && bp.focus.current == Some(post_row_id(owner, app, gid))
                            && !gids.contains(&gid)
                    });
                    // A covered/sizing pass cannot consume the remembered
                    // return before the exact row is actually registered.
                    let receipt = active.then(|| session.take_visible_return(owner, app, visit,
                        &gids, wait.is_some(), f.view.intersect(ui.clip_rect()))).flatten();
                    let returning = receipt.map(|(target, _)| target);
                    let return_gap = receipt.and_then(|(_, gap)| gap);
                    if let Some(target)=returning.or_else(||{
                        (active && !abandon && session.post_return.is_none() && (reveal_return || focused_vanished))
                            .then(||resolve_post_focus(owner,app,&gids,session.post_anchor)).flatten()
                    }) {
                        reveal_news_anchor(bp, target);
                        reveal_return = true;
                    }
                    for (gid, post) in posts {
                        let title_preview = sanitize_title(&article_title(&post.title));
                        let title = if title_preview.is_empty() { t!("News") } else { &title_preview };
                        let date = publication_date(post.time).unwrap_or_default();
                        let row_id=post_row_id(owner,app,gid);
                        let gap=if returning==Some(row_id){return_gap}else{None};
                        let (focused, activated, viewport_gap) =
                            row(bp, row_id, title, &date, reveal_return,gap);
                        if focused {
                            focused_post = Some((app, gid, adjacent_gids(&gids, gid)));
                        }
                        if activated && !window_changed && !(online && f.y) {
                            focused_post = Some((app, gid, adjacent_gids(&gids, gid)));
                            session.remember_post_position(owner,app,gid,viewport_gap);
                            next = Some((View::article(app, gid, post, login, news_scope, language), Some(app), Some(gid)));
                            break;
                        }
                    }
                }
                if filtered_empty {
                    // A valid feed with no rows in this window is not a
                    // failed/empty fetch. The existing filter stays actionable.
                    let label = paint::wrapped(ui.painter(), pos2(left, first), t!("No results"),
                        w::font(22.0 * s), c_text, width, 2);
                    if let Some(id) = window_id {
                        bp.preferred = Some(id);
                        if active && !abandon && session.post_anchor.is_some_and(|(o,a,gid,_)|
                            (o,a)==(owner,app) && bp.focus.current==Some(post_row_id(owner,app,gid)))
                        {
                            reveal_news_anchor(bp,id);
                        }
                    }
                    if active {
                        session.post_return = None;
                        session.post_position = None;
                    }
                    // The short state still keeps the control in reach when
                    // a previously long window collapses to an empty one.
                    return_filtered_height = Some(label.bottom() - top + 24.0 * s);
                } else if let Some((label, body_text, can_retry)) =
                    headline_empty_state(online, &f.app.state.link, cached, has_valid)
                {
                    let can_retry = can_retry && read.can_retry();
                    let action = if can_retry {
                        Some((icons::REFRESH, t!("Retry")))
                    } else {
                        Some((icons::CARET_LEFT, t!("Back")))
                    };
                    bp.preferred = Some(Id::unique(("bp-empty", label)));
                    if empty(bp, ui, f, first, icons::NOTE, label, body_text, action) == Some(true)
                        && active
                        && !bp.focus.moved
                    {
                        if can_retry {
                            fetch = Some(app);
                        } else {
                            go_back_for = Some(app);
                        }
                    }
                }
            }
            if online && active && f.y && !bp.focus.moved && !window_changed
                && read.can_retry() && !region_denied(cached)
            {
                fetch = Some(app);
            }
        }
        _ => unreachable!(),
    }
    // Default focus in the cached draw is not a new opener. An explicit
    // selection (or manual navigation, which abandons the receipt above)
    // can still replace it.
    if active && (session.post_return.is_none() || next.is_some())
        && let Some((app, gid, neighbor)) = focused_post
    {
        session.post_anchor = Some((owner, app, gid, neighbor));
    }
    if let Some(back_app) = go_back_for {
        bp.back(f.now);
        if back_app != 0 && matches!(bp.page(),Page::CommunityNews(who,View::Games(_)) if who==owner) {
            session.pending_return_focus = Some((owner,bp.page_focus_epoch,game_row_id(owner, back_app)));
        }
        ui.ctx().data_mut(|d| d.insert_temp(session_key(), session));
        ui.ctx().request_repaint();
        return height;
    }
    if let Some(app) = fetch {
        session.start_request(owner, app);
        if request(f, owner, app, true) {
            ui.ctx().request_repaint();
        } else {
            session.finish_request(owner, app);
        }
    }
    let first_pass=ui.ctx().current_pass_index()==0;
    ui.ctx().data_mut(|d| {
        // Connection/readback bookkeeping is independent of which frame
        // can consume or replace the real opener's return receipt.
        d.insert_temp(session_key(), session);
        if first_pass {d.insert_temp(rows_key, painted);}
    });
    if let Some((view, anchor_app, anchor_gid)) = next {
        if let (Some(app), Some(gid)) = (anchor_app, anchor_gid) {
            anchor_post(bp, owner, app, gid);
        } else if let Some(app) = anchor_app {
            anchor_game(bp, owner, app);
        }
        bp.open(Page::CommunityNews(owner, view), f.now);
    }
    return_filtered_height.unwrap_or(y - top).max(height)
}

// Keep the previously ARM-only Article/Headlines tests on that surface.
// The standalone Home Feed tests above follow the now shared read-only reader.
#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
mod tests {
    use super::*;

    #[test]
    fn w53_community_news_empty_clip_preserves_both_return_receipts() {
        let (owner, app, gid, visit) = (7, 570, 31, 11);
        let id = post_row_id(owner, app, gid);
        let mut session = NewsSession { post_anchor: Some((owner, app, gid, [Some(32), None])),
            ..Default::default() };
        session.remember_post_position(owner, app, gid, 82.0);
        session.retain_post_return(owner, app, visit, Some(id), false, true);
        let view = Rect::from_min_size(pos2(0.0, 100.0), vec2(600.0, 360.0));
        let gids = [32, 34, gid];
        let saved = (session.post_return, session.post_position);
        assert!(saved.0.is_some() && saved.1.is_some());
        for clip in [Rect::NOTHING, Rect::from_min_size(view.min, vec2(0.0, 10.0))] {
            assert_eq!(session.take_visible_return(owner, app, visit, &gids, false,
                view.intersect(clip)), None);
            assert_eq!((session.post_return, session.post_position), saved);
        }
        let receipt = session.take_visible_return(owner, app, visit, &gids, false, view);
        assert_eq!(receipt, Some((id, Some(82.0))));
        let row = Rect::from_min_size(pos2(10.0, 332.0), vec2(580.0, 62.0));
        assert_eq!(return_scroll(receipt.unwrap().1.unwrap(), row, view, 200.0), Some(350.0));
        assert_eq!((session.post_return, session.post_position), (None, None));
    }

    #[test]
    fn w53_m42l_news_retry_keeps_the_exact_return_receipt_until_rows_arrive() {
        use client::hub::{Cache, NewsFailure, Request, Response};

        let (owner, app, gid, neighbor, visit) = (7, 42, 30, 31, 20);
        let opener = post_row_id(owner, app, gid);
        let mut cache = Cache::default();
        let read = |cache: &Cache| cache.news_read(owner, app, "english", NEWS_LIST, false);
        let mut session = NewsSession {
            post_anchor: Some((owner, app, gid, [Some(neighbor), None])),
            ..Default::default()
        };
        session.remember_post_position(owner, app, gid, 82.0);
        session.retain_post_return(owner, app, visit, Some(opener), false, true);
        let saved = (session.post_return, session.post_position);
        let Request::ScopedNews(first) =
            cache.request_news(owner, app, "english", NEWS_LIST, false).unwrap()
        else { panic!("expected initial scoped request") };
        cache.apply(&Response::ScopedNews { ticket: first.clone(), result: Err(NewsFailure {
            message: "synthetic retry".into(), retry_after: None, region: false,
        }) });
        let failed = read(&cache);
        assert!(failed.can_retry());
        let retry_focus = Id::new("retry-or-back");
        // Pointer-down and controller movement use the same abandonment gate.
        session.retain_post_return(owner, app, visit, Some(retry_focus),
            headline_navigation_has_rows(&failed), true);
        assert_eq!((session.post_return, session.post_position), saved);

        let Request::ScopedNews(retry) =
            cache.request_news(owner, app, "english", NEWS_LIST, true).unwrap()
        else { panic!("expected retry of the scoped request") };
        let news = |id: u64| News { id: id.to_string(), ..Default::default() };
        cache.apply(&Response::ScopedNews {
            ticket: first,
            result: Ok(vec![news(neighbor)]),
        });
        let pending = read(&cache);
        assert!(pending.wait.is_some());
        assert!(!headline_navigation_has_rows(&pending));
        let viewport = Rect::from_min_size(pos2(0.0, 100.0), vec2(560.0, 320.0));
        assert_eq!(session.take_visible_return(owner, app, visit, &[], true, viewport), None);
        assert_eq!((session.post_return, session.post_position), saved);

        cache.apply(&Response::ScopedNews {
            ticket: retry,
            result: Ok(vec![news(neighbor), news(gid)]),
        });
        let ready = read(&cache);
        assert!(headline_navigation_has_rows(&ready));
        let gids = headline_rows(&ready).iter().map(|&(id, _)| id).collect::<Vec<_>>();
        assert_eq!(gids, [neighbor, gid]);
        assert_eq!(session.take_visible_return(owner, app, visit, &gids, false, viewport),
            Some((opener, Some(82.0))));
        assert_eq!(session.take_visible_return(owner, app, visit, &gids, false, viewport), None);

        // A real navigation over the recovered list still abandons the receipt.
        session.remember_post_position(owner, app, gid, 82.0);
        session.retain_post_return(owner, app, visit + 1, Some(opener), false, true);
        session.retain_post_return(owner, app, visit + 1, Some(opener),
            headline_navigation_has_rows(&ready), true);
        assert_eq!((session.post_return, session.post_position), (None, None));
    }

    #[test]
    fn w53_m42l_news_unavailable_reader_freezes_and_releases_only_its_route() {
        let ctx = egui::Context::default();
        let viewport = egui::ViewportId::ROOT;
        let key = |owner, gid, visit| article_route(owner, 42, gid, 3, 4, visit, viewport)
            .with("unavailable-read-position");
        let original = key(7, 30, 20);
        assert_eq!(article_position_hold(&ctx, original, Some((82.0, 96.0))), Some((82.0, 96.0)));
        // Gestures on unavailable status, e.g. while retrying, cannot move text.
        assert_eq!(article_position_hold(&ctx, original, Some((0.0, 210.0))), Some((82.0, 96.0)));
        for other in [key(7, 31, 20), key(7, 30, 21), key(8, 30, 20)] {
            assert_eq!(article_position_hold(&ctx, other, None), None);
        }
        assert_eq!(article_position_hold(&ctx, original, None), Some((82.0, 96.0)));
        assert_eq!(article_position_hold(&ctx, original, None), None);
    }

    #[test]
    fn w53_community_news_paragraph_clip_preserves_measured_extent() {
        let view = Rect::from_min_max(pos2(10.0, 50.0), pos2(200.0, 100.0));
        let heights = [40.0, 35.0, 45.0, 48.0];
        let mut y = 0.0;
        let mut painted = Vec::new();
        for (n, h) in heights.into_iter().enumerate() {
            let origin = pos2(10.0, y);
            let size = vec2(190.0, h);
            let (end, visible) = article_paragraph_layout(origin, size, view);
            let (empty_end, empty_visible) = article_paragraph_layout(origin, size, Rect::NOTHING);
            assert_eq!(end, empty_end);
            assert!(!empty_visible);
            if visible { painted.push(n); }
            y = end;
        }
        assert_eq!(painted, [1, 2]);
        assert_eq!(y, heights.into_iter().sum::<f32>());
        // Edge-only contact emits no text.
        assert!(!article_paragraph_layout(pos2(10.0, 100.0), vec2(190.0, 10.0), view).1);
    }

    #[test]
    fn w53_community_news_bounded_body_marks_both_spoiler_versions() {
        const LIMIT: usize = 32 * 1024;
        let exact = "a".repeat(LIMIT);
        assert_eq!(article_body_source(&exact), (exact.as_str(), false));
        let multibyte = format!("{}界 trailing", "a".repeat(LIMIT - 1));
        let (prefix, truncated) = article_body_source(&multibyte);
        assert!(truncated);
        assert_eq!(prefix.len(), LIMIT - 1);
        for tag in ["[url=https://example.invalid/]", "<a href=\"https://example.invalid/\">"] {
            let spoiler = "[spoiler]secret[/spoiler]";
            let content = format!("{spoiler}{}{tag}unread", "a".repeat(LIMIT - 4 - spoiler.len()));
            let (prefix, truncated) = article_body_source(&content);
            assert!(truncated);
            assert_eq!(prefix.len(), LIMIT - 4);
            let news = News { contents: content, ..Default::default() };
            let mut view = View::article(570, 31, &news, 1, 1, "english");
            let View::Article { text, .. } = &view else { panic!() };
            assert!(text.ends_with("\n\n…") && !text.contains("secret"));
            assert!(!text.contains("unread") && !text.contains("example.invalid"));
            view.toggle();
            let View::Article { text, .. } = &view else { panic!() };
            assert!(text.ends_with("\n\n…") && text.contains("secret"));
            assert!(!text.contains("unread") && !text.contains("example.invalid"));
        }
    }

    #[test]
    fn m29e_article_locale_retry_needs_fresh_control_and_exact_scoped_failure() {
        use client::hub::{Cache, NewsFailure, Request, Response};

        let (owner, app, gid, login, visit) = (7, 42, 80, 4, 2);
        let mut cache = Cache::default();
        let scope = cache.news_scope();
        let read = |cache: &Cache| cache.news_read(owner, app, "french", NEWS_LIST, false);
        let Request::ScopedNews(first) =
            cache.request_news(owner, app, "french", NEWS_LIST, false).unwrap() else { panic!() };
        assert!(!can_retry_article_locale(&read(&cache)));
        cache.apply(&Response::ScopedNews { ticket: first.clone(), result: Err(NewsFailure {
            message: "transient".into(), region: false, retry_after: None,
        }) });
        assert!(can_retry_article_locale(&read(&cache)));
        assert!(!can_retry_article_locale(&cache.news_read(owner, app, "english", NEWS_LIST, false)));
        assert!(!can_retry_article_locale(&cache.news_read(owner + 1, app, "french", NEWS_LIST, false)));
        let mut denied = read(&cache);
        denied.retry_wait = Some(std::time::Duration::from_secs(1));
        assert!(!can_retry_article_locale(&denied));
        denied.retry_wait = None;
        denied.result = Some(Arc::new(Err("HTTP 451".into())));
        assert!(!can_retry_article_locale(&denied));

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(340.0, 240.0));
        let rect = Rect::from_min_size(pos2(18.0, 68.0), vec2(300.0, 52.0));
        let mut bp = BigPicture::default();
        let route = article_route(owner, app, gid, login, scope, visit, egui::ViewportId::ROOT);
        let retry_id = article_retry_id(route, "french");
        let paint_key = Id::new("community-article-retry-paint");
        let mut attempts = 0;
        let mut ticket = None;
        for (n, lang, clipped) in [(0, "french", false), (1, "english", false), (2, "french", true),
            (3, "french", false), (4, "french", false), (5, "french", false)]
        {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let id = article_retry_id(route, lang);
                bp.focus.current = Some(id);
                bp.focus.begin(ui, None, true);
                let clip = if clipped { Rect::from_min_max(screen.min, pos2(340.0, 100.0)) } else { screen };
                let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
                let present = id == retry_id && can_retry_article_locale(&read(&cache))
                    && news_row_fully_visible(rect, clip);
                let accepted = reader_action(&ctx, paint_key, id, id, rect, present, &hit, bp.focus.moved);
                assert_eq!(accepted, n == 4);
                if accepted {
                    attempts += 1;
                    ticket = cache.request_news(owner, app, lang, NEWS_LIST, true);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
        assert_eq!(attempts, 1);
        let Some(Request::ScopedNews(retry)) = ticket else { panic!("expected same-scope retry") };
        assert_eq!((retry.owner, retry.app, retry.language.as_str(), retry.scope),
            (owner, app, "french", scope));
        assert_ne!(retry.attempt, first.attempt);
        assert!(!can_retry_article_locale(&read(&cache)));
        let post = News { id: gid.to_string(), time: 1_767_225_600, ..Default::default() };
        cache.apply(&Response::ScopedNews { ticket: first, result: Ok(vec![post.clone()]) });
        assert!(read(&cache).wait.is_some());
        cache.apply(&Response::ScopedNews { ticket: retry, result: Ok(vec![post]) });
        assert!(!can_retry_article_locale(&read(&cache)));
        cache.retire_news();
        assert!(!can_retry_article_locale(&read(&cache)));
    }

    #[test]
    fn m29e_publication_uses_the_frozen_timestamp_and_localized_ui_date() {
        let publication = 1_767_225_600;
        let news = News { id: "80".into(), title: "Post".into(), time: publication,
            ..Default::default() };
        let View::Article { time, .. } = View::article(42, 80, &news, 4, 2, "french")
            else { panic!("expected frozen article") };
        assert_eq!(publication_date(time), Some(ui::date(publication)));
        assert_eq!(publication_date(0), None);
        assert_eq!(publication_date(u64::from(u32::MAX) + 1), None);
    }

    #[test]
    fn m29e_news_time_windows_preserve_exact_visible_opener_and_filtered_empty() {
        let now = 1_767_225_600;
        let day = 86_400;
        let (owner, app, visit) = (7, 42, 2);
        let create = |gid: u64, time| News { id: gid.to_string(), title: gid.to_string(),
            time, ..Default::default() };
        let rows = vec![create(10, now - 31*day), create(20, now - 7*day),
            create(30, now + 1), create(40, 0), create(50, now - 30*day)];
        let ids = |window: HeadlineWindow, clock| items(&rows)
            .filter(|(_, row)| window.contains(clock, row.time)).map(|(gid, _)| gid).collect::<Vec<_>>();
        assert_eq!(ids(HeadlineWindow::All, now), vec![10,20,30,40,50]);
        assert_eq!(ids(HeadlineWindow::Week, now), vec![20]);
        assert_eq!(ids(HeadlineWindow::Month, now), vec![20,50]);
        assert_eq!(ids(HeadlineWindow::Week, now+1), vec![30]);
        assert!(ids(HeadlineWindow::Week,0).is_empty());
        assert_eq!(HeadlineWindow::Week.next_boundary(now, now - 7*day),Some(1));
        assert_eq!(HeadlineWindow::Week.next_boundary(now+1, now - 7*day),None);
        assert_eq!(HeadlineWindow::Week.next_boundary(now, now+4),Some(4));

        let mut session = NewsSession { post_anchor: Some((owner,app,20,[Some(50), None])),
            headline_window: Some((app,HeadlineWindow::Week)), ..Default::default() };
        let opener = post_row_id(owner,app,20);
        session.remember_post_position(owner, app, 20, 82.0);
        session.retain_post_return(owner,app,visit,Some(opener),false,true);
        assert_eq!(session.resolve_return(owner,app,visit,&ids(HeadlineWindow::Week,0),true),None);
        assert_eq!(session.resolve_return(owner,app,visit,&ids(HeadlineWindow::Week,now),false),Some(opener));
        assert_eq!(session.take_return_position(owner,app,opener),Some(82.0));
        assert_eq!(session.headline_window(app),HeadlineWindow::Week);
        assert_eq!(session.headline_window(app+1),HeadlineWindow::All);
    }

    #[test]
    fn community_news_back_restores_each_level_without_replacing_article() {
        let mut bp = BigPicture::default();
        let games = Page::CommunityNews(7, View::Games(vec![(12, "示例".into())].into()));
        let list = Page::CommunityNews(7, View::Headlines(12));
        bp.open(games.clone(), 1.0);
        let game = Id::unique(("news-game", 7u64, 12u32));
        bp.focus.current = Some(game);
        bp.open(list.clone(), 2.0);
        let post = Id::unique(("news-post", 7u64, 12u32, 99u64));
        bp.focus.current = Some(post);
        bp.scroller("page").pos = 180.0;
        let mut news =
            News { id: "99".into(), title: "First".into(), contents: "First article".into(), ..Default::default() };
        let snapshot = View::article(12, 99, &news, 1, 2, "english");
        news.contents = "Different article".into();
        let View::Article { text, .. } = &snapshot else { panic!() };
        assert_ne!(text.as_ref(), news.contents.as_str());
        assert_eq!(text.as_ref(), "First article");
        bp.open(Page::CommunityNews(7, snapshot), 3.0);
        bp.back(4.0);
        assert_eq!(bp.page(), list);
        assert_eq!(bp.focus.current, Some(post));
        assert_eq!(bp.scroller("page").pos, 180.0);
        bp.back(5.0);
        assert_eq!(bp.page(), games);
        assert_eq!(bp.focus.current, Some(game));
    }

    #[test]
    fn community_news_identity_survives_reordering_and_bad_gids() {
        let news = |id: &str| News { id: id.to_owned(), ..Default::default() };
        let mut list = [news("7"), news("0"), news("8"), news("7"), news("?")];
        assert_eq!(items(&list).map(|(id, _)| id).collect::<Vec<_>>(), [7, 8]);
        list.swap(0, 2);
        assert_eq!(items(&list).map(|(id, _)| id).collect::<Vec<_>>(), [8, 7]);
    }

    #[test]
    fn w52_news_repost_alias_cannot_replace_the_actual_return_gid() {
        let post = |gid: u64, feed: &str| News {
            id: gid.to_string(),
            title: "Synthetic repost".into(),
            time: 12,
            contents: "The full syndicated announcement.".into(),
            feed: feed.into(),
            ..Default::default()
        };
        let list = [post(32, "Feed A"), post(31, "Feed B"), News { id: "34".into(), ..Default::default() }];
        assert_eq!(items(&list).map(|(gid, _)| gid).collect::<Vec<_>>(), [32, 34]);
        assert_eq!(items_preferring(&list, Some(31)).map(|(gid, _)| gid).collect::<Vec<_>>(), [31, 34]);
        let changed = [post(31, "Feed B"), post(32, "Feed A"), News { id: "34".into(), ..Default::default() }];
        assert_eq!(items_preferring(&changed, Some(31)).map(|(gid, _)| gid).collect::<Vec<_>>(), [31, 34]);
        assert_eq!(items_preferring(&list[..1], Some(31)).map(|(gid, _)| gid).collect::<Vec<_>>(), [32]);

        // If source, full body, or publication time is unavailable, do not
        // treat the two distinct GIDs as aliases, even with a preferred GID.
        let missing_source = [post(32, " "), post(31, "Feed B")];
        let mut missing_contents = [post(32, "Feed A"), post(31, "Feed B")];
        missing_contents.iter_mut().for_each(|row| row.contents.clear());
        let mut unknown_date = [post(32, "Feed A"), post(31, "Feed B")];
        unknown_date.iter_mut().for_each(|row| row.time = 0);
        let mut overlong = [post(32, "Feed A"), post(31, "Feed B")];
        overlong.iter_mut().for_each(|row| row.contents = "a".repeat(ARTICLE_BODY_LIMIT + 1));
        overlong[1].contents.push('b');
        for rows in [missing_source, missing_contents, unknown_date, overlong] {
            let gids = |preferred| items_preferring(&rows, preferred).map(|(gid, _)| gid).collect::<Vec<_>>();
            assert_eq!(gids(None), [32, 31]);
            assert_eq!(gids(Some(31)), [32, 31]);
        }
    }

    #[test]
    fn w53_news_same_second_different_payloads_survive_scoped_refresh_and_back() {
        use client::hub::{Cache, Request, Response};

        let (owner, app, visit, second) = (7, 42, 11, 32);
        let language = "english";
        let opener = post_row_id(owner, app, second);
        let post = |gid: u64, contents: &str, feed: &str| News {
            id: gid.to_string(),
            title: "Two updates at the same time".into(),
            time: 123,
            contents: contents.into(),
            feed: feed.into(),
            ..Default::default()
        };

        for second_feed in ["", "Another Feed"] {
            let mut cache = Cache::default();
            let first = post(31, "The first readable article.", "News Feed");
            let other = post(second, "The second readable article.", second_feed);
            let Request::ScopedNews(ticket) = cache.request_news(owner, app, language, NEWS_LIST, false).unwrap() else {
                panic!("expected a scoped request");
            };
            cache.apply(&Response::ScopedNews { ticket, result: Ok(vec![first.clone(), other.clone()]) });
            let read = cache.news_read(owner, app, language, NEWS_LIST, false);
            let rows = headline_rows(&read);
            let gids = rows.iter().map(|&(gid, _)| gid).collect::<Vec<_>>();
            assert_eq!(gids, [31, second]);
            assert_ne!(post_row_id(owner, app, gids[0]), opener);
            let mut bp = BigPicture::default();
            let list = Page::CommunityNews(owner, View::Headlines(app));
            bp.open(list.clone(), 1.0);
            anchor_post(&mut bp, owner, app, second);
            bp.scroller("page").pos = 73.0;
            let article = View::article(app, second, rows[1].1, 1, cache.news_scope(), language);
            assert!(matches!(&article, View::Article { gid, text, .. }
                if *gid == second && text.as_ref() == "The second readable article."));
            bp.open(Page::CommunityNews(owner, article), 2.0);

            let Request::ScopedNews(ticket) = cache.request_news(owner, app, language, NEWS_LIST, true).unwrap() else {
                panic!("expected a scoped refresh");
            };
            cache.apply(&Response::ScopedNews { ticket, result: Ok(vec![other, first]) });
            // Back is the same stack operation used by the controller.
            bp.back(3.0);
            assert_eq!(bp.page(), list);
            assert_eq!(bp.focus.current, Some(opener));
            assert_eq!(bp.scroller("page").pos, 73.0);
            let settled = cache.news_read(owner, app, language, NEWS_LIST, false);
            let back_rows = headline_rows_preferring(&settled, Some(second));
            let gids = back_rows.iter().map(|&(gid, _)| gid).collect::<Vec<_>>();
            assert_eq!(gids, [second, 31]);
            assert_eq!(back_rows[1].1.contents.as_str(), "The first readable article.");

            let mut session = NewsSession { post_anchor: Some((owner, app, second, [Some(31), None])), ..Default::default() };
            session.remember_post_position(owner, app, second, 82.0);
            session.retain_post_return(owner, app, visit, bp.focus.current, false, true);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 360.0));
            let (target, gap) = session.take_visible_return(owner, app, visit, &gids, false, screen).unwrap();
            assert_eq!((target, gap), (opener, Some(82.0)));
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let opener_rect = Rect::from_min_size(pos2(16.0, 16.0), vec2(560.0, 44.0));
            let mut warm = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                bp.focus.item(ui, opener, opener_rect, screen, Place::Page);
                bp.focus.end(&[opener], opener);
            });
            textures.finish(&mut warm);
            let mut press = None;
            let mut restored = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, true);
                let arrived = bp.focus.controller_press_on(opener);
                reveal_news_anchor(&mut bp, target);
                let pending = bp.focus.take_press();
                if press.is_none() { press = Some((arrived, pending)); }
            });
            textures.finish(&mut restored);
            assert_eq!(press, Some((true, false)));
            assert_eq!(bp.focus.current, Some(opener));
            assert_eq!(session.take_visible_return(owner, app, visit, &gids, false, screen), None);
        }
    }


    #[test]
    fn m54l_news_switch_same_gid_keeps_own_cache_focus_and_reflow() {
        use client::hub::{Cache, Request, Response};

        let (owner, a, b, gid, login) = (7, 42, 43, 31, 8);
        let lang = "english";
        let mut cache = Cache::default();
        let title_a = format!("{}A tail", "公告 Actualización mise à jour ".repeat(12));
        let post = |title: &str, text: &str| News {
            id: gid.to_string(), title: title.into(), contents: text.into(),
            time: 123, feed: "same synthetic feed".into(), ..Default::default()
        };
        let Request::ScopedNews(first) = cache.request_news(owner, a, lang, NEWS_LIST, false).unwrap() else {
            panic!("expected a scoped request");
        };
        cache.apply(&Response::ScopedNews { ticket: first, result: Ok(vec![post(&title_a, "A initial body")]) });
        let first_a = cache.news_read(owner, a, lang, NEWS_LIST, false);
        let scope = cache.news_scope();
        let article_a = View::article(a, gid, current_article(first_a.result.as_deref()
            .unwrap().as_ref().unwrap(), gid).unwrap(), login, scope, lang);
        let Request::ScopedNews(late_a) = cache.request_news(owner, a, lang, NEWS_LIST, true).unwrap() else {
            panic!("expected a scoped refresh");
        };
        let Request::ScopedNews(first_b) = cache.request_news(owner, b, lang, NEWS_LIST, false).unwrap() else {
            panic!("expected a scoped request");
        };
        let mut session = NewsSession { owner, online: true, ..Default::default() };
        session.start_request(owner, a);
        session.sync_active_app(owner, Some(b));
        assert!(!session.allows_wait(owner, a));
        session.start_request(owner, b);
        cache.apply(&Response::ScopedNews { ticket: late_a, result: Ok(vec![post("A refreshed", "A newer body")]) });
        session.finish_request(owner, a);
        assert_eq!(session.in_flight, Some((owner, b)));
        let loading_b = cache.news_read(owner, b, lang, NEWS_LIST, false);
        assert!(loading_b.wait.is_some() && headline_rows(&loading_b).is_empty());
        cache.apply(&Response::ScopedNews { ticket: first_b, result: Ok(vec![post("B only", "B only body")]) });
        session.finish_request(owner, b);
        session.observe(owner, false);
        let cached_b = cache.news_read(owner, b, lang, NEWS_LIST, false);
        assert_eq!(headline_rows(&cached_b)[0].1.title, "B only");
        let cached_a = cache.news_read(owner, a, lang, NEWS_LIST, false);
        assert_eq!(headline_rows(&cached_a)[0].1.title, "A refreshed");
        let View::Article { app, title, text, .. } = &article_a else { panic!("not an article"); };
        assert_eq!((*app, title.as_ref(), text.as_ref()), (a, title_a.as_str(), "A initial body"));
        let article_b = View::article(b, gid, headline_rows(&cached_b)[0].1, login, scope, lang);
        assert!(matches!(article_b, View::Article { app, title, .. } if app == b && title.as_ref() == "B only"));

        let a_id = post_row_id(owner, a, gid);
        let b_id = post_row_id(owner, b, gid);
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 180.0));
        let row = Rect::from_min_size(pos2(12.0, 52.0), vec2(296.0, 44.0));
        assert_ne!(a_id, b_id);
        let route = |app, visit| article_route(owner, app, gid, login, scope, visit, egui::ViewportId::ROOT);
        let old = route(a, 6);
        let other = route(b, 7);
        let reopened = route(a, 8);
        let mut pressed = ReaderRowsPaint::new(old, 1);
        pressed.rows.push((a_id, row));
        pressed.contact = Some((a_id, row));
        let mut b_rows = ReaderRowsPaint::new(other, 2);
        assert_eq!(b_rows.record(Some(&pressed), b_id, row, None, false, true), (false, false));

        // The same numeric GID cannot spend the other game's saved opener or gap.
        session.post_anchor = Some((owner, a, gid, [None, None]));
        session.remember_post_position(owner, a, gid, 52.0);
        session.retain_post_return(owner, b, 7, Some(b_id), false, true);
        assert_eq!(session.take_visible_return(owner, b, 7, &[gid], false, view), None);
        session.remember_post_position(owner, a, gid, 52.0);
        session.retain_post_return(owner, a, 8, Some(a_id), false, true);
        assert_eq!(session.take_visible_return(owner, a, 8, &[gid], false, view), Some((a_id, Some(52.0))));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut checked = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            let wrapped = reader_galley(ui.painter(), title, egui::FontId::proportional(27.0),
                Color32::WHITE, 164.0);
            let measured = (wrapped.text().to_owned(), wrapped.elided, wrapped.rows.len(), wrapped.size().x);
            let picture = Id::unique("same synthetic media payload");
            let mut prior = ArticleFlow::new(old, 20);
            prior.image_extent(picture, 20.0, 120.0);
            let mut late_image = ArticleFlow::new(old, 21);
            late_image.image_extent(picture, 20.0, 220.0);
            let mut b_flow = ArticleFlow::new(other, 21);
            b_flow.image_extent(picture, 20.0, 220.0);
            let mut new_a = ArticleFlow::new(reopened, 22);
            new_a.image_extent(picture, 20.0, 220.0);
            checked = Some((measured, late_image.reflow_scroll(&prior, 45.0, 70.0),
                b_flow.reflow_scroll(&prior, 45.0, 70.0), new_a.reflow_scroll(&prior, 45.0, 70.0)));
        });
        textures.finish(&mut out);
        let ((drawn, elided, lines, width), live, switched, returned) = checked.unwrap();
        assert_eq!(drawn, title_a);
        assert!(!elided && lines > 2 && width <= 165.0);
        assert_eq!(live, Some((70.0, 120.0)));
        assert_eq!(switched, None);
        assert_eq!(returned, None);
    }

    #[test]
    fn community_news_reader_keeps_tail_and_hides_spoilers_and_targets() {
        let text =
            |s: &str, spoiler| rich::Span { text: s.into(), style: rich::Style { spoiler, ..Default::default() } };
        let blocks = [
            Block::Para(vec![text("a", false), text("private", true), text("hidden", true)]),
            Block::Quote(vec![Block::Code("界".repeat(550))]),
            Block::Image("image-target".into()),
            Block::Video("video-target".into()),
            Block::Para(vec![text("结尾", false)]),
        ];
        let (article, hidden) = body(&blocks, &[], false);
        assert!(hidden);
        let mut view = View::Article { app: 12, gid: 99, login: 1, news_scope: 2, time: 0, language: "english".into(), title: "a".into(), text: article.clone().into(),
            alternate: Some(("a".into(), body(&blocks, &[], true).0.into())), revealed: false };
        let anchor = view.key();
        view.toggle();
        assert_eq!(view.key(), anchor);
        view.toggle();
        assert!(matches!(view, View::Article { text, revealed: false, .. } if text.as_ref() == article));
        assert!(body(&blocks, &[], true).0.contains("privatehidden"));
        assert!(article.ends_with("结尾"));
        assert!(article.contains(&"界".repeat(550)));
        assert_eq!(article.matches(t!("Spoiler")).count(), 1);
        assert!(!article.contains("private") && !article.contains("hidden") && !article.contains("target"));
    }

    #[test]
    fn w52_news_title_only_spoiler_enables_existing_toggle_and_keeps_list_concealed() {
        let news = News {
            title: "Update [spoiler]Title secret[/spoiler] End".into(),
            contents: "Public body".into(),
            ..Default::default()
        };
        let hidden = format!("Update [{}] End", t!("Spoiler"));
        let mut view = View::article(12, 99, &news, 1, 2, "english");
        let View::Article { title, text, alternate: Some((shown_title, shown_body)), revealed: false, .. } = &view else { panic!() };
        assert_eq!(title.as_ref(), hidden.as_str());
        assert_eq!(shown_title.as_ref(), "Update Title secret End");
        assert_eq!(text.as_ref(), "Public body");
        assert!(Arc::ptr_eq(text, shown_body));
        let key = view.key();
        view.toggle();
        assert!(matches!(&view, View::Article { title, text, revealed: true, .. }
            if title.as_ref() == "Update Title secret End" && text.as_ref() == "Public body"));
        assert_eq!(view.key(), key);
        assert_eq!(sanitize_title(&article_title(&news.title)), sanitize_title(&hidden));
        assert!(!sanitize_title(&article_title(&news.title)).contains("Title secret"));
    }

    #[test]
    fn w52_news_body_only_spoiler_keeps_title_and_toggles_body() {
        let news = News {
            title: "[b]Public heading[/b]".into(),
            contents: "Patch [spoiler]Body secret[/spoiler] Tail".into(),
            ..Default::default()
        };
        let hidden = format!("Patch [{}] Tail", t!("Spoiler"));
        let mut view = View::article(12, 99, &news, 1, 2, "english");
        let View::Article { title, text, alternate: Some((shown_title, shown_body)), revealed: false, .. } = &view else { panic!() };
        assert_eq!(title.as_ref(), "Public heading");
        assert!(Arc::ptr_eq(title, shown_title));
        assert_eq!(text.as_ref(), hidden.as_str());
        assert_eq!(shown_body.as_ref(), "Patch Body secret Tail");
        view.toggle();
        assert!(matches!(&view, View::Article { title, text, revealed: true, .. }
            if title.as_ref() == "Public heading" && text.as_ref() == "Patch Body secret Tail"));
    }

    #[test]
    fn w52_news_title_and_body_reveal_as_one_frozen_article() {
        let mut news = News {
            title: "Start [spoiler]Title secret[/spoiler] End".into(),
            contents: "Start [spoiler]Body secret[/spoiler] Tail".into(),
            ..Default::default()
        };
        let mut view = View::article(12, 99, &news, 3, 4, "english");
        let hidden_title = format!("Start [{}] End", t!("Spoiler"));
        let hidden_body = format!("Start [{}] Tail", t!("Spoiler"));
        assert!(matches!(&view, View::Article { title, text, alternate: Some(_), revealed: false, .. }
            if title.as_ref() == hidden_title.as_str() && text.as_ref() == hidden_body.as_str()));
        // Both variants belong to the opened receipt, not a later cache value.
        news.title = "Replacement heading".into();
        news.contents = "Replacement body".into();
        view.toggle();
        assert!(matches!(&view, View::Article { app: 12, gid: 99, login: 3, news_scope: 4, language, title, text, revealed: true, .. }
            if language.as_ref() == "english" && title.as_ref() == "Start Title secret End" &&
                text.as_ref() == "Start Body secret Tail"));
        view.toggle();
        assert!(matches!(&view, View::Article { title, text, revealed: false, .. }
            if title.as_ref() == hidden_title.as_str() && text.as_ref() == hidden_body.as_str()));
    }

    #[test]
    fn w52_news_rehide_restores_exact_pair_and_return_opener() {
        let news = News {
            title: "[spoiler]Secret heading[/spoiler]".into(),
            contents: "[spoiler]Secret body[/spoiler]".into(),
            ..Default::default()
        };
        let hidden = View::article(12, 99, &news, 1, 2, "english");
        let mut view = hidden.clone();
        view.toggle();
        assert_ne!(view, hidden);
        view.toggle();
        assert_eq!(view, hidden);
        view.toggle();
        let mut bp = BigPicture::default();
        let list = Page::CommunityNews(7, View::Headlines(12));
        bp.open(list.clone(), 1.0);
        let opener = post_row_id(7, 12, 99);
        bp.focus.current = Some(opener);
        bp.scroller("page").pos = 180.0;
        bp.open(Page::CommunityNews(7, view), 2.0);
        bp.back(3.0);
        assert_eq!(bp.page(), list);
        assert_eq!(bp.focus.current, Some(opener));
        assert_eq!(bp.scroller("page").pos, 180.0);
        assert_eq!(View::article(12, 99, &news, 1, 2, "english"), hidden);
        // A plain article has no alternate, so A remains a no-op.
        let ordinary = View::article(12, 100, &News { title: "Public".into(),
            contents: "Public body".into(), ..Default::default() }, 1, 2, "english");
        assert!(matches!(&ordinary, View::Article { alternate: None, revealed: false, .. }));
        let mut ordinary_toggled = ordinary.clone();
        ordinary_toggled.toggle();
        assert_eq!(ordinary_toggled, ordinary);
    }

    #[test]
    fn w52_news_title_only_reveal_preserves_same_body_at_settled_end() {
        let news = News {
            title: format!("[spoiler]{}[/spoiler]", "Long headline ".repeat(25)),
            contents: "Readable article body ".repeat(100) + "Final line",
            ..Default::default()
        };
        let mut article = View::article(12, 99, &news, 1, 2, "english");
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0));
        let mut exercised = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let scope = Id::new(article.key());
            let draw = |view: &View, frame| {
                let View::Article { title, text, .. } = view else { panic!() };
                let title_g = reader_galley(ui.painter(), title.as_ref(), egui::FontId::proportional(30.0), Color32::WHITE, 250.0);
                let body_g = reader_galley(ui.painter(), text.as_ref(), egui::FontId::proportional(20.0), Color32::WHITE, 250.0);
                let mut flow = ArticleFlow::new(scope, frame);
                let body_start = title_g.size().y + 24.0;
                let height = body_start + body_g.size().y + 36.0;
                flow.text(scope.with("title"), 0.0, title_g);
                flow.text(scope.with("body"), body_start, body_g);
                flow.set_view_end(height, 320.0);
                flow
            };
            let old = draw(&article, 1);
            article.toggle();
            let revealed = draw(&article, 2);
            let old_end = old.scroll_end.unwrap();
            let shown_end = revealed.scroll_end.unwrap();
            assert!(old_end > 0.0 && shown_end > old_end);
            assert_eq!(revealed.reflow_scroll(&old, old_end, old_end), Some((shown_end, shown_end)));
            article.toggle();
            let hidden = draw(&article, 3);
            assert_eq!(hidden.reflow_scroll(&revealed, shown_end, shown_end), Some((old_end, old_end)));
            exercised = true;
        });
        textures.finish(&mut out);
        assert!(exercised);
    }

    #[test]
    fn w39_community_reader_freezes_full_bounded_title_and_visible_inline_urls() {
        let title = format!("{}End", "LongUnbroken".repeat(14));
        let safe = "https://example.test/a-b?x=1#end";
        let secret = "https://example.test/private";
        let news = News {
            title: title.clone(),
            contents: format!(
                concat!(
                    "[url={safe}][b]read[/b] more[/url] [url=javascript:blocked]bad[/url] ",
                    "[url={secret}]label[spoiler] hidden[/spoiler][/url] Tail"
                ),
                safe = safe,
                secret = secret,
            ),
            ..Default::default()
        };
        let mut article = View::article(12, 99, &news, 1, 2, "english");
        let View::Article { title: opened, text, .. } = &article else { panic!() };
        assert_eq!(opened.as_ref(), title.as_str());
        assert_eq!(sanitize_title(&title).chars().count(), 96);
        let cjk = format!("{}尾", "界".repeat(340));
        assert_eq!(article_title(&cjk), cjk);
        assert!(bounded(&format!("{cjk}越界"), 1024).ends_with('尾'));
        assert_eq!(text.matches(safe).count(), 1);
        assert!(text.contains("read more"));
        assert!(!text.contains("javascript:") && !text.contains(secret));
        assert!(text.ends_with("Tail"));
        article.toggle();
        let View::Article { text, .. } = &article else { panic!() };
        assert_eq!(text.matches(secret).count(), 1);
        assert!(inline_readout_url("https://name:password@example.test/x").is_none());
        assert!(inline_readout_url("https://example.test/a\u{202e}b").is_none());
    }

    #[test]
    fn w39_community_reader_keeps_long_text_inside_chrome_at_150_percent() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let ui_bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(280.0, 400.0));
        let viewport = Rect::from_min_max(pos2(0.0, 60.0), pos2(280.0, 338.0));
        let scroll = 324.0;
        let content = "W".repeat(360) + "End";
        let mut info = None;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(ui_bounds), ..Default::default() },
            |ui| {
                let col = article_column(viewport, 100.0, 1.5).unwrap();
                let p = ui.painter().with_clip_rect(ui.clip_rect().intersect(col));
                let origin = pos2(col.left(), col.top() - scroll);
                let layout = reader_galley(&p, &content, w::font(33.0), Color32::WHITE, col.width());
                let text_rect = Rect::from_min_size(origin, layout.size());
                p.galley(origin, layout.clone(), Color32::WHITE);
                info = Some((col, p.clip_rect(), text_rect, layout.rows.len(), layout.elided));
            },
        );
        textures.finish(&mut out);
        let (col, clip, text_rect, rows, elided) = info.unwrap();
        assert!(viewport.contains_rect(col));
        assert!(viewport.contains_rect(clip));
        assert!(col.width() >= 180.0);
        assert!(text_rect.min.y < viewport.min.y && text_rect.max.y > viewport.max.y);
        assert!(rows > 4 && !elided);
        assert!(article_column(Rect::NOTHING, 0.0, 1.5).is_none());
    }

    #[test]
    fn w47_news_return_waits_for_exact_row_and_rejects_old_visit() {
        let mut session = NewsSession::default();
        let (owner, app, gid) = (7, 570, 31);
        let anchor = post_row_id(owner, app, gid);
        session.post_anchor = Some((owner, app, gid, [Some(32), None]));
        session.retain_post_return(owner, app, 11, Some(anchor), false, true);
        assert_eq!(session.resolve_return(owner, app, 11, &[], false), None);
        assert!(session.post_return.is_some());
        // A loading placeholder has displaced focus, but not the return receipt.
        session.retain_post_return(owner, app, 11, None, false, true);
        assert_eq!(session.resolve_return(owner, app, 11, &[32, 34, 31], false), Some(anchor));
        session.retain_post_return(owner, app, 11, Some(anchor), false, true);
        assert!(session.post_return.is_none());
        session.retain_post_return(owner, app, 12, Some(anchor), false, true);
        assert_eq!(session.resolve_return(owner, app, 12, &[34, 32], false), Some(post_row_id(owner, app, 32)));
        session.retain_post_return(owner, app, 13, Some(anchor), false, true);
        assert_eq!(session.resolve_return(owner + 1, app, 13, &[31], false), None);
        session.retain_post_return(owner, app, 14, Some(anchor), false, true);
        session.retain_post_return(owner, app, 14, Some(anchor), true, true);
        assert!(session.post_return.is_none());
    }

    #[test]
    fn w52_back_ignores_covered_or_discarded_list_before_the_opener_returns() {
        let (owner, app, gid) = (7, 570, 31);
        let opener = post_row_id(owner, app, gid);
        let mut session = NewsSession::default();
        session.post_anchor = Some((owner, app, gid, [Some(32), None]));
        session.remember_post_position(owner, app, gid, 82.0);
        // The first paint after B is not an admission: a cover/discard pass
        // has neither the original focus nor a valid manual scroll.
        session.retain_post_return(owner, app, 11, None, true, false);
        assert!(session.list_visit.is_none());
        assert!(session.post_position.is_some());
        session.retain_post_return(owner, app, 11, Some(opener), false, true);
        assert_eq!(session.resolve_return(owner, app, 11, &[], false), None);
        session.retain_post_return(owner, app, 11, None, true, false);
        let target = session.resolve_return(owner, app, 11, &[32, 31], false).unwrap();
        assert_eq!(target, opener);
        assert_eq!(session.take_return_position(owner, app, target), Some(82.0));
    }

    #[test]
    fn w52_home_news_same_url_never_adopts_old_gid_and_back_restores_second_opener() {
        use super::super::{select_news_event, NewsScope, NewsVisit, Tab};

        const URL: &str = "https://example.invalid/unchanged-header";
        let event = |gid: &str, title: &str| store::events::GameEvent {
            gid: gid.into(), title: title.into(), kind: store::events::EventKind::News, time: 1,
            capsule: None, header: Some(URL.into()), body: Vec::new(), summary: String::new(),
            votes_up: 0, comments: 0,
        };
        let ticket = |gid: &str| NewsVisit {
            scope: NewsScope { owner: 7, login_epoch: 23, country: "US".into(),
                language: "english", online: true, session: Some(7) },
            app: 11, index: 2, gid: gid.into(), published: None, locale_handoff: None,
        };
        let mut bp = BigPicture::default();
        let first = Id::new("fixture-news-opener-a");
        let second = Id::new("fixture-news-opener-b");
        bp.focus.current = Some(first);
        bp.open_news_visit(ticket("old-gid"), 1.0);
        let first_visit = bp.page_state_key();
        bp.scroller("page").pos = 60.0;
        bp.back(2.0);
        assert_eq!(bp.focus.current, Some(first));
        bp.focus.current = Some(second);
        bp.scroller("page").pos = 200.0;
        bp.scroller("page").target = 200.0;
        bp.open_news_visit(ticket("new-gid"), 3.0);
        assert_ne!(bp.page_state_key(), first_visit);
        assert_eq!(bp.scroller("page").pos, 0.0);
        let visit = bp.news_visit().unwrap();
        let late = (11, 2, event("old-gid", "Old text"));
        let current = (11, 2, event("new-gid", "New text"));
        let wrong = [(11, 2, "old-gid".to_owned())];
        let actual = [(11, 2, "new-gid".to_owned())];
        assert!(select_news_event(vec![late.clone()], true, &wrong, visit).is_none());
        assert!(select_news_event(vec![late.clone()], true, &actual, visit).is_none());
        assert_eq!(select_news_event(vec![late, current], true, &actual, visit).unwrap().title, "New text");
        assert!(select_news_event(Vec::new(), false, &[], visit).is_none());
        // No network or input event is synthesized: this is the actual
        // host Back operation used even when the article body is unavailable.
        bp.news_body_unavailable = true;
        bp.back(4.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Home));
        assert_eq!(bp.focus.current, Some(second));
        assert_eq!((bp.scroller("page").pos, bp.scroller("page").target), (200.0, 200.0));
    }

    #[test]
    fn w52_news_reread_holds_the_missing_opener_until_authoritative_rows() {
        let (owner, app, gid, visit) = (7, 570, 31, 11);
        let opener = post_row_id(owner, app, gid);
        let mut session = NewsSession::default();
        session.post_anchor = Some((owner, app, gid, [Some(32), None]));
        session.remember_post_position(owner, app, gid, 82.0);
        session.retain_post_return(owner, app, visit, Some(opener), false, true);

        // Refreshing with real, but provisional, rows: don't spend the
        // one-shot semantic and pixel anchors on the cached neighbor.
        assert_eq!(session.resolve_return(owner, app, visit, &[34, 32], true), None);
        assert!(session.post_return.is_some());
        let target = session.resolve_return(owner, app, visit, &[34, 32, 31], false).unwrap();
        assert_eq!(target, opener);
        assert_eq!(session.take_return_position(owner, app, target), Some(82.0));
        assert_eq!(session.resolve_return(owner, app, visit, &[34, 32, 31], false), None);

        // Only a settled (or offline) list can fall back without the opener.
        session.remember_post_position(owner, app, gid, 82.0);
        session.retain_post_return(owner, app, visit + 1, Some(opener), false, true);
        assert_eq!(session.resolve_return(owner, app, visit + 1, &[34, 32], true), None);
        let fallback = session.resolve_return(owner, app, visit + 1, &[34, 32], false).unwrap();
        assert_eq!(fallback, post_row_id(owner, app, 32));
        assert_eq!(session.take_return_position(owner, app, fallback), None);
    }

    #[test]
    fn w52_news_return_keeps_exact_opened_card_viewport_offset_after_reorder() {
        let (owner,app,gid)=(7,570,31);
        let anchor=post_row_id(owner,app,gid);
        let mut session=NewsSession::default();
        session.post_anchor=Some((owner,app,gid,[Some(32), None]));
        session.remember_post_position(owner,app,gid,82.0);
        session.retain_post_return(owner,app,11,Some(anchor),false,true);
        assert_eq!(session.resolve_return(owner,app,11,&[],false),None);
        let target=session.resolve_return(owner,app,11,&[32,34,31],false).unwrap();
        assert_eq!(target,anchor);
        let gap=session.take_return_position(owner,app,target).unwrap();
        let view=Rect::from_min_size(pos2(0.0,100.0),vec2(600.0,360.0));
        // Old scroll pos=200. The same card has moved 150px down and
        // remains partly visible. Preserve its exact original 82px gap.
        let row=Rect::from_min_size(pos2(10.0,332.0),vec2(580.0,62.0));
        assert_eq!(return_scroll(gap,row,view,200.0),Some(350.0));
        assert_eq!(session.take_return_position(owner,app,target),None);
        // A bigger text size leaves less available room; clamp the gap.
        let large=Rect::from_min_size(row.min,vec2(580.0,320.0));
        assert_eq!(return_scroll(gap,large,view,200.0),Some(392.0));
        assert_eq!(return_scroll(f32::NAN,row,view,200.0),None);
        session.remember_post_position(owner,app,gid,82.0);
        session.retain_post_return(owner,app,12,Some(anchor),false,true);
        let replacement=session.resolve_return(owner,app,12,&[32,34],false).unwrap();
        assert_ne!(replacement,anchor);
        assert_eq!(session.take_return_position(owner,app,replacement),None);
        session.remember_post_position(owner,app,gid,82.0);
        session.retain_post_return(owner,app,13,Some(anchor),false,true);
        session.retain_post_return(owner,app,13,Some(anchor),true,true);
        assert!(session.post_position.is_none());
    }

    #[test]
    fn w53_article_back_keeps_surviving_predecessor_over_unrelated_insert() {
        let (owner, app, original, visit) = (7, 42, 20, 12);
        let opener = post_row_id(owner, app, original);
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(440.0, 400.0));
        let resized = Rect::from_min_size(pos2(0.0, 0.0), vec2(310.0, 270.0));
        let mut session = NewsSession {
            post_anchor: Some((owner, app, original, adjacent_gids(&[5, 10, 20, 30, 40], original))),
            ..Default::default()
        };
        session.remember_post_position(owner, app, original, 84.0);
        session.retain_post_return(owner, app, visit, Some(opener), false, true);
        let saved = session;
        let updated = [90, 5, 40, 10];

        // Pending refresh, settled empty and a clipped resize cannot spend
        // this return on an unrelated first row, Retry or a hidden card.
        assert_eq!(session.take_visible_return(owner, app, visit, &updated, true, view), None);
        assert_eq!(session.take_visible_return(owner, app, visit, &[], false, view), None);
        assert_eq!(session.take_visible_return(owner, app, visit, &updated, false, Rect::NOTHING), None);
        assert_eq!(session, saved);

        // Same identity wins even after insertion/resize; its measured
        // viewport gap belongs only to that exact article.
        let mut exact = saved;
        assert_eq!(exact.take_visible_return(owner, app, visit, &[90, 5, 40, 10, 20], false, resized),
            Some((opener, Some(84.0))));
        let mut next = saved;
        assert_eq!(next.take_visible_return(owner, app, visit, &[90, 5, 40, 10, 30], false, resized),
            Some((post_row_id(owner, app, 30), None)));

        assert_eq!(session.take_visible_return(owner, app, visit, &updated, false, resized),
            Some((post_row_id(owner, app, 10), None)));
        assert_eq!(session.take_visible_return(owner, app, visit, &updated, false, resized), None);
        let mut reentry = saved;
        reentry.retain_post_return(owner, app, visit + 1, None, false, true);
        assert_eq!(reentry.take_visible_return(owner, app, visit + 1, &updated, false, resized), None);
    }

    #[test]
    fn w53_article_back_touch_does_not_follow_a_replacement_at_the_same_rect() {
        let scope = Id::new("news-return");
        let old = post_row_id(7, 42, 20);
        let replacement = post_row_id(7, 42, 10);
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(300.0, 42.0));
        let mut painted = ReaderRowsPaint::new(scope, 1);
        painted.record(None, old, rect, None, false, false);
        let mut pressed = ReaderRowsPaint::new(scope, 2);
        assert_eq!(pressed.record(Some(&painted), old, rect, Some(rect.center()), true, false),
            (true, false));
        let mut returned = ReaderRowsPaint::new(scope, 3);
        assert_eq!(returned.record(Some(&pressed), replacement, rect, None, false, true),
            (false, false));
        let mut fresh = ReaderRowsPaint::new(scope, 4);
        assert_eq!(fresh.record(Some(&returned), replacement, rect, Some(rect.center()), true, false),
            (true, false));
        let mut released = ReaderRowsPaint::new(scope, 5);
        assert_eq!(released.record(Some(&fresh), replacement, rect, None, false, true),
            (true, true));
    }

    #[test]
    fn w47_reader_rows_require_consecutive_same_visit_full_shape_and_contact() {
        let scope = Id::new("news");
        let id = Id::new("row");
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(100.0, 40.0));
        let mut first = ReaderRowsPaint::new(scope, 1);
        assert_eq!(first.record(None, id, rect, Some(rect.center()), false, true), (false, false));
        let mut second = ReaderRowsPaint::new(scope, 2);
        assert_eq!(second.record(Some(&first), id, rect, Some(rect.center()), true, false), (true, false));
        let moved = rect.translate(vec2(0.0, 10.0));
        let mut moved_release = ReaderRowsPaint::new(scope, 3);
        assert_eq!(moved_release.record(Some(&second), id, moved, None, false, true), (false, false));
        let mut release = ReaderRowsPaint::new(scope, 3);
        assert_eq!(release.record(Some(&second), id, rect, None, false, true), (true, true));
        let mut wrong = ReaderRowsPaint::new(scope.with("other"), 3);
        assert_eq!(wrong.record(Some(&second), id, rect, None, false, true), (false, false));
        let mut late = ReaderRowsPaint::new(scope, 5);
        assert_eq!(late.record(Some(&second), id, rect, None, false, true), (false, false));
        let mut no_contact = ReaderRowsPaint::new(scope, 2);
        assert_eq!(no_contact.record(Some(&first), id, rect, None, false, true), (true, false));
    }

    #[test]
    fn w47_article_reflow_retains_same_character_row_not_stale_pixel() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(pos2(0.0,0.0), vec2(440.0,420.0));
        let text = "中文ReadingNewsWithoutWordBreaks".repeat(24) + "尾段";
        let scope = Id::new("flow");
        let body = scope.with("body");
        let mut result = None;
        let mut out = ctx.run_ui(egui::RawInput{screen_rect:Some(viewport),..Default::default()},|ui| {
            let p = ui.painter();
            let wide = reader_galley(p, &text, egui::FontId::proportional(20.0), Color32::WHITE, 300.0);
            let narrow = reader_galley(p, &text, egui::FontId::proportional(30.0), Color32::WHITE, 140.0);
            assert_eq!(wide.job.text, text);
            assert_eq!(narrow.job.text, text);
            assert!(!wide.elided && !narrow.elided);
            assert!(narrow.rows.len()>wide.rows.len());
            let anchor = wide.rows[4].min_y()+100.0;
            let mut old = ArticleFlow::new(scope,1);
            old.text(body,100.0,wide);
            let mut new = ArticleFlow::new(scope,2);
            new.text(body,150.0,narrow);
            let delta = new.delta(&old,anchor).expect("same article character is retained");
            assert!(delta > 50.0);
            assert_eq!(new.reflow_scroll(&old, 0.0, anchor), Some((0.0, anchor + delta)));
            let wrong = ArticleFlow::new(scope.with("other"),2);
            assert_eq!(wrong.delta(&old,anchor),None);
            let mut changed = ArticleFlow::new(scope,3);
            changed.text(body,150.0,reader_galley(p,"different report",egui::FontId::proportional(30.0),Color32::WHITE,140.0));
            assert_eq!(changed.delta(&old,anchor),None);
            result=Some(delta);
        });
        textures.finish(&mut out);
        assert!(result.is_some());
    }

    #[test]
    fn w52_community_long_article_preserves_true_end_only_across_its_own_reflow() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 450.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let scope = Id::new("synthetic-article-visit");
            let id = scope.with("body");
            let text = "Mixed_long_unbroken_article_".repeat(90) + "Final readable line";
            let galley = |size, width| reader_galley(ui.painter(), &text,
                egui::FontId::proportional(size), Color32::WHITE, width);
            let wide = galley(20.0, 360.0);
            let narrow = galley(30.0, 140.0);
            assert!(!wide.elided && !narrow.elided);
            assert!(narrow.rows.len() > wide.rows.len());
            let mut old = ArticleFlow::new(scope, 7);
            let mut new = ArticleFlow::new(scope, 8);
            old.text(id, 60.0, wide);
            new.text(id, 90.0, narrow);
            let view = 320.0;
            let wide_body_end = old.blocks.last().unwrap().end;
            let narrow_body_end = new.blocks.last().unwrap().end;
            old.set_view_end(wide_body_end + 36.0, view);
            new.set_view_end(narrow_body_end + 54.0, view);
            let old_end = old.scroll_end.unwrap();
            let new_end = new.scroll_end.unwrap();
            let ordinary = old_end + new.delta(&old, old_end).unwrap();
            assert!(ordinary + view < narrow_body_end);
            assert!(new_end + view >= narrow_body_end);
            assert_eq!(new.reflow_scroll(&old, old_end, old_end), Some((new_end, new_end)));
            assert_eq!(new.settled_end(&old, old_end - 1.0, old_end - 1.0), None);
            assert_eq!(new.settled_end(&old, old_end, old_end - 35.0), None);
            let mut next = new.clone();
            next.scope = scope.with("other-gid-or-reopened-visit");
            assert_eq!(next.reflow_scroll(&old, old_end, old_end), None);
            let mut revised = ArticleFlow::new(scope, 8);
            revised.text(id, 90.0, reader_galley(ui.painter(), "Replacement body",
                egui::FontId::proportional(30.0), Color32::WHITE, 140.0));
            revised.set_view_end(576.0, view);
            assert_eq!(revised.reflow_scroll(&old, old_end, old_end), None);
            let mut translated = ArticleFlow::new(scope, 9);
            old.reader_language("english");
            translated.reader_language("french");
            translated.parallel_text(scope.with("translated-body"), id, 110.0, reader_galley(
                ui.painter(), &"Derniere ligne synthetique ".repeat(210),
                egui::FontId::proportional(30.0), Color32::WHITE, 140.0));
            let translated_end = translated.blocks.last().unwrap().end;
            old.set_home_view_end(wide_body_end + 36.0, view);
            translated.set_home_view_end(translated_end + 54.0, view);
            let max = translated.scroll_end.unwrap();
            assert!(max > new_end && new_end > old_end);
            assert_eq!(translated.reflow_scroll(&old, old_end, old_end), Some((max, max)));
            assert_eq!(translated.reflow_scroll(&old, old_end, old_end + 22.0), Some((max, max)));
            assert_eq!(translated.settled_end(&old, old_end - 1.0, old_end - 1.0), None);
            assert_eq!(translated.forward_end(&old, old_end, old_end - 35.0), None);
            old.set_view_end(250.0, view);
            assert_eq!(new.reflow_scroll(&old, 0.0, 0.0), None);
            assert_eq!(translated.settled_end(&old, 0.0, 0.0), None);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_article_reflow_preserves_gap_between_the_same_visible_blocks() {
        let scope = Id::new("article-flow-gap");
        let header = scope.with("header");
        let body = scope.with("body");
        let mut old = ArticleFlow::new(scope, 20);
        old.extent(header, 25.0, 105.0);
        old.extent(body, 135.0, 1000.0);
        let mut resized = ArticleFlow::new(scope, 21);
        resized.extent(header, 30.0, 210.0);
        resized.extent(body, 270.0, 1500.0);

        // Reading at 1/2 of the drawn 30-point gap should remain at
        // 1/2 of the new 60-point gap, not jump into the resized header.
        assert_eq!(resized.delta(&old, 120.0), Some(120.0));
        assert_eq!(resized.delta(&old, 105.0), Some(105.0));
        assert_eq!(resized.delta(&old, 135.0), Some(135.0));
        assert_eq!(resized.delta(&old, 10.0), None);
        assert_eq!(resized.delta(&old, 1008.0), None);

        let mut closed = ArticleFlow::new(scope, 21);
        closed.extent(header, 30.0, 210.0);
        closed.extent(body, 210.0, 1500.0);
        assert_eq!(closed.delta(&old, 120.0), Some(90.0));
        closed.blocks[1].start = 200.0;
        assert_eq!(closed.delta(&old, 120.0), None);

        let mut replacement = ArticleFlow::new(scope, 21);
        replacement.extent(header, 30.0, 210.0);
        replacement.extent(scope.with("different-body"), 270.0, 1500.0);
        assert_eq!(replacement.delta(&old, 120.0), None);
        let mut inserted = ArticleFlow::new(scope, 21);
        inserted.extent(header, 30.0, 210.0);
        inserted.extent(scope.with("new-image"), 220.0, 250.0);
        inserted.extent(body, 270.0, 1500.0);
        assert_eq!(inserted.delta(&old, 120.0), None);
        let mut other_visit = resized.clone();
        other_visit.scope = scope.with("another-visit");
        assert_eq!(other_visit.delta(&old, 120.0), None);
    }

    #[test]
    fn w52_news_reflow_keeps_the_same_fraction_inside_a_resized_image() {
        let scope=Id::new("reader-image");
        let image=scope.with("same-image");
        let paragraph=scope.with("paragraph");
        let mut old=ArticleFlow::new(scope,1);
        old.image_extent(image,100.0,500.0);
        old.extent(paragraph,520.0,700.0);
        let mut shrunk=ArticleFlow::new(scope,2);
        shrunk.image_extent(image,150.0,250.0);
        shrunk.extent(paragraph,270.0,450.0);
        assert_eq!(shrunk.delta(&old,400.0),Some(-175.0)); // 75% to 75%
        assert_eq!(shrunk.reflow_scroll(&old,400.0,560.0),Some((225.0,310.0)));
        assert!(400.0+shrunk.delta(&old,400.0).unwrap()<250.0);
        let mut replaced=ArticleFlow::new(scope,2);
        replaced.image_extent(scope.with("other-image"),150.0,250.0);
        assert_eq!(replaced.delta(&old,400.0),None);
        let mut wrong_kind=ArticleFlow::new(scope,2);
        wrong_kind.extent(image,150.0,250.0);
        assert_eq!(wrong_kind.delta(&old,400.0),None);
        let mut decoded=old.clone();
        decoded.frame=2;
        assert_eq!(decoded.reflow_scroll(&old,400.0,560.0),None);
    }

    #[test]
    fn w52_news_reflow_maps_in_flight_scroll_endpoints_independently() {
        let scope = Id::new("article-in-flight-scroll");
        let headline = scope.with("headline");
        let image = scope.with("inline-reserved-image");
        let paragraph = scope.with("paragraph-after-image");
        let mut old = ArticleFlow::new(scope, 40);
        old.extent(headline, 40.0, 140.0);
        old.extent(image, 150.0, 275.0);
        old.extent(paragraph, 290.0, 480.0);

        // A larger scale changes the geometry of the space between the
        // current viewport and the queued scroll destination.
        let mut resized = ArticleFlow::new(scope, 41);
        resized.extent(headline, 60.0, 170.0);
        resized.extent(image, 190.0, 395.0);
        resized.extent(paragraph, 410.0, 690.0);
        assert_eq!(resized.reflow_scroll(&old, 80.0, 345.0), Some((100.0, 465.0)));
        assert_eq!(resized.reflow_scroll(&old, 345.0, 80.0), Some((465.0, 100.0)));
        assert_eq!(resized.reflow_scroll(&old, 0.0, 345.0), Some((0.0, 465.0)));
        assert_eq!(resized.reflow_scroll(&old, 80.0, 0.0), Some((100.0, 0.0)));
        assert_eq!(resized.reflow_scroll(&old, 80.0, 80.0), Some((100.0, 100.0)));

        // No corrective scroll or wake when the image loads into its
        // reserved box without moving the reading layout.
        let mut decoded = old.clone();
        decoded.frame = 41;
        assert_eq!(decoded.reflow_scroll(&old, 80.0, 345.0), None);

        let mut other = resized.clone();
        other.scope = scope.with("another-visit");
        assert_eq!(other.reflow_scroll(&old, 80.0, 345.0), None);
        assert_eq!(old.reflow_scroll(&old, 80.0, 345.0), None);
        assert_eq!(resized.reflow_scroll(&old, f32::NAN, 345.0), None);

        // A removed/reordered destination has no valid semantic transfer.
        // An otherwise valid visible anchor retains the old pixel intent.
        let mut changed = ArticleFlow::new(scope, 41);
        changed.extent(headline, 200.0, 320.0);
        changed.extent(scope.with("replacement"), 410.0, 690.0);
        assert_eq!(changed.reflow_scroll(&old, 80.0, 345.0), Some((240.0, 505.0)));
        changed.extent(paragraph, 20.0, 170.0);
        assert_eq!(changed.reflow_scroll(&old, 80.0, 345.0), Some((240.0, 505.0)));
    }

    #[test]
    fn w52_home_news_pending_down_still_reaches_the_resized_tail() {
        let scope = Id::new("home-news-paging");
        let (image, card, tail) = (scope.with("image"), scope.with("card"), scope.with("tail"));
        let mut old = ArticleFlow::new(scope, 10);
        old.image_extent(image, 10.0, 130.0);
        old.card_extent(card, 150.0, 270.0);
        old.extent(tail, 290.0, 500.0);
        old.set_home_view_end(540.0, 140.0);

        let mut new = ArticleFlow::new(scope, 11);
        new.image_extent(image, 10.0, 330.0);
        new.card_extent(card, 350.0, 430.0);
        new.extent(tail, 450.0, 760.0);
        new.set_home_view_end(800.0, 140.0);
        assert_eq!(new.reflow_scroll(&old, 240.0, 410.0), Some((410.0, 660.0)));
        assert_eq!(new.reflow_scroll(&old, 240.0, 400.0), Some((410.0, 660.0)));
        assert_eq!(new.reflow_scroll(&old, 240.0, 320.0), Some((410.0, 480.0)));
        assert_eq!(new.reflow_scroll(&old, 400.0, 240.0), Some((560.0, 410.0)));
        assert_eq!(new.reflow_scroll(&old, 400.0, 400.0), Some((660.0, 660.0)));

        let mut shortened = new.clone();
        shortened.set_home_view_end(800.0, 800.0);
        assert_eq!(shortened.reflow_scroll(&old, 240.0, 410.0), Some((0.0, 0.0)));
        let mut changed_tail = new.clone();
        changed_tail.blocks.last_mut().unwrap().id = scope.with("different-tail");
        assert_eq!(changed_tail.forward_end(&old, 240.0, 410.0), None);
        let mut changed_visit = new.clone();
        changed_visit.scope = scope.with("another-visit");
        assert_eq!(changed_visit.reflow_scroll(&old, 240.0, 410.0), None);
        let mut originally_fit = old.clone();
        originally_fit.set_home_view_end(540.0, 560.0);
        assert_eq!(new.forward_end(&originally_fit, 0.0, 120.0), None);
        let mut same_bounds = old.clone();
        same_bounds.frame += 1;
        assert_eq!(same_bounds.reflow_scroll(&old, 240.0, 410.0), None);
    }

    #[test]
    fn w52_home_news_reflow_keeps_long_link_and_final_unicode_rows() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut exercised = false;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let scope = Id::new("home-long-synthetic-news");
            let text = format!("First paragraph\n\nhttps://example.invalid/{}\n\nFinal readable segment 尾段", "ab".repeat(140));
            let wide = reader_galley(ui.painter(), &text, egui::FontId::proportional(20.0), Color32::WHITE, 410.0);
            let narrow = reader_galley(ui.painter(), &text, egui::FontId::proportional(30.0), Color32::WHITE, 160.0);
            assert_eq!(wide.job.text, text);
            assert_eq!(narrow.job.text, text);
            assert!(!wide.elided && !narrow.elided && narrow.rows.len() > wide.rows.len());
            let mut old = ArticleFlow::new(scope, 1);
            let mut new = ArticleFlow::new(scope, 2);
            let link = scope.with("linked-paragraph");
            let old_start = 240.0;
            let new_start = 410.0;
            old.text(link, old_start, wide.clone());
            new.text(link, new_start, narrow.clone());
            let old_end = old_start + wide.size().y;
            let new_end = new_start + narrow.size().y;
            old.set_home_view_end(old_end + 40.0, 145.0);
            new.set_home_view_end(new_end + 60.0, 135.0);
            let old_max = old.scroll_end.unwrap();
            let (pos, goal) = new.reflow_scroll(&old, old_max - 60.0, old_max + 100.0).unwrap();
            assert!(pos > old_max - 60.0 && pos <= goal);
            assert_eq!(goal, new.scroll_end.unwrap());
            let tail = narrow.rows.last().unwrap();
            assert!(new_start + tail.min_y() >= goal);
            assert!(new_start + tail.max_y() <= goal + 135.0);
            exercised = true;
        });
        textures.finish(&mut out);
        assert!(exercised);
    }

    #[test]
    fn w52_news_drawn_link_and_late_image_reflow_share_the_live_scroll() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let scope = Id::unique("synthetic-live-news-resize");
        let key = scope.with("paint");
        let body = format!("Linked paragraph https://example.invalid/{}\nLast paragraph", "ab".repeat(90));
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(680.0, 480.0));
        let mut bp = BigPicture::default();
        let mut expected = None;
        for (i, active) in [true, false, true].into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, ..Default::default()
            }, |ui| {
                let (width, font, image, paragraph) = if i == 0 {
                    (390.0, 20.0, (100.0, 300.0), 320.0)
                } else {
                    (165.0, 30.0, (120.0, 220.0), 250.0)
                };
                let origin = bp.scroller("page").pos;
                let viewport = Rect::from_min_size(Pos2::ZERO, egui::vec2(width, 160.0));
                let painter = ui.painter().with_clip_rect(viewport);
                let galley = reader_galley(&painter, &body, egui::FontId::proportional(font),
                    Color32::WHITE, width);
                assert_eq!(galley.job.text, body);
                assert!(!galley.elided);
                assert!(galley.rows.iter().all(|row| row.rect().width() <= width + 1.0));
                painter.rect_filled(Rect::from_min_max(pos2(0.0, image.0 - origin),
                    pos2(width, image.1 - origin)), 0.0, Color32::DARK_GRAY);
                painter.galley(pos2(0.0, paragraph - origin), galley.clone(), Color32::WHITE);

                let row = &galley.rows[0];
                let first_row_anchor = paragraph + row.min_y() + row.rect().height() * 0.5;
                let mut flow = ArticleFlow::new(scope, ui.ctx().cumulative_frame_nr());
                flow.image_extent(scope.with("known-inline-image"), image.0, image.1);
                flow.text(scope.with("exact-paragraph"), paragraph, galley.clone());
                flow.set_home_view_end(paragraph + galley.size().y + 30.0, viewport.height());
                if i == 0 {
                    bp.scroller("page").pos = 200.0; // halfway through the reserved image
                    bp.scroller("page").target = first_row_anchor; // pending motion into the link
                    expected = Some(first_row_anchor);
                }
                flow.apply(&mut bp, ui.ctx(), key, active);
                let scroller = bp.scroller("page");
                if i < 2 {
                    assert_eq!((scroller.pos, scroller.target), (200.0, expected.unwrap()));
                } else {
                    assert_eq!(scroller.pos, 170.0, "keep the position within the same late image");
                    assert!((scroller.target - first_row_anchor).abs() < 0.05,
                        "keep the text anchor independently, not a shared pixel delta");
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_localized_news_maps_parallel_paragraphs_but_not_reordered_or_revised_bodies() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let scope = Id::new(("verified-story-revision", 11_u64, 99_u64, 910_u64));
            let build = |scope: Id, lang, frame, lines: [&str; 2], image: &str, scale| {
                let mut flow = ArticleFlow::new(scope, frame);
                flow.reader_language(lang);
                let launch = 100.0 * scale;
                flow.image_extent(scope.with(image), 25.0, launch);
                for (i, line) in lines.into_iter().enumerate() {
                    let g = reader_galley(ui.painter(), line, egui::FontId::proportional(22.0 * scale),
                        Color32::WHITE, 260.0 / scale);
                    flow.parallel_text(scope.with(("body", line)), scope.with(("slot", i)),
                        launch + i as f32 * 150.0 * scale, g);
                }
                let content = flow.blocks.last().unwrap().end + 30.0;
                flow.set_home_view_end(content, 85.0);
                flow
            };
            let old = build(scope, "english", 5, ["first part", "remaining paragraph"], "stable asset", 1.0);
            let new = build(scope, "french", 7, ["premiere partie", "paragraphe suivant"], "stable asset", 1.4);
            let old_pos = old.blocks[2].start + (old.blocks[2].end - old.blocks[2].start) * 0.35;
            let new_pos = new.blocks[2].start + (new.blocks[2].end - new.blocks[2].start) * 0.35;
            let (pos, target) = new.reflow_scroll(&old, old_pos, old_pos).expect("same verified slot");
            assert!((pos - new_pos).abs() < 0.05 && (target - new_pos).abs() < 0.05);
            let gap = |flow: &ArticleFlow, ratio: f32| {
                let end = flow.blocks[1].end;
                end + ratio * (flow.blocks[2].start - end)
            };
            let new_gap = gap(&new, 0.4);
            let (pos, goal) = new.reflow_scroll(&old, gap(&old, 0.4), gap(&old, 0.7)).unwrap();
            assert!((pos - new_gap).abs() < 0.05 && (goal - gap(&new, 0.7)).abs() < 0.05);
            let replaced = build(scope, "french", 7, ["premiere partie", "remaining paragraph"], "other asset", 1.4);
            let swapped = build(scope, "french", 7, ["remaining paragraph", "autre partie"], "stable asset", 1.4);
            let revision = build(scope.with("updated"), "french", 7,
                ["premiere partie", "paragraphe suivant"], "stable asset", 1.4);
            let mut removed = new.clone();
            removed.blocks.pop();
            let mut inserted = new.clone();
            inserted.extent(scope.with("new-block"), 900.0, 910.0);
            let old_end = old.scroll_end.unwrap();
            for changed in [replaced, swapped, revision, removed, inserted] {
                assert!(!changed.parallel_locale(&old));
                assert_eq!(changed.reflow_scroll(&old, old_pos, old_pos), None);
                assert_eq!(changed.reflow_scroll(&old, gap(&old, 0.4), gap(&old, 0.7)), None);
                assert_eq!(changed.reflow_scroll(&old, old_end, old_end), None);
                assert_eq!(changed.reflow_scroll(&old, old_end, old_end + 50.0), None);
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w53_localized_news_live_flow_keeps_gap_and_real_end_across_frames() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(670.0, 480.0));
        let short = [
            "\u{4f8b}\u{6587}\u{7532}".repeat(6),
            "\u{4f8b}\u{6587}\u{4e59}".repeat(8),
            "\u{4f8b}\u{6587}\u{4e19}".repeat(80),
        ];
        let long = [
            "Erster synthetischer Abschnitt mit langem Testinhalt. ".repeat(12),
            "Zweiter Abschnitt fuer einen reproduzierbaren Umbruch. ".repeat(10),
            "Letzter Testabsatz der mehr Platz zum Lesen braucht. ".repeat(30),
        ];
        for (case, mode) in ["gap", "settled", "forward", "reordered", "revised", "changed-image"]
            .into_iter().enumerate()
        {
            let mut bp = BigPicture::default();
            let scope = Id::new(("synthetic-article-route-and-revision", case));
            let key = scope.with("flow");
            let mut before = (0.0, 0.0);
            let mut previous_end = 0.0;
            let round_trip = matches!(mode, "gap" | "settled" | "forward");
            let frames = if round_trip { 3 } else { 2 };
            for phase in 0..frames {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    let translated = phase == 1;
                    let (scale, width) = if translated { (1.5, 280.0) } else { (1.0, 420.0) };
                    let view = Rect::from_min_size(Pos2::ZERO, vec2(width, 145.0));
                    let column = article_column(view, 18.0 * scale, scale).unwrap();
                    let painter = ui.painter().with_clip_rect(column);
                    let scroll = bp.scroller("page").pos;
                    let revision = if translated && mode == "revised" { scope.with("new-revision") } else { scope };
                    let mut flow = ArticleFlow::new(revision, ui.ctx().cumulative_frame_nr());
                    flow.reader_language(if translated { "german" } else { "schinese" });

                    // Use the same reserved image extent and galley/clip path
                    // as the reader, without fetching any article or media.
                    let image = if translated && mode == "changed-image" { "replacement" } else { "same" };
                    let image_end = 98.0 * scale;
                    flow.image_extent(revision.with(image), 12.0, image_end);
                    painter.rect_filled(Rect::from_min_max(
                        pos2(column.left(), 12.0 - scroll),
                        pos2(column.right(), image_end - scroll)), 0.0, Color32::GRAY);
                    let mut paragraphs = if translated { [&long[0], &long[1], &long[2]] }
                        else { [&short[0], &short[1], &short[2]] };
                    if translated && mode == "reordered" {
                        paragraphs = [&short[1], &short[0], &short[2]];
                    }
                    let mut y = image_end + 18.0 * scale;
                    for (i, paragraph) in paragraphs.into_iter().enumerate() {
                        let galley = reader_galley(&painter, paragraph,
                            egui::FontId::proportional(22.0 * scale), Color32::WHITE, column.width());
                        let origin = pos2(column.left(), y - scroll);
                        let (_, visible) = article_paragraph_layout(origin, galley.size(), painter.clip_rect());
                        flow.parallel_text(revision.with(("body", paragraph)),
                            revision.with(("slot", i)), y, galley.clone());
                        if visible { painter.galley(origin, galley.clone(), Color32::WHITE); }
                        y += galley.size().y + [16.0, 24.0, 36.0][i] * scale;
                    }
                    flow.set_home_view_end(y, view.height());
                    let end = flow.scroll_end.unwrap();
                    let gap = |i: usize, ratio: f32| {
                        let left = flow.blocks[i].end;
                        left + ratio * (flow.blocks[i + 1].start - left)
                    };
                    let anchors = (gap(1, 0.30), gap(2, 0.70));
                    assert!(anchors.0 < anchors.1 && anchors.1 < end);
                    if phase == 0 {
                        before = match mode {
                            "gap" => anchors,
                            "forward" => (anchors.0, end + 35.0),
                            _ => (end, end),
                        };
                        let scroller = bp.scroller("page");
                        (scroller.pos, scroller.target) = before;
                    }
                    let expected = match (phase, mode) {
                        (0, _) => before,
                        (_, "gap") => anchors,
                        (_, "settled") => (end, end),
                        (_, "forward") => (anchors.0, end),
                        _ => before,
                    };
                    if round_trip && phase == 1 {
                        assert!(end > previous_end);
                    }
                    if round_trip && phase == 2 {
                        assert!(end < previous_end);
                    }
                    previous_end = end;
                    flow.apply(&mut bp, ui.ctx(), key, true);
                    let actual = bp.scroller("page");
                    assert!((actual.pos - expected.0).abs() < 0.05
                        && (actual.target - expected.1).abs() < 0.05,
                        "{mode} frame {phase}: got ({}, {}), expected {expected:?}",
                        actual.pos, actual.target);
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn w52_article_reflow_does_not_adopt_a_changed_heading_across_a_gap() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let scope = Id::new("article-flow-caption");
        let title = scope.with("title");
        let body = scope.with("body");
        let mut exercised = false;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            let font = egui::FontId::proportional(20.0);
            let heading = reader_galley(p, "News headline", font.clone(), Color32::WHITE, 210.0);
            let different = reader_galley(p, "Replacement headline", font, Color32::WHITE, 210.0);
            let previous_end = 25.0 + heading.size().y;
            let mut old = ArticleFlow::new(scope, 1);
            old.text(title, 25.0, heading.clone());
            old.extent(body, previous_end + 30.0, previous_end + 600.0);
            let mut new = ArticleFlow::new(scope, 2);
            new.text(title, 40.0, heading);
            new.extent(body, previous_end + 75.0, previous_end + 600.0);
            assert_eq!(new.delta(&old, previous_end + 15.0), Some(30.0));

            let mut changed = ArticleFlow::new(scope, 2);
            let changed_end = 40.0 + different.size().y;
            changed.text(title, 40.0, different);
            changed.extent(body, changed_end + 60.0, changed_end + 600.0);
            assert_eq!(changed.delta(&old, previous_end + 15.0), None);
            exercised = true;
        });
        textures.finish(&mut out);
        assert!(exercised);
    }

    #[test]
    fn community_news_session_cancels_stale_account_app_and_offline_requests() {
        let mut session = NewsSession::default();
        assert_eq!(session.observe(7, true), SessionTransition { purge_all: false, purge_errors: false });
        session.start_request(7, 570);
        assert!(session.allows_wait(7, 570));
        assert!(!session.allows_wait(7, 730));

        // Switching to a different app cancels the stale app's in-flight state.
        session.sync_active_app(7, Some(730));
        assert!(session.in_flight.is_none());
        assert!(!session.allows_wait(7, 570));
        assert!(!session.allows_wait(7, 730));

        // Starting a fresh request for the new app re-enables waiting for it.
        session.start_request(7, 730);
        assert!(session.allows_wait(7, 730));

        // Going offline cancels in-flight wait; reconnecting clears stale errors.
        assert_eq!(session.observe(7, false), SessionTransition { purge_all: false, purge_errors: false });
        assert!(session.in_flight.is_none());
        assert!(!session.allows_wait(7, 730));
        assert_eq!(session.observe(7, true), SessionTransition { purge_all: false, purge_errors: true });
        assert!(!session.allows_wait(7, 730));

        // Switching accounts purges all cached news and cancels any in-flight wait.
        session.start_request(7, 730);
        assert_eq!(session.observe(8, true), SessionTransition { purge_all: true, purge_errors: true });
        assert!(session.in_flight.is_none());
        assert!(!session.allows_wait(8, 730));
    }

    #[test]
    fn w27_news_projects_markup_as_bounded_noninteractive_text() {
        assert_eq!(article_title("<p>[b]News[/b]\u{202e}</p>"), "News");
        assert!(!article_title("Safe <script>not a headline</script>").contains("not a headline"));
        assert_eq!(bounded("ab水z", 4), "ab");
        assert!(!safe_body_char('\u{2066}'));
        assert!(safe_body_char('\n'));
        assert!(regional_error("HTTP 451 Unavailable For Legal Reasons"));
        assert!(!regional_error("403 Forbidden"));
        assert!(!regional_error("timeout"));
    }

    #[test]
    fn community_news_empty_error_and_offline_states_are_distinct() {
        assert!(region_denied(Some(&Err("Region-restricted".into()))));
        assert!(!region_denied(Some(&Err("Timeout".into()))));
        assert!(!region_denied(None));
        let online = client::Link::Online;
        let offline = client::Link::Offline;
        let reconnecting = client::Link::Reconnecting { attempt: 1, retry_in: 5 };
        let empty_ok: Result<Vec<News>, String> = Ok(Vec::new());
        let bad_gid_ok: Result<Vec<News>, String> = Ok(vec![News { id: "bad".into(), ..Default::default() }]);
        let err: Result<Vec<News>, String> = Err("timeout".into());

        assert_eq!(headline_empty_state(true, &online, Some(&empty_ok), true), None);
        assert_eq!(headline_empty_state(false, &offline, Some(&empty_ok), true), None);
        assert_eq!(
            headline_empty_state(true, &online, Some(&empty_ok), false),
            Some((t!("No news yet"), t!("This game hasn't posted any news."), true))
        );
        assert_eq!(
            headline_empty_state(true, &online, Some(&bad_gid_ok), false),
            Some((t!("Article unavailable"), t!("Check back later."), true))
        );
        assert_eq!(
            headline_empty_state(true, &online, Some(&err), false),
            Some((t!("Couldn't load news"), t!("Check back later."), true))
        );
        assert_eq!(
            headline_empty_state(false, &offline, None, false),
            Some((t!("Steam offline"), t!("This page needs a connection to Steam."), false))
        );
        assert_eq!(
            headline_empty_state(false, &reconnecting, Some(&err), false),
            Some((t!("Reconnecting…"), t!("This page needs a connection to Steam."), false))
        );
    }

    #[test]
    fn community_news_anchors_activated_row_and_falls_back_to_neighbor_after_refresh() {
        let mut bp = BigPicture::default();
        let games = Page::CommunityNews(7, View::Games(vec![(12, "A".into()), (15, "B".into())].into()));
        bp.open(games.clone(), 1.0);
        bp.focus.current = Some(game_row_id(7, 12));
        bp.focus.by_pointer = true;
        anchor_game(&mut bp, 7, 15);
        bp.open(Page::CommunityNews(7, View::Headlines(15)), 2.0);
        bp.back(3.0);
        assert_eq!(bp.page(), games);
        assert_eq!(bp.focus.current, Some(game_row_id(7, 15)));
        assert!(!bp.focus.by_pointer);

        // Post neighbor resolution across reorder and removal.
        let gids = [10u64, 20, 30];
        assert_eq!(adjacent_gids(&gids, 20), [Some(30), Some(10)]);
        assert_eq!(adjacent_gids(&gids, 30), [None, Some(20)]);
        let anchor = Some((7, 15, 20, adjacent_gids(&gids, 20)));
        assert_eq!(resolve_post_focus(7, 15, &[30, 10, 20], anchor), Some(post_row_id(7, 15, 20)));
        assert_eq!(resolve_post_focus(7, 15, &[10, 30], anchor), Some(post_row_id(7, 15, 30)));
        assert_eq!(resolve_post_focus(7, 15, &[10], anchor), Some(post_row_id(7, 15, 10)));
        assert_eq!(resolve_post_focus(7, 15, &[], anchor), None);
        assert_eq!(resolve_post_focus(8, 15, &[10, 30], anchor), None);
        assert_eq!(sanitize_title(" \u{202e}Game\n\t "), "Game");
    }

    #[test]
    fn community_news_refresh_keeps_scoped_rows_and_the_article_back_target() {
        use client::hub::{Cache, Request, Response};

        let owner = 7;
        let app = 42;
        let language = "english";
        let mut cache = Cache::default();
        let Request::ScopedNews(initial) = cache.request_news(owner, app, language, NEWS_LIST, false).unwrap() else {
            panic!("expected a scoped request")
        };
        let cold = cache.news_read(owner, app, language, NEWS_LIST, false);
        assert!(cold.wait.is_some());
        assert!(headline_rows(&cold).is_empty());

        let post = |gid: u64| News { id: gid.to_string(), ..Default::default() };
        cache.apply(&Response::ScopedNews { ticket: initial, result: Ok(vec![post(10), post(20), post(30)]) });
        let Request::ScopedNews(refresh) = cache.request_news(owner, app, language, NEWS_LIST, true).unwrap() else {
            panic!("expected an explicit scoped refresh")
        };
        let pending = cache.news_read(owner, app, language, NEWS_LIST, false);
        let rows = headline_rows(&pending);
        assert!(pending.wait.is_some());
        assert_eq!(rows.iter().map(|&(gid, _)| gid).collect::<Vec<_>>(), [10, 20, 30]);
        assert!(headline_rows(&cache.news_read(8, app, language, NEWS_LIST, false)).is_empty());
        assert!(headline_rows(&cache.news_read(owner, app, "schinese", NEWS_LIST, false)).is_empty());

        let mut bp = BigPicture::default();
        let list = Page::CommunityNews(owner, View::Headlines(app));
        bp.open(list.clone(), 1.0);
        let target = post_row_id(owner, app, 20);
        anchor_post(&mut bp, owner, app, 20);
        bp.scroller("page").pos = 73.0;
        let article = View::article(app, 20, rows[1].1, 1, cache.news_scope(), language);
        bp.open(Page::CommunityNews(owner, article), 2.0);
        bp.back(3.0);
        assert_eq!(bp.page(), list);
        assert_eq!(bp.scroller("page").pos, 73.0);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 220.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            let first = post_row_id(owner, app, rows[0].0);
            for (i, &(gid, _)) in rows.iter().enumerate() {
                let rect = Rect::from_min_size(pos2(16.0, 16.0 + i as f32 * 48.0), vec2(288.0, 44.0));
                bp.focus.item(ui, post_row_id(owner, app, gid), rect, screen, Place::Page);
            }
            assert!(!bp.focus.end(&[first], first));
            assert_eq!(bp.focus.current, Some(target));
        });
        textures.finish(&mut out);

        cache.apply(&Response::ScopedNews { ticket: refresh, result: Ok(vec![post(30), post(10)]) });
        let settled = cache.news_read(owner, app, language, NEWS_LIST, false);
        assert!(settled.wait.is_none());
        let gids: Vec<_> = headline_rows(&settled).into_iter().map(|(gid, _)| gid).collect();
        assert_eq!(resolve_post_focus(owner, app, &gids, Some((owner, app, 20, [Some(30), None]))),
            Some(post_row_id(owner, app, 30)));
        cache.retire_news();
        assert!(headline_rows(&cache.news_read(owner, app, language, NEWS_LIST, false)).is_empty());
    }

    #[test]
    fn w43_article_heading_preserves_segments_without_injecting_breaks_into_preview() {
        let src = "  第一段\r\n\r\n  Editorial\tupdate\n末尾\u{202e}  ";
        assert_eq!(article_title(src), "第一段\nEditorial update\n末尾");
        assert_eq!(sanitize_title(src), "第一段 Editorial update 末尾");
        assert_eq!(article_title("<p>First group</p><p>Second group</p>"), "First group\nSecond group");
    }

    #[test]
    fn w43_refresh_fallback_reveals_without_retargeting_old_a() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 220.0));
        let mut bp = BigPicture::default();
        let gone = post_row_id(7, 42, 20);
        let target = resolve_post_focus(7, 42, &[30, 10], Some((7, 42, 20, [Some(30), None]))).unwrap();
        let row = Rect::from_min_size(pos2(16.0, 30.0), vec2(288.0, 52.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.current = Some(gone);
            bp.focus.begin(ui, None, true);
            reveal_news_anchor(&mut bp, target);
            let hit = bp.focus.item(ui, target, row, screen, Place::Page);
            assert!(hit.focused && !hit.activated && bp.focus.moved);
            assert_eq!(bp.preferred, Some(target));
            assert!(news_row_fully_visible(row, screen));
            let clipped = Rect::from_min_max(screen.min, pos2(320.0, 65.0));
            assert!(!news_row_fully_visible(row, clipped));
            assert!(!news_row_fully_visible(Rect::NOTHING, screen));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn community_news_unaccepted_initial_read_reenters_without_bypassing_authority() {
        let owner = 7;
        let app = 42;
        let mut bp = BigPicture::default();
        let mut session = NewsSession::default();
        let game = Page::CommunityNews(owner, View::Games(vec![(app, "Example".into())].into()));
        let list = Page::CommunityNews(owner, View::Headlines(app));
        let idle = client::hub::NewsRead::default();

        bp.open(game.clone(), 1.0);
        anchor_game(&mut bp, owner, app);
        bp.open(list.clone(), 2.0);
        assert!(session.auto_request(owner, app, bp.page_focus_epoch, &idle));
        assert!(!session.auto_request(owner, app, bp.page_focus_epoch, &idle));
        assert_eq!(bp.page(), list);

        bp.back(3.0);
        assert_eq!(bp.page(), game);
        assert_eq!(bp.focus.current, Some(game_row_id(owner, app)));
        bp.open(list.clone(), 4.0);
        assert!(session.auto_request(owner, app, bp.page_focus_epoch, &idle));

        let delay = Some(std::time::Duration::from_secs(10));
        let cooling = client::hub::NewsRead { retry_wait: delay, ..Default::default() };
        let waiting = client::hub::NewsRead { wait: delay, ..Default::default() };
        let denied = client::hub::NewsRead { region: true, ..Default::default() };
        let failure = client::hub::NewsRead { result: Some(Arc::new(Err("timeout".into()))), ..Default::default() };
        for (i, read) in [cooling, waiting, denied, failure].iter().enumerate() {
            bp.back(5.0 + i as f64 * 2.0);
            bp.open(list.clone(), 6.0 + i as f64 * 2.0);
            assert!(!session.auto_request(owner, app, bp.page_focus_epoch, read));
        }
    }

    #[test]
    fn steam_skin_community_news_row_uses_sp_palette_and_suppresses_outer_ring_only_in_steam_skin() {
        assert_eq!(
            steam_row_colors(true),
            (
                SpPalette::FOCUS_BG,
                SpPalette::FOCUS_INK,
                SpPalette::GREYNEUTRAL_6,
                SpPalette::FOCUS_BG,
                SpPalette::FOCUS_INK,
            )
        );
        assert_eq!(
            steam_row_colors(false),
            (
                SpPalette::GREYNEUTRAL_6,
                SpPalette::HIGH_EMPHASIS,
                SpPalette::GREYNEUTRAL_11,
                SpPalette::GREYNEUTRAL_8,
                SpPalette::BLUE_8,
            )
        );

        let count_ring_shapes = |steam_skin: bool, focused_target: bool| -> usize {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            if steam_skin {
                ctx.data_mut(|d| {
                    d.insert_temp(
                        Id::unique("aurora_active_skin"),
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                    );
                });
            }
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 200.0));
            let id = Id::unique("community-news-row-ring-test");
            let bounds = Rect::from_min_size(pos2(16.0, 40.0), vec2(280.0, 56.0));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let hit = bp.focus.item(ui, id, bounds, screen, Place::Page);
                suppress_outer_ring_if_steam(&mut bp, steam_skin, hit.focused && focused_target);
                bp.focus.paint_ring(ui, &ui::Theme::default(), 1.0, 8.0, screen);
            });
            textures.finish(&mut output);
            output
                .shapes
                .iter()
                .filter(|shape| matches!(&shape.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0))
                .count()
        };

        assert_eq!(count_ring_shapes(true, true), 0);
        assert!(count_ring_shapes(false, true) > 0);
        assert!(count_ring_shapes(true, false) > 0);
    }
}
