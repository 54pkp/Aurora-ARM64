//! Reading the feeds' HTML. Steam has no API for either, so this follows
//! the pages' classes and keeps going when a part is missing.
//!
//! Ported from upstream SteamInRust (PR #101 by madonchik123).

use super::{Feed, Post, PostKind};
use crate::hub::{decode, strip_tags};
use model::SteamId;

const BASE_ID: u64 = 76561197960265728;

/// The answer of `ajaxgetusernews`: JSON with the feed's HTML (one day) and
/// the link to the day before.
pub fn parse_activity(body: &str) -> Result<Feed, String> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|_| "Steam didn't send the activity feed".to_string())?;
    if v.get("success").and_then(|s| s.as_bool()) != Some(true) {
        return Err("Steam didn't send the activity feed".into());
    }
    // Read the exact query field. A timestamp named timestart is a different field.
    let next = v.get("next_request").and_then(|n| n.as_str()).and_then(|url| {
        let decoded = decode(url);
        let url = decoded.split('#').next()?;
        let query = url.split_once('?').map_or(url, |(_, query)| query);
        let mut starts = query.split('&').filter_map(|part| part.strip_prefix("start="));
        let start = starts.next()?.parse::<u64>().ok()?;
        (starts.next().is_none() && start != 0).then_some(start)
    }).unwrap_or(0);
    let html = v.get("blotter_html").and_then(|h| h.as_str()).unwrap_or_default();
    Ok(Feed { posts: parse_blotter(html), next })
}

/// The activity feed's HTML: days, each with a roll-up of small events
/// ("X and Y are now friends") and blocks for bigger ones (a review, a
/// shared file, a purchase, a status, an announcement).
pub fn parse_blotter(html: &str) -> Vec<Post> {
    let mut posts = Vec::new();
    for day in class_slices(html, "blotter_day") {
        let when = div_inner(day, "blotter_day_header_date").map(text).unwrap_or_default();
        for block in class_slices(day, "blotter_block") {
            if let Some(rollup) = div_inner(block, "blotter_daily_rollup") {
                for line in class_slices(rollup, "blotter_daily_rollup_line") {
                    posts.extend(rollup_line(line, &when));
                }
            } else {
                posts.extend(blotter_block(block, &when));
            }
        }
    }
    retain_distinct(&mut posts, Post::activity_record_identity);
    posts
}

fn rollup_line(line: &str, when: &str) -> Option<Post> {
    let span = between(line, "<span>", "</span>")?;
    let action = text(span);
    if action.is_empty() {
        return None;
    }
    let author = miniprofile(line);
    let author_name = between(span, "data-miniprofile=\"", "</a>").and_then(|s| s.split_once('>')).map(|(_, n)| text(n)).unwrap_or_default();
    let avatar = img_srcs(div_inner(line, "blotter_rollup_avatar").unwrap_or_default()).into_iter().find(|s| s.contains("avatars."));
    // Achievement icons come after the line, named in their `title`.
    let tail = line.split_once("</span>").map(|x| x.1).unwrap_or_default();
    let images: Vec<String> = img_srcs(tail).into_iter().filter(|s| !s.contains("avatars.")).collect();
    let names: Vec<String> = tail.split("<img").skip(1).filter_map(|t| attr(t.split('>').next().unwrap_or_default(), "title")).map(|t| t.trim().to_string()).collect();
    // Achievement icons only come with achievements: that tells them in any
    // language (the words are the reader's).
    let lower = action.to_lowercase();
    let kind = if images.iter().any(|s| s.contains("/images/apps/")) || span.contains("achievement") || lower.contains("achieved") || lower.contains("unlocked") {
        PostKind::Achievement
    } else if lower.contains("now owns") || lower.contains("purchased") {
        PostKind::Purchase
    } else {
        PostKind::Status
    };
    let url = links(span).into_iter().find(|l| l.contains("/app/") || l.contains("filedetails")).unwrap_or_default();
    // The opened roll-up element can carry its authoritative AppID.
    // Keep an actual AppID when the localized text has no app link.
    let app_id = attr(line.split('>').next().unwrap_or_default(), "data-appid")
        .and_then(|id| id.parse().ok()).filter(|id| *id != 0).unwrap_or_else(|| app_link(span));
    let names = names.join("\n\n");
    // "+18": more achievements than the icons shown.
    let more = div_inner(tail, "rollup_plus").map(|m| first_number(&text(m))).unwrap_or(0);
    // The game's name, from its link.
    let game = span.split("<a ").skip(1).find(|a| a.contains("/app/")).and_then(|a| between(a, ">", "</a>")).map(text).unwrap_or_default();
    Some(Post { kind, author, author_name, avatar, app_id, game, action, text: names, images, url, more, when: when.to_string(), ..Default::default() })
}

fn blotter_block(block: &str, when: &str) -> Option<Post> {
    let (outer, block) = block.split_once('>')?;
    let class = between(block, "class=\"", "\"")?.split_whitespace().next()?.to_string();
    let mut p = Post { when: when.to_string(), ..Default::default() };
    let head = block.split('>').next().unwrap_or_default();
    // The block opener and its typed child may both contain source metadata.
    // Only use explicit IDs; a day header or pagination cursor is not an app.
    p.app_id = attr(outer, "data-appid").or_else(|| attr(head, "data-appid"))
        .and_then(|a| a.parse().ok()).unwrap_or(0);
    if let Some(author) = div_inner(block, "blotter_author_block") {
        p.author = miniprofile(author);
        if p.author == 0 {
            p.author = profile_id(author);
        }
        p.avatar = img_srcs(author).into_iter().find(|s| s.contains("avatars."));
        // The author's name, then what they did ("reviewed <game>").
        // A decorative game tile can occur between author/action fragments.
        // Exclude only its element, not the preceding part of the action.
        let header = without_feed_element(author, "blotter_avatar_holder");
        let rest = without_feed_element(&header, "blotter_userstatus_game");
        p.author_name = links_text(&rest).into_iter().next().unwrap_or_default();
        let all = text(&rest);
        p.action = all.strip_prefix(p.author_name.as_str()).unwrap_or(&all).trim().to_string();
        if p.app_id == 0 {
            p.app_id = app_link(author);
        }
    }
    p.kind = match class.as_str() {
        "blotter_gamepurchase" => PostKind::Purchase,
        "blotter_recommendation" => PostKind::Review,
        "blotter_userstatus" if block.contains("blotter_group_announcement") => PostKind::Announcement,
        "blotter_userstatus" => PostKind::Status,
        "blotter_workshopitempublished" => {
            let kind = classes_of(block, "blotter_workshopitem");
            if block.contains("blotter_webguide") || kind.iter().any(|k| k.contains("guide")) {
                PostKind::Guide
            } else if kind.iter().any(|k| k == "artwork") {
                PostKind::Artwork
            } else if kind.iter().any(|k| k == "screenshot") {
                PostKind::Screenshot
            } else if kind.iter().any(|k| k == "video") {
                PostKind::Video
            } else {
                PostKind::Workshop
            }
        }
        c if c.contains("achievement") => PostKind::Achievement,
        c if c.contains("screenshot") => PostKind::Screenshot,
        _ => PostKind::Other,
    };
    match p.kind {
        PostKind::Purchase => {
            if let Some(c) = div_inner(block, "blotter_gamepurchase_content") {
                p.images = img_srcs(c);
                p.text = between(c, "class=\"blotter_gamepurchase_text\">", "<").map(text).unwrap_or_default();
                p.url = links(c).into_iter().next().unwrap_or_default();
                if p.app_id == 0 {
                    p.app_id = between(c, "data-appid=\"", "\"").and_then(|a| a.parse().ok()).unwrap_or(0);
                }
            }
        }
        PostKind::Review => {
            if let Some(c) = div_inner(block, "blotter_recommendation_content") {
                review_fields(&mut p, c);
            }
        }
        PostKind::Announcement => {
            let head = div_inner(block, "blotter_group_announcement_header_text").unwrap_or_default();
            p.game = links_text(head).into_iter().next().unwrap_or_default();
            p.author_name = p.game.clone();
            p.avatar = img_srcs(div_inner(block, "blotter_group_announcement_header_ogg").unwrap_or_default()).into_iter().next();
            if p.app_id == 0 {
                p.app_id = app_link(head);
            }
            if let Some(h) = div_inner(block, "blotter_group_announcement_headline") {
                p.title = text(h);
                p.url = links(h).into_iter().next().unwrap_or_default();
            }
            if let Some(body) = div_inner(block, "group_announcement_auto_collapse") {
                p.images = img_srcs(body).into_iter().take(1).collect();
                p.text = shorten(&text_lines(body), 600);
            }
        }
        PostKind::Status => {
            p.text = div_inner(block, "blotter_userstatus_content").map(text_lines).unwrap_or_default();
            // A quoted record can carry its own controls. Read the link and
            // count only from the unique control after this status's own body,
            // before its closing tag. An unproven count stays unknown.
            let status = div_inner(block, "blotter_userstatus").unwrap_or_default();
            let tail = if find_class(status, "blotter_userstatus_content").is_some() {
                after_div(status, "blotter_userstatus_content")
            } else {
                ""
            };
            let threads = class_slices(tail, "blotter_comment_thread");
            let own_control = if threads.len() == 1 {
                div_inner(tail, "blotter_comment_thread").and_then(|thread| {
                    let class = "blotter_viewallcomments_container";
                    (class_slices(thread, class).len() == 1)
                        .then(|| div_inner(thread, class))
                        .flatten()
                })
            } else {
                None
            };
            let source = if threads.is_empty() {
                div_inner(status, "blotter_author_block")
            } else {
                own_control
            };
            p.url = source.and_then(unique_status_link).unwrap_or_default();
            p.set_comment_count(own_control.and_then(comment_control_count));
            p.set_like_count(status_like_count(status));
            // Keep an independent source witness only for the sole comment
            // control after this status's own body, never the header fallback
            // or a mimic inside user text. Do not grant authority from display metadata.
            p.status_thread_source = (|| {
                let status = div_inner(block, "blotter_userstatus")?;
                if class_slices(status, "blotter_author_block").len() != 1
                    || class_slices(status, "blotter_userstatus_content").len() != 1
                    || class_slices(status, "blotter_comment_thread").len() != 1
                {
                    return None;
                }
                let author = div_inner(status, "blotter_author_block")?;
                let mut accounts = author.split("data-miniprofile=\"").skip(1).map(|s| {
                    let account = super::positive_id(s.split_once('"')?.0)?;
                    u32::try_from(account).ok()
                });
                let account = accounts.next()??;
                if accounts.any(|id| id != Some(account))
                    || model::account_to_steam_id(account) != p.author
                {
                    return None;
                }
                let tail = after_div(status, "blotter_userstatus_content");
                let thread = div_inner(tail, "blotter_comment_thread")?;
                if class_slices(thread, "blotter_viewallcomments_container").len() != 1 {
                    return None;
                }
                let control = div_inner(thread, "blotter_viewallcomments_container")?;
                let mut anchors = control.split("<a ").skip(1);
                let tag = anchors.next()?.split_once('>')?.0;
                let href_count = tag.match_indices("href=\"")
                    .filter(|(at, _)| *at == 0 || tag[..*at].ends_with(char::is_whitespace))
                    .count();
                if anchors.next().is_some() || href_count != 1 {
                    return None;
                }
                super::StatusThreadSource::from_control(p.author, p.app_id, &attr(tag, "href")?)
            })();
        }
        _ => {
            let item = div_inner(block, "blotter_workshopitem").or_else(|| div_inner(block, "blotter_screenshot")).unwrap_or(block);
            p.images = img_srcs(item).into_iter().filter(|s| !s.contains("avatars.") && !s.contains("community_assets")).collect();
            p.title = div_inner(item, "blotter_workshopitem_title").map(text).unwrap_or_default();
            p.text = div_inner(item, "blotter_workshopitem_description").map(text_lines).unwrap_or_default();
            p.file_id = between(item, "data-publishedfileid=\"", "\"").and_then(|a| a.parse().ok()).unwrap_or(0);
            p.url = links(item).into_iter().find(|l| l.contains("filedetails")).unwrap_or_default();
        }
    }
    // The review's helpful count is a different control from the activity
    // post's own social reactions. Never replace a reported review zero with
    // a later voters label, nor invent one vote from a name-only label.
    if !matches!(p.kind, PostKind::Review | PostKind::Status) {
        p.set_like_count(blotter_like_count(block));
    }
    if p.kind != PostKind::Status {
        p.set_comment_count(blotter_comment_count(block));
    }
    (!p.action.is_empty() || !p.title.is_empty() || !p.text.is_empty() || !p.images.is_empty()).then_some(p)
}

/// A review card's parts (a review in the feed, or on the community home).
fn review_fields(p: &mut Post, c: &str) {
    if let Some(t) = div_inner(c, "title") {
        let title = text(t).to_lowercase();
        if !title.is_empty() {
            let negative = ["not ", "不推荐", "不推薦", "no recomendado", "non recommandé",
                            "не рекомендую", "nicht empfohlen"];
            p.recommended = Some(!negative.iter().any(|prefix| title.starts_with(*prefix)));
        }
    }
    if c.to_ascii_lowercase().contains("icon_thumbsdown") {
        p.recommended = Some(false);
    }
    p.hours = div_inner(c, "hours").map(text).unwrap_or_default();
    if let Some(body) = div_inner(c, "apphub_CardTextContent") {
        let body = match div_inner(body, "date_posted") {
            Some(d) => {
                p.when = text(d);
                after_div(body, "date_posted")
            }
            None => body,
        };
        p.text = text_lines(body);
    }
    if let Some(h) = div_inner(c, "found_helpful") {
        // "579 people found this review helpful<br>6 people found this review funny"
        let h = h.split("<div").next().unwrap_or_default().replace("<br/>", "<br>").replace("<br />", "<br>");
        let mut helpful = None;
        let mut helpful_conflict = false;
        for line in h.split("<br>") {
            let line = text(line);
            if line.contains("funny") {
                p.funny = first_number(&line);
            } else if line.ends_with("found this review helpful") {
                let reported = leading_labeled_count(&line, &[
                    " people found this review helpful",
                    " person found this review helpful",
                ]);
                // A duplicated or malformed count is not a coherent receipt.
                if reported.is_none() || helpful.is_some_and(|old| Some(old) != reported) {
                    helpful_conflict = true;
                } else {
                    helpful = reported;
                }
            }
        }
        p.set_like_count(if helpful_conflict { None } else { helpful });
    }
    if p.url.is_empty() {
        p.url = links(c).into_iter().find(|l| l.contains("/recommended/")).unwrap_or_default();
    }
}

/// Steam's community-wide feed (`allcontenthome`): cards of screenshots,
/// artwork, videos, broadcasts, Workshop items, guides and reviews.
pub fn parse_explore(html: &str) -> Vec<Post> {
    let mut posts: Vec<_> = class_slices(html, "apphub_Card").into_iter()
        .filter_map(explore_card).collect();
    retain_distinct(&mut posts, Post::community_record_identity);
    posts
}

fn explore_card(card: &str) -> Option<Post> {
    let mut p = Post::default();
    let head = card.split('>').next().unwrap_or_default();
    p.url = attr(head, "data-modal-content-url").filter(|u| u.starts_with("https://")).unwrap_or_default();
    p.file_id = attr(card, "data-publishedfileid").and_then(|a| a.parse().ok()).unwrap_or(0);
    p.app_id = attr(card, "data-appid").and_then(|a| a.parse().ok()).unwrap_or(0);
    if let Some(name) = div_inner(card, "apphub_CardContentAppName") {
        p.game = text(name);
        if p.app_id == 0 {
            p.app_id = app_link(name);
        }
    }
    let label = div_inner(card, "apphub_CardContentType").map(text).unwrap_or_default();
    let parts = label.rsplit_once('：').or_else(|| label.rsplit_once(": "));
    if let Some((game, _)) = parts {
        if p.game.is_empty() {
            p.game = game.trim().to_string();
        }
    }
    // The kind from the card's markup: Steam writes the label in the
    // reader's language. Screenshots and artwork look the same; the label
    // tells them apart in English, Steam's file details in any language.
    let kind = parts.map_or(label.as_str(), |(_, k)| k).trim().to_lowercase();
    let classes = attr(head, "class").unwrap_or_default();
    let has_class = |c: &str| classes.split_whitespace().any(|x| x == c);
    p.kind = if has_class("Announcement_Card") || card.contains("apphub_CardContentNewsTitle") {
        PostKind::Announcement
    } else if card.contains("apphub_CardContentDiscussionTitle") {
        PostKind::Discussion
    } else if card.contains("apphub_UserReviewCardContent") {
        PostKind::Review
    } else if has_class("Broadcast_Card") {
        PostKind::Broadcast
    } else if card.contains("apphub_CardContentGuideTitle") || classes_of(card, "apphub_CardContentType").iter().any(|c| c == "guide") {
        PostKind::Guide
    } else if card.contains("apphub_CardContentPlayVideoIcon") {
        PostKind::Video
    } else if classes_of(card, "apphub_CardBG").iter().any(|c| c == "workshop") {
        PostKind::Workshop
    } else if kind.contains("artwork") || matches!(kind.as_str(), "艺术作品" | "藝術作品") {
        PostKind::Artwork
    } else if card.contains("apphub_CardContentPreviewImage") {
        PostKind::Screenshot
    } else if has_class("ugc") {
        PostKind::Workshop
    } else {
        PostKind::Other
    };
    let preview = tag_of(card, "apphub_CardContentPreviewImage").or_else(|| tag_of(card, "apphub_CardContentGuideImage")).and_then(|t| attr(t, "src"));
    p.images = preview.into_iter().filter(|s| s.starts_with("https://")).collect();
    // The author (Steam shows one on some cards only).
    if let Some(block) = div_inner(card, "apphub_CardContentAuthorBlock") {
        p.author = miniprofile(block);
        if p.author == 0 {
            p.author = profile_id(block);
        }
        p.author_name = div_inner(block, "apphub_CardContentAuthorName").map(text).unwrap_or_default();
        p.avatar = img_srcs(block).into_iter().find(|s| s.contains("avatars."));
    }
    match p.kind {
        PostKind::Announcement => {
            p.title = div_inner(card, "apphub_CardContentNewsTitle").map(text).unwrap_or_default();
            p.when = div_inner(card, "apphub_CardContentNewsDate").map(text).unwrap_or_default();
            if p.app_id == 0 {
                // Steam quotes this one with single quotes.
                let id = attr(head, "data-partner-event-appid").or_else(|| between(head, "data-partner-event-appid='", "'").map(String::from));
                p.app_id = id.and_then(|a| a.parse().ok()).unwrap_or(0);
            }
            if let Some(body) = div_inner(card, "apphub_CardTextContent") {
                if let Some(image) = img_srcs(body).into_iter().next() {
                    p.images = vec![image];
                }
                p.text = shorten(&text_lines(body), 600);
            }
        }
        PostKind::Discussion => {
            p.title = div_inner(card, "apphub_CardContentDiscussionTitle").map(text).unwrap_or_default();
            p.text = div_inner(card, "apphub_CardTextContent").map(text_lines).map(|t| shorten(&t, 600)).unwrap_or_default();
            // Which forum it's in, where a friend's post says what they did.
            p.action = div_inner(card, "apphub_CardContentDiscussionType").map(text).unwrap_or_default();
            if let Some(block) = div_inner(card, "apphub_CardContentDiscussionAuthorBlock") {
                p.author = miniprofile(block);
                if p.author == 0 {
                    p.author = profile_id(block);
                }
                p.author_name = div_inner(block, "apphub_CardContentAuthorName").map(text).unwrap_or_default();
                p.avatar = img_srcs(block).into_iter().find(|s| s.contains("avatars."));
                p.when = div_inner(block, "apphub_CardContentDiscussionDate").map(text).unwrap_or_default();
            }
        }
        PostKind::Review => {
            review_fields(&mut p, card);
            if p.author == 0 {
                p.author = profile_id(&format!("href=\"{}\"", p.url));
            }
        }
        PostKind::Guide => {
            p.title = div_inner(card, "apphub_CardContentGuideTitle").map(text).unwrap_or_default();
            p.text = div_inner(card, "apphub_CardContentGuideDesc").map(text).unwrap_or_default();
        }
        PostKind::Broadcast => {
            p.live = true;
            p.views = div_inner(card, "apphub_CardContentViewers").map(|v| first_number(&text(v))).unwrap_or(0);
            p.title = div_inner(card, "apphub_CardContentTitle").map(text).unwrap_or_default();
            if p.url.is_empty() {
                p.url = links(card).into_iter().find(|l| l.contains("/broadcast/")).unwrap_or_default();
            }
        }
        _ => p.title = div_inner(card, "apphub_CardContentTitle").map(text).unwrap_or_default(),
    }
    if p.kind != PostKind::Review {
        // Only the actual rate-up control reports positive votes. A
        // starRating count (including localized wording) counts ratings,
        // not likes; a zero in either source must never be guessed.
        let rating_classes = classes_of(card, "apphub_CardRating");
        let count = if rating_classes.iter().any(|c| c == "rateUp")
            && !rating_classes.iter().any(|c| c == "starRating")
        {
            div_inner(card, "apphub_CardRating").and_then(|r| exact_comment_number(&text(r)))
        } else {
            None
        };
        p.set_like_count(count);
    }
    p.set_comment_count(div_inner(card, "apphub_CardCommentCount").and_then(|c| exact_comment_number(&text(c))));
    // Never a card with nothing in it.
    let something = !p.title.is_empty() || !p.text.is_empty() || !p.images.is_empty();
    (something && (!p.url.is_empty() || !p.images.is_empty())).then_some(p)
}

// ---------- small HTML helpers ----------

// Keep source order and each complete opening tag, including attributes
// preceding the class name. Bound a malformed record by its next same-level
// marker, as the old split did, without matching class-name substrings.
fn class_slices<'a>(html: &'a str, class: &str) -> Vec<&'a str> {
    let mut starts = Vec::new();
    let mut from = 0;
    while let Some((open, _, body)) = find_class(&html[from..], class) {
        starts.push(from + open);
        from += body;
        if from >= html.len() { break; }
    }
    starts.iter().enumerate().map(|(i, &start)| {
        let end = starts.get(i + 1).copied().unwrap_or(html.len());
        &html[start..end]
    }).collect()
}

fn retain_distinct(posts: &mut Vec<Post>, identity: impl Fn(&Post) -> Option<super::RecordIdentity>) {
    let mut seen = std::collections::HashSet::new();
    // First source occurrence wins; never sort by localized display time or
    // turn unknown identity into an artificial shared empty key.
    posts.retain(|post| identity(post).is_none_or(|key| seen.insert(key)));
}

fn unique_status_link(html: &str) -> Option<String> {
    let mut candidates = links(html).into_iter().filter(|l| l.contains("/status/"));
    let first = candidates.next()?;
    candidates.all(|link| link == first).then_some(first)
}

fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let a = s.find(start)? + start.len();
    let b = s[a..].find(end)? + a;
    Some(&s[a..b])
}

/// An attribute's value (whole names only: `src` doesn't match `data-src`).
fn attr(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let mut from = 0;
    while let Some(i) = tag[from..].find(&needle).map(|i| i + from) {
        if i == 0 || tag[..i].ends_with(|c: char| c.is_whitespace()) {
            return between(&tag[i..], &needle, "\"").map(decode);
        }
        from = i + needle.len();
    }
    None
}

/// Position of the first element with this class: (start of the `<tag`,
/// the tag's name, end of its opening tag).
fn find_class(html: &str, class: &str) -> Option<(usize, String, usize)> {
    let mut from = 0;
    loop {
        let attr_start = html[from..].find("class=\"").map(|i| i + from)?;
        let i = attr_start + 7;
        let end = html[i..].find('"')? + i;
        from = end;
        if (attr_start != 0 && !html[..attr_start].ends_with(char::is_whitespace))
            || !html[i..end].split_whitespace().any(|c| c == class) {
            continue;
        }
        let open = html[..i].rfind('<')?;
        let tag = html[open + 1..].split(|c: char| c.is_whitespace() || c == '>').next()?.to_string();
        let body = html[end..].find('>')? + end + 1;
        return Some((open, tag, body));
    }
}

/// The opening tag of the first element with this class.
fn tag_of<'a>(html: &'a str, class: &str) -> Option<&'a str> {
    let (open, _, body) = find_class(html, class)?;
    Some(&html[open..body])
}

/// The inside of the first element with this class (nested ones matched).
fn div_inner<'a>(html: &'a str, class: &str) -> Option<&'a str> {
    let (_, tag, start) = find_class(html, class)?;
    let end = close_of(html, &tag, start);
    Some(&html[start..end])
}

/// What comes after the first element with this class.
fn after_div<'a>(html: &'a str, class: &str) -> &'a str {
    let Some((_, tag, start)) = find_class(html, class) else { return html };
    let end = close_of(html, &tag, start);
    let rest = &html[end..];
    rest.split_once('>').map(|x| x.1).unwrap_or(rest)
}

/// Where the element opened before `start` closes.
fn close_of(html: &str, tag: &str, start: usize) -> usize {
    let (o, c) = (format!("<{tag}"), format!("</{tag}"));
    let mut depth = 1;
    let mut pos = start;
    loop {
        let next_o = html[pos..].find(&o).map(|x| x + pos);
        let Some(b) = html[pos..].find(&c).map(|x| x + pos) else { return html.len() };
        match next_o {
            Some(a) if a < b => {
                depth += 1;
                pos = a + o.len();
            }
            _ => {
                depth -= 1;
                if depth == 0 {
                    return b;
                }
                pos = b + c.len();
            }
        }
    }
}

/// The classes of the first element whose class list has `class`.
fn classes_of(html: &str, class: &str) -> Vec<String> {
    let Some((open, _, body)) = find_class(html, class) else { return Vec::new() };
    attr(&html[open..body], "class").unwrap_or_default().split_whitespace().map(String::from).collect()
}

fn text(html: &str) -> String {
    strip_tags(html).trim().to_string()
}

/// Text keeping its line breaks.
fn text_lines(html: &str) -> String {
    let mut s = html.to_string();
    for br in ["<br>", "<br/>", "<br />", "</p>", "</div>"] {
        s = s.replace(br, "\n");
    }
    let decoded = s.split('\n').map(strip_tags).collect::<Vec<_>>().join("\n");
    // Preserve the same two-newline bound in one pass, instead of repeatedly
    // copying the entire rich text body for every long newline run.
    let mut out = String::with_capacity(decoded.len());
    let mut run = 0;
    for ch in decoded.chars() {
        if ch == '\n' {
            if run < 2 { out.push(ch); }
            run = (run + 1).min(2);
        } else {
            run = 0;
            out.push(ch);
        }
    }
    out.trim().to_string()
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max).collect();
    format!("{}…", cut.trim_end())
}

/// Pictures in a piece of HTML (`src`, else the first of `srcset`), leaving
/// out emoticons. Only https links.
fn img_srcs(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in html.split("<img").skip(1) {
        let tag = part.split('>').next().unwrap_or_default();
        if tag.contains("class=\"emoticon\"") {
            continue;
        }
        let src = attr(tag, "src").or_else(|| attr(tag, "srcset").map(|s| s.split_whitespace().next().unwrap_or_default().to_string()));
        if let Some(s) = src.filter(|s| s.starts_with("https://")) {
            out.push(s);
        }
    }
    out
}

fn links(html: &str) -> Vec<String> {
    html.split("href=\"").skip(1).filter_map(|p| p.split('"').next()).filter(|l| l.starts_with("https://")).map(decode).collect()
}

fn links_text(html: &str) -> Vec<String> {
    html.split("<a ").skip(1).filter_map(|p| between(p, ">", "</a>")).map(text).filter(|s| !s.is_empty()).collect()
}

/// The game of the first `/app/<id>` link.
fn app_link(html: &str) -> model::AppId {
    links(html).iter().find_map(|l| l.split("/app/").nth(1)?.split(['/', '?']).next()?.parse().ok()).unwrap_or(0)
}

/// The SteamID of the first `data-miniprofile` (an account id).
fn miniprofile(html: &str) -> SteamId {
    between(html, "data-miniprofile=\"", "\"").and_then(|a| a.parse::<u64>().ok()).filter(|a| *a > 0 && *a < BASE_ID).map(|a| a + BASE_ID).unwrap_or(0)
}

/// The SteamID of the first `/profiles/<id>` link.
fn profile_id(html: &str) -> SteamId {
    links(html).iter().find_map(|l| l.split("/profiles/").nth(1)?.split(['/', '?']).next()?.parse().ok()).unwrap_or(0)
}

/// Activity voter summaries may list names instead of a full count. Accept
/// only a dedicated count label with an exact integer; a person's name can
/// contain digits and never proves the aggregate count.
fn blotter_like_count(block: &str) -> Option<u32> {
    let control = div_inner(block, "blotter_control_container")?;
    let labels = div_inner(control, "blotter_voters_names")?;
    leading_labeled_count(&text(labels), &[" people rated this up", " person rated this up"])
}

/// A status can embed another card's vote summary in its body, or a quoted
/// reply in its comment thread. Only an unambiguous own control after the
/// complete status body is evidence. No body, no complete boundary, or
/// multiple controls/labels means the count is unknown (including zero).
fn status_like_count(status: &str) -> Option<u32> {
    let (_, tag, start) = find_class(status, "blotter_userstatus_content")?;
    let close = close_of(status, &tag, start);
    let tail = status.get(close..)?.strip_prefix(&format!("</{tag}>"))?;
    // Remove complete comment-thread regions, not just their headers. A
    // rendered reply or a quote inside it cannot authorize the status count.
    // Walk remaining slices once; malformed regions fail closed.
    let mut own = String::with_capacity(tail.len());
    let mut remaining = tail;
    while let Some((open, tag, start)) = find_class(remaining, "blotter_comment_thread") {
        own.push_str(&remaining[..open]);
        own.push(' ');
        let close = close_of(remaining, &tag, start);
        remaining = remaining.get(close..)?.strip_prefix(&format!("</{tag}>"))?;
    }
    own.push_str(remaining);
    if find_class(&own, "blotter_userstatus_content").is_some()
        || find_class(&own, "blotter_userstatus").is_some()
        || class_slices(&own, "blotter_control_container").len() != 1 {
        return None;
    }
    let (_, tag, start) = find_class(&own, "blotter_control_container")?;
    let close = close_of(&own, &tag, start);
    own.get(close..)?.strip_prefix(&format!("</{tag}>"))?;
    let control = own.get(start..close)?;
    if class_slices(control, "blotter_voters_names").len() != 1 {
        return None;
    }
    // Preserve the existing exact integer/label semantics, in particular an
    // explicitly reported zero and the distinction from a name-only label.
    let (_, tag, start) = find_class(control, "blotter_voters_names")?;
    let close = close_of(control, &tag, start);
    control.get(close..)?.strip_prefix(&format!("</{tag}>"))?;
    leading_labeled_count(&text(control.get(start..close)?), &[" people rated this up", " person rated this up"])
}

fn leading_labeled_count(label: &str, suffixes: &[&str]) -> Option<u32> {
    let number = suffixes.iter().find_map(|suffix| label.strip_suffix(*suffix))?;
    exact_comment_number(number.trim())
}

// Use only the dedicated source control, never the body's text or a partial
// list of rendered replies as a proxy for the count.
fn blotter_comment_count(block: &str) -> Option<u32> {
    let thread = div_inner(block, "blotter_comment_thread")?;
    comment_control_count(div_inner(thread, "blotter_viewallcomments_container")?)
}

fn comment_control_count(control: &str) -> Option<u32> {
    let mut labels = links_text(control).into_iter();
    let label = labels.next()?;
    if labels.next().is_some() {
        return None;
    }

    // The link's role is structural and its wording can be localized. Only
    // accept a complete integer, not a range, decimal, compact or signed count.
    let (start, _) = label.char_indices().find(|&(_, c)| comment_digit(c).is_some())?;
    let (last, digit) = label.char_indices().rev().find(|&(_, c)| comment_digit(c).is_some())?;
    let end = last + digit.len_utf8();
    let before = &label[..start];
    let after = &label[end..];
    let label_text = |s: &str| s.chars().all(|c| {
        c.is_alphabetic() || c.is_whitespace()
            || matches!(c, '(' | ')' | ':' | '\'' | '\u{2019}' | '\u{ff08}' | '\u{ff09}' | '\u{ff1a}')
    });
    let suffix = after.trim_start();
    let first_word = suffix.split(|c: char| !c.is_alphabetic()).next().unwrap_or_default();
    let scaled = [
        "k", "m", "b", "thousand", "million", "millions", "billion", "billions", "mil",
        "mille", "mill\u{f3}n", "millones", "\u{442}\u{44b}\u{441}", "\u{43c}\u{43b}\u{43d}",
        "\u{43c}\u{43b}\u{440}\u{434}",
    ];
    if !label_text(before)
        || !label_text(after)
        || after.starts_with(|c: char| c.is_ascii_alphabetic())
        || scaled.iter().any(|unit| first_word.eq_ignore_ascii_case(unit))
        || suffix.starts_with(['\u{5343}', '\u{4e07}', '\u{842c}', '\u{4ebf}', '\u{5104}'])
    {
        return None;
    }
    exact_comment_number(&label[start..end])
}

fn comment_digit(c: char) -> Option<u32> {
    match c {
        '0'..='9' => Some(c as u32 - '0' as u32),
        '\u{ff10}'..='\u{ff19}' => Some(c as u32 - 0xff10),
        _ => None,
    }
}

/// Accept a plain integer or consistently grouped thousands. Overflow and
/// malformed groups are unknown; never truncate or convert them to zero.
fn exact_comment_number(number: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut digits = 0;
    let mut group = 0;
    let mut separator = None;
    for c in number.chars() {
        if let Some(digit) = comment_digit(c) {
            digits += 1;
            group += 1;
            if digits > 10 {
                return None;
            }
            value = value.checked_mul(10)?.checked_add(digit)?;
            continue;
        }
        let c = match c {
            ',' | '\u{ff0c}' => ',',
            '.' | '\u{ff0e}' => '.',
            ' ' | '\u{a0}' | '\u{2009}' | '\u{202f}' => ' ',
            _ => return None,
        };
        match separator {
            None if (1..=3).contains(&group) => separator = Some(c),
            Some(previous) if previous == c && group == 3 => {}
            _ => return None,
        }
        group = 0;
    }
    (group != 0 && (separator.is_none() || group == 3)).then_some(value)
}

fn without_feed_element<'a>(html: &'a str, class: &str) -> std::borrow::Cow<'a, str> {
    let Some((open, tag, start)) = find_class(html, class) else { return html.into() };
    let close = close_of(html, &tag, start);
    let Some((_, rest)) = html[close..].split_once('>') else { return html.into() };
    format!("{} {rest}", &html[..open]).into()
}

fn first_number(s: &str) -> u32 {
    let digits: String = s.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit() || *c == ',' || *c == '.' || *c == '\u{a0}').filter(|c| c.is_ascii_digit()).collect();
    digits.parse().unwrap_or(0)
}

#[cfg(test)]
mod tests;

#[test]
fn exact_activity_cursor_and_localized_review() {
    let feed = parse_activity(r#"{"success":true,"next_request":"?timestart=99&amp;start=52#start=1"}"#).unwrap();
    assert_eq!(feed.next, 52);
    let mut review = Post::default();
    review_fields(&mut review, r#"<div class="title">不推荐</div>"#);
    assert_eq!(review.recommended, Some(false));
}

#[test]
fn localized_cards_keep_distinct_images_even_without_ids() {
    let card = r#"<div class="apphub_Card"><div class="apphub_CardContentType">游戏：艺术作品</div>
        <img class="apphub_CardContentPreviewImage" src="https://example.invalid/a.jpg"></div>"#;
    let rows = parse_explore(&format!("{card}{}", card.replace("a.jpg", "b.jpg")));
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].kind, PostKind::Artwork);
    assert_eq!(rows[0].game, "游戏");
    assert_ne!(rows[0].images, rows[1].images);
}

#[test]
fn same_rollup_source_keeps_distinct_real_day_and_app() {
    let line = r#" data-appid="42"><span><a data-miniprofile="12">Friend</a> visited <a href="https://example.invalid/app/42">Game</a></span>"#;
    let first = rollup_line(line, "2026-12-01").expect("first actual date");
    let second = rollup_line(line, "2026-12-02").expect("second actual date");
    assert_eq!(first.app_id, 42);
    assert_eq!(first.app_id, second.app_id);
    assert_eq!(first.url, second.url);
    assert_ne!(first.when, second.when);
    assert_eq!(first.time, 0);
}

#[test]
fn w52_friend_thread_locator_uses_only_the_unique_same_author_status_control() {
    fn fixture(header: &str, body: &str, tail: &str) -> Post {
        let html = format!(r#"<div class="blotter_block">
          <div class="blotter_userstatus">
            <div class="blotter_author_block">{header} posted a status</div>
            <div class="blotter_userstatus_content">{body}</div>{tail}
          </div></div>"#);
        blotter_block(&html, "fixture").unwrap()
    }
    fn thread(anchors: &str) -> String {
        format!(r#"<div class="blotter_comment_thread"><div class="blotter_viewallcomments_container">{anchors}</div></div>"#)
    }

    let actor = model::account_to_steam_id(22);
    let url = format!("https://steamcommunity.com/profiles/{actor}/status/101");
    let header = format!(r#"<a data-miniprofile="22" href="{url}">fixture</a>"#);
    let exact = format!(r#"<a href="{url}">View all 2 comments</a>"#);
    let quoted = format!(r#"<a href="https://steamcommunity.com/profiles/{actor}/status/999">quote</a>"#);

    let matched = fixture(&header, &quoted, &thread(&exact));
    assert_eq!(matched.url, url);
    assert_eq!(matched.comment_count(), Some(2));
    assert!(matched.status_thread_source.is_some());

    let header_only = fixture(&header, "fixture body", "");
    assert_eq!(header_only.url, url);
    assert!(header_only.status_thread_source.is_none());

    for invalid in [
        "View all 2 comments".to_owned(),
        format!("{exact}{exact}"),
        format!(r#"<a href="https://other.invalid/profiles/{actor}/status/101">other site</a>"#),
        format!(r#"<a href="https://steamcommunity.com/profiles/{}/status/101">other owner</a>"#, model::account_to_steam_id(23)),
        format!(r#"<a href="https://steamcommunity.com/id/{actor}/status/101">vanity</a>"#),
        format!(r#"<a href="https://steamcommunity.com/profiles/{actor}/status/4294967296">overflow</a>"#),
        format!(r#"<a href="{url}?id=102">unproved query</a>"#),
        format!(r#"<a href="{url}" href="{url}">ambiguous attribute</a>"#),
    ] {
        assert!(fixture(&header, "fixture body", &thread(&invalid)).status_thread_source.is_none(), "{invalid}");
    }

    let conflict = format!(r#"{header}<a data-miniprofile="23">other author</a>"#);
    assert!(fixture(&conflict, "fixture body", &thread(&exact)).status_thread_source.is_none());
    assert!(fixture(&header, &thread(&exact), "").status_thread_source.is_none());
    assert!(fixture(&header, "fixture body", &format!("{}{}", thread(&exact), thread(&exact))).status_thread_source.is_none());
}

#[test]
fn m53d_status_vote_count_requires_own_unique_control_after_body() {
    let actor = model::account_to_steam_id(12);
    let vote = |label: &str| format!(r#"<div class="blotter_control_container"><span class="blotter_voters_names">{label}</span></div>"#);
    let own_zero = vote("0 people rated this up");
    let own_positive = vote("7 people rated this up");
    let quoted = vote("99 people rated this up");
    let comment = |inside: &str| format!(r#"<div class="blotter_comment_thread">
       <div class="blotter_viewallcomments_container"><a href="https://steamcommunity.com/profiles/{actor}/status/101">View all 2 comments</a></div>{inside}</div>"#);
    let quote = |content: &str| format!(r#"<div class="blotter_userstatus"><div class="blotter_userstatus_content">quoted {content}</div></div>"#);
    let wrap = |body: Option<&str>, tail: &str, outside: &str| {
        let body = body.map(|content| format!(r#"<div class="blotter_userstatus_content">{content}</div>"#)).unwrap_or_default();
        let html = format!(r#"<div class="blotter_day"><div class="blotter_day_header_date">Same day</div>
            <div class="blotter_block" data-appid="42"><div class="blotter_userstatus">
            <div class="blotter_author_block"><a data-miniprofile="12">Fixture</a> posted</div>
            {body}{tail}</div>{outside}</div></div>"#);
        let feed = parse_activity(&serde_json::json!({"success":true,"blotter_html":html}).to_string()).unwrap();
        assert_eq!(feed.posts.len(), 1);
        feed.posts.into_iter().next().unwrap()
    };
    let with_quoted_body = format!("plain quote {quoted}");
    let nested_quote = quote(&quoted);
    let two_controls = format!("{own_zero}{own_positive}");
    let repeated_controls = format!("{own_zero}{own_zero}");
    let two_labels = r#"<div class="blotter_control_container"><span class="blotter_voters_names">0 people rated this up</span>
       <span class="blotter_voters_names">99 people rated this up</span></div>"#;
    let double_body = format!(r#"<div class="blotter_userstatus_content">{quoted}</div>{own_zero}"#);
    let comment_quote = comment(&quoted);
    let own_and_comment_quote = format!("{comment_quote}{own_zero}");
    let quote_only_tail = format!("{}{}", comment(""), own_zero);
    let normal_comment = comment("");
    let normal_zero = format!("{normal_comment}{own_zero}");
    let normal_positive = format!("{normal_comment}{own_positive}");
    for (label, body, tail, outside, expected) in [
        ("original quoted 99 / own zero", Some(with_quoted_body.as_str()), normal_zero.as_str(), "", Some(0)),
        ("full nested quoted status / own zero", Some(nested_quote.as_str()), normal_zero.as_str(), "", Some(0)),
        ("quoted 99 only", Some(with_quoted_body.as_str()), normal_comment.as_str(), "", None),
        ("two conflicting own containers", Some("body"), two_controls.as_str(), "", None),
        ("even duplicate own containers are ambiguous", Some("body"), repeated_controls.as_str(), "", None),
        ("two conflicting labels in one own container", Some("body"), two_labels, "", None),
        ("name only, no exact count", Some("body"), "<div class=\"blotter_control_container\"><span class=\"blotter_voters_names\">Fixture 7</span></div>", "", None),
        ("no quote own zero", Some("body"), normal_zero.as_str(), "", Some(0)),
        ("no quote own positive", Some("body"), normal_positive.as_str(), "", Some(7)),
        ("quoted control in rendered reply only", Some("body"), comment_quote.as_str(), "", None),
        ("rendered reply quote excluded, own zero remains", Some("body"), own_and_comment_quote.as_str(), "", Some(0)),
        ("quote in body plus own status and comment", Some(with_quoted_body.as_str()), quote_only_tail.as_str(), "", Some(0)),
        ("missing body cannot witness own region", None, own_zero.as_str(), "", None),
        ("second body outside first is ambiguous", Some("body"), double_body.as_str(), "", None),
        ("sibling control outside closed status", Some("body"), "", own_positive.as_str(), None),
        ("unclosed voter label is not evidence", Some("body"), "<div class=\"blotter_control_container\"><span class=\"blotter_voters_names\">7 people rated this up</div>", "", None),
    ] {
        let row = wrap(body, tail, outside);
        assert_eq!(row.like_count(), expected, "{label}");
        assert_eq!(row.votes_up_reported, expected.is_some(), "{label}");
        assert_eq!(row.votes_up, expected.unwrap_or_default(), "{label}");
    }
    let prior_body = format!(r#"<div class="blotter_day"><div class="blotter_day_header_date">Same day</div>
       <div class="blotter_block"><div class="blotter_userstatus">
       <div class="blotter_author_block"><a data-miniprofile="12">Fixture</a> posted {quoted}</div>
       <div class="blotter_userstatus_content">Own text</div></div></div></div>"#);
    let row = parse_activity(&serde_json::json!({"success":true,"blotter_html":prior_body}).to_string()).unwrap();
    assert_eq!(row.posts[0].like_count(), None, "pre-body quote is not an own operation");
    // The exact original probe also requires the same status's comment and
    // locator survive. The quoted body's count is never shifted to this row.
    let row = wrap(Some(&with_quoted_body), &normal_zero, "");
    assert_eq!(row.comment_count(), Some(2));
    assert!(row.url.ends_with("/status/101"));
    assert_eq!(row.kind, PostKind::Status);
    // Independent review helpful evidence keeps precedence, not a status vote.
    let review = r#"<div class="blotter_day"><div class="blotter_day_header_date">Same day</div>
       <div class="blotter_block"><div class="blotter_recommendation"><div class="blotter_recommendation_content">
       <div class="title">Recommended</div><div class="apphub_CardTextContent">Review</div>
       <div class="found_helpful">0 people found this review helpful</div></div>
       <div class="blotter_control_container"><span class="blotter_voters_names">99 people rated this up</span></div>
       </div></div></div>"#;
    let review = parse_activity(&serde_json::json!({"success":true,"blotter_html":review}).to_string()).unwrap();
    assert_eq!(review.posts[0].kind, PostKind::Review);
    assert_eq!(review.posts[0].like_count(), Some(0));
}
