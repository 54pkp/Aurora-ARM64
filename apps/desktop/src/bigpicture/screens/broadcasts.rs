//! Controller list for the existing Community broadcast player.
use super::*;
use crate::builtin::community_home::{CommunityHome, PAGE};
use client::feed::{ExploreQuery, Post, PostKind, Section};
use model::SteamId;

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

fn anchor_broadcast(bp: &mut BigPicture, owner: SteamId, id: u64) {
    bp.focus.current = Some(row_id(owner, id));
    bp.focus.by_pointer = false;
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
    if f.app.demo || f.app.exiting || bp.in_game() || super::super::identity::viewer(&f.app.state) != Some(owner) {
        bp.back(f.now);
        return 0.0;
    }
    let height = f.view.height();
    let active = bp.active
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
        if f.app.state.online()
            && with_home(f, |home, _| home.pad_show(ui, &theme, (owner, id), pause, mute, retry)) == Some(true)
        {
            return height;
        }
        // The modal can close during paint (pointer, minimized, lost player).
        // Register the restored row before focus.end falls back to the tab bar.
        bp.back(f.now);
        if bp.page() != Page::Broadcasts(owner, None) {
            return height;
        }
    }
    let active = active && watch.is_none();
    let top = if watch.is_some() { f.view.top() - bp.scroller("page").pos } else { top };
    let mut y = top + 20.0 * f.s;
    heading(ui, f, &mut y, t!("Broadcasts"));
    if !f.app.state.online() {
        empty(bp, ui, f, y, icons::MONITOR, t!("Steam offline"), t!("Check back later."), None);
        return height;
    }
    let query = ExploreQuery {
        section: Section::Broadcasts,
        page: 1,
        language: i18n::language().steam_name().to_owned(),
        ..Default::default()
    };
    let mut selected = None;
    let mut fetch = false;
    match f.app.state.hub.explore.get(&query.key()) {
        None => {
            // Keep A off the tab bar while the feed is loading. A distinct ID
            // prevents a press on the placeholder from opening the first stream.
            let key = Id::unique(("loading-broadcasts", owner));
            let rect =
                Rect::from_min_size(pos2(f.view.left() + f.pad, y), vec2(f.view.width() - 2.0 * f.pad, 62.0 * f.s));
            compact_row(bp, ui, f, key, rect, icons::MONITOR, t!("Loading…"), "");
            bp.preferred = Some(key);
            fetch = active;
        }
        Some(Err(_)) => {
            fetch = empty(
                bp,
                ui,
                f,
                y,
                icons::MONITOR,
                t!("Couldn't load broadcasts"),
                "",
                Some((icons::REFRESH, t!("Retry"))),
            ) == Some(true)
                && active
                && !bp.focus.moved;
        }
        Some(Ok(feed)) => {
            let start = y;
            let width = f.view.width() - 2.0 * f.pad;
            for (id, post) in rows(&feed.posts) {
                let key = row_id(owner, id);
                if y == start {
                    bp.preferred = Some(key);
                }
                let rect = Rect::from_min_size(pos2(f.view.left() + f.pad, y), vec2(width, 62.0 * f.s));
                let hit = compact_row(bp, ui, f, key, rect, icons::MONITOR, &label(post), &format!("#{id}"));
                if hit.activated && active && !bp.focus.moved {
                    selected = Some(id);
                }
                y += 72.0 * f.s;
            }
            if y == start {
                let title = if feed.posts.is_empty() {
                    t!("No one is broadcasting right now")
                } else {
                    t!("Couldn't load broadcasts")
                };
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
        if with_home(f, |home, ctx| home.pad_feed(ctx, query)).is_none() {
            f.actions.push(Action::Toast(t!("This page isn't available").into()));
            bp.back(f.now);
        }
    } else if let Some(id) = selected {
        if with_home(f, |home, _| home.pad_open(owner, id)) == Some(true) {
            anchor_broadcast(bp, owner, id);
            bp.open(Page::Broadcasts(owner, Some(id)), f.now);
        } else {
            f.actions.push(Action::Toast(t!("Couldn't play broadcast").into()));
        }
    }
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
}
