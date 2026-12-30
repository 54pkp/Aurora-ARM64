//! Controller list for the existing Community broadcast player.
use super::*;
use super::super::steam_skin::SpPalette;
use crate::builtin::community_home::{CommunityHome, PAGE};
use client::feed::{ExploreQuery, Post, PostKind, Section};
use egui::{Stroke, StrokeKind};
use model::SteamId;

const LOAD_TIMEOUT_MS: i64 = 15_000;

pub(super) fn with_home<R>(f: &mut Frame, use_home: impl FnOnce(&mut CommunityHome, &mut extensions::Ctx) -> R) -> Option<R> {
    let app = &mut *f.app;
    let env = extensions::Env {
        state: &app.state,
        local: &app.local,
        theme: &f.t,
        zoom: app.prefs.zoom,
        client: &app.client,
        actions: f.actions,
    };
    app.registry.with_ext::<CommunityHome, R>(PAGE, env, use_home)
}

// Watch links identify the channel. The author of the post is not necessarily
// its broadcaster, and a row's position can change on a feed refresh.
fn channel(post: &Post) -> Option<u64> {
    if post.kind != PostKind::Broadcast || !post.live {
        return None;
    }
    let path = post.url.trim().split(['?', '#']).next()?;
    let tail = path.strip_prefix("https://steamcommunity.com/broadcast/watch/")?;
    let id = tail.strip_suffix('/').unwrap_or(tail);
    if !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    id.parse().ok().filter(|n| *n != 0)
}

fn rows(posts: &[Post]) -> impl Iterator<Item = (u64, &Post)> {
    let mut seen = std::collections::HashSet::new();
    posts.iter().filter_map(move |post| {
        let id = channel(post)?;
        seen.insert(id).then_some((id, post))
    })
}

fn row_id(owner: SteamId, id: u64) -> Id {
    Id::unique(("watch-broadcast", owner, id))
}

fn session_key() -> Id {
    Id::unique("bp-broadcast-session")
}

/// Tracks account, query, and connection transitions so cached live directories
/// or stalled fetches from before a disconnect, language change, or account switch
/// cannot survive as stale "Live" rows or an endless spinner.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SessionState {
    owner: SteamId,
    online: bool,
    last_query_key: String,
    loading_since_ms: Option<i64>,
    row_anchor: Option<(SteamId, u64, Option<u64>)>,
}

impl SessionState {
    fn observe(&mut self, owner: SteamId, online: bool) -> bool {
        let account_changed = self.owner != 0 && self.owner != owner;
        let stale = !online
            || account_changed
            || (self.owner == owner && !self.online && online);
        if stale {
            self.loading_since_ms = None;
            if account_changed {
                self.row_anchor = None;
            }
        }
        self.owner = owner;
        self.online = online;
        stale
    }

    fn observe_query(&mut self, query_key: &str) -> Option<String> {
        if self.last_query_key == query_key {
            return None;
        }
        let prev = if self.last_query_key.is_empty() {
            None
        } else {
            self.loading_since_ms = None;
            Some(std::mem::take(&mut self.last_query_key))
        };
        self.last_query_key = query_key.to_owned();
        prev
    }

    fn begin_load(&mut self, now_ms: i64) {
        self.loading_since_ms = Some(now_ms);
    }

    fn finish_load(&mut self) {
        self.loading_since_ms = None;
    }

    fn load_timed_out(&self, now_ms: i64) -> bool {
        self.loading_since_ms
            .is_some_and(|start| now_ms.saturating_sub(start) >= LOAD_TIMEOUT_MS)
    }

    fn remaining_wait(&self, now_ms: i64) -> std::time::Duration {
        let left_ms = self
            .loading_since_ms
            .map_or(LOAD_TIMEOUT_MS, |start| (LOAD_TIMEOUT_MS - now_ms.saturating_sub(start)).clamp(100, LOAD_TIMEOUT_MS));
        std::time::Duration::from_millis(left_ms as u64)
    }
}

fn empty_list_title(posts: &[Post]) -> &'static str {
    let has_unparsed_live = posts.iter().any(|p| p.kind == PostKind::Broadcast && p.live && channel(p).is_none());
    if has_unparsed_live {
        t!("Couldn't load broadcasts")
    } else {
        t!("No one is broadcasting right now")
    }
}

fn offline_title(link: &client::Link) -> &'static str {
    match link {
        client::Link::Reconnecting { .. } => t!("Reconnecting…"),
        _ => t!("Steam offline"),
    }
}

fn offline_body(link: &client::Link) -> &'static str {
    match link {
        client::Link::Reconnecting { .. } => t!("Check back later."),
        _ => t!("This page needs a connection to Steam."),
    }
}

fn adjacent_channel(ids: &[u64], target: u64) -> Option<u64> {
    let pos = ids.iter().position(|&id| id == target)?;
    ids.get(pos + 1).copied().or_else(|| pos.checked_sub(1).and_then(|i| ids.get(i).copied()))
}

fn resolve_broadcast_focus(
    owner: SteamId,
    ids: &[u64],
    anchor: Option<(SteamId, u64, Option<u64>)>,
) -> Option<Id> {
    let (a_owner, id, neighbor) = anchor?;
    if a_owner != owner {
        return None;
    }
    if ids.contains(&id) {
        return Some(row_id(owner, id));
    }
    neighbor
        .filter(|n| ids.contains(n))
        .or_else(|| ids.first().copied())
        .map(|fallback| row_id(owner, fallback))
}

fn anchor_broadcast(bp: &mut BigPicture, owner: SteamId, id: u64) {
    bp.focus.current = Some(row_id(owner, id));
    bp.focus.by_pointer = false;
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

fn broadcast_row(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    id: Id,
    rect: Rect,
    title: &str,
    value: &str,
) -> Hit {
    if !f.is_steam_skin() {
        return compact_row(bp, ui, f, id, rect, icons::MONITOR, title, value);
    }
    let s = f.s;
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
        icons::MONITOR,
        w::font(19.0 * s),
        icon_color,
    );
    let val_w = if value.is_empty() {
        0.0
    } else {
        let vw = paint::text_width(p, value, w::font_semibold(15.0 * s));
        paint::line(
            p,
            pos2(rect.right() - 16.0 * s, cy),
            Align2::RIGHT_CENTER,
            value,
            w::font_semibold(15.0 * s),
            sub_ink,
            (rect.width() * 0.35).max(1.0),
        );
        vw + 24.0 * s
    };
    let text_x = icon_x + 30.0 * s;
    paint::line(
        p,
        pos2(text_x, cy),
        Align2::LEFT_CENTER,
        title,
        w::font_semibold(18.0 * s),
        ink,
        (rect.right() - text_x - val_w - 16.0 * s).max(1.0),
    );
    hit
}

fn label(post: &Post) -> String {
    for raw in [&post.title, &post.game, &post.author_name] {
        let clean: String = raw
            .chars()
            .filter(|&c| {
                !c.is_control()
                    && !matches!(
                        c,
                        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                    )
            })
            .skip_while(|c| c.is_whitespace())
            .take(120)
            .collect();
        let trimmed = clean.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    t!("Steam Broadcast").to_owned()
}

pub(super) fn page(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    top: f32,
    owner: SteamId,
    watch: Option<u64>,
) -> f32 {
    if f.app.demo
        || f.app.exiting
        || bp.in_game()
        || f.app.state.playing.is_some()
        || super::super::identity::viewer(&f.app.state) != Some(owner)
    {
        with_home(f, |home, _| home.close_broadcast());
        bp.broadcast_press = false;
        if let Some(prev) = ui.ctx().data_mut(|d| {
            let old = d.get_temp::<SessionState>(session_key());
            d.remove_temp::<SessionState>(session_key());
            old
        }) && !prev.last_query_key.is_empty()
        {
            f.app.state.hub.explore.retain(|k, _| k != &prev.last_query_key);
        }
        bp.back(f.now);
        return 0.0;
    }
    super::paint_steam_viewport_bg(ui, f, top);
    let query = ExploreQuery {
        section: Section::Broadcasts,
        page: 1,
        language: i18n::language().steam_name().to_owned(),
        ..Default::default()
    };
    let query_key = query.key();
    let online = f.app.state.online();
    let now_ms = if f.now.is_finite() { (f.now * 1000.0).round() as i64 } else { 0 };
    let mut session = ui.ctx().data(|d| d.get_temp::<SessionState>(session_key())).unwrap_or_default();
    let old_query_key = session.observe_query(&query_key);
    let session_stale = session.observe(owner, online);
    if session_stale {
        f.app.state.hub.explore.retain(|k, _| k != &query_key);
    }
    if let Some(prev_key) = old_query_key {
        f.app.state.hub.explore.retain(|k, _| k != &prev_key);
    }
    let height = f.view.height();
    let active = bp.active
        && ui.ctx().current_pass_index() == 0
        && !bp.launch_dialog
        && ui.is_enabled()
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && super::super::handoff::focused(ui.ctx());
    if let Some(id) = watch {
        let theme = f.t.clone();
        let pause = active && bp.broadcast_press;
        let mute = active && f.x;
        let retry = active && f.y;
        if online
            && !session_stale
            && with_home(f, |home, _| home.pad_show(ui, &theme, (owner, id), pause, mute, retry)) == Some(true)
        {
            ui.ctx().data_mut(|d| d.insert_temp(session_key(), session));
            bp.focus.hide_ring();
            return height;
        }
        // Tear down playback immediately on offline/stream drop or modal close so
        // no stale Live player or audio survives behind the list.
        with_home(f, |home, _| home.close_broadcast());
        bp.broadcast_press = false;
        // The modal can close during paint (pointer, minimized, lost player).
        // Register the restored row before focus.end falls back to the tab bar.
        bp.back(f.now);
        if bp.page() != Page::Broadcasts(owner, None) {
            ui.ctx().data_mut(|d| d.insert_temp(session_key(), session));
            return height;
        }
    } else {
        // Leaving watch mode via B pops straight to the list before page() runs;
        // ensure any active broadcast player is closed on this frame.
        with_home(f, |home, _| home.close_broadcast());
        bp.broadcast_press = false;
    }
    let active = active && watch.is_none();
    let top = if watch.is_some() { f.view.top() - bp.scroller("page").pos } else { top };
    let mut y = top + 20.0 * f.s;
    heading(ui, f, &mut y, t!("Broadcasts"));
    if !online {
        let title = offline_title(&f.app.state.link);
        bp.preferred = Some(Id::unique(("bp-empty", title)));
        if empty(
            bp,
            ui,
            f,
            y,
            icons::MONITOR,
            title,
            offline_body(&f.app.state.link),
            Some((icons::CARET_LEFT, t!("Back"))),
        ) == Some(true)
            && active
            && !bp.focus.moved
        {
            ui.ctx().data_mut(|d| d.insert_temp(session_key(), session));
            bp.back(f.now);
            return height;
        }
        ui.ctx().data_mut(|d| d.insert_temp(session_key(), session));
        return height;
    }
    let mut selected: Option<(u64, Option<u64>)> = None;
    let mut fetch = false;
    let mut clear_error_before_fetch = false;
    match f.app.state.hub.explore.get(&query_key) {
        None => {
            if session.load_timed_out(now_ms) {
                let title = t!("Couldn't load broadcasts");
                bp.preferred = Some(Id::unique(("bp-empty", title)));
                if empty(
                    bp,
                    ui,
                    f,
                    y,
                    icons::MONITOR,
                    title,
                    t!("Check back later."),
                    Some((icons::REFRESH, t!("Retry"))),
                ) == Some(true)
                    && active
                    && !bp.focus.moved
                {
                    session.begin_load(now_ms);
                    fetch = true;
                }
            } else {
                // Keep A off the tab bar while the feed is loading. A distinct ID
                // prevents a press on the placeholder from opening the first stream.
                if session.loading_since_ms.is_none() && active {
                    session.begin_load(now_ms);
                    fetch = true;
                }
                if session.loading_since_ms.is_some() {
                    ui.ctx().request_repaint_after(session.remaining_wait(now_ms));
                }
                let key = Id::unique(("loading-broadcasts", owner));
                let row_h = (62.0 * f.s).max(44.0);
                let rect =
                    Rect::from_min_size(pos2(f.view.left() + f.pad, y), vec2(f.view.width() - 2.0 * f.pad, row_h));
                broadcast_row(bp, ui, f, key, rect, t!("Loading…"), "");
                bp.preferred = Some(key);
            }
        }
        Some(Err(_)) => {
            session.finish_load();
            let title = t!("Couldn't load broadcasts");
            bp.preferred = Some(Id::unique(("bp-empty", title)));
            if empty(
                bp,
                ui,
                f,
                y,
                icons::MONITOR,
                title,
                t!("Check back later."),
                Some((icons::REFRESH, t!("Retry"))),
            ) == Some(true)
                && active
                && !bp.focus.moved
            {
                clear_error_before_fetch = true;
                fetch = true;
            }
        }
        Some(Ok(feed)) => {
            session.finish_load();
            let live_ids: Vec<u64> = rows(&feed.posts).map(|(id, _)| id).collect();
            let returning = watch.is_some() || (bp.slide < 0.0 && bp.page_since == f.now);
            let focused_vanished = session.row_anchor.is_some_and(|(o, id, _)| {
                o == owner && bp.focus.current == Some(row_id(owner, id)) && !live_ids.contains(&id)
            });
            let reveal_now = returning || focused_vanished;
            if reveal_now
                && let Some(target) = resolve_broadcast_focus(owner, &live_ids, session.row_anchor)
            {
                bp.focus.current = Some(target);
                bp.focus.by_pointer = false;
                bp.preferred = Some(target);
            }
            let start = y;
            let width = f.view.width() - 2.0 * f.pad;
            let row_h = (62.0 * f.s).max(44.0);
            for (id, post) in rows(&feed.posts) {
                let key = row_id(owner, id);
                if y == start && bp.preferred.is_none() {
                    bp.preferred = Some(key);
                }
                let rect = Rect::from_min_size(pos2(f.view.left() + f.pad, y), vec2(width, row_h));
                let hit = broadcast_row(bp, ui, f, key, rect, &label(post), &format!("#{id}"));
                if hit.focused {
                    session.row_anchor = Some((owner, id, adjacent_channel(&live_ids, id)));
                    if reveal_now && !f.view.contains_rect(rect) {
                        bp.scroller("page").reveal(y - top, y - top + rect.height(), height, 12.0 * f.s);
                    }
                }
                if hit.activated && active && !bp.focus.moved {
                    selected = Some((id, adjacent_channel(&live_ids, id)));
                }
                y += row_h + (10.0 * f.s).max(6.0);
            }
            if y == start {
                let title = empty_list_title(&feed.posts);
                bp.preferred = Some(Id::unique(("bp-empty", title)));
                fetch = empty(
                    bp,
                    ui,
                    f,
                    y,
                    icons::MONITOR,
                    title,
                    t!("Check back later."),
                    Some((icons::REFRESH, t!("Retry"))),
                ) == Some(true)
                    && active
                    && !bp.focus.moved;
            }
        }
    }
    // A live directory can outlast its streams. Refresh only on request
    // and route it through the same per-query gate as desktop.
    if fetch || (active && f.y && !bp.focus.moved) {
        if clear_error_before_fetch || f.app.state.hub.explore.get(&query_key).is_some_and(Result::is_err) {
            f.app.state.hub.explore.retain(|k, _| k != &query_key);
        }
        session.begin_load(now_ms);
        if with_home(f, |home, ctx| home.pad_feed(ctx, query)).is_none() {
            session.finish_load();
            with_home(f, |home, _| home.close_broadcast());
            ui.ctx().data_mut(|d| d.insert_temp(session_key(), session));
            f.actions.push(Action::Toast(t!("This page isn't available").into()));
            bp.back(f.now);
            return height;
        }
    } else if let Some((id, neighbor)) = selected {
        if with_home(f, |home, _| home.pad_open(owner, id)) == Some(true) {
            session.row_anchor = Some((owner, id, neighbor));
            ui.ctx().data_mut(|d| d.insert_temp(session_key(), session));
            anchor_broadcast(bp, owner, id);
            bp.open(Page::Broadcasts(owner, Some(id)), f.now);
            return (y - top).max(height);
        } else {
            with_home(f, |home, _| home.close_broadcast());
            f.actions.push(Action::Toast(t!("Couldn't play broadcast").into()));
        }
    }
    ui.ctx().data_mut(|d| d.insert_temp(session_key(), session));
    (y - top).max(height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broadcast_back_restores_the_selected_row_and_scroll_position() {
        let mut bp = BigPicture::default();
        let list = Page::Broadcasts(7, None);
        bp.open(list.clone(), 1.0);
        let selected = Id::unique(("watch-broadcast", 7u64, 17u64));
        bp.focus.current = Some(selected);
        bp.scroller("page").pos = 240.0;
        bp.open(Page::Broadcasts(7, Some(17)), 2.0);
        bp.back(3.0);
        assert_eq!(bp.page(), list);
        assert_eq!(bp.focus.current, Some(selected));
        assert_eq!(bp.scroller("page").pos, 240.0);
    }

    #[test]
    fn broadcast_open_anchors_activated_row_even_when_focus_was_stale() {
        let mut bp = BigPicture::default();
        let list = Page::Broadcasts(7, None);
        bp.open(list.clone(), 1.0);
        bp.focus.current = Some(row_id(7, 3));
        bp.focus.by_pointer = true;
        bp.scroller("page").pos = 144.0;
        anchor_broadcast(&mut bp, 7, 17);
        bp.open(Page::Broadcasts(7, Some(17)), 2.0);
        bp.back(3.0);
        assert_eq!(bp.page(), list);
        assert_eq!(bp.focus.current, Some(row_id(7, 17)));
        assert!(!bp.focus.by_pointer);
        assert_eq!(bp.scroller("page").pos, 144.0);
    }

    #[test]
    fn broadcast_label_falls_back_past_control_and_bidi_only_fields() {
        let post = Post {
            title: "\u{202e}\u{200f}\n\t".to_owned(),
            game: " \u{202a}Dota 2\u{202c} ".to_owned(),
            author_name: "Broadcaster".to_owned(),
            ..Default::default()
        };
        assert_eq!(label(&post), "Dota 2");
        let empty_post = Post {
            title: "\u{0007}".to_owned(),
            game: "\u{2066}".to_owned(),
            author_name: "   ".to_owned(),
            ..Default::default()
        };
        assert_eq!(label(&empty_post), t!("Steam Broadcast"));
    }

    #[test]
    fn broadcast_list_uses_live_channel_identity_and_first_occurrence() {
        let post = |tail: &str| Post {
            kind: PostKind::Broadcast,
            live: true,
            url: format!("https://steamcommunity.com/broadcast/watch/{tail}"),
            ..Default::default()
        };
        let items = [
            post("17?x"),
            post("3/"),
            post("17"),
            post("0"),
            post("7bad"),
            post("2/4"),
            Post { live: false, ..post("10") },
            Post { kind: PostKind::Video, ..post("99") },
        ];
        assert_eq!(rows(&items).map(|(id, _)| id).collect::<Vec<_>>(), [17, 3]);
    }

    #[test]
    fn broadcast_session_purges_cached_live_feed_on_disconnect_reconnect_and_account_switch() {
        let mut session = SessionState::default();
        assert!(!session.observe(7, true));
        assert!(!session.observe(7, true));
        // Going offline invalidates the cached live directory immediately.
        assert!(session.observe(7, false));
        // Reconnecting under the same account also requires a fresh directory.
        assert!(session.observe(7, true));
        assert!(!session.observe(7, true));
        // Switching accounts invalidates the previous account's directory.
        assert!(session.observe(8, true));
        assert!(!session.observe(8, true));
    }

    #[test]
    fn broadcast_empty_and_offline_states_distinguish_ended_streams_from_parse_errors() {
        let ended = [Post {
            kind: PostKind::Broadcast,
            live: false,
            url: "https://steamcommunity.com/broadcast/watch/17".into(),
            ..Default::default()
        }];
        assert_eq!(empty_list_title(&[]), t!("No one is broadcasting right now"));
        assert_eq!(empty_list_title(&ended), t!("No one is broadcasting right now"));

        let malformed_live = [Post {
            kind: PostKind::Broadcast,
            live: true,
            url: "https://steamcommunity.com/broadcast/watch/invalid".into(),
            ..Default::default()
        }];
        assert_eq!(empty_list_title(&malformed_live), t!("Couldn't load broadcasts"));
        assert_eq!(offline_title(&client::Link::Offline), t!("Steam offline"));
        assert_eq!(offline_body(&client::Link::Offline), t!("This page needs a connection to Steam."));
        assert_eq!(
            offline_title(&client::Link::Reconnecting { attempt: 1, retry_in: 5 }),
            t!("Reconnecting…")
        );
        assert_eq!(
            offline_body(&client::Link::Reconnecting { attempt: 1, retry_in: 5 }),
            t!("Check back later.")
        );
    }

    #[test]
    fn broadcast_session_cancels_stale_query_loads_and_detects_timeout() {
        let mut session = SessionState::default();
        assert_eq!(session.observe_query("broadcasts:english"), None);
        session.begin_load(1_000);
        assert!(!session.load_timed_out(10_000));
        assert!(session.load_timed_out(16_000));
        assert_eq!(session.remaining_wait(11_000), std::time::Duration::from_millis(5_000));

        // Changing language/query cancels the previous load and returns the stale key to purge.
        assert_eq!(session.observe_query("broadcasts:schinese").as_deref(), Some("broadcasts:english"));
        assert!(session.loading_since_ms.is_none());
        assert!(!session.load_timed_out(20_000));

        // Account switch drops both pending load and prior row anchor.
        session.observe(7, true);
        session.begin_load(20_000);
        session.row_anchor = Some((7, 17, Some(3)));
        assert!(session.observe(8, true));
        assert!(session.loading_since_ms.is_none());
        assert!(session.row_anchor.is_none());
    }

    #[test]
    fn broadcast_focus_fallback_tracks_ended_stream_neighbor_cleanly() {
        let ids = [3u64, 17, 25];
        assert_eq!(adjacent_channel(&ids, 17), Some(25));
        assert_eq!(adjacent_channel(&ids, 25), Some(17));
        assert_eq!(adjacent_channel(&[17], 17), None);

        let anchor = Some((7u64, 17u64, Some(25u64)));
        assert_eq!(resolve_broadcast_focus(7, &[25, 3, 17], anchor), Some(row_id(7, 17)));
        assert_eq!(resolve_broadcast_focus(7, &[3, 25], anchor), Some(row_id(7, 25)));
        assert_eq!(resolve_broadcast_focus(7, &[3], anchor), Some(row_id(7, 3)));
        assert_eq!(resolve_broadcast_focus(7, &[], anchor), None);
        assert_eq!(resolve_broadcast_focus(8, &[3, 25], anchor), None);
    }

    #[test]
    fn steam_skin_broadcast_row_uses_sp_palette_and_suppresses_outer_ring_only_in_steam_skin() {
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
            if steam_skin {
                ctx.data_mut(|d| {
                    d.insert_temp(
                        Id::unique("aurora_active_skin"),
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                    );
                });
            }
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 200.0));
            let id = Id::unique("broadcast-row-ring-test");
            let bounds = Rect::from_min_size(pos2(16.0, 40.0), vec2(280.0, 56.0));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let hit = bp.focus.item(ui, id, bounds, screen, Place::Page);
                suppress_outer_ring_if_steam(&mut bp, steam_skin, hit.focused && focused_target);
                bp.focus.paint_ring(ui, &ui::Theme::default(), 1.0, 8.0, screen);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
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
