//! Turns the small subset of HTML used in store descriptions into blocks the
//! UI can lay out natively (headings, paragraphs, bullet points, images).

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Heading(String),
    /// Runs of (text, bold).
    Paragraph(Vec<(String, bool)>),
    Bullet(Vec<(String, bool)>),
    Image(String),
    /// A YouTube video id.
    Video(String),
}

/// Plain text with tags removed and entities decoded.
/// Unclosed or non-tag `<` sequences (e.g. `"HP < 50%"`) are preserved instead of truncating the rest of the text.
pub fn text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let after_lt = &rest[start + 1..];
        let starts_tag = after_lt
            .as_bytes()
            .first()
            .is_some_and(|&b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?'));
        if !starts_tag {
            out.push('<');
            rest = after_lt;
            continue;
        }
        let Some(end) = after_lt.find('>') else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        if after_lt[..end].contains('<') {
            out.push('<');
            rest = after_lt;
            continue;
        }
        rest = &after_lt[end + 1..];
    }
    out.push_str(rest);
    decode(&out)
        .chars()
        .filter(|c| !matches!(c, '\u{200B}'..='\u{200F}' | '\u{FEFF}' | '\u{2028}' | '\u{2029}') && !c.is_control() || *c == ' ' || *c == '\n')
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn decode(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.contains('&') {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        let matched = if let Some(r) = after.strip_prefix("&quot;") {
            out.push('"');
            Some(r)
        } else if let Some(r) = after.strip_prefix("&#39;") {
            out.push('\'');
            Some(r)
        } else if let Some(r) = after.strip_prefix("&apos;") {
            out.push('\'');
            Some(r)
        } else if let Some(r) = after.strip_prefix("&lt;") {
            out.push('<');
            Some(r)
        } else if let Some(r) = after.strip_prefix("&gt;") {
            out.push('>');
            Some(r)
        } else if let Some(r) = after.strip_prefix("&nbsp;") {
            out.push(' ');
            Some(r)
        } else if let Some(r) = after.strip_prefix("&reg;") {
            out.push('®');
            Some(r)
        } else if let Some(r) = after.strip_prefix("&trade;") {
            out.push('™');
            Some(r)
        } else if let Some(r) = after.strip_prefix("&copy;") {
            out.push('©');
            Some(r)
        } else if let Some(r) = after.strip_prefix("&amp;") {
            out.push('&');
            Some(r)
        } else {
            None
        };
        if let Some(next) = matched {
            rest = next;
        } else {
            out.push('&');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = name.to_ascii_lowercase();
    let mut offset = 0;
    while let Some(pos) = lower[offset..].find(&needle) {
        let start = offset + pos;
        let boundary_ok = start == 0 || lower.as_bytes()[start - 1].is_ascii_whitespace();
        let after = start + needle.len();
        if boundary_ok && let Some(rest) = tag[after..].strip_prefix('=') {
            if let Some(inner) = rest.strip_prefix('"') {
                return Some(inner[..inner.find('"')?].to_string());
            }
            if let Some(inner) = rest.strip_prefix('\'') {
                return Some(inner[..inner.find('\'')?].to_string());
            }
        }
        offset = after;
    }
    None
}

pub fn valid_http_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.chars().any(|c| c.is_control()) {
        return None;
    }
    let rest = if s.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://")) {
        &s[8..]
    } else if s.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://")) {
        &s[7..]
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('\\') {
        return None;
    }
    let parsed = reqwest::Url::parse(s).ok()?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return None;
    }
    if parsed.host_str().is_none_or(|h| h.is_empty()) {
        return None;
    }
    Some(s.to_string())
}

pub fn valid_youtube_id(raw: &str) -> Option<&str> {
    let id = raw.trim();
    (!id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')).then_some(id)
}

pub fn parse(html: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut runs: Vec<(String, bool)> = Vec::new();
    let mut bold = 0i32;
    let mut in_heading = false;
    let mut in_li = false;
    let mut buf = String::new();

    fn push_text(runs: &mut Vec<(String, bool)>, buf: &mut String, bold: bool) {
        if buf.is_empty() {
            return;
        }
        let decoded = decode(buf);
        if decoded.trim().is_empty() && runs.is_empty() {
            drop(decoded);
            buf.clear();
            return;
        }
        let mut t = String::with_capacity(decoded.len());
        for word in decoded.split_whitespace() {
            if !t.is_empty() {
                t.push(' ');
            }
            t.push_str(word);
        }
        drop(decoded);
        buf.clear();
        if t.is_empty() {
            return;
        }
        match runs.last_mut() {
            Some((prev, b)) if *b == bold => {
                prev.push(' ');
                prev.push_str(&t);
            }
            _ => runs.push((t, bold)),
        }
    }
    fn flush(blocks: &mut Vec<Block>, runs: &mut Vec<(String, bool)>, li: bool) {
        if runs.iter().any(|(t, _)| !t.trim().is_empty()) {
            let r = std::mem::take(runs);
            blocks.push(if li { Block::Bullet(r) } else { Block::Paragraph(r) });
        }
        runs.clear();
    }

    fn push_heading(blocks: &mut Vec<Block>, buf: &mut String) {
        let text = decode(buf).split_whitespace().collect::<Vec<_>>().join(" ");
        buf.clear();
        if !text.is_empty() {
            blocks.push(Block::Heading(text));
        }
    }

    let mut rest = html;
    while !rest.is_empty() {
        if let Some(start) = rest.find('<') {
            buf.push_str(&rest[..start]);
            let Some(end) = rest[start..].find('>') else {
                buf.push_str(&rest[start..]);
                break;
            };
            let tag = &rest[start + 1..start + end];
            rest = &rest[start + end + 1..];
            let lower = tag.to_ascii_lowercase();
            let name = lower.trim_start_matches('/').split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
            let closing = lower.starts_with('/');
            match name {
                "b" | "strong" if !in_heading => {
                    push_text(&mut runs, &mut buf, bold > 0);
                    bold += if closing { -1 } else { 1 };
                    bold = bold.max(0);
                }
                "h1" | "h2" | "h3" | "h4" => {
                    if closing {
                        push_heading(&mut blocks, &mut buf);
                        in_heading = false;
                    } else {
                        push_text(&mut runs, &mut buf, bold > 0);
                        flush(&mut blocks, &mut runs, in_li);
                        in_li = false;
                        in_heading = true;
                    }
                }
                "li" => {
                    push_text(&mut runs, &mut buf, bold > 0);
                    flush(&mut blocks, &mut runs, in_li);
                    in_li = !closing;
                }
                "br" | "p" | "ul" | "ol" | "div" if !in_heading => {
                    push_text(&mut runs, &mut buf, bold > 0);
                    flush(&mut blocks, &mut runs, in_li);
                    if closing && matches!(name, "ul" | "ol") {
                        in_li = false;
                    }
                }
                "img" => {
                    push_text(&mut runs, &mut buf, bold > 0);
                    flush(&mut blocks, &mut runs, in_li);
                    if let Some(src) = attr(tag, "src").and_then(|s| valid_http_url(&decode(&s))) {
                        blocks.push(Block::Image(src));
                    }
                }
                _ => {}
            }
        } else {
            buf.push_str(rest);
            break;
        }
    }
    if in_heading {
        push_heading(&mut blocks, &mut buf);
    } else {
        push_text(&mut runs, &mut buf, bold > 0);
        flush(&mut blocks, &mut runs, in_li);
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_store_html() {
        let b = parse(r#"<h2 class="x">About</h2>Fight <strong>gods</strong> &amp; more.<br><img src="https://a/b.gif" /><ul><li><strong>OS:</strong> Windows 10</li></ul>"#);
        assert_eq!(b[0], Block::Heading("About".into()));
        assert_eq!(b[1], Block::Paragraph(vec![("Fight".into(), false), ("gods".into(), true), ("& more.".into(), false)]));
        assert_eq!(b[2], Block::Image("https://a/b.gif".into()));
        assert_eq!(b[3], Block::Bullet(vec![("OS:".into(), true), ("Windows 10".into(), false)]));
    }

    #[test]
    fn rejects_non_http_img_sources() {
        let b = parse(
            r#"<img src="file://attacker/share/pwn.png" /><img src="file:///etc/passwd" /><img src="javascript:alert(1)" /><img src="//attacker/p.png" /><img src="https://" /><img src="http:\\attacker\share\a.png" /><img src="http://ok.example/a.png" />"#,
        );
        assert_eq!(b, vec![Block::Image("http://ok.example/a.png".into())]);
    }

    #[test]
    fn preserves_formatted_headings_list_order_and_unclosed_text() {
        assert_eq!(parse("<h3>结尾 <b>标题</b>"), vec![Block::Heading("结尾 标题".into())]);
        let b = parse(r#"<h2><strong>核心特性</strong></h2><ul><li>第一项<li>第二项</ul><p>普通段落 HP < 50%"#);
        assert_eq!(
            b,
            vec![
                Block::Heading("核心特性".into()),
                Block::Bullet(vec![("第一项".into(), false)]),
                Block::Bullet(vec![("第二项".into(), false)]),
                Block::Paragraph(vec![("普通段落 HP < 50%".into(), false)]),
            ]
        );
    }

    #[test]
    fn text_preserves_unclosed_angle_bracket_and_img_respects_attribute_boundaries() {
        assert_eq!(text("HP < 50% &amp; <b>safe</b>"), "HP < 50% & safe");
        assert_eq!(text("<unclosed"), "<unclosed");
        let blocks = parse(r#"<IMG DATA-SRC="https://wrong.example/x.png" SRC='https://ok.example/y.png' />"#);
        assert_eq!(blocks, vec![Block::Image("https://ok.example/y.png".into())]);
    }
}
