use super::{Post, parse_activity, parse_explore};

fn status_post(header: &str, body: &str, controls: &str) -> Post {
    let page = format!(
        r#"<div class="blotter_day"><div class="blotter_day_header_date">12 Sep</div>
        <div class="blotter_block"><div class="blotter_userstatus">
        <div class="blotter_author_block">{header}</div>
        <div class="blotter_userstatus_content">{body}</div>{controls}</div></div></div>"#
    );
    let answer = serde_json::json!({ "success": true, "blotter_html": page }).to_string();
    let mut feed = parse_activity(&answer).unwrap();
    assert_eq!(feed.posts.len(), 1);
    feed.posts.remove(0)
}

fn comment_control(label: &str) -> String {
    format!(
        r#"<div class="blotter_comment_thread"><div class="blotter_viewallcomments_container">
        <a href="https://example.invalid/status/1"><span><i class="ico16 comment"></i> {label}</span></a>
        </div></div>"#
    )
}

#[test]
fn w52_activity_comment_count_preserves_explicit_zero_and_ignores_body_text() {
    let body = "Fixture: View all 999 comments";
    let omitted = status_post("", body, "");
    assert_eq!((omitted.comments, omitted.comment_count()), (0, None));
    let zero = status_post("", body, &comment_control("View all 0 comments"));
    assert_eq!((zero.comments, zero.comment_count()), (0, Some(0)));
    let one = status_post("", body, &comment_control("View all 1 comment"));
    assert_eq!((one.comments, one.comment_count()), (1, Some(1)));
    let legacy = Post { comments: 3, ..Post::default() };
    assert_eq!(legacy.comment_count(), Some(3));
}

#[test]
fn w52_feed_comment_counts_require_complete_in_range_integers() {
    for (label, expected) in [
        ("Voir les 1&#8239;234 commentaires", Some(1234)),
        ("Ver los 1.234 comentarios", Some(1234)),
        ("&#26597;&#30475; &#65297;&#65292;&#65298;&#65299;&#65300; &#26465;&#35780;&#35770;", Some(1234)),
        ("View all 4,294,967,295 comments", Some(u32::MAX)),
        ("View all 4,294,967,296 comments", None),
        ("View all 001234567890 comments", None),
        ("View all 1-20 comments", None),
        ("View all 1.2k comments", None),
        ("View all 1 K comments", None),
        ("Voir les 2 millions de commentaires", None),
        ("View all -1 comment", None),
        ("View all 1 20 comments", None),
        ("View all comments", None),
    ] {
        let p = status_post("", "Body goes here", &comment_control(label));
        assert_eq!(p.comment_count(), expected, "{label}");
        assert_eq!(p.comments, expected.unwrap_or_default());
    }

    let card = |count| format!(
        r#"<div class="apphub_Card" data-modal-content-url="https://example.invalid/post">
        <div class="apphub_CardContentTitle">Fixture</div>
        <div class="apphub_CardCommentCount">{count}</div></div>"#
    );
    assert_eq!(parse_explore(&card("0"))[0].comment_count(), Some(0));
    assert_eq!(parse_explore(&card("")).first().unwrap().comment_count(), None);
}

#[test]
fn w52_activity_action_keeps_source_order_around_the_game_tile() {
    let header = r#"
        <div class="blotter_avatar_holder"><a href="https://example.invalid/profile">Avatar</a></div>
        <div><a href="https://example.invalid/profile" data-miniprofile="1">Friend</a></div>
        <div>posted before</div>
        <div class="blotter_userstatus_game"><a href="https://example.invalid/app/42">Tile label</a></div>
        <div>and after</div>"#;
    let p = status_post(header, "Separate body", &comment_control("View all 2 comments"));
    assert_eq!(p.author_name, "Friend");
    assert_eq!(p.app_id, 42);
    assert_eq!(p.action, "posted before and after");
    assert_eq!(p.text, "Separate body");
    assert_eq!(p.comment_count(), Some(2));
}
