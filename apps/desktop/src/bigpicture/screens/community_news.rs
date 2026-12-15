//! Controller reader for Steam Community game news. The library's What's
//! New shelf uses a different data source and its indices are not news IDs.
use super::*;
use crate::builtin::hub::rich::{self, Block};
use client::hub::News;
use model::SteamId;
use std::sync::Arc;

#[derive(Clone, PartialEq)]
pub(crate) enum View {
    Games(Arc<[(AppId, String)]>),
    Headlines(AppId),
    // Freeze the selected text once. A late cache replacement must not
    // replace the article under the reader or cause a reparse per frame.
    Article { app: AppId, gid: u64, title: Arc<str>, text: Arc<str>, alternate: Option<Arc<str>>, revealed: bool },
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
            Self::Headlines(app) => format!("list/{app}"),
            Self::Article { app, gid, .. } => format!("post/{app}/{gid}"),
        }
    }

    fn article(app: AppId, gid: u64, news: &News) -> Self {
        let doc = rich::parse(&news.contents);
        let (text, spoilers) = body(&doc.blocks, false);
        let alternate = spoilers.then(|| Arc::from(body(&doc.blocks, true).0));
        Self::Article { app, gid, title: news.title.trim().into(), text: text.into(), alternate, revealed: false }
    }

    pub(crate) fn toggle(&mut self) {
        if let Self::Article { text, alternate: Some(other), revealed, .. } = self {
            std::mem::swap(text, other);
            *revealed = !*revealed;
        }
    }
}

fn request(f: &mut Frame, owner: SteamId, app: AppId) -> bool {
    if super::broadcasts::with_home(f, |home, ctx| home.pad_news(ctx, owner, app)).is_none() {
        f.actions.push(Action::Toast(t!("This page isn't available").into()));
        return false;
    }
    true
}

// Only render the text. No link handlers, remote images or embedded players.
fn body(blocks: &[Block], reveal: bool) -> (String, bool) {
    let mut spoilers = false;
    let mut result = String::new();
    let mut stack: Vec<_> = blocks.iter().rev().collect();
    while let Some(block) = stack.pop() {
        match block {
            Block::Para(spans) => {
                let mut hidden = false;
                for span in spans {
                    if reveal || !span.style.spoiler {
                        result.push_str(&span.text);
                    } else if !hidden {
                        spoilers = true;
                        result.push_str(&format!("[{}]", t!("Spoiler")));
                    }
                    hidden = span.style.spoiler;
                }
            }
            Block::Code(text) => result.push_str(text),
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
    let mut seen = std::collections::HashSet::new();
    list.iter().filter_map(move |news| {
        let gid = news.id.parse::<u64>().ok()?;
        (gid != 0 && seen.insert(gid)).then_some((gid, news))
    })
}

pub(super) fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, owner: SteamId, view: View) -> f32 {
    if f.app.demo || f.app.exiting || bp.in_game() || f.app.state.playing.is_some()
        || super::super::identity::viewer(&f.app.state) != Some(owner)
    {
        bp.back(f.now);
        return 0.0;
    }
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let height = f.view.height();
    let mut y = top + 20.0 * s;
    let active = bp.active
        && ui.ctx().current_pass_index() == 0
        && !bp.launch_dialog
        && ui.is_enabled()
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && super::super::handoff::focused(ui.ctx());
    if let View::Article { title, text, .. } = &view {
        // No selectable links in the text reader. Keep the fallback tab
        // from looking like the target of a controller press.
        bp.focus.hide_ring();
        let width = width.min(1100.0 * s);
        let title = if title.is_empty() { t!("News") } else { title.as_ref() };
        y = paint::wrapped(ui.painter(), pos2(left, y), title, w::font_bold(32.0 * s), f.t.text, width, usize::MAX)
            .bottom()
            + 24.0 * s;
        let text = if text.is_empty() { t!("Article unavailable") } else { text.as_ref() };
        y = paint::wrapped(ui.painter(), pos2(left, y), text, w::font(22.0 * s), f.t.text_dim, width, usize::MAX)
            .bottom();
        return y - top + 36.0 * s;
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
            .unwrap_or_default();
        let heading = format!("{} · {game}  #{id}", t!("News"));
        paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, &heading, w::font_bold(30.0 * s), f.t.text, width);
        y += 54.0 * s;
    } else {
        heading(ui, f, &mut y, t!("News"));
    }
    let first = y;
    let online = f.app.state.online();
    // A pending read gets a single timeout wake. Expiry exposes Retry,
    // including after eviction; drawing the list never starts a read.
    let wait = if let View::Headlines(app) = &view
        && online
        && !f.app.state.hub.news.get(app).is_some_and(Result::is_ok)
    {
        super::broadcasts::with_home(f, |home, _| home.pad_news_wait(*app)).flatten()
    } else {
        None
    };
    let mut next = None;
    let mut fetch = None;
    let mut row = |bp: &mut BigPicture, id, title: &str, value: &str| {
        if y == first {
            bp.preferred = Some(id);
        }
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, 62.0 * s));
        let hit = compact_row(bp, ui, f, id, rect, icons::NOTE, title, value);
        // Back normally restores the exact scroll offset. If a feed refresh
        // moved this gid outside the viewport, reveal it once on return.
        if hit.focused && bp.slide < 0.0 && bp.page_since == f.now && !f.view.contains_rect(rect) {
            bp.scroller("page").reveal(y - top, y - top + rect.height(), height, 12.0 * s);
        }
        y += 72.0 * s;
        active && hit.activated && !bp.focus.moved
    };
    match view {
        View::Games(games) => {
            if games.is_empty() {
                empty(
                    bp,
                    ui,
                    f,
                    first,
                    icons::NOTE,
                    t!("No games yet"),
                    t!("News from the developers of your games shows here."),
                    None,
                );
            }
            for (app, game) in games.iter() {
                if row(bp, Id::unique(("news-game", owner, app)), game, &format!("#{app}")) {
                    next = Some(View::Headlines(*app));
                    if online && !f.app.state.hub.news.contains_key(app) {
                        fetch = Some(*app);
                    }
                    break;
                }
            }
        }
        View::Headlines(app) => {
            let mut message = None;
            match (wait, f.app.state.hub.news.get(&app)) {
                (Some(delay), _) => {
                    ui.ctx().request_repaint_after(delay);
                    row(bp, Id::unique(("pending-news", owner, app)), t!("Loading…"), "");
                }
                (_, None | Some(Err(_))) => {
                    message = Some(if online { t!("Couldn't load news") } else { t!("Steam offline") })
                }
                (_, Some(Ok(list))) => {
                    let mut present = false;
                    for (gid, post) in items(list) {
                        present = true;
                        let title = if post.title.trim().is_empty() { t!("News") } else { post.title.trim() };
                        let date = if post.time == 0 { String::new() } else { ui::date(post.time) };
                        if row(bp, Id::unique(("news-post", owner, app, gid)), title, &date) && !(online && f.y) {
                            next = Some(View::article(app, gid, post));
                            break;
                        }
                    }
                    if !present {
                        message = Some(if list.is_empty() { t!("No news yet") } else { t!("Article unavailable") });
                    }
                }
            }
            if let Some(label) = message {
                let action = online.then_some((icons::REFRESH, t!("Retry")));
                if empty(bp, ui, f, first, icons::NOTE, label, "", action) == Some(true) && active && !bp.focus.moved {
                    fetch = Some(app);
                }
            }
            if online && active && f.y && !bp.focus.moved {
                fetch = Some(app);
            }
        }
        View::Article { .. } => unreachable!(),
    }
    if let Some(app) = fetch
        && !request(f, owner, app)
    {
        return height;
    }
    if let Some(view) = next {
        bp.open(Page::CommunityNews(owner, view), f.now);
    }
    (y - top).max(height)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let snapshot = View::article(12, 99, &news);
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
        let (article, hidden) = body(&blocks, false);
        assert!(hidden);
        assert!(body(&blocks, true).0.contains("privatehidden"));
        assert!(article.ends_with("结尾"));
        assert!(article.contains(&"界".repeat(550)));
        assert_eq!(article.matches(t!("Spoiler")).count(), 1);
        assert!(!article.contains("private") && !article.contains("hidden") && !article.contains("target"));
    }
}
