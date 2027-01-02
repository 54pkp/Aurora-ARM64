//! Profile showcases, like Steam's profile page: which showcases a profile
//! has (`Player.GetProfileCustomization`), plus what their slots point at:
//! workshop files and screenshots, the favorite group, and achievements.

use model::{AppId, Showcase, ShowcaseAchievement, ShowcaseFile, ShowcaseGame, ShowcaseGroup, ShowcaseSlot, SteamId, showcase as kind};
use net::Connection;
use proto::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};

const CLAN_BASE: u64 = 103582791429521408;
/// Games whose achievements are looked up per profile.
const MAX_GAMES: usize = 8;

// The numbered slot is scoped to one customization, not the whole profile.
// A contradictory refresh gives us no authoritative item for that position.
fn ordered_slots(slots: &[ProfileCustomizationSlot]) -> Vec<&ProfileCustomizationSlot> {
    let mut numbered: BTreeMap<u32, Option<&ProfileCustomizationSlot>> = BTreeMap::new();
    let mut unnumbered = Vec::new();
    for row in slots {
        if let Some(position) = row.slot {
            numbered
                .entry(position)
                .and_modify(|existing| {
                    if *existing != Some(row) {
                        *existing = None;
                    }
                })
                .or_insert(Some(row));
        } else {
            // Older unnumbered rows are not evidence of position zero.
            unnumbered.push(row);
        }
    }
    numbered.into_values().flatten().chain(unnumbered).collect()
}

fn project_customizations(r: &CPlayerGetProfileCustomizationResponse) -> Vec<Showcase> {
    r
        .customizations
        .iter()
        .filter(|c| c.active.unwrap_or(true))
        .map(|c| Showcase {
            kind: c.customization_type.unwrap_or(0),
            style: c.customization_style.unwrap_or(0),
            slots: ordered_slots(&c.slots)
                .into_iter()
                .map(|s| ShowcaseSlot {
                    app_id: s.appid(),
                    file: (s.publishedfileid() != 0).then(|| ShowcaseFile { id: s.publishedfileid(), ..Default::default() }),
                    asset_id: s.item_assetid(),
                    context_id: s.item_contextid(),
                    title: s.title().to_string(),
                    notes: s.notes().to_string(),
                    account_id: s.accountid(),
                    badge_id: s.badgeid(),
                    border_color: s.border_color(),
                    achievement: None,
                })
                .collect(),
            ..Default::default()
        })
        .filter(|s| s.kind != 0)
        .collect()
}

pub async fn load(conn: &Connection, steam_id: SteamId, language: &str) -> Result<Vec<Showcase>, String> {
    let r: CPlayerGetProfileCustomizationResponse = conn
        .call(
            "Player.GetProfileCustomization#1",
            &CPlayerGetProfileCustomizationRequest { steamid: Some(steam_id), include_inactive_customizations: Some(false), include_purchased_customizations: Some(false) },
        )
        .await
        .map_err(|e| e.to_string())?;
    let mut list = project_customizations(&r);

    // Files: screenshots, artwork, workshop items, guides.
    let ids: Vec<u64> = list.iter().flat_map(|s| s.slots.iter().filter_map(|x| x.file.as_ref().map(|f| f.id))).collect::<BTreeSet<_>>().into_iter().collect();
    if !ids.is_empty() {
        let req = CPublishedFileGetDetailsRequest { publishedfileids: ids, short_description: Some(true), ..Default::default() };
        match conn.call::<_, CPublishedFileGetDetailsResponse>("PublishedFile.GetDetails#1", &req).await {
            Ok(d) => project_showcase_files(&mut list, &d.publishedfiledetails),
            Err(e) => {
                tracing::debug!("showcase files: {e}");
                project_showcase_files(&mut list, &[]);
            }
        }
    }

    // Favorite group.
    for s in list.iter_mut().filter(|s| s.kind == kind::FAVORITE_GROUP) {
        if let Some(account) = s.slots.iter().map(|x| x.account_id).find(|a| *a != 0) {
            s.group = group(CLAN_BASE + account as u64).await;
        }
    }

    // Achievements: favorite game, achievement and completionist showcases.
    let mut apps: Vec<AppId> = Vec::new();
    for s in &list {
        if matches!(s.kind, kind::FAVORITE_GAME | kind::RARE_ACHIEVEMENTS | kind::ACHIEVEMENTS | kind::COMPLETIONIST) {
            for a in s.slots.iter().map(|x| x.app_id).filter(|a| *a != 0) {
                if !apps.contains(&a) && apps.len() < MAX_GAMES {
                    apps.push(a);
                }
            }
        }
    }
    let mut by_app: HashMap<AppId, (ShowcaseGame, HashMap<String, ShowcaseAchievement>)> = HashMap::new();
    for app in apps {
        if let Some(found) = achievements(conn, steam_id, app, language).await {
            by_app.insert(app, found);
        }
    }
    for s in &mut list {
        let mut games = Vec::new();
        for slot in &mut s.slots {
            let Some((game, named)) = by_app.get(&slot.app_id) else { continue };
            if !slot.title.is_empty() {
                slot.achievement = named.get(&slot.title).cloned();
            }
            if matches!(s.kind, kind::FAVORITE_GAME | kind::COMPLETIONIST) && !games.iter().any(|g: &ShowcaseGame| g.app_id == slot.app_id) {
                games.push(game.clone());
            }
        }
        s.games = games;
    }
    Ok(list)
}

// Per-file EResult values; missing details and transient failures are not
// evidence that the selected file is unavailable.
const PUBLISHED_FILE_NOT_FOUND: u32 = 9;
const PUBLISHED_FILE_ACCESS_DENIED: u32 = net::eresult::ACCESS_DENIED as u32;

fn project_showcase_files(list: &mut [Showcase], details: &[PublishedFileDetails]) {
    let mut found: HashMap<u64, Vec<&PublishedFileDetails>> = HashMap::new();
    for details in details.iter().filter(|f| f.result() == 1) {
        found.entry(details.publishedfileid()).or_default().push(details);
    }
    let unavailable: BTreeSet<_> = details
        .iter()
        .filter(|f| matches!(f.result(), PUBLISHED_FILE_NOT_FOUND | PUBLISHED_FILE_ACCESS_DENIED))
        .map(|f| f.publishedfileid())
        .collect();
    for s in list {
        let full = matches!(s.kind, kind::ARTWORK | kind::SINGLE_ARTWORK | kind::SCREENSHOTS);
        // Favorite Guide cards can enrich a bare file ID from the cached profile page,
        // so explicit denial must retire the ID, not merely omit title or image.
        let file_layout = full || matches!(s.kind, kind::WORKSHOP | kind::GUIDES);
        let mut seen = BTreeSet::new();
        for slot in &mut s.slots {
            let Some(file) = slot.file.as_mut() else { continue };
            // Do not let rejected or duplicate IDs consume the renderer's
            // bounded first-N slots. Keep unrelated slot fields untouched.
            if file_layout && (unavailable.contains(&file.id) || !seen.insert(file.id)) {
                slot.file = None;
                continue;
            }
            if let Some(rows) = found.get(&file.id) {
                if let Some((first, rest)) = rows.split_first() {
                    let display = showcase_file_display(first, full);
                    // Conflicting successful replies are not proof of the
                    // selected file's display data. Do not pick by reply order.
                    if rest.iter().all(|d| showcase_file_display(d, full) == display) {
                        let (title, app_id, image) = display;
                        file.title = title.to_string();
                        file.app_id = app_id;
                        file.image = image.map(|(url, fitted)| if fitted { fit_width(url) } else { url.to_string() });
                    }
                }
            }
            // The gallery paints pictures only, unlike Workshop's titled
            // placeholder tiles. Pick the first paintable item as its hero.
            if full && file.image.is_none() {
                slot.file = None;
            }
        }
    }
}

fn showcase_file_display(d: &PublishedFileDetails, full: bool) -> (&str, AppId, Option<(&str, bool)>) {
    let image = if full && d.file_url().starts_with("https://") {
        // fit_width discards the query string.
        Some((d.file_url().split('?').next().unwrap_or(d.file_url()), true))
    } else {
        [d.preview_url(), d.file_url()]
            .into_iter()
            .find(|url| url.starts_with("https://"))
            .map(|url| (url, false))
    };
    (d.title(), d.consumer_appid(), image)
}

/// A user-content picture resized by Steam to the showcase width, keeping
/// its shape and animation (what Steam's profile page asks for).
fn fit_width(url: &str) -> String {
    let base = url.split('?').next().unwrap_or(url);
    format!("{base}?imw=800&ima=fit&impolicy=Letterbox&letterbox=false")
}

/// A game's achievements for one profile: progress, and each achievement by
/// its API name.
async fn achievements(conn: &Connection, steam_id: SteamId, app_id: AppId, language: &str) -> Option<(ShowcaseGame, HashMap<String, ShowcaseAchievement>)> {
    let schema: CPlayerGetGameAchievementsResponse = conn
        .call("Player.GetGameAchievements#1", &CPlayerGetGameAchievementsRequest { appid: Some(app_id), language: Some(language.to_string()), hash_only: Some(false) })
        .await
        .ok()?;
    let theirs: Option<CPlayerGetUserAchievementsResponse> =
        conn.call("Player.GetUserAchievements#1", &CPlayerGetUserAchievementsRequest { steamid: Some(steam_id), appid: Some(app_id) }).await.ok();
    let unlocked: HashMap<u32, u64> = theirs.map(|m| m.achievements.iter().filter(|a| a.unlocked()).map(|a| (a.internal_key(), a.unlock_time() as u64)).collect()).unwrap_or_default();
    let image = |file: &str| if file.is_empty() { String::new() } else { format!("https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/{app_id}/{file}") };
    let mut game = ShowcaseGame { app_id, ..Default::default() };
    let mut named = HashMap::new();
    let mut got: Vec<(f32, ShowcaseAchievement)> = Vec::new();
    for a in schema.achievements.iter().filter(|a| !a.archived()) {
        let percent: f32 = a.player_percent_unlocked().parse().unwrap_or(100.0);
        let has = unlocked.contains_key(&a.internal_key());
        let entry = ShowcaseAchievement {
            name: a.localized_name().to_string(),
            description: a.localized_desc().to_string(),
            icon: image(if has || a.icon_gray().is_empty() { a.icon() } else { a.icon_gray() }),
            percent,
        };
        game.total += 1;
        if has {
            game.unlocked += 1;
            if percent < 10.0 {
                game.rare += 1;
            }
            got.push((percent, entry.clone()));
        }
        named.insert(a.internal_name().to_string(), ShowcaseAchievement { icon: image(a.icon()), ..entry });
    }
    got.sort_by(|a, b| a.0.total_cmp(&b.0));
    game.recent = got.into_iter().take(6).map(|g| g.1).collect();
    (game.total > 0).then_some((game, named))
}

/// A Steam group's name, avatar and member counts (its public XML).
async fn group(gid: u64) -> Option<ShowcaseGroup> {
    let body = crate::http()
        .get(format!("https://steamcommunity.com/gid/{gid}/memberslistxml/?xml=1"))
        .send()
        .await
        .ok()?
        .text()
        .await
        .ok()?;
    parse_group(&body)
}

fn xml_field(body: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let start = body.find(&open)? + open.len();
    let end = body[start..].find(&format!("</{tag}>"))? + start;
    let raw = body[start..end].trim();
    let raw = raw.strip_prefix("<![CDATA[").and_then(|r| r.strip_suffix("]]>")).unwrap_or(raw);
    Some(decode_entities(raw.trim()))
}

/// Steam HTML-escapes group names even inside CDATA ("yanna &lt;3").
fn decode_entities(s: &str) -> String {
    let mut out = s.to_string();
    for (from, to) in [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&#039;", "'"), ("&apos;", "'"), ("&nbsp;", " ")] {
        out = out.replace(from, to);
    }
    out.replace("&amp;", "&")
}

fn parse_group(body: &str) -> Option<ShowcaseGroup> {
    let num = |tag: &str| xml_field(body, tag).and_then(|v| v.replace(',', "").parse().ok()).unwrap_or(0);
    let name = xml_field(body, "groupName").filter(|n| !n.is_empty())?;
    let url = xml_field(body, "groupURL").map(|u| format!("https://steamcommunity.com/groups/{u}")).unwrap_or_default();
    Some(ShowcaseGroup {
        name,
        headline: xml_field(body, "headline").unwrap_or_default(),
        url,
        avatar: xml_field(body, "avatarFull").filter(|a| a.starts_with("https://")),
        members: num("memberCount"),
        in_game: num("membersInGame"),
        online: num("membersOnline"),
        in_chat: num("membersInChat"),
    })
}

#[cfg(test)]
mod tests {
    use super::{ProfileCustomizationSlot, ordered_slots};

    fn slot(position: Option<u32>, file: u64) -> ProfileCustomizationSlot {
        ProfileCustomizationSlot {
            slot: position,
            publishedfileid: Some(file),
            ..Default::default()
        }
    }

    fn files(rows: &[ProfileCustomizationSlot]) -> Vec<u64> {
        ordered_slots(rows).into_iter().map(|row| row.publishedfileid()).collect()
    }

    #[test]
    fn w53_m28v_numbered_slots_are_reordered_and_ambiguous_positions_are_not_rendered() {
        let first = slot(Some(0), 10);
        let repeated = slot(Some(2), 20);
        let last = slot(Some(4), 40);
        let conflict = slot(Some(0), 11);
        let legacy = slot(None, 90);
        assert_eq!(
            files(&[last.clone(), repeated.clone(), first.clone(), repeated.clone(), legacy.clone()]),
            vec![10, 20, 40, 90]
        );
        assert_eq!(
            files(&[first.clone(), conflict.clone(), first.clone(), last.clone(), repeated.clone()]),
            vec![20, 40]
        );
        assert_eq!(files(&[last, conflict, first.clone(), repeated]), vec![20, 40]);
        // A later authoritative snapshot is independent; no retired slot
        // from a previous customization or refresh remains in this one.
        assert_eq!(files(&[legacy.clone(), first]), vec![10, 90]);
        assert_eq!(files(&[legacy, slot(None, 80)]), vec![90, 80]);
    }

    #[test]
    fn reads_group_xml() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><memberList><groupID64>103582791429521408</groupID64><groupDetails><groupName><![CDATA[yanna <3]]></groupName><groupURL><![CDATA[yannaa]]></groupURL><avatarFull><![CDATA[https://avatars.example/x_full.jpg]]></avatarFull><memberCount>2</memberCount><membersInChat>0</membersInChat><membersInGame>0</membersInGame><membersOnline>2</membersOnline></groupDetails></memberList>"#;
        let g = super::parse_group(xml).unwrap();
        assert_eq!(g.name, "yanna <3");
        assert_eq!(g.url, "https://steamcommunity.com/groups/yannaa");
        assert_eq!(g.avatar.as_deref(), Some("https://avatars.example/x_full.jpg"));
        assert_eq!((g.members, g.in_game, g.online, g.in_chat), (2, 0, 2, 0));
        assert!(super::parse_group("<memberList></memberList>").is_none());
        // Steam escapes names inside CDATA too.
        let escaped = xml.replace("yanna <3", "yanna &lt;3 &amp; co");
        assert_eq!(super::parse_group(&escaped).unwrap().name, "yanna <3 & co");
    }
}

#[cfg(test)]
mod file_projection_tests {
    use super::*;
    fn card(kind: i32, ids: &[u64]) -> Showcase {
        Showcase { kind, slots: ids.iter().map(|&id| ShowcaseSlot {
            app_id: 4242, notes: "同じ順序 / À suivre".into(),
            file: (id != 0).then(|| ShowcaseFile { id, ..Default::default() }),
            ..Default::default()
        }).collect(), ..Default::default() }
    }
    fn detail(id: u64, result: u32, title: &str, preview: &str, full: &str) -> PublishedFileDetails {
        PublishedFileDetails { publishedfileid: Some(id), result: Some(result),
            title: Some(title.into()), preview_url: Some(preview.into()), file_url: Some(full.into()),
            consumer_appid: Some(570), ..Default::default() }
    }
    fn files(s: &Showcase) -> Vec<&ShowcaseFile> {
        s.slots.iter().filter_map(|s| s.file.as_ref()).collect()
    }
    #[test]
    fn workshop_first_four_keep_valid_later_choices_and_previewless_cards() {
        let mut s = [card(kind::WORKSHOP, &[10, 20, 20, 30, 40, 50, 60]),
                     card(kind::WORKSHOP, &[20])];
        project_showcase_files(&mut s, &[
            detail(10, 9, "removed", "", ""), detail(30, 15, "private", "https://example.test/not-for-view", ""),
            detail(30, 1, "stale counterpart", "https://example.test/stale", ""),
            detail(20, 1, "工作坊 / Élan", "", ""), detail(40, 1, "Ж", "http://example.test/no", "https://example.test/full"),
            detail(50, 1, "中", "https://example.test/preview", ""),
            detail(60, 1, "語", "https://example.test/last", "")
        ]);
        let f = files(&s[0]);
        assert_eq!(f.iter().take(4).map(|f| f.id).collect::<Vec<_>>(), [20, 40, 50, 60]);
        assert_eq!(f[0].title, "工作坊 / Élan");
        assert!(f[0].image.is_none());
        assert_eq!(f[1].image.as_deref(), Some("https://example.test/full"));
        assert_eq!(f[2].app_id, 570);
        assert_eq!(s[0].slots[0].notes, "同じ順序 / À suivre");
        assert_eq!(files(&s[1])[0].id, 20); // dedupe is per showcase
    }
    #[test]
    fn gallery_skips_unpaintable_slots_and_uses_next_valid_picture_at_full_size() {
        let mut s = [card(kind::ARTWORK, &[1, 2, 3, 3, 4, 5, 6, 7])];
        let details = [
            detail(1, 1, "blank", "", "http://example.test/no"),
            detail(3, 1, "封面", "https://example.test/thumb", "https://example.test/main?x=1"),
            detail(4, 1, "A", "https://example.test/a", ""), detail(5, 1, "B", "https://example.test/b", ""),
            detail(6, 1, "C", "https://example.test/c", ""), detail(7, 1, "D", "https://example.test/d", ""),
        ];
        project_showcase_files(&mut s, &details);
        let f = files(&s[0]);
        assert_eq!(f.iter().map(|x| x.id).collect::<Vec<_>>(), [3,4,5,6,7]);
        assert_eq!(f[0].image.as_deref(), Some("https://example.test/main?imw=800&ima=fit&impolicy=Letterbox&letterbox=false"));
        assert_eq!(f[0].title, "封面");
    }
    #[test]
    fn unknown_results_are_not_treated_as_denied_and_non_file_showcases_keep_slots() {
        let mut s = [card(kind::WORKSHOP, &[11, 12]), card(kind::MY_GUIDES, &[13, 13]), card(kind::BADGES, &[14])];
        project_showcase_files(&mut s, &[detail(12, 20, "", "", ""), detail(13, 9, "", "", "")]);
        assert_eq!(files(&s[0]).iter().map(|f| f.id).collect::<Vec<_>>(), [11, 12]);
        assert_eq!(files(&s[1]).len(), 2);
        assert_eq!(files(&s[2])[0].id, 14);
    }

    #[test]
    fn m49d_conflicting_success_details_cannot_select_the_showcase_hero_by_reply_order() {
        let early = detail(10, 1, "own caption", "https://example.test/own", "https://example.test/own-full");
        let mut late = detail(10, 1, "different caption", "https://example.test/other", "");
        late.consumer_appid = Some(730);
        let valid = detail(20, 1, "valid next", "https://example.test/good-preview", "https://example.test/good-full");
        let duplicate = valid.clone();
        let denied = detail(30, 15, "private", "", "");
        let stale = detail(30, 1, "cached image", "https://example.test/cached", "");
        for details in [
            [early.clone(), late.clone(), early.clone(), valid.clone(), denied.clone(), stale.clone(), duplicate.clone()],
            [late, early.clone(), early, duplicate, valid, stale, denied],
        ] {
            let mut rows = [
                card(kind::ARTWORK, &[0, 10, 10, 30, 20]),
                card(kind::ARTWORK, &[20, 10]),
                card(kind::WORKSHOP, &[10, 10, 20]),
            ];
            project_showcase_files(&mut rows, &details);
            assert_eq!(files(&rows[0]).iter().map(|f| f.id).collect::<Vec<_>>(), [20]);
            assert_eq!(files(&rows[1]).iter().map(|f| f.id).collect::<Vec<_>>(), [20]);
            assert_eq!(files(&rows[0])[0].image.as_deref(), Some("https://example.test/good-full?imw=800&ima=fit&impolicy=Letterbox&letterbox=false"));
            let workshop = files(&rows[2]);
            assert_eq!(workshop.iter().map(|f| f.id).collect::<Vec<_>>(), [10, 20]);
            assert!(workshop[0].image.is_none());
            assert!(workshop[0].title.is_empty());
            assert_eq!(workshop[0].app_id, 0);
            assert_eq!(workshop[1].title, "valid next");
            assert_eq!(rows[0].slots[1].notes, "同じ順序 / À suivre");
            assert_eq!(rows[0].slots[1].app_id, 4242);
        }
    }

    #[test]
    fn m49d_gallery_uses_matching_projected_image_despite_unused_preview_differences() {
        let a = detail(21, 1, "same", "https://example.test/preview-a", "https://example.test/full?a=1");
        let b = detail(21, 1, "same", "https://example.test/preview-b", "https://example.test/full?b=1");
        for details in [[a.clone(), b.clone()], [b, a]] {
            let mut rows = [card(kind::ARTWORK, &[21]), card(kind::WORKSHOP, &[21])];
            project_showcase_files(&mut rows, &details);
            assert_eq!(files(&rows[0])[0].image.as_deref(), Some("https://example.test/full?imw=800&ima=fit&impolicy=Letterbox&letterbox=false"));
            assert_eq!(files(&rows[0])[0].title, "same");
            assert!(files(&rows[1])[0].image.is_none());
        }
    }

    #[test]
    fn m50p_denied_guide_slots_cannot_feed_stale_html_after_reorder_or_empty_refresh() {
        let customization = |active, slots| ProfileCustomization {
            customization_type: Some(kind::GUIDES), active: Some(active), slots,
            ..Default::default()
        };
        let wire_slot = |position, file| ProfileCustomizationSlot {
            slot: Some(position), publishedfileid: Some(file),
            appid: Some(4242), notes: Some("synthetic slot note".into()),
            ..Default::default()
        };
        let good = detail(20, 1, "current guide", "https://example.test/good", "");
        let denied = detail(10, 15, "private guide", "", "");
        let removed = detail(30, 9, "removed", "", "");
        let stale = detail(10, 1, "old private caption", "https://example.test/old", "");
        let irrelevant = detail(99, 1, "another profile's file", "https://example.test/foreign", "");
        let transient = detail(40, 20, "temporary", "", "");
        // Reorder numbered slots, leave a contradictory position, duplicate one
        // public guide, and simulate stale successful metadata plus authoritative denial.
        for reverse in [false, true] {
            let mut slots = vec![wire_slot(4, 20), wire_slot(0, 10), wire_slot(5, 20),
                wire_slot(1, 30), wire_slot(2, 40), wire_slot(3, 50), wire_slot(3, 51)];
            let mut details = vec![good.clone(), denied.clone(), stale.clone(), removed.clone(),
                irrelevant.clone(), transient.clone()];
            if reverse { slots.reverse(); details.reverse(); }
            let r = CPlayerGetProfileCustomizationResponse {
                customizations: vec![customization(false, vec![wire_slot(0, 99)]),
                    customization(true, slots)], ..Default::default()
            };
            let mut list = project_customizations(&r);
            assert_eq!(list.len(), 1);
            project_showcase_files(&mut list, &details);
            // The desktop guide iterator accepts every nonzero file id, including
            // a blank placeholder; leaving ID 10 or 30 would let stale HTML paint
            // or navigate to that denied/removed file. Missing detail isn't denial.
            let f = files(&list[0]);
            assert_eq!(f.iter().map(|x| x.id).collect::<Vec<_>>(), [40, 20]);
            assert!(f[0].title.is_empty() && f[0].image.is_none());
            assert_eq!(f[1].title, "current guide");
            assert_eq!(list[0].slots[0].notes, "synthetic slot note");
            assert_eq!(list[0].slots[0].app_id, 4242);
            // New responses replace the previous roster; stale details alone
            // cannot create a guide on a hidden, shortened or empty profile.
            let mut short = project_customizations(&CPlayerGetProfileCustomizationResponse {
                customizations: vec![customization(true, vec![wire_slot(0, 20)])],
                ..Default::default()
            });
            project_showcase_files(&mut short, &details);
            assert_eq!(files(&short[0]).iter().map(|f| f.id).collect::<Vec<_>>(), [20]);
            let mut empty = project_customizations(&CPlayerGetProfileCustomizationResponse {
                customizations: vec![customization(true, vec![]), customization(false, vec![wire_slot(0, 99)])],
                ..Default::default()
            });
            project_showcase_files(&mut empty, &details);
            assert_eq!(empty.len(), 1);
            assert!(files(&empty[0]).is_empty());
            assert!(project_customizations(&CPlayerGetProfileCustomizationResponse::default()).is_empty());
        }
    }
}
