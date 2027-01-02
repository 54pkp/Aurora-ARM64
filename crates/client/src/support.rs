//! Steam Support (help.steampowered.com). It has no API, so your requests
//! and their messages are read from its pages with your signed-in session.

use std::sync::{Arc, Weak, atomic::{AtomicU64, Ordering}};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadTarget {
    List,
    Ticket(String),
}

/// The producer receives only a weak lease. It cannot keep a closed or
/// superseded presentation alive while work is queued or in flight.
#[derive(Clone, Debug)]
pub struct ReadRequest {
    owner: model::SteamId,
    epoch: u64,
    order: u64,
    target: ReadTarget,
    lease: Weak<()>,
}

pub struct ReadHandle {
    request: ReadRequest,
    _lease: Arc<()>,
}

impl ReadHandle {
    pub fn new(owner: model::SteamId, epoch: u64, target: ReadTarget) -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if owner == 0 || epoch == 0 || matches!(&target, ReadTarget::Ticket(id) if id.is_empty()) {
            return None;
        }
        let mut order = NEXT.load(Ordering::Relaxed);
        loop {
            match NEXT.compare_exchange_weak(order, order.checked_add(1)?, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(current) => order = current,
            }
        }
        let lease = Arc::new(());
        let request = ReadRequest { owner, epoch, order, target, lease: Arc::downgrade(&lease) };
        Some(Self { request, _lease: lease })
    }

    pub fn request(&self) -> &ReadRequest { &self.request }
}

#[derive(Clone, Debug)]
pub enum ReadResult {
    List(Result<Vec<model::SupportTicket>, String>),
    Ticket(Result<Vec<model::SupportMessage>, String>),
}

impl ReadRequest {
    pub fn target(&self) -> &ReadTarget { &self.target }

    pub fn same(&self, other: &Self) -> bool {
        (self.owner, self.epoch, self.order, &self.target)
            == (other.owner, other.epoch, other.order, &other.target)
            && Weak::ptr_eq(&self.lease, &other.lease)
    }

    pub(crate) fn live(&self) -> bool { self.lease.strong_count() != 0 }

    pub(crate) fn current(&self, owner: model::SteamId, epoch: u64) -> bool {
        (self.owner, self.epoch) == (owner, epoch) && self.live()
    }

    pub(crate) fn takes(&self, result: &ReadResult) -> bool {
        matches!((&self.target, result), (ReadTarget::List, ReadResult::List(_))
            | (ReadTarget::Ticket(_), ReadResult::Ticket(_)))
    }
}

/// List and detail retire separately; the detail page has a single current
/// conversation, not one independent mutable slot for every historical ID.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReadSlots {
    list: Option<(ReadRequest, bool)>,
    detail: Option<(ReadRequest, bool)>,
}

impl ReadSlots {
    fn slot(&self, read: &ReadRequest) -> &Option<(ReadRequest, bool)> {
        match read.target() {
            ReadTarget::List => &self.list,
            ReadTarget::Ticket(_) => &self.detail,
        }
    }

    fn slot_mut(&mut self, read: &ReadRequest) -> &mut Option<(ReadRequest, bool)> {
        match read.target() {
            ReadTarget::List => &mut self.list,
            ReadTarget::Ticket(_) => &mut self.detail,
        }
    }

    pub(crate) fn start(&mut self, read: &ReadRequest) {
        let slot = self.slot_mut(read);
        if slot.as_ref().is_none_or(|(current, _)| read.order > current.order) {
            *slot = Some((read.clone(), false));
        }
    }

    pub(crate) fn finish(&mut self, read: &ReadRequest, result: &ReadResult) -> bool {
        let Some((current, finished)) = self.slot_mut(read) else { return false; };
        if *finished || !current.same(read) || !read.takes(result) { return false; }
        *finished = true;
        true
    }

    pub(crate) fn finished(&self, read: &ReadRequest) -> bool {
        self.slot(read).as_ref().is_some_and(|(current, finished)| *finished && current.same(read))
    }
}

pub(crate) fn clean(s: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in s.chars() {
        match c {
            '<' => tag = true,
            '>' => tag = false,
            _ if !tag => out.push(c),
            _ => {}
        }
    }
    let out = out.replace("&amp;", "&").replace("&quot;", "\"").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&nbsp;", " ");
    out.split_whitespace().collect::<Vec<_>>().join(" ").replace('\u{FFFD}', "")
}

// These pages use the same element classes across locales. Match tokens on
// actual start tags, not occurrences of a class name in text or attributes.
#[derive(Clone, Copy)]
struct Tag<'a> {
    start: usize,
    end: usize,
    name: &'a str,
    attrs: &'a str,
    closing: bool,
}

impl<'a> Tag<'a> {
    fn is(self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }

    fn attr(self, wanted: &str) -> Option<&'a str> {
        let mut rest = self.attrs;
        loop {
            rest = rest.trim_start();
            if rest.is_empty() {
                return None;
            }
            let n = rest
                .find(|c: char| c.is_ascii_whitespace() || c == '=')
                .unwrap_or(rest.len());
            let (name, after_name) = rest.split_at(n);
            rest = after_name.trim_start();
            if let Some(value) = rest.strip_prefix('=') {
                rest = value.trim_start();
                let val;
                if let Some(q @ ('\'' | '"')) = rest.chars().next() {
                    let n = rest[1..].find(q)? + 1;
                    val = &rest[1..n];
                    rest = &rest[n + 1..];
                } else {
                    let n = rest
                        .find(|c: char| c.is_ascii_whitespace())
                        .unwrap_or(rest.len());
                    (val, rest) = rest.split_at(n);
                }
                if name.eq_ignore_ascii_case(wanted) {
                    return Some(val);
                }
            }
        }
    }

    fn has_class(self, class: &str) -> bool {
        self.attr("class")
            .is_some_and(|list| list.split_ascii_whitespace().any(|c| c == class))
    }
}

fn tags(html: &str) -> impl Iterator<Item = Tag<'_>> {
    let mut pos = 0;
    std::iter::from_fn(move || {
        loop {
            let start = pos + html[pos..].find('<')?;
            let rest = &html[start + 1..];
            if let Some(comment) = rest.strip_prefix("!--") {
                pos = start + 4 + comment.find("-->")? + 3;
                return Some(Tag {
                    start,
                    end: pos,
                    name: "",
                    attrs: "",
                    closing: false,
                });
            }
            let closing = rest.starts_with('/');
            let offset = start + 1 + usize::from(closing);
            pos = offset;
            let name = &html[offset..];
            if !name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
                continue;
            }
            let name_end = name
                .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
                .unwrap_or(name.len());
            let (name, attrs) = name.split_at(name_end);
            let mut quote = None;
            let end = attrs.bytes().position(|b| {
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else if matches!(b, b'\'' | b'"') {
                    quote = Some(b);
                } else if b == b'>' {
                    return true;
                }
                false
            })?;
            pos = offset + name_end + end + 1;
            let tag = Tag {
                start,
                end: pos,
                name,
                attrs: &attrs[..end],
                closing,
            };
            if !closing && (tag.is("script") || tag.is("style")) {
                // Raw-text contents are not markup, even if they contain fake tags.
                let raw = html[pos..].as_bytes();
                let n = name.len();
                let raw_end = raw.windows(n + 3).position(|w| {
                    w.starts_with(b"</")
                        && w[2..2 + n].eq_ignore_ascii_case(name.as_bytes())
                        && (w[2 + n] == b'>' || w[2 + n].is_ascii_whitespace())
                })?;
                pos += raw_end;
                pos += html[pos..].find('>')? + 1;
                return Some(Tag {
                    start,
                    end: pos,
                    name: "",
                    attrs: "",
                    closing: false,
                });
            }
            return Some(tag);
        }
    })
}

fn div_body<'a>(html: &'a str, open: Tag<'_>) -> Option<&'a str> {
    let tail = &html[open.end..];
    let mut depth = 1;
    for tag in tags(tail).filter(|tag| tag.is("div")) {
        if tag.closing {
            depth -= 1;
            if depth == 0 {
                return Some(&tail[..tag.start]);
            }
        } else {
            depth += 1;
        }
    }
    None
}

fn field_tag<'a>(html: &'a str, class: &str) -> Option<Tag<'a>> {
    tags(html).find(|tag| tag.is("div") && !tag.closing && tag.has_class(class))
}

fn field<'a>(html: &'a str, class: &str) -> Option<&'a str> {
    div_body(html, field_tag(html, class)?)
}

fn support_text(html: &str) -> String {
    let mut visible = String::new();
    let mut end = 0;
    for tag in tags(html) {
        visible.push_str(&html[end..tag.start]);
        end = tag.end;
    }
    visible.push_str(&html[end..]);
    let mut decoded = String::new();
    let mut rest = visible.as_str();
    while let Some((before, after)) = rest.split_once('&') {
        decoded.push_str(before);
        // Bound entity scanning and decode exactly once, including numeric
        // Unicode scalars. Leave unknown or invalid entities literal.
        let entity = after
            .bytes()
            .take(24)
            .position(|b| b == b';')
            .and_then(|n| {
                let name = &after[..n];
                let c = match name {
                    "amp" => '&',
                    "quot" => '"',
                    "apos" => '\'',
                    "lt" => '<',
                    "gt" => '>',
                    "nbsp" => ' ',
                    "eacute" => 'é',
                    "Eacute" => 'É',
                    "ntilde" => 'ñ',
                    "ouml" => 'ö',
                    "copy" => '©',
                    "reg" => '®',
                    "trade" => '™',
                    _ => {
                        let number = name.strip_prefix('#')?;
                        let scalar = if let Some(hex) = number.strip_prefix(['x', 'X']) {
                            u32::from_str_radix(hex, 16).ok()?
                        } else {
                            number.parse().ok()?
                        };
                        char::from_u32(scalar).filter(|c| *c != '\0')?
                    }
                };
                Some((c, n + 1))
            });
        if let Some((c, consumed)) = entity {
            decoded.push(c);
            rest = &after[consumed..];
        } else {
            decoded.push('&');
            rest = after;
        }
    }
    decoded.push_str(rest);
    decoded
        .replace('\u{FFFD}', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn parse_tickets(body: &str) -> Vec<model::SupportTicket> {
    let mut seen = std::collections::HashSet::new();
    let mut rows = tags(body)
        .filter(|tag| tag.is("a") && !tag.closing && tag.has_class("help_request_row"))
        .peekable();
    let mut tickets = Vec::new();
    while let Some(tag) = rows.next() {
        let Some(url) = tag.attr("href") else {
            continue;
        };
        let path = url.split(['?', '#']).next().unwrap_or_default();
        let id = path.rsplit('/').next().unwrap_or_default();
        if id.is_empty() || seen.contains(id) {
            continue;
        }
        let bound = rows.peek().map_or(body.len(), |next| next.start);
        let tail = &body[tag.end..bound];
        let Some(end) = tags(tail).find(|t| t.is("a") && t.closing) else {
            continue;
        };
        let row = &tail[..end.start];
        seen.insert(id);
        let text = |class| support_text(field(row, class).unwrap_or_default());
        tickets.push(model::SupportTicket {
            id: id.to_owned(),
            open: !tag.has_class("closed"),
            updated: text("date_created"),
            status: text("status"),
            title: text("help_request_name"),
            area: text("help_request_area"),
            icon: tags(row)
                .find(|t| t.is("img") && t.has_class("help_request_icon"))
                .and_then(|t| t.attr("src"))
                .map(String::from),
            url: url.to_owned(),
        });
    }
    tickets
}

/// The conversation on a support request's page, oldest first.
pub fn parse_messages(body: &str) -> Vec<model::SupportMessage> {
    let mut seen = std::collections::HashSet::new();
    let mut opens = tags(body)
        .filter(|tag| tag.is("div") && !tag.closing && tag.has_class("help_request_message"))
        .peekable();
    let mut messages = Vec::new();
    while let Some(tag) = opens.next() {
        // Stop at the next sibling message opener even if this one was
        // truncated. Never borrow missing fields from a different reply.
        let bound = opens.peek().map_or(body.len(), |next| next.start);
        let Some(block) = div_body(&body[..bound], tag) else {
            continue;
        };
        let Some(text) = field_tag(block, "help_request_text") else {
            continue;
        };
        // Author metadata must finish before the body starts. A class inside
        // the body is not a reply author, even if the actual header is absent.
        let Some(header) = field(&block[..text.start], "author_bar_text").map(support_text) else {
            continue;
        };
        let Some(html) = div_body(block, text) else {
            continue;
        };
        if header.is_empty() {
            continue;
        }
        if let Some(id) = tag.attr("id").filter(|s| !s.is_empty())
            && !seen.insert(id)
        {
            continue;
        }
        messages.push(model::SupportMessage {
            from_steam: tag.has_class("from_steam"),
            header,
            html: html.trim().to_owned(),
        });
    }
    messages
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_messages() {
        let page = r#"<div class="help_request_initial_body help_request_message"> <div class="help_request_author_bar"> <div class="author_bar_text"> <div class="help_request_author_avatar"></div> Message from you on Oct 7 @ 12:09pm | 4 weeks ago </div> <div style="clear: left;"></div> </div> <div class="help_request_text"> Please refund </div> </div> <div class="help_request_message from_steam"> <div class="help_request_author_bar"> <div class="author_bar_text"> Message from Steam Support on Oct 9 @ 2:43pm </div> <div style="clear: left;"></div> </div> <div class="help_request_text"> <b>Sorry</b> </div> </div> <div class="help_request_footerbox"><div>Reply</div></div>"#;
        let m = super::parse_messages(page);
        assert_eq!(m.len(), 2);
        assert!(!m[0].from_steam && m[1].from_steam);
        assert!(m[0].header.starts_with("Message from you"), "{}", m[0].header);
        assert_eq!(m[0].html, "Please refund");
        assert_eq!(m[1].html, "<b>Sorry</b>");
    }

    #[test]
    fn reads_requests() {
        let page = r#"<a class="help_request_row closed" href="https://help.steampowered.com/en/wizard/HelpRequest/HT-AAAA-BBBB">
            <div class="help_request_columns"><div class="col date_created">Oct 7</div><div class="col status">Closed</div>
            <div class="col message"><img class="help_request_icon" src="https://x/570.jpg">
            <div class="help_request_name ellipsis"> Refund Request - Accidentally purchased twice </div>
            <div class="help_request_area ellipsis"> Dota 2 </div></div></div></a>"#;
        let t = super::parse_tickets(page);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].id, "HT-AAAA-BBBB");
        assert_eq!(t[0].title, "Refund Request - Accidentally purchased twice");
        assert_eq!(t[0].area, "Dota 2");
        assert_eq!(t[0].status, "Closed");
        assert!(!t[0].open);
    }
    #[test]
    fn bounded_messages_keep_adjacent_authors_and_complete_bodies() {
        let page = r#"
            <div class="help_request_message"><div class="author_bar_text">Stale header</div></div>
            <!-- <div class="help_request_message from_steam"><div class="author_bar_text">Comment</div><div class="help_request_text">ignore</div></div> -->
            <div data-example="help_request_message" class="help_request_message_extra">
                <div class="author_bar_text">Unrelated</div><div class="help_request_text">ignore</div>
            </div>
            <div class='notice from_steam help_request_message' data-label="help_request_message > other">
                <div class='author_bar_text'><div class="help_request_author_avatar"></div>客服 &#x5C0F;&#29579; &amp; Caf&eacute;</div>
                <div class='help_request_text'>第一行
<div>Вторая строка</div>
終わり &amp; ok</div>
            </div>
            <div class="help_request_message">
              <div class="author_bar_text">本人 &amp;#王;</div>
              <div class="help_request_text"> </div>
            </div>
            <div class="help_request_message">
              <div class="help_request_text">No author</div>
            </div>
            <div class="author_bar_text">Outer decoration</div>
            <div class="help_request_message"><div class="author_bar_text">Truncated</div>
                <div class="help_request_text">must not be attached
            <div class="help_request_message"><div class="author_bar_text">Last</div><div class="help_request_text">help_request_message is just text</div></div>
        "#;

        let m = super::parse_messages(page);
        assert_eq!(m.len(), 3, "{m:?}");
        assert!(m[0].from_steam);
        assert_eq!(m[0].header, "客服 小王 & Café");
        assert_eq!(m[0].html, "第一行\n<div>Вторая строка</div>\n終わり &amp; ok");
        assert!(!m[1].from_steam);
        assert_eq!(m[1].header, "本人 &#王;");
        assert!(m[1].html.is_empty(), "a complete empty reply stays under its author");
        assert_eq!(m[2].header, "Last");
        assert_eq!(m[2].html, "help_request_message is just text");
    }

    #[test]
    fn repeated_pages_do_not_duplicate_rows_or_collapse_unidentified_replies() {
        let ticket_a = r#"<a href="https://help.steampowered.com/en/wizard/HelpRequest/HT-A-1?offset=0" class="closed help_request_row">
            <div class="help_request_name ellipsis">Solicitud &#241;</div></a>"#;
        let ticket_a_again = r#"<a class="help_request_row" href="https://help.steampowered.com/es/wizard/HelpRequest/HT-A-1#detail">
            <div class="help_request_name ellipsis">Twice</div></a>"#;
        let ticket_b = r#"<a class="help_request_row" href="https://help.steampowered.com/en/wizard/HelpRequest/HT-B-2">
            <div class="help_request_name ellipsis">Second</div></a>"#;
        let not_a_row = r#"<a class="help_request_row_hint" href="https://help.steampowered.com/en/wizard/HelpRequest/HT-C-3">Ignore</a>"#;
        let t = super::parse_tickets(&format!("{ticket_a}{not_a_row}{ticket_b}{ticket_a_again}{ticket_b}"));
        assert_eq!(t.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["HT-A-1", "HT-B-2"]);
        assert_eq!(t[0].title, "Solicitud ñ");
        assert!(!t[0].open && t[1].open);
        assert!(t[0].url.ends_with("?offset=0"));

        let identified = r#"<div id="reply-1" class="help_request_message"><div class="author_bar_text">author</div><div class="help_request_text">same</div></div>"#;
        let anonymous = r#"<div class="help_request_message"><div class="author_bar_text">author</div><div class="help_request_text">same</div></div>"#;
        let other = identified.replace("reply-1", "reply-2");
        let m = super::parse_messages(&format!("{identified}{anonymous}{other}{identified}{anonymous}"));
        assert_eq!(m.len(), 4, "dedup only an explicit message identity, not equal words: {m:?}");
        assert!(m.into_iter().all(|m| m.header == "author" && m.html == "same"));
    }

    #[test]
    fn unrelated_or_incomplete_content_cannot_form_a_reply() {
        let page = r#"<div class="help_request_message"><div class="author_bar_text">Valid but no body</div></div>
            <div class="help_request_text">Different part of the page</div>
            <div class="help_request_message"><div class="help_request_text"><div class="author_bar_text">Wrong scope</div></div></div>
            <script>const mock = '<div class="help_request_message"><div class="author_bar_text">Author</div><div class="help_request_text">Synthetic</div></div>';</script>
            <div class="help_request_message"><div class="author_bar_text">Truncated</div><div class="help_request_text">No closing tags"#;
        assert!(super::parse_messages(page).is_empty());
    }

    #[test]
    fn classic_multiline_reply_preserves_its_complete_html() {
        let page = r#"<div class="help_request_message from_steam">
            <div class="author_bar_text">客服</div><div style="clear: left;"></div>
            <div class="help_request_text"><div>第一行</div><br>Deuxième ligne</div>
        </div>"#;
        let m = super::parse_messages(page);
        assert_eq!(m.len(), 1);
        assert!(m[0].from_steam);
        assert_eq!(m[0].header, "客服");
        assert_eq!(m[0].html, "<div>第一行</div><br>Deuxième ligne");
    }

    #[test]
    fn duplicate_message_id_does_not_hide_an_equal_reply_with_another_id() {
        let msg = r#"<div class="help_request_message" id="reply-1"><div class="author_bar_text">author</div>
            <div style="clear: left;"></div><div class="help_request_text">same</div></div>"#;
        let again = msg.replace("reply-1", "reply-2");
        let parsed = super::parse_messages(&format!("{msg}{msg}{again}"));
        assert_eq!(parsed.len(), 2);
        assert!(parsed.into_iter().all(|m| m.header == "author" && m.html == "same"));
    }
}
