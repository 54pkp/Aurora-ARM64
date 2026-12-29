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

fn voter_control(label: &str) -> String {
    format!(r#"<div class="blotter_control_container"><span class="blotter_voters_names">{label}</span></div>"#)
}

#[test]
fn w52_store_stats_vote_count_only_accepts_actual_reported_counts() {
    let body = "99 people rated this up";
    let missing = status_post("", body, "");
    assert_eq!((missing.votes_up, missing.votes_up_reported, missing.like_count()), (0, false, None));
    for (label, expected) in [
        ("0 people rated this up", Some(0)),
        ("1 person rated this up", Some(1)),
        ("1,234 people rated this up", Some(1234)),
        ("4,294,967,295 people rated this up", Some(u32::MAX)),
        ("4,294,967,296 people rated this up", None),
        ("1.2k people rated this up", None),
        ("1-2 people rated this up", None),
        ("-1 people rated this up", None),
        ("Fixture 12 rated this up", None),
        ("", None),
    ] {
        let post = status_post("", body, &voter_control(label));
        assert_eq!(post.like_count(), expected, "{label}");
        assert_eq!(post.votes_up, expected.unwrap_or_default());
        assert_eq!(post.votes_up_reported, expected.is_some());
    }
    assert_eq!(Post { votes_up: 7, ..Post::default() }.like_count(), Some(7));
    assert_eq!(Post { votes_up_reported: true, ..Post::default() }.like_count(), Some(0));
}

#[test]
fn w52_store_stats_rate_up_is_not_star_rating_and_review_helpful_keeps_zero() {
    let card = |classes: &str, count: &str| format!(
        r#"<div class="apphub_Card" data-modal-content-url="https://example.invalid/post">
        <div class="apphub_CardContentTitle">Fixture</div>
        <div class="apphub_CardRating {classes}">{count}</div>
        <div class="apphub_CardCommentCount">0</div></div>"#
    );
    for (classes, count, expected) in [
        ("rateUp withRateButtons", "0", Some(0)),
        ("rateUp withRateButtons", "19", Some(19)),
        ("rateUp withRateButtons", "", None),
        ("rateUp withRateButtons", "1.2k", None),
        ("rateUp withRateButtons", "4294967296", None),
        ("fourStar starRating", "165 ratings", None),
        ("fourStar starRating", "0", None),
        ("rateUp starRating", "55", None),
    ] {
        let post = &parse_explore(&card(classes, count))[0];
        assert_eq!(post.like_count(), expected, "{classes} {count}");
        assert_eq!(post.comment_count(), Some(0));
    }

    // The two different controls can coexist on a review activity card.
    // In particular its real helpful zero cannot be overwritten by the
    // activity object's positive social-vote label.
    let review = |helpful: &str| {
        let page = format!(
            r#"<div class="blotter_day"><div class="blotter_day_header_date">12 Sep</div>
            <div class="blotter_block"><div class="blotter_recommendation">
            <div class="blotter_recommendation_content">
              <div class="found_helpful">{helpful}</div>
              <div class="apphub_CardTextContent">Synthetic review</div>
            </div>{}</div></div></div>"#, voter_control("8 people rated this up")
        );
        let answer = serde_json::json!({"success": true, "blotter_html": page}).to_string();
        parse_activity(&answer).unwrap().posts.remove(0)
    };
    for (label, expected) in [
        ("0 people found this review helpful<br>3 people found this review funny", Some(0)),
        ("1 person found this review helpful", Some(1)),
        ("1,579 people found this review helpful", Some(1579)),
        ("0 people found this review helpful<br>8 people found this review helpful", None),
        ("1.2k people found this review helpful", None),
        ("", None),
    ] {
        assert_eq!(review(label).like_count(), expected, "{label}");
    }
}

#[test]
fn w52_store_stats_current_zero_replaces_prior_positive_and_old_scoped_reply_is_inert() {
    use crate::hub::{Cache, Request, Response};
    use super::Feed;
    let make = |count: u32| {
        let post = status_post(
            "", "Same synthetic body",
            &format!("{}{}", voter_control(&format!("{count} people rated this up")),
                comment_control(&format!("View all {count} comments"))),
        );
        Ok(Feed { posts: vec![post], next: 0 })
    };
    let mut cache = Cache::default();
    // The existing legacy feed page replaces rather than max-merges counts.
    cache.apply(&Response::Activity { start: 0, result: make(7) });
    cache.apply(&Response::Activity { start: 0, result: make(0) });
    let latest = &cache.activity.get(&0).unwrap().as_ref().unwrap().posts[0];
    assert_eq!((latest.comment_count(), latest.like_count()), (Some(0), Some(0)));

    // The real current Home read uses a session lease. Retiring that lease
    // must reject a delayed former positive result even after the new zero.
    cache.activate_home_activity(41, 3, true);
    let Some(Request::ScopedHomeActivity(old)) = cache.begin_home_activity(41, 3, "english", false)
        else { panic!("synthetic original receipt") };
    cache.apply(&Response::ScopedHomeActivity { ticket: old.clone(), result: make(7) });
    assert_eq!(cache.home_activity(41, "english").unwrap().as_ref().unwrap().posts[0].like_count(), Some(7));
    cache.invalidate_home_activity();
    let Some(Request::ScopedHomeActivity(current)) = cache.begin_home_activity(41, 3, "english", false)
        else { panic!("synthetic current receipt") };
    cache.apply(&Response::ScopedHomeActivity { ticket: current, result: make(0) });
    cache.apply(&Response::ScopedHomeActivity { ticket: old, result: make(7) });
    let latest = &cache.home_activity(41, "english").unwrap().as_ref().unwrap().posts[0];
    assert_eq!((latest.comment_count(), latest.like_count()), (Some(0), Some(0)));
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
