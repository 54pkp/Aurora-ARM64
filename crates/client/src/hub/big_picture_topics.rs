//! Pure closed navigation/parser for the public Big Picture feedback board.
//! No Web client, I/O, permission, write operation, arbitrary href or raw HTML.
use std::{borrow::Cow, num::NonZeroU64};

pub const ROOT_URL: &str = "https://steamcommunity.com/groups/bigpicture/discussions/4/";
const ROOT_PATH: &str = "/groups/bigpicture/discussions/4/";
pub const MAX_PAGE: u32 = 100;
pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const PAGE_SIZE: u32 = 15;
const MAX_TOTAL: u32 = 1_000_000;
const MAX_NODES: usize = 24_000;
const MAX_DEPTH: usize = 96;
const MAX_ATTRS: usize = 64;
const MAX_TAG_BYTES: usize = 16_384;
const MAX_NAME: usize = 256;
const MAX_TITLE: usize = 768;
const MAX_POST: usize = 8192;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Language(&'static str);
impl Language {
    pub fn from_steam(value: &str) -> Option<Self> {
        const LANGS: &[&str] = &["english","schinese","tchinese","japanese","koreana",
            "french","german","italian","spanish","latam","russian","portuguese","brazilian",
            "polish","turkish","danish","dutch","finnish","norwegian","swedish","hungarian",
            "czech","romanian","thai","bulgarian","greek","ukrainian","indonesian","vietnamese"];
        LANGS.iter().copied().find(|lang| *lang == value).map(Self)
    }
    pub fn as_steam(self) -> &'static str { self.0 }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct TopicId(NonZeroU64);
impl TopicId {
    pub fn new(value: u64) -> Option<Self> { NonZeroU64::new(value).map(Self) }
    pub fn get(self) -> u64 { self.0.get() }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Read {
    topic: Option<TopicId>,
    page: u32,
    language: Language,
}
impl Read {
    pub fn root(language: Language) -> Self { Self { topic: None, page: 1, language } }
    pub fn list(page: u32, language: Language) -> Option<Self> { Self::make(None, page, language) }
    pub fn thread(topic: TopicId, page: u32, language: Language) -> Option<Self> {
        Self::make(Some(topic), page, language)
    }
    fn make(topic: Option<TopicId>, page: u32, language: Language) -> Option<Self> {
        (1..=MAX_PAGE).contains(&page).then_some(Self { topic, page, language })
    }
    pub fn page(self) -> u32 { self.page }
    pub fn topic(self) -> Option<TopicId> { self.topic }
    pub fn language(self) -> Language { self.language }

    /// The sole outbound route string; never carries input href, draft,
    /// owner, cookie or arbitrary query. Separate transport authorization.
    pub fn url(self) -> String {
        let l = self.language.as_steam();
        match self.topic {
            Some(id) => format!("{ROOT_URL}{}/?ctp={}&l={l}", id.get(), self.page),
            None => format!("{ROOT_URL}?fp={}&l={l}", self.page),
        }
    }
    fn next(self, end: u32, total: u32) -> Option<Self> {
        (end < total).then(|| Self::make(self.topic, self.page + 1, self.language)).flatten()
    }
}

/// Actual transport observations supplied by a separate authorized caller,
/// never inferred from intended route or from the HTML content.
pub struct ResponseEvidence<'a> {
    pub status: u16,
    pub final_url: &'a str,
    pub redirected: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    Redirected, WrongDestination, LoginRequired, Blocked, Unavailable,
    WrongBoard, WrongTopic, WrongPage, InvalidMarkup, LimitExceeded,
}

/// Inert display string only. No raw HTML, avatars/profile URLs, account IDs,
/// reply permissions or write receipts.
#[derive(Clone, Eq, PartialEq)]
pub struct PlainText(String);
impl PlainText { pub fn as_str(&self) -> &str { &self.0 } }

#[derive(Clone, Eq, PartialEq)]
pub struct TopicRow {
    pub id: TopicId,
    pub title: PlainText,
    pub author: PlainText,
    pub replies: u32,
    pub pinned: bool,
    pub locked: bool,
}
#[derive(Clone, Eq, PartialEq)]
pub struct Post { pub author: PlainText, pub text: PlainText }
#[derive(Clone, Eq, PartialEq)]
pub struct TopicPage {
    pub read: Read, pub total: u32, pub rows: Vec<TopicRow>, pub next: Option<Read>,
    /// True even when the bounded page cap means no next route is issued.
    pub has_more: bool,
}
#[derive(Clone, Eq, PartialEq)]
pub struct ThreadPage {
    pub read: Read, pub title: PlainText, pub original: Post,
    pub total_replies: u32, pub replies: Vec<Post>, pub next: Option<Read>, pub has_more: bool,
}
#[derive(Clone, Eq, PartialEq)]
pub enum Page { Topics(TopicPage), Thread(ThreadPage) }

pub fn parse_response(read: Read, observed: ResponseEvidence<'_>, body: &str) -> Result<Page, Failure> {
    if observed.redirected { return Err(Failure::Redirected); }
    if observed.final_url != read.url().as_str() { return Err(Failure::WrongDestination); }
    match observed.status {
        200 => {}
        401 => return Err(Failure::LoginRequired),
        403 | 429 | 451 => return Err(Failure::Blocked),
        300..=399 => return Err(Failure::Redirected),
        _ => return Err(Failure::Unavailable),
    }
    if body.len() > MAX_BODY_BYTES { return Err(Failure::LimitExceeded); }
    let dom = Dom::parse(body)?;
    if dom.nodes.iter().any(|n| n.tag.eq_ignore_ascii_case("meta")
        && n.attr("http-equiv").is_some_and(|v| v.eq_ignore_ascii_case("refresh"))) {
        return Err(Failure::Redirected);
    }
    let content = dom.by_class("forum_topics").next().is_some() || dom.by_class("forum_op").next().is_some();
    if !content {
        if dom.nodes.iter().any(|n| n.visible() && (n.attr("id").is_some_and(|id|
            matches!(id, "loginForm" | "login_form" | "login_btn_signin"))
            || n.has_class("loginbox") || n.has_class("newlogindialog_LoginForm"))) {
            return Err(Failure::LoginRequired);
        }
        if dom.nodes.iter().any(|n| n.visible() &&
            (n.has_class("error_ctn") || n.attr("id") == Some("error_box"))) {
            return Err(Failure::Blocked);
        }
        return Err(Failure::InvalidMarkup);
    }
    match read.topic {
        None => parse_topics(&dom, read).map(Page::Topics),
        Some(topic) => parse_thread(&dom, read, topic).map(Page::Thread),
    }
}

fn topic_number(raw: &str) -> Option<TopicId> {
    if raw.len() > 20 || raw.starts_with('0') || !super::numeric_segment(raw) { return None; }
    TopicId::new(raw.parse().ok()?)
}

fn count(raw: &str) -> Option<u32> {
    let s = raw.trim();
    if super::numeric_segment(s) { return s.parse::<u32>().ok().filter(|n| *n <= MAX_TOTAL); }
    // Numeric group separators only, never a fractional value or arbitrary punctuation.
    let sep = s.chars().find(|c| !c.is_ascii_digit())?;
    if !matches!(sep, ',' | '.' | ' ' | '\u{a0}' | '\u{202f}') { return None; }
    let mut pieces = s.split(sep);
    let first = pieces.next()?;
    if !(1..=3).contains(&first.len()) || !super::numeric_segment(first) { return None; }
    let mut cleaned = first.to_string();
    for part in pieces {
        if part.len() != 3 || !super::numeric_segment(part) { return None; }
        cleaned.push_str(part);
        if cleaned.len() > 7 { return None; }
    }
    cleaned.parse::<u32>().ok().filter(|n| *n <= MAX_TOTAL)
}

fn path(href: &str) -> Option<&str> {
    if !href.is_ascii() || href.len() > 256 || href.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        || href.contains(['%', '?', '#', '\\', '@']) { return None; }
    let p = href.strip_prefix("https://steamcommunity.com").unwrap_or(href);
    (p.starts_with('/') && !p.starts_with("//") && !p.contains("://")).then_some(p)
}
fn board_path(href: &str) -> bool { path(href) == Some(ROOT_PATH) }
fn overlay_topic(href: &str) -> Option<TopicId> {
    topic_number(path(href)?.strip_prefix(ROOT_PATH)?.strip_suffix('/')?)
}
fn unsafe_link(node: &Node<'_>) -> bool {
    node.attrs.iter().any(|(name, _)| name.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("on")))
}

fn board_proof(dom: &Dom<'_>, excluded: &[usize], topic: Option<TopicId>) -> Result<(), Failure> {
    let outside = |i| !excluded.iter().copied().any(|root| i == root || dom.inside(root, i) || dom.inside(i, root));
    let mut exact = false;
    for (i, node) in dom.nodes.iter().enumerate().filter(|(i,n)| outside(*i) && n.visible()) {
        let crumb = node.has_class("forum_breadcrumbs") && excluded.iter().all(|&root| i < root);
        let selected = node.has_class("rightbox_list_option") && node.has_class("selected")
            && dom.by_class("forum_list").any(|root| dom.inside(root, i));
        if !crumb && !selected { continue; }
        let mut selected_exact = false;
        for j in dom.descendants(i).filter(|&j| dom.nodes[j].tag.eq_ignore_ascii_case("a")) {
            let anchor = &dom.nodes[j];
            let href = anchor.attr("href").ok_or(Failure::InvalidMarkup)?;
            if board_path(href) && !unsafe_link(anchor) {
                exact = true; selected_exact = true;
            } else if selected {
                return Err(Failure::WrongBoard);
            } else if href.contains("/discussions") {
                let parent = matches!(path(href), Some("/groups/bigpicture/discussions/") | Some("/groups/bigpicture/discussions"));
                if !parent && (topic.is_none() || overlay_topic(href) != topic || unsafe_link(anchor)) {
                    return Err(Failure::WrongBoard);
                }
            }
        }
        if selected && !selected_exact { return Err(Failure::WrongBoard); }
    }
    exact.then_some(()).ok_or(Failure::WrongBoard)
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Paging { start: u32, end: u32, total: u32 }
fn paging_dom(dom: &Dom<'_>, excluded: &[usize], is_thread: bool) -> Result<Option<Paging>, Failure> {
    let outside = |i| !excluded.iter().copied().any(|root| i == root || dom.inside(root, i) || dom.inside(i, root));
    let mut unique = None;
    for (i, node) in dom.nodes.iter().enumerate().filter(|(i,n)| outside(*i) && n.visible()) {
        let summary = if is_thread { node.has_class("commentthread_paging") || node.has_class("commentthread_paging_summary") }
            else { node.has_class("forum_paging_summary") };
        if !summary { continue; }
        let get = |suffix: &str| -> Result<Option<u32>, Failure> {
            let mut hits = dom.descendants(i).filter(|&j| dom.nodes[j].attr("id").is_some_and(|id| id.ends_with(suffix)));
            let Some(j) = hits.next() else { return Ok(None); };
            if hits.next().is_some() { return Err(Failure::InvalidMarkup); }
            Ok(Some(count(dom.text(j, 64)?.as_str()).ok_or(Failure::InvalidMarkup)?))
        };
        let fields = (get("_pagestart")?, get("_pageend")?, get("_pagetotal")?);
        let (Some(start), Some(end), Some(total)) = fields else {
            if fields != (None, None, None) { return Err(Failure::InvalidMarkup); }
            continue;
        };
        let found = Paging { start, end, total };
        if unique.replace(found).is_some_and(|old| old != found) { return Err(Failure::WrongPage); }
    }
    Ok(unique)
}

fn check_page(found: Paging, read: Read, observed: usize) -> Result<Paging, Failure> {
    if found.total == 0 {
        return if read.page == 1 && found.start == 0 && found.end == 0 && observed == 0 { Ok(found) }
            else { Err(Failure::WrongPage) };
    }
    let start = (read.page - 1) * PAGE_SIZE + 1;
    let end = (start + PAGE_SIZE - 1).min(found.total);
    if start > found.total || found.start != start || found.end != end || observed != (end - start + 1) as usize {
        return Err(Failure::WrongPage);
    }
    Ok(found)
}

fn parse_topics(dom: &Dom<'_>, read: Read) -> Result<TopicPage, Failure> {
    let list = one(dom.by_class("forum_topics"))?;
    if dom.by_class("forum_op").next().is_some() { return Err(Failure::WrongPage); }
    board_proof(dom, &[list], None)?;
    let mut rows = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for idx in dom.descendants(list).filter(|&i| dom.nodes[i].has_class("forum_topic") && !dom.nodes[i].has_class("forum_topic_mini")) {
        if rows.len() >= PAGE_SIZE as usize { return Err(Failure::LimitExceeded); }
        let node = &dom.nodes[idx];
        if !node.tag.eq_ignore_ascii_case("div") || node.parent != Some(list) { return Err(Failure::InvalidMarkup); }
        let id = node.attr("data-gidforumtopic").and_then(topic_number).ok_or(Failure::InvalidMarkup)?;
        if !seen.insert(id) { return Err(Failure::InvalidMarkup); }
        let anchor = one(dom.descendants(idx).filter(|&j| dom.nodes[j].has_class("forum_topic_overlay")))?;
        let a = &dom.nodes[anchor];
        if !a.tag.eq_ignore_ascii_case("a") || a.parent != Some(idx) || unsafe_link(a)
            || a.attr("href").and_then(overlay_topic) != Some(id) {
            return Err(Failure::WrongTopic);
        }
        let title = one(dom.descendants(idx).filter(|&j| dom.nodes[j].has_class("forum_topic_name")))?;
        let author = one(dom.descendants(idx).filter(|&j| dom.nodes[j].has_class("forum_topic_op")))?;
        let replies = one(dom.descendants(idx).filter(|&j| dom.nodes[j].has_class("forum_topic_reply_count")))?;
        rows.push(TopicRow { id, title: nonempty(dom.text(title, MAX_TITLE)?)?,
            author: nonempty(dom.text(author, MAX_NAME)?)?,
            replies: count(dom.text(replies, 64)?.as_str()).ok_or(Failure::InvalidMarkup)?,
            pinned: node.has_class("sticky"), locked: node.has_class("locked") });
    }
    let page = check_page(paging_dom(dom, &[list], false)?.ok_or(Failure::InvalidMarkup)?, read, rows.len())?;
    Ok(TopicPage { read, total: page.total, rows, next: read.next(page.end, page.total), has_more: page.end < page.total })
}
fn parse_thread(dom: &Dom<'_>, read: Read, topic: TopicId) -> Result<ThreadPage, Failure> {
    let op = one(dom.by_class("forum_op"))?;
    let comments = one(dom.by_class("commentthread_comments"))?;
    if dom.by_class("forum_topics").next().is_some() || dom.inside(op, comments) || dom.inside(comments, op) {
        return Err(Failure::WrongPage);
    }
    board_proof(dom, &[op, comments], Some(topic))?;
    let actual = &dom.nodes[op];
    // Existing parser on the lexically verified real opening div, never on
    // an arbitrary string or quoted descendant id.
    if !actual.tag.eq_ignore_ascii_case("div") || super::forum_op_id(actual.open) != Some(topic.get())
        || actual.attr("id") != Some(format!("forum_op_{}", topic.get()).as_str()) {
        return Err(Failure::WrongTopic);
    }
    let title = one(dom.descendants(op).filter(|&j| dom.nodes[j].has_class("topic")))?;
    let content = one(dom.descendants(op).filter(|&j| dom.nodes[j].has_class("content")))?;
    let author = one(dom.descendants(op).filter(|&j| dom.nodes[j].has_class("forum_op_author")))?;
    if dom.nodes[title].attr("id") != Some(format!("forum_op_topic_{}", topic.get()).as_str())
        || dom.nodes[content].attr("id") != Some(format!("forum_op_content_{}", topic.get()).as_str())
        || dom.nodes[title].parent != Some(op) || dom.nodes[content].parent != Some(op)
        || !dom.nodes[author].tag.eq_ignore_ascii_case("a")
        || dom.inside(content, author) || dom.inside(title, author) { return Err(Failure::WrongTopic); }
    let title = nonempty(dom.text(title, MAX_TITLE)?)?;
    let original = Post { author: nonempty(dom.text(author, MAX_NAME)?)?, text: nonempty(dom.text(content, MAX_POST)?)? };
    let mut seen = std::collections::HashSet::new();
    let mut replies = Vec::new();
    for row in dom.descendants(comments).filter(|&j| dom.nodes[j].has_class("commentthread_comment")) {
        if replies.len() >= PAGE_SIZE as usize { return Err(Failure::LimitExceeded); }
        let id = dom.nodes[row].attr("id").and_then(|s| s.strip_prefix("comment_")).and_then(topic_number)
            .ok_or(Failure::InvalidMarkup)?;
        if id == topic || !seen.insert(id) { return Err(Failure::InvalidMarkup); }
        let author = one(dom.descendants(row).filter(|&j| dom.nodes[j].has_class("commentthread_author_link")))?;
        let text = one(dom.descendants(row).filter(|&j| dom.nodes[j].has_class("commentthread_comment_text")))?;
        if dom.nodes[row].parent != Some(comments) || !dom.nodes[row].tag.eq_ignore_ascii_case("div")
            || !dom.nodes[author].tag.eq_ignore_ascii_case("a")
            || dom.nodes[text].attr("id") != Some(format!("comment_content_{}", id.get()).as_str())
            || dom.inside(text, author) || dom.inside(author, text) {
            return Err(Failure::InvalidMarkup);
        }
        replies.push(Post { author: nonempty(dom.text(author, MAX_NAME)?)?, text: nonempty(dom.text(text, MAX_POST)?)? });
    }
    let pager = paging_dom(dom, &[op, comments], true)?;
    let config = thread_page_config(dom, op, comments)?;
    let observed = match (pager, config) {
        (Some(a), Some(b)) if a != b => return Err(Failure::WrongPage),
        (Some(a), _) | (_, Some(a)) => a,
        _ => return Err(Failure::InvalidMarkup),
    };
    let page = check_page(observed, read, replies.len())?;
    Ok(ThreadPage { read, title, original, total_replies: page.total, replies, next: read.next(page.end, page.total), has_more: page.end < page.total })
}
// The existing app reader observes an InitializeCommentThread configuration.
// Only accept this narrow inert JSON call from actual chrome outside OP and
// replies and only when its exact id matches the actual comment container.
// Never execute script, use arbitrary script hrefs or accept user text as metadata.
fn thread_page_config(dom: &Dom<'_>, op: usize, comments: usize) -> Result<Option<Paging>, Failure> {
    let Some(key) = dom.nodes[comments].attr("id").and_then(|id| id.strip_suffix("_posts")) else { return Ok(None); };
    if key.is_empty() || key.len() > 128 || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return Err(Failure::InvalidMarkup);
    }
    let mut found = None;
    for script in &dom.scripts {
        if script.hidden || [op, comments].into_iter().any(|i| {
            script.at >= dom.nodes[i].start && script.at < dom.nodes[i].end
        }) { continue; }
        let mut call = script.text.trim();
        if let Some(wrapped) = call.strip_prefix("$J(") {
            let Some(inner) = wrapped.trim().strip_suffix(");") else { continue; };
            let Some(inner) = inner.trim().strip_prefix("function()") else { continue; };
            let Some(inner) = inner.trim().strip_prefix('{').and_then(|s| s.trim().strip_suffix('}')) else { continue; };
            call = inner.trim();
        }
        let Some(args) = call.strip_prefix("InitializeCommentThread(").and_then(|s| s.trim_end().strip_suffix(");")) else { continue; };
        if args.len() > 4096 { return Err(Failure::LimitExceeded); }
        let encoded = format!("[{args}]");
        let json: Vec<serde_json::Value> = serde_json::from_str(&encoded).map_err(|_| Failure::InvalidMarkup)?;
        if json.len() != 3 { return Err(Failure::InvalidMarkup); }
        if json[0].as_str() != Some("ForumTopic") || json[1].as_str() != Some(key) { continue; }
        #[derive(serde::Deserialize)]
        struct Config { total_count: u32, start: u32, pagesize: u32 }
        // The typed second parse rejects duplicate recognized config keys.
        let (_, _, cfg): (String, String, Config) = serde_json::from_str(&encoded).map_err(|_| Failure::InvalidMarkup)?;
        let (total, offset, size) = (cfg.total_count, cfg.start, cfg.pagesize);
        if total > MAX_TOTAL || offset > MAX_TOTAL { return Err(Failure::LimitExceeded); }
        if size != PAGE_SIZE || (total == 0 && offset != 0) || (total > 0 && offset >= total) {
            return Err(Failure::WrongPage);
        }
        let p = if total == 0 { Paging { start: 0, end: 0, total } }
            else { Paging { start: offset+1, end: (offset+size).min(total), total } };
        if found.replace(p).is_some() { return Err(Failure::InvalidMarkup); }
    }
    Ok(found)
}

fn one(mut candidates: impl Iterator<Item = usize>) -> Result<usize, Failure> {
    let first = candidates.next().ok_or(Failure::InvalidMarkup)?;
    if candidates.next().is_some() { return Err(Failure::InvalidMarkup); }
    Ok(first)
}
fn nonempty(text: PlainText) -> Result<PlainText, Failure> {
    if text.0.is_empty() { Err(Failure::InvalidMarkup) } else { Ok(text) }
}

// Small, bounded structural reader. No script/style/hidden/template markup
// participates in identities. It does not try to recover ambiguous structure.
struct Node<'a> {
    tag: &'a str,
    attrs: Vec<(&'a str, &'a str)>,
    open: &'a str,
    start: usize, end: usize, end_node: usize, parent: Option<usize>, hidden: bool, closed: bool,
}
impl Node<'_> {
    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.iter().find(|(name, _)| name.eq_ignore_ascii_case(key)).map(|(_, value)| *value)
    }
    fn has_class(&self, class: &str) -> bool {
        self.attr("class").is_some_and(|s| s.split_ascii_whitespace().any(|word| word == class))
    }
    fn visible(&self) -> bool { self.closed && !self.hidden }
}
struct Script<'a> { at: usize, text: &'a str, hidden: bool }
struct Dom<'a> { body: &'a str, nodes: Vec<Node<'a>>, chunks: Vec<(usize, usize, bool)>, scripts: Vec<Script<'a>> }

fn forbidden_control(c: char) -> bool {
    (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}
fn ascii_name(b: u8) -> bool { b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.') }

fn tag_end(body: &str, at: usize) -> Result<usize, Failure> {
    let mut quote = None;
    for (off, b) in body.as_bytes()[at+1..].iter().copied().enumerate() {
        if off >= MAX_TAG_BYTES { return Err(Failure::LimitExceeded); }
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if matches!(b, b'\'' | b'"') => quote = Some(b),
            None if b == b'>' => return Ok(at + 1 + off),
            None if b == b'<' => return Err(Failure::InvalidMarkup),
            None => {}
        }
    }
    Err(Failure::InvalidMarkup)
}

fn parse_open(raw: &str) -> Result<(&str, Vec<(&str, &str)>, bool), Failure> {
    let tail = raw.strip_prefix('<').ok_or(Failure::InvalidMarkup)?;
    let n = tail.bytes().take_while(|b| ascii_name(*b)).count();
    if n == 0 { return Err(Failure::InvalidMarkup); }
    let name = &tail[..n];
    let mut rest = &tail[n..];
    let mut attrs: Vec<(&str, &str)> = Vec::new();
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
        if rest.is_empty() { return Ok((name, attrs, false)); }
        if rest == "/" { return Ok((name, attrs, true)); }
        if attrs.len() >= MAX_ATTRS { return Err(Failure::LimitExceeded); }
        let n = rest.bytes().take_while(|b| ascii_name(*b)).count();
        if n == 0 { return Err(Failure::InvalidMarkup); }
        let key = &rest[..n];
        if attrs.iter().any(|(old,_)| old.eq_ignore_ascii_case(key)) { return Err(Failure::InvalidMarkup); }
        rest = rest[n..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        let value = if let Some(after) = rest.strip_prefix('=') {
            let value = after.trim_start_matches(|c: char| c.is_ascii_whitespace());
            let (v, tail) = match value.as_bytes().first().copied() {
                Some(q @ (b'\'' | b'"')) => value[1..].split_once(q as char).ok_or(Failure::InvalidMarkup)?,
                Some(_) => {
                    let n = value.find(|c: char| c.is_ascii_whitespace()).unwrap_or(value.len());
                    let pair = value.split_at(n);
                    if pair.0.contains(['\'','"','<','>','=', '\u{60}']) { return Err(Failure::InvalidMarkup); }
                    pair
                }
                None => return Err(Failure::InvalidMarkup),
            };
            if !tail.is_empty() && !tail.starts_with('/') && !tail.starts_with(|c: char| c.is_ascii_whitespace()) {
                return Err(Failure::InvalidMarkup);
            }
            rest = tail;
            v
        } else { "" };
        attrs.push((key, value));
    }
}
fn void_tag(tag: &str) -> bool {
    ["area","base","br","col","embed","hr","img","input","link","meta","param","source","track","wbr"]
        .iter().any(|t| tag.eq_ignore_ascii_case(t))
}
fn optional_end(tag: &str) -> bool {
    ["html","head","body","li","p","dt","dd","thead","tbody","tfoot","tr","td","th","option","optgroup","rt","rp"]
        .iter().any(|t| tag.eq_ignore_ascii_case(t))
}

impl<'a> Dom<'a> {
    fn parse(body: &'a str) -> Result<Self, Failure> {
        if body.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) {
            return Err(Failure::InvalidMarkup);
        }
        let mut result = Self { body, nodes: Vec::new(), chunks: Vec::new(), scripts: Vec::new() };
        let mut stack: Vec<usize> = Vec::new();
        let mut at = 0;
        while at < body.len() {
            let pos = body[at..].find('<').map_or(body.len(), |n| at+n);
            if pos > at {
                if result.chunks.len() >= MAX_NODES { return Err(Failure::LimitExceeded); }
                result.chunks.push((at, pos, stack.last().is_some_and(|&i| result.nodes[i].hidden)));
            }
            if pos == body.len() { break; }
            let tail = &body[pos..];
            if let Some(comment) = tail.strip_prefix("<!--") {
                at = pos + 4 + comment.find("-->").ok_or(Failure::InvalidMarkup)? + 3;
                continue;
            }
            let end = tag_end(body, pos)?;
            let raw = &body[pos..end];
            at = end+1;
            if raw.get(..9).is_some_and(|s| s.eq_ignore_ascii_case("<!doctype")) { continue; }
            if let Some(close) = raw.strip_prefix("</") {
                let close = close.trim();
                if close.is_empty() || !close.bytes().all(ascii_name) { return Err(Failure::InvalidMarkup); }
                let Some(i) = stack.iter().rposition(|&j| result.nodes[j].tag.eq_ignore_ascii_case(close)) else {
                    if optional_end(close) { continue; }
                    return Err(Failure::InvalidMarkup);
                };
                if stack[i+1..].iter().any(|&j| !optional_end(result.nodes[j].tag)) { return Err(Failure::InvalidMarkup); }
                let end_node = result.nodes.len();
                for j in stack.drain(i..) {
                    let node = &mut result.nodes[j];
                    node.end = pos; node.end_node = end_node; node.closed = true;
                }
                continue;
            }
            let (tag, attrs, self_close) = parse_open(raw)?;
            if tag.eq_ignore_ascii_case("script") || tag.eq_ignore_ascii_case("style") {
                // Real HTML raw-text end tag; script content never contributes
                // topic ids, pagination, board links or rendered text.
                let mut scan = at;
                loop {
                    let relative = body.as_bytes()[scan..].windows(tag.len()+2).position(|w|
                        w.starts_with(b"</") && w[2..].eq_ignore_ascii_case(tag.as_bytes())).ok_or(Failure::InvalidMarkup)?;
                    let close = scan+relative;
                    let ce = tag_end(body, close)?;
                    if body[close+2..ce].trim().eq_ignore_ascii_case(tag) {
                        if tag.eq_ignore_ascii_case("script") {
                            if result.scripts.len() >= 256 { return Err(Failure::LimitExceeded); }
                            let hidden = stack.last().is_some_and(|&i| result.nodes[i].hidden)
                                || attrs.iter().any(|(name,_)| name.eq_ignore_ascii_case("src")
                                    || name.eq_ignore_ascii_case("hidden"));
                            result.scripts.push(Script { at: pos, text: &body[at..close], hidden });
                        }
                        at = ce+1; break;
                    }
                    scan = ce+1;
                }
                continue;
            }
            if result.nodes.len() >= MAX_NODES || stack.len() >= MAX_DEPTH { return Err(Failure::LimitExceeded); }
            let parent_hidden = stack.last().is_some_and(|&i| result.nodes[i].hidden);
            let mut node = Node { tag, attrs, open: raw, start: at, end: at, end_node: result.nodes.len()+1,
                parent: stack.last().copied(), hidden: parent_hidden, closed: false };
            let own_hidden = ["template","noscript","iframe","object","svg"].iter().any(|t| tag.eq_ignore_ascii_case(t))
                || node.attr("hidden").is_some() || node.attr("aria-hidden").is_some_and(|v| v.eq_ignore_ascii_case("true"))
                || node.has_class("hidden") || node.has_class("forum_topic_label")
                || node.has_class("forum_author_action_pulldown") || node.attr("style").is_some_and(|s| {
                    let normalized = s.to_ascii_lowercase().replace(char::is_whitespace, "");
                    normalized.contains("display:none") || normalized.contains("visibility:hidden")
                });
            node.hidden |= own_hidden;
            if self_close && !void_tag(tag) && !node.hidden { return Err(Failure::InvalidMarkup); }
            let leaf = void_tag(tag) || self_close;
            node.closed = leaf;
            let idx = result.nodes.len();
            result.nodes.push(node);
            if !leaf { stack.push(idx); }
        }
        if stack.iter().any(|&i| !optional_end(result.nodes[i].tag)) { return Err(Failure::InvalidMarkup); }
        let n = result.nodes.len();
        for i in stack {
            result.nodes[i].end = body.len(); result.nodes[i].end_node = n; result.nodes[i].closed = true;
        }
        Ok(result)
    }
    fn inside(&self, root: usize, child: usize) -> bool { child > root && child < self.nodes[root].end_node }
    fn descendants(&self, root: usize) -> impl Iterator<Item = usize> + '_ {
        (root+1..self.nodes[root].end_node).filter(|&i| self.nodes[i].visible())
    }
    fn by_class<'b>(&'b self, class: &'b str) -> impl Iterator<Item = usize> + 'b {
        self.nodes.iter().enumerate().filter_map(move |(i,n)| (n.visible() && n.has_class(class)).then_some(i))
    }
    fn text(&self, idx: usize, limit: usize) -> Result<PlainText, Failure> {
        let n = &self.nodes[idx];
        if !n.visible() { return Err(Failure::InvalidMarkup); }
        let mut plain = String::new();
        let first = self.chunks.partition_point(|&(start,_,_)| start < n.start);
        for &(start,end,hidden) in &self.chunks[first..] {
            if start >= n.end { break; }
            if hidden { continue; }
            if end > n.end { return Err(Failure::InvalidMarkup); }
            let raw = &self.body[start..end];
            // Bound the existing entity decoder work before calling it.
            if raw.len() > limit * 8 || raw.matches("&#").count() > 256 { return Err(Failure::LimitExceeded); }
            let decoded = super::decode(raw);
            if decoded.chars().any(forbidden_control) { return Err(Failure::InvalidMarkup); }
            for word in decoded.split_whitespace() {
                let word = inert_word(word);
                if plain.len() + word.len() + (if plain.is_empty() { 0 } else { 1 }) > limit { return Err(Failure::LimitExceeded); }
                if !plain.is_empty() { plain.push(' '); }
                plain.push_str(&word);
            }
        }
        Ok(PlainText(plain))
    }
}

fn has_link_marker(lower: &str) -> bool {
    lower.contains("://") || lower.contains("www.")
        || ["mailto:", "javascript:", "file:", "steam:", "http:", "https:", "ftp:", "data:"]
            .iter().any(|prefix| lower.contains(*prefix))
}

fn inert_word(word: &str) -> Cow<'_, str> {
    let lower = word.to_ascii_lowercase();
    if !has_link_marker(&lower) {
        return Cow::Borrowed(word);
    }
    // Paired, full-width prose delimiters give the inert address its own
    // segment even when the language does not put spaces between words.
    // Require a single unambiguous enclosure; a bare comma/period or an
    // additional link marker outside it is not proof of an address boundary.
    for (open, close) in [('（', '）'), ('［', '］'), ('【', '】'), ('「', '」'), ('『', '』')] {
        let (Some(left), Some(right)) = (word.find(open), word.rfind(close)) else { continue };
        let start = left + open.len_utf8();
        let Some(inner) = lower.get(start..right) else { continue };
        if inner.contains([open, close]) || !has_link_marker(inner)
            || has_link_marker(&lower[..left])
            || has_link_marker(&lower[right + close.len_utf8()..])
        {
            continue;
        }
        let mut safe = String::with_capacity(start + "[link]".len() + word.len() - right);
        safe.push_str(&word[..start]);
        safe.push_str("[link]");
        safe.push_str(&word[right..]);
        return Cow::Owned(safe);
    }
    Cow::Borrowed("[link]")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn en() -> Language { Language::from_steam("english").unwrap() }
    fn parse(read: Read, html: &str) -> Result<Page, Failure> {
        parse_response(read, ResponseEvidence { status: 200, final_url: &read.url(), redirected: false }, html)
    }
    fn crumb() -> String {
        format!(r#"<div class="forum_breadcrumbs"><a href="/groups/bigpicture/discussions/">Group</a><a href="{ROOT_URL}">Feedback</a></div>"#)
    }
    fn pager(class: &str, start: u32, end: u32, total: u32) -> String {
        format!(r#"<div class="{class}"><span id="q_pagestart">{start}</span><span id="q_pageend">{end}</span><span id="q_pagetotal">{total}</span></div>"#)
    }
    fn row(id: u64, title: &str) -> String {
        format!(r#"<div class="forum_topic sticky locked" data-gidforumtopic="{id}">
             <a class="forum_topic_overlay" href="{ROOT_URL}{id}/"></a>
             <div class="forum_topic_name"><span class="forum_topic_label">PIN</span>{title}</div>
             <div class="forum_topic_op">Synthetic author</div>
             <div class="forum_topic_reply_count">3</div></div>"#)
    }
    fn list(start: u32, end: u32, total: u32, rows: &str) -> String {
        format!("{}{}<div class=\"forum_topics\">{rows}</div>", crumb(), pager("forum_paging_summary", start, end, total))
    }
    fn op(id: u64, content: &str) -> String {
        format!(r#"<div class="forum_op" id="forum_op_{id}">
           <a class="forum_op_author" data-miniprofile="123" href="https://invalid.example/">Original author</a>
           <div class="topic" id="forum_op_topic_{id}">Synthetic title</div>
           <div class="content" id="forum_op_content_{id}">{content}</div></div>"#)
    }
    fn reply(id: u64) -> String {
        format!(r#"<div class="commentthread_comment" id="comment_{id}"><a class="commentthread_author_link">Reply author</a>
            <div class="commentthread_comment_text" id="comment_content_{id}">Synthetic reply</div></div>"#)
    }
    fn thread(id: u64, content: &str, replies: &str, start: u32, end: u32, total: u32) -> String {
        format!("{}{}{}<div class=\"commentthread_comments\" id=\"example_posts\">{replies}</div>",
            crumb(), op(id, content), pager("commentthread_paging", start, end, total))
    }

    #[test]
    fn w52_qam_group_routes_are_typed_and_fixed_and_response_is_exact() {
        let root = Read::root(en());
        assert_eq!(root.url(), format!("{ROOT_URL}?fp=1&l=english"));
        let id = TopicId::new(347).unwrap();
        assert_eq!(Read::thread(id, 2, Language::from_steam("schinese").unwrap()).unwrap().url(),
            format!("{ROOT_URL}347/?ctp=2&l=schinese"));
        assert!(TopicId::new(0).is_none() && Read::list(0,en()).is_none() && Read::thread(id,MAX_PAGE+1,en()).is_none());
        for invalid in ["", "english&fp=9", "en-US", "english%00", "ENGLISH", "english\n"] {
            assert!(Language::from_steam(invalid).is_none());
        }
        let empty = list(0,0,0,"");
        assert!(parse_response(root, ResponseEvidence{status:200,final_url: &root.url(),redirected:true},&empty).err()==Some(Failure::Redirected));
        for wrong in ["https://invalid.example/", "https://steamcommunity.com/groups/else/discussions/4/?fp=1&l=english",
            ROOT_URL,"https://steamcommunity.com/groups/bigpicture/discussions/4/?fp=2&l=english"] {
            assert!(parse_response(root,ResponseEvidence{status:200,final_url:wrong,redirected:false},&empty).err()==Some(Failure::WrongDestination));
        }
    }

    #[test]
    fn w52_qam_group_real_row_ids_not_titles_and_verified_next() {
        let root = Read::root(en());
        let rows = (1..=15).map(|id| row(id, "Same &amp; title")).collect::<Vec<_>>().join("");
        let Page::Topics(first) = parse(root, &list(1,15,17,&rows)).unwrap() else { panic!("list"); };
        assert_eq!(first.rows.len(),15);
        assert_eq!(first.rows[0].title.as_str(),"Same & title");
        assert_eq!(first.rows[0].id.get(),1);
        assert_eq!(first.rows[1].id.get(),2);
        assert!(first.rows[0].pinned && first.rows[0].locked && first.has_more);
        let next = first.next.unwrap();
        assert_eq!(next.page(),2);
        assert_eq!(next.url(),format!("{ROOT_URL}?fp=2&l=english"));
        let last = list(16,17,17,&format!("{}{}",row(16,"Same"),row(17,"Same")));
        let Page::Topics(second) = parse(next,&last).unwrap() else { panic!("list"); };
        assert!(second.next.is_none() && !second.has_more && second.total==17);
        assert_eq!(parse(root,&last).err(),Some(Failure::WrongPage));
        let nested = list(1,2,2,&row(1,&row(2,"Nested fake")));
        assert!(parse(root,&nested).is_err());
        let duplicate = list(1,2,2,&format!("{}{}",row(1,"A"),row(1,"B")));
        assert_eq!(parse(root,&duplicate).err(),Some(Failure::InvalidMarkup));
        let cap = Read::list(MAX_PAGE,en()).unwrap();
        let caprows = (1..=15).map(|id|row(id,"A")).collect::<Vec<_>>().join("");
        let Page::Topics(capped) = parse(cap,&list(1486,1500,1501,&caprows)).unwrap() else { panic!("list"); };
        assert!(capped.next.is_none() && capped.has_more);
    }

    #[test]
    fn m46z_topics_reloading_last_page_uses_fresh_totals_and_stable_ids() {
        let root = Read::root(Language::from_steam("french").unwrap());
        let rows = (1..=15).map(|id| row(id, "Title")).collect::<Vec<_>>().join("");
        let Page::Topics(first) = parse(root, &list(1, 15, 18, &rows)).unwrap() else {
            panic!("first list page");
        };
        let last = first.next.unwrap();
        let old_rows = format!("{}{}{}", row(16, "Same"), row(17, "Same"), row(18, "Same"));
        let Page::Topics(before) = parse(last, &list(16, 18, 18, &old_rows)).unwrap() else {
            panic!("last list page");
        };
        let selected = before.rows[1].id;
        assert_eq!(selected.get(), 17);
        assert_eq!(before.rows[1].replies, 3);

        // A normal reload after the board shrinks and the remaining topic moves.
        let fresh_rows = row(17, "Renamed").replace(">3</div>", ">1&#8239;205</div>");
        let body = list(16, 16, 16, &fresh_rows);
        let Page::Topics(after) = parse(last, &body).unwrap() else {
            panic!("reloaded list page");
        };
        assert_eq!(after.read, last);
        assert_eq!(after.total, 16);
        assert_eq!(after.rows.len(), 1);
        assert_eq!(after.rows[0].id, selected);
        assert_eq!(after.rows[0].title.as_str(), "Renamed");
        assert_eq!(after.rows[0].replies, 1205);
        assert!(!after.has_more && after.next.is_none());
        assert!(parse(last, &body).unwrap() == Page::Topics(after));

        let Page::Topics(empty) = parse(root, &list(0, 0, 0, "")).unwrap() else {
            panic!("empty list");
        };
        assert!(empty.rows.is_empty() && empty.total == 0 && !empty.has_more && empty.next.is_none());
    }

    #[test]
    fn w52_qam_group_empty_login_blocked_and_wrong_board_are_distinct() {
        let r = Read::root(en());
        let Page::Topics(empty)=parse(r,&list(0,0,0,"")).unwrap() else { panic!("list"); };
        assert!(empty.rows.is_empty() && empty.total==0 && empty.next.is_none());
        assert_eq!(parse(r,r#"<form id="loginForm"></form>"#).err(),Some(Failure::LoginRequired));
        assert_eq!(parse(r,r#"<div class="error_ctn">Unavailable</div>"#).err(),Some(Failure::Blocked));
        assert_eq!(parse(r,&format!("{}<div class=\"forum_topics\"></div>",crumb())).err(),Some(Failure::InvalidMarkup));
        assert_eq!(parse(r,&list(0,0,0,"").replace("/groups/bigpicture/discussions/4/","/groups/other/discussions/4/")).err(),Some(Failure::WrongBoard));
        assert_eq!(parse(r,&list(0,0,0,"").replace("/discussions/4/","/discussions/5/")).err(),Some(Failure::WrongBoard));
        assert_eq!(parse(r,r#"<meta http-equiv="refresh" content="0;url=https://invalid.example/"><div class="forum_topics"></div>"#).err(),Some(Failure::Redirected));
        assert_eq!(parse_response(r,ResponseEvidence{status:429,final_url:&r.url(),redirected:false},"").err(),Some(Failure::Blocked));
    }

    #[test]
    fn w52_qam_group_overlay_actual_href_exactly_matches_positive_id() {
        let r=Read::root(en());
        let valid=row(1,"Synthetic");
        for bad in ["https://invalid.example/groups/bigpicture/discussions/4/1/",
            "https://steamcommunity.com.evil/groups/bigpicture/discussions/4/1/",
            "https://steamcommunity.com/groups/bigpicture/discussions/3/1/",
            "https://steamcommunity.com/groups/bigpicture/discussions/4/2/",
            "https://steamcommunity.com/groups/bigpicture/discussions/4/1/?next=x",
            "/groups/bigpicture/discussions/4/%31/","//steamcommunity.com/groups/bigpicture/discussions/4/1/"] {
            let html=list(1,1,1,&valid.replace(&format!("{ROOT_URL}1/"),bad));
            assert_eq!(parse(r,&html).err(),Some(Failure::WrongTopic),"{bad}");
        }
        let dishonest=valid.replace("class=\"forum_topic_overlay\"","class=\"forum_topic_overlay\" onclick=\"fake()\"");
        assert_eq!(parse(r,&list(1,1,1,&dishonest)).err(),Some(Failure::WrongTopic));
        let fake=valid.replace("href=\"","title=\"href='").replace("/\"></a>","/'\"></a>");
        assert_eq!(parse(r,&list(1,1,1,&fake)).err(),Some(Failure::WrongTopic));
        for id in ["0","-1","01","18446744073709551616"] {
            assert_eq!(parse(r,&list(1,1,1,&valid.replace("data-gidforumtopic=\"1\"",&format!("data-gidforumtopic=\"{id}\"")))).err(),Some(Failure::InvalidMarkup));
        }
    }

    #[test]
    fn w53_qam_discussion_inert_link_keeps_cjk_surrounding_text() {
        let id = TopicId::new(42).unwrap();
        let read = Read::thread(id, 1, Language::from_steam("schinese").unwrap()).unwrap();
        let replies = reply(51).replace("Synthetic reply",
            "再開&#x300C;www.example.invalid/guide&#12301;を確認。 Then https://example.invalid/check now. 次ftp://example.invalid/path、後");
        let html = thread(42,
            "先设为离线&#65288;https://example.invalid/guide&#xFF09;再重试。 <script>hidden</script>",
            &replies, 1, 1, 1).replace("Synthetic title", "説明【HTTP://example.invalid/title】を読む。");
        let Page::Thread(page) = parse(read, &html).unwrap() else { panic!("thread") };
        assert_eq!(page.title.as_str(), "説明【[link]】を読む。");
        assert_eq!(page.original.text.as_str(), "先设为离线（[link]）再重试。");
        assert_eq!(page.replies[0].text.as_str(), "再開「[link]」を確認。 Then [link] now. [link]");
    }

    #[test]
    fn w52_qam_group_thread_requires_board_op_reply_and_page_bound() {
        let id=TopicId::new(42).unwrap();
        let r=Read::thread(id,1,en()).unwrap();
        let replies=(100..115).map(reply).collect::<Vec<_>>().join("");
        let html=thread(42,"Hello <b>world</b><script>fake identity</script> https://invalid.example/page",&replies,1,15,16);
        let Page::Thread(t)=parse(r,&html).unwrap() else { panic!("thread"); };
        assert_eq!(t.read.topic(),Some(id));
        assert_eq!(t.original.text.as_str(),"Hello world [link]");
        assert_eq!(t.original.author.as_str(),"Original author");
        assert_eq!(t.replies.len(),15);
        let next=t.next.unwrap();
        assert_eq!(next.url(),format!("{ROOT_URL}42/?ctp=2&l=english"));
        let last=thread(42,"Hello",&reply(115),16,16,16);
        let Page::Thread(t)=parse(next,&last).unwrap() else { panic!("thread"); };
        assert_eq!(t.replies.len(),1);assert!(t.next.is_none() && !t.has_more);
        assert_eq!(parse(r,&last).err(),Some(Failure::WrongPage));
        assert_eq!(parse(r,&html.replace("id=\"forum_op_42\"","id=\"forum_op_41\"")).err(),Some(Failure::WrongTopic));
        assert_eq!(parse(r,&html.replace("id=\"forum_op_42\"","title=\"id='forum_op_42'\"")).err(),Some(Failure::WrongTopic));
        assert_eq!(parse(r,&html.replace("forum_op_content_42","forum_op_content_48")).err(),Some(Failure::WrongTopic));
        assert_eq!(parse(r,&thread(42,"Hello",&format!("{}{}",reply(100),reply(100)),1,2,2)).err(),Some(Failure::InvalidMarkup));
        let no=thread(42,"Hello","",0,0,0);
        let Page::Thread(t)=parse(r,&no).unwrap() else { panic!("thread"); };
        assert!(t.replies.is_empty() && t.total_replies==0);
    }

    #[test]
    fn w52_qam_group_chrome_json_is_inert_and_bound_to_comment_container() {
        let r=Read::thread(TopicId::new(42).unwrap(),1,en()).unwrap();
        let cfg=r#"<script>$J( function() { InitializeCommentThread( "ForumTopic", "example", {"total_count":1,"start":0,"pagesize":15}); } );</script>"#;
        let html=format!("{}{}{}<div id=\"example_posts\" class=\"commentthread_comments\">{}</div>",crumb(),op(42,"Original"),cfg,reply(100));
        let Page::Thread(t)=parse(r,&html).unwrap() else { panic!("thread"); };
        assert_eq!(t.total_replies,1);
        assert!(parse(r,&html.replace("\"example\",","\"other\",")).is_err());
        assert_eq!(parse(r,&html.replace("\"start\":0","\"start\":0,\"start\":0")).err(),Some(Failure::InvalidMarkup));
        assert_eq!(parse(r,&html.replace("\"start\":0","\"start\":1")).err(),Some(Failure::WrongPage));
        let buried=format!("{}{}<div id=\"example_posts\" class=\"commentthread_comments\">{}</div>",crumb(),op(42,&format!("Original {cfg}")),reply(100));
        assert_eq!(parse(r,&buried).err(),Some(Failure::InvalidMarkup));
        let conflicting=format!("{html}{}",pager("commentthread_paging",1,2,2));
        assert_eq!(parse(r,&conflicting).err(),Some(Failure::WrongPage));
    }

    #[test]
    fn w52_qam_group_forged_structures_controls_and_limits_fail_closed() {
        let r=Read::root(en());
        let rows=list(1,1,1,&row(1,"Sample"));
        for false_chrome in [format!("<script>{}</script>",crumb()),format!("<!--{}-->",crumb()),
            format!("<div hidden>{}</div>",crumb()),format!("<template>{}</template>",crumb())] {
            assert_eq!(parse(r,&rows.replace(&crumb(),&false_chrome)).err(),Some(Failure::WrongBoard));
        }
        assert_eq!(parse(r,&rows.replace("Sample","&#1;")).err(),Some(Failure::InvalidMarkup));
        assert_eq!(parse(r,&rows.replace("Sample","&#8238;")).err(),Some(Failure::InvalidMarkup));
        assert_eq!(parse(r,&rows.replace("Sample",&"x".repeat(MAX_TITLE+1))).err(),Some(Failure::LimitExceeded));
        assert_eq!(parse(r,&"x".repeat(MAX_BODY_BYTES+1)).err(),Some(Failure::LimitExceeded));
        let excess=(1..=16).map(|id|row(id,"X")).collect::<Vec<_>>().join("");
        assert_eq!(parse(r,&list(1,15,16,&excess)).err(),Some(Failure::LimitExceeded));
        assert_eq!(parse(r,&rows.replace("data-gidforumtopic=\"1\"","data-gidforumtopic=\"1\" data-gidforumtopic=\"2\"")).err(),Some(Failure::InvalidMarkup));
        assert_eq!(parse(r,&rows.replace("class=\"forum_topics\"","class=\"forum_topics\" hidden")).err(),Some(Failure::InvalidMarkup));
        assert!(parse(r,&rows[..rows.len()-5]).is_err());
    }
}
