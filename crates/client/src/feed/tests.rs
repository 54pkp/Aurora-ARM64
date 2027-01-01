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

fn w52_news_fixture_day(when: &str, blocks: &str) -> String {
    format!(r#"<div data-x="day" class="blotter_day visible">
        <div class="blotter_day_header_date">{when}</div>{blocks}</div>"#)
}

fn w52_news_fixture_status(id: Option<u64>, body: &str, count: u32) -> String {
    // These are synthetic resource-shaped strings, never opened.
    let own = id.map(|id| format!(r#"<a href="https://steamcommunity.com/profiles/76561197960265740/status/{id}">View all {count} comments</a>"#))
        .unwrap_or_else(|| format!("View all {count} comments"));
    format!(r#"<div data-appid="42" class="blotter_block visible">
        <div class="blotter_userstatus">
          <div class="blotter_author_block"><a data-miniprofile="12">Fixture</a> posted a status</div>
          <div class="blotter_userstatus_content">{body}</div>
          <div class="blotter_comment_thread"><div class="blotter_viewallcomments_container">{own}</div></div>
        </div></div>"#)
}

fn w52_news_fixture_page(html: &str, cursor: &str) -> super::Feed {
    parse_activity(&serde_json::json!({
        "success": true, "blotter_html": html, "next_request": cursor,
    }).to_string()).unwrap()
}

#[test]
fn w52_news_badge_status_record_source_not_body_quote_or_same_title() {
    let same = r#"相同消息 <a href="https://steamcommunity.com/profiles/76561197960265740/status/999">quoted record</a>"#;
    let first = w52_news_fixture_status(Some(100), same, 0);
    let duplicate = w52_news_fixture_status(Some(100), same, 7);
    let second = w52_news_fixture_status(Some(101), same, 3);
    let unknown = w52_news_fixture_status(None, same, 0);
    let day = w52_news_fixture_day("12月29日", &format!("{first}{duplicate}{second}{unknown}{unknown}"));
    let posts = w52_news_fixture_page(&day, "?start=90").posts;
    assert_eq!(posts.len(), 4, "exact duplicate only; unknown rows remain distinct");
    assert!(posts[0].url.ends_with("/status/100") && posts[1].url.ends_with("/status/101"));
    assert_eq!(posts[0].app_id, 42, "outer attribute before class is actual metadata");
    assert_eq!(posts[0].when, "12月29日");
    assert_eq!(posts[0].time, 0, "localized date is not a guessed timestamp");
    assert_eq!(posts[0].text, posts[1].text);
    assert_ne!(posts[0].activity_record_identity(), posts[1].activity_record_identity());
    assert!(posts[0].activity_record_identity().is_some());
    assert!(posts[2..].iter().all(|p| p.url.is_empty() && p.activity_record_identity().is_none()));
    assert_eq!(posts[0].comment_count(), Some(0), "first source receipt, not later duplicate positive");
    // Real different date context is retained even for the same linked record.
    let older = w52_news_fixture_day("12月28日", &first);
    let both = w52_news_fixture_page(&format!("{day}{older}"), "?start=80");
    assert_eq!(both.posts.len(), 5);
    assert_ne!(both.posts[0].activity_record_identity(), both.posts[4].activity_record_identity());
}

#[test]
fn w52_news_badge_community_dedup_preserves_distinct_ids_exact_zero_and_source_order() {
    let card = |id: u64, count: u32| format!(r#"<div data-publishedfileid="{id}" class="other apphub_Card ugc"
        data-modal-content-url="https://steamcommunity.com/sharedfiles/filedetails/?id={id}">
        <div class="apphub_CardContentTitle">Identical title</div>
        <div class="apphub_CardCommentCount">{count}</div></div>"#);
    let unknown = r#"<div class="apphub_Card" data-modal-content-url="https://example.invalid/post">
        <div class="apphub_CardContentTitle">Identical title</div></div>"#;
    let false_marker = r#"<div data-class="apphub_Card" data-modal-content-url="https://example.invalid/not-card">
        <div class="apphub_CardContentTitle">Not a source card</div></div>"#;
    let posts = parse_explore(&format!("{false_marker}{}{}{}{unknown}{unknown}", card(42, 0), card(41, 2), card(42, 9)));
    assert_eq!(posts.len(), 4);
    assert_eq!((posts[0].file_id, posts[1].file_id), (42, 41));
    assert_eq!((posts[0].comment_count(), posts[1].comment_count()), (Some(0), Some(2)));
    assert!(posts[0].community_record_identity().is_some());
    assert_ne!(posts[0].community_record_identity(), posts[1].community_record_identity());
    assert!(posts[2..].iter().all(|p| p.community_record_identity().is_none()));

    let mut actual = posts[0].clone();
    let key = actual.community_record_identity();
    actual.title = "Changed display title".into();
    actual.text = "Different preview".into();
    actual.url.push_str("&l=chinese");
    // Shared-file details can replace the initially guessed display kind,
    // title, author and creation time. The exact resource does not change.
    super::fill_from_details(&mut actual, 76561197960265740, 5, "Ignored", 123);
    assert_eq!(actual.community_record_identity(), key);
    assert!(actual.activity_record_identity().is_none(),
        "a shared-file resource alone is not an observed activity-event ID");
    for invalid in [
        "https://steamcommunity.com/sharedfiles/filedetails/?id=42&id=41",
        "https://steamcommunity.com/sharedfiles/filedetails/?id=41",
        "https://steamcommunity.com.example.invalid/sharedfiles/filedetails/?id=42",
        "https://steamcommunity.com/app/42",
        "https://steamcommunity.com/sharedfiles/filedetails/?id=0",
    ] {
        actual.url = invalid.into();
        assert!(actual.community_record_identity().is_none(), "{invalid}");
    }
}

#[test]
fn w52_news_badge_ambiguous_cursor_and_long_unicode_body_without_fake_time() {
    for cursor in ["?start=90&start=90", "?start=90&start=80", "?start=invalid&start=80", "?start=0"] {
        assert_eq!(w52_news_fixture_page("", cursor).next, 0, "{cursor}");
    }
    assert_eq!(w52_news_fixture_page("", "?timestart=99&amp;start=90#start=5").next, 90);
    assert_eq!(super::older_cursor(90, 90), 0);
    assert_eq!(super::older_cursor(90, 89), 89);
    let prefix = "长\u{1f642}é".repeat(1600);
    let body = format!("<p>{prefix}</p>{}<p>尾部</p>", "<br>".repeat(400));
    let post = status_post("", &body, "");
    assert!(post.text.starts_with(&prefix) && post.text.ends_with("尾部"));
    assert!(!post.text.contains("\n\n\n"));
    assert_eq!(post.time, 0);
    assert!(post.activity_record_identity().is_none());
}

#[test]
fn w52_news_badge_current_scope_new_record_survives_old_reply_and_repeat_keys() {
    use crate::hub::{Cache, Request, Response};
    let new = w52_news_fixture_status(Some(200), "Same title", 0);
    let older = w52_news_fixture_status(Some(199), "Same title", 1);
    let make = |blocks: &str| w52_news_fixture_page(&w52_news_fixture_day("29 déc.", blocks), "?start=80");
    let mut cache = Cache::default();
    cache.activate_home_activity(41, 3, true);
    let Some(Request::ScopedHomeActivity(old)) = cache.begin_home_activity(41, 3, "french", false)
        else { panic!("old synthetic ticket") };
    cache.invalidate_home_activity();
    let Some(Request::ScopedHomeActivity(current)) = cache.begin_home_activity(41, 3, "french", false)
        else { panic!("current synthetic ticket") };
    let current_page = make(&format!("{new}{older}{older}"));
    let keys: Vec<_> = current_page.posts.iter().map(|p| p.activity_record_identity().unwrap()).collect();
    assert_eq!(keys.len(), 2);
    assert_ne!(keys[0], keys[1]);
    // This exact repeated older resource in its same source context is a
    // usable key for an authorized pagination consumer, not a badge receipt.
    assert_eq!(make(&older).posts[0].activity_record_identity().as_ref(), Some(&keys[1]));
    cache.apply(&Response::ScopedHomeActivity { ticket: current, result: Ok(current_page) });
    cache.apply(&Response::ScopedHomeActivity { ticket: old, result: Ok(make(&older)) });
    let observed = &cache.home_activity(41, "french").unwrap().as_ref().unwrap().posts;
    assert_eq!(observed.len(), 2);
    assert_eq!(observed[0].activity_record_identity().as_ref(), Some(&keys[0]));
    assert_eq!(observed[0].comment_count(), Some(0));
}


#[test]
fn w53_activity_mixed_day_boundary_drops_blanks_without_collapsing_unlinked_events() {
    let multilingual = "旅🙂éЖ".repeat(300);
    let body = format!("<p>{multilingual}</p><p>跨日 &#x65E5; &amp; fin</p>");
    let quote = r#"Réponse <a href="https://steamcommunity.com/profiles/76561197960265740/status/999">引用</a>"#;
    let first = w52_news_fixture_status(Some(190), &body, 0);
    let duplicate = w52_news_fixture_status(Some(190), "Unexpected replay payload", 9);
    let other = w52_news_fixture_status(Some(210), &body, 2);
    let no_source = w52_news_fixture_status(None, quote, 0);
    let blank = r#"<div class="blotter_block"><div class="blotter_userstatus">
        <div class="blotter_userstatus_content"><p>&nbsp;</p></div>
        </div></div>"#;
    let current_day = w52_news_fixture_day(
        "1 janv.",
        &format!("{blank}{first}{no_source}{duplicate}{other}{no_source}{blank}"),
    );
    let empty_day = w52_news_fixture_day("31 déc.", blank);
    let preceding_day = w52_news_fixture_day("30 déc.", &format!("{duplicate}{first}"));
    let current = w52_news_fixture_page(&format!("{current_day}{empty_day}{preceding_day}"), "?start=70");
    assert_eq!(current.next, 70);
    assert_eq!(current.posts.iter().map(|p| (p.when.as_str(), p.time))
        .collect::<Vec<_>>(), [("1 janv.", 0), ("1 janv.", 0), ("1 janv.", 0),
            ("1 janv.", 0), ("30 déc.", 0)]);
    for (i, id, count) in [(0, 190, 0), (2, 210, 2), (4, 190, 9)] {
        let p = &current.posts[i];
        assert!(p.url.ends_with(&format!("/status/{id}")));
        assert_eq!(p.comment_count(), Some(count));
        assert!(p.activity_record_identity().is_some());
    }
    assert_eq!(current.posts[0].text, format!("{multilingual}\n跨日 日 & fin"));
    assert_eq!(current.posts[0].text, current.posts[2].text);
    assert_eq!(current.posts[4].text, "Unexpected replay payload");
    for i in [1, 3] {
        let post = &current.posts[i];
        assert_eq!(post.text, "Réponse 引用");
        assert!(post.url.is_empty());
        assert!(post.activity_record_identity().is_none());
        assert!(post.status_thread_source.is_none());
    }
    assert_ne!(current.posts[0].activity_record_identity(), current.posts[4].activity_record_identity());
    let older = w52_news_fixture_page(&preceding_day, "?start=60");
    assert_eq!(super::older_cursor(current.next, older.next), 60);
    assert_eq!(older.posts.len(), 1);
    assert_eq!(older.posts[0].activity_record_identity(), current.posts[4].activity_record_identity());
}

#[test]
fn w53_news_mixed_cards_reject_cancelled_and_duplicate_loads_after_relogin() {
    use crate::hub::{Cache, Request, Response};
    use std::time::{Duration, Instant};
    use super::PostKind;

    let make = |blocks: &str, start: u64| {
        parse_activity(&serde_json::json!({
            "success": true,
            "blotter_html": w52_news_fixture_day("2 janv.", blocks),
            "next_request": format!("?timestart=99&amp;start={start}"),
            "future_metadata": {"next_request": "?start=1", "items": [17, null]},
        }).to_string()).unwrap()
    };

    let removed = w52_news_fixture_status(Some(301), "a-first-visit-only", 3);
    let other_account = w52_news_fixture_status(Some(401), "b-only", 5);
    let current = w52_news_fixture_status(
        Some(302), "<p>\u{65c5}\u{1f642} <em>caf\u{e9}</em> &amp; fin</p>", 0,
    );
    let duplicate_card = w52_news_fixture_status(Some(302), "duplicate-payload", 99);
    let purchase = r#"<div data-appid="91" class="blotter_block"><div class="blotter_gamepurchase">
        <div class="blotter_author_block"><a data-miniprofile="22">Buyer</a> bought a game</div>
        <div class="blotter_gamepurchase_content"><div class="blotter_gamepurchase_text">Game &amp; add-on</div></div>
        </div></div>"#;
    let instant = Instant::now();
    let mut cache = Cache::default();

    cache.activate_home_activity(41, 3, true);
    let Some(Request::ScopedHomeActivity(first)) = cache.begin_home_activity_fixture_at(
        41, 3, "french", instant.checked_sub(Duration::from_secs(6)).unwrap(),
    ) else { panic!("initial A request") };
    cache.apply(&Response::ScopedHomeActivity { ticket: first, result: Ok(make(&removed, 93)) });
    assert!(cache.home_activity(41, "french").unwrap().as_ref().unwrap()
        .posts[0].url.ends_with("/status/301"));
    let Some(Request::ScopedHomeActivity(cancelled_a)) =
        cache.begin_home_activity_fixture_at(41, 3, "french", instant)
    else { panic!("explicit A refresh") };
    assert!(cache.begin_home_activity_fixture_at(41, 3, "french", instant).is_none());
    assert!(cache.begin_home_activity(41, 3, "french", false).is_none());
    cache.invalidate_home_activity();
    assert!(cache.home_activity(41, "french").is_none());

    cache.activate_home_activity(42, 4, true);
    let Some(Request::ScopedHomeActivity(old_b)) = cache.begin_home_activity(42, 4, "french", false)
    else { panic!("B request") };
    cache.apply(&Response::ScopedHomeActivity {
        ticket: cancelled_a.clone(), result: Ok(make(&removed, 80)),
    });
    assert!(cache.home_activity(42, "french").is_none(), "late A cannot answer B");
    cache.apply(&Response::ScopedHomeActivity {
        ticket: old_b.clone(), result: Ok(make(&other_account, 79)),
    });
    assert_eq!(cache.home_activity(42, "french").unwrap().as_ref().unwrap()
        .posts[0].text, "b-only");
    assert!(cache.home_activity(41, "french").is_none());

    cache.activate_home_activity(41, 5, true);
    assert!(cache.home_activity(41, "french").is_none(), "same owner must not replay prior login");
    assert!(cache.begin_home_activity(41, 3, "french", false).is_none());
    let Some(Request::ScopedHomeActivity(new_a)) = cache.begin_home_activity(41, 5, "french", false)
    else { panic!("A re-login request") };
    cache.apply(&Response::ScopedHomeActivity {
        ticket: new_a.clone(), result: Ok(make(&format!("{purchase}{current}{duplicate_card}"), 67)),
    });
    // The accepted stream no longer contains A's old row. Neither stale login
    // nor a duplicate completion may restore it or replace this mixed page.
    cache.apply(&Response::ScopedHomeActivity {
        ticket: old_b, result: Ok(make(&other_account, 78)),
    });
    cache.apply(&Response::ScopedHomeActivity {
        ticket: cancelled_a, result: Ok(make(&removed, 77)),
    });
    cache.apply(&Response::ScopedHomeActivity {
        ticket: new_a, result: Ok(make(&removed, 76)),
    });
    let feed = cache.home_activity(41, "french").unwrap().as_ref().unwrap();
    assert_eq!(feed.next, 67);
    assert_eq!(feed.posts.len(), 2);
    let [purchase, status] = feed.posts.as_slice() else { unreachable!() };
    assert_eq!((purchase.kind, purchase.app_id, purchase.text.as_str()),
        (PostKind::Purchase, 91, "Game & add-on"));
    assert_eq!((status.kind, status.app_id, status.text.as_str(), status.comment_count()),
        (PostKind::Status, 42, "\u{65c5}\u{1f642} caf\u{e9} & fin", Some(0)));
    assert!(status.url.ends_with("/status/302"));
    assert!(cache.home_activity(42, "french").is_none());
}
