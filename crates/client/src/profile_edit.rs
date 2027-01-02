//! Editing your own profile, the way Steam's "Edit Profile" pages do it:
//! name, real name, custom URL, location and summary, privacy settings,
//! avatar, profile items you own (backgrounds, mini profile backgrounds,
//! avatar frames, animated avatars), themes, and featured badge.
//!
//! Adapted from upstream SteamInRust PR #74 / #101 by madonchik123.
//!
//! The current values come from the edit page's own data; saving uses the
//! same steamcommunity.com calls as the page, and items, themes, and the
//! featured badge use the Player service over the Steam connection.

pub mod private_apps;

use crate::market::Web;
use model::{PointRewardCommunityKey, PointRewardInventoryEntry, ProfileEdit, ProfileItemChoice, ProfilePrivacy};
use net::Connection;
use proto::*;
use serde_json::Value;

const COMMUNITY: &str = "https://steamcommunity.com";
const MAX_AVATAR_BYTES: usize = 16 * 1024 * 1024;

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(|s| s.as_str()).unwrap_or_default().to_string()
}

fn num(v: &Value, k: &str) -> Option<i64> {
    let x = v.get(k)?;
    x.as_i64().or_else(|| x.as_str().and_then(|s| s.parse().ok()))
}

/// A `data-…="{json}"` attribute of a page, unescaped and parsed.
pub fn data_attr(body: &str, name: &str) -> Option<Value> {
    let start = body.find(&format!("{name}=\""))? + name.len() + 2;
    let end = body[start..].find('"')? + start;
    let raw = body[start..end]
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    serde_json::from_str(&raw).ok()
}

/// Zeroes represent an unknown panel, not any preset to send to Steam.
pub fn complete_privacy(p: ProfilePrivacy) -> bool {
    [p.profile, p.games, p.playtime, p.friends, p.inventory, p.gifts]
        .into_iter().all(|v| (1..=3).contains(&v)) && p.comments <= 2
}

fn read_privacy(privacy: &Value) -> Option<ProfilePrivacy> {
    let levels = privacy.get("PrivacySettings")?;
    let level = |name| num(levels, name).filter(|v| (1..=3).contains(v)).map(|v| v as u8);
    Some(ProfilePrivacy {
        profile: level("PrivacyProfile")?,
        inventory: level("PrivacyInventory")?,
        gifts: level("PrivacyInventoryGifts")?,
        games: level("PrivacyOwnedGames")?,
        playtime: level("PrivacyPlaytime")?,
        friends: level("PrivacyFriendsList")?,
        comments: num(privacy, "eCommentPermission").filter(|v| (0..=2).contains(v))? as u8,
    })
}

/// Read the edit page's data (`data-profile-edit`).
pub fn parse(body: &str) -> Result<ProfileEdit, String> {
    let d = data_attr(body, "data-profile-edit").ok_or("Steam's edit page didn't have the profile's details")?;
    Ok(parse_edit_details(&d))
}

fn parse_edit_details(d: &Value) -> ProfileEdit {
    let loc = d.get("LocationData").cloned().unwrap_or(Value::Null);
    let privacy = d.get("Privacy").and_then(read_privacy).unwrap_or_default();
    ProfileEdit {
        persona_name: text(d, "strPersonaName"),
        real_name: text(d, "strRealName"),
        custom_url: text(d, "strCustomURL"),
        summary: text(d, "strSummary"),
        country: text(&loc, "locCountryCode"),
        state: text(&loc, "locStateCode"),
        city: num(&loc, "locCityCode").filter(|c| *c > 0).map(|c| c.to_string()).unwrap_or_default(),
        location_text: [text(&loc, "locCity"), text(&loc, "locState"), text(&loc, "locCountry")]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        privacy,
        hide_awards: d.get("ProfilePreferences").and_then(|x| num(x, "hide_profile_awards")).unwrap_or(0) == 1,
        theme: d.get("ActiveTheme").map(|t| text(t, "theme_id")).unwrap_or_default(),
        themes: d
            .get("rgAvailableThemes")
            .and_then(|t| t.as_array())
            .into_iter()
            .flatten()
            .map(|t| (text(t, "theme_id"), text(t, "title")))
            .filter(|t| !t.0.is_empty())
            .collect(),
        ..Default::default()
    }
}

// ProfileItem.communityitemid is the inventory instance, not item_type,
// defid or appid. A response category confers ownership; an explicitly
// contradictory class is not accepted (SteamDeckStartupMovie = 17).
fn startup_movie_choice(i: &ProfileItem) -> Option<ProfileItemChoice> {
    if i.communityitemid() == 0 || i.item_class.is_some_and(|class| class != 17) {
        return None;
    }
    let app_id = i.appid();
    let movie = model::art::startup_movie_url(app_id, i.movie_mp4())
        .filter(|url| url.ends_with(".mp4"))
        .or_else(|| model::art::startup_movie_url(app_id, i.movie_webm())
            .filter(|url| url.ends_with(".webm")))?;
    let large = model::art::startup_movie_art_url(app_id, i.image_large()).unwrap_or_default();
    let image = model::art::startup_movie_art_url(app_id, i.image_small())
        .unwrap_or_else(|| large.clone());
    Some(ProfileItemChoice {
        id: i.communityitemid(),
        name: if i.item_title().is_empty() { i.name() } else { i.item_title() }.to_string(),
        image, app_id, large, movie, app_name: String::new(),
    })
}

// Retain the returned order, collapse exact repeats, and retire *all*
// choices for a conflicting inventory ID, including a malformed repeat.
fn startup_movies(items: &[ProfileItem]) -> Vec<ProfileItemChoice> {
    use std::collections::{HashMap, hash_map::Entry};
    let mut by_id = HashMap::new();
    let mut order = Vec::new();
    for item in items {
        let id = item.communityitemid();
        if id == 0 {
            continue;
        }
        let choice = startup_movie_choice(item);
        match by_id.entry(id) {
            Entry::Vacant(e) => { order.push(id); e.insert(choice); }
            Entry::Occupied(mut e) => {
                if e.get() != &choice { e.insert(None); }
            }
        }
    }
    order.into_iter().filter_map(|id| by_id.remove(&id).flatten()).collect()
}

// Owned identity survives absent, malformed or cross-app media. Preserve
// both independently validated formats for the later playback policy.
fn startup_movie_entry(item: &ProfileItem) -> Option<model::StartupMovieEntry> {
    if item.item_class.is_some_and(|class| class != 17) {
        return None;
    }
    model::StartupMovieEntry::from_owned(ProfileItemChoice {
        id: item.communityitemid(),
        name: if item.item_title().is_empty() { item.name() } else { item.item_title() }.to_string(),
        image: item.image_small().to_string(),
        app_id: item.appid(),
        large: item.image_large().to_string(),
        ..Default::default()
    }, item.movie_mp4(), item.movie_webm())
}

fn startup_movie_inventory(items: &[ProfileItem]) -> Result<model::StartupMovieInventory, model::StartupMovieFailure> {
    use std::collections::{HashMap, hash_map::Entry};
    let mut by_id = HashMap::new();
    let mut order = Vec::new();
    for item in items {
        let id = item.communityitemid();
        if id == 0 { continue; }
        let entry = startup_movie_entry(item);
        match by_id.entry(id) {
            Entry::Vacant(e) => { order.push(id); e.insert((item, entry)); }
            Entry::Occupied(mut e) => {
                // Compare the full original wire row as well as its validated
                // projection: two conflicting bad URLs must not become an
                // apparently exact repeat just because both were rejected.
                if e.get().0 != item || e.get().1 != entry { e.get_mut().1 = None; }
            }
        }
    }
    let entries = order.into_iter().filter_map(|id| by_id.remove(&id).and_then(|(_, entry)| entry)).collect();
    model::StartupMovieInventory::from_entries(entries, items.len())
}

// The transport-only worker has no Web argument, no PICS, equipped or
// badge dependencies. The injected future is the real owned RPC in production.
async fn read_startup_movie_inventory<F, E>(
    current: impl Fn() -> bool,
    timeout: std::time::Duration,
    fetch: F,
) -> Result<model::StartupMovieInventory, model::StartupMovieFailure>
where
    F: std::future::Future<Output = Result<CPlayerGetProfileItemsOwnedResponse, E>>,
{
    use model::StartupMovieFailure::*;
    if !current() { return Err(TransportChanged); }
    let result = tokio::time::timeout(timeout, fetch).await;
    if !current() { return Err(TransportChanged); }
    match result {
        Ok(Ok(owned)) => startup_movie_inventory(&owned.steam_deck_startup_movies),
        Ok(Err(_)) => Err(RequestFailed),
        Err(_) => Err(Timeout),
    }
}

pub(crate) async fn load_startup_movies(
    conn: &Connection, owner: u64, language: &str,
) -> Result<model::StartupMovieInventory, model::StartupMovieFailure> {
    let request = CPlayerGetProfileItemsOwnedRequest {
        language: Some(language.to_string()), ..Default::default()
    };
    read_startup_movie_inventory(
        || owner != 0 && conn.is_logged_on() && conn.steam_id() == owner,
        std::time::Duration::from_secs(15),
        conn.call("Player.GetProfileItemsOwned#1", &request),
    ).await
}

// Positive evidence only from the protocol's owned categories. An instance
// identifies duplicate or equipped rows; it is never used as a catalog key.
type PointRewardOwnedTypes = std::collections::BTreeMap<u64, Option<PointRewardCommunityKey>>;

fn point_reward_item_key(item: &ProfileItem, class: u32) -> Option<PointRewardCommunityKey> {
    if item.communityitemid() == 0 || item.item_class.is_some_and(|wire| wire != class) {
        return None;
    }
    PointRewardCommunityKey::new(item.appid(), class, item.item_type?)
}

fn point_reward_owned_types(owned: &CPlayerGetProfileItemsOwnedResponse) -> PointRewardOwnedTypes {
    let mut types = PointRewardOwnedTypes::new();
    for (class, items) in [
        (3, &owned.profile_backgrounds),
        (8, &owned.profile_modifiers),
        (13, &owned.mini_profile_backgrounds),
        (14, &owned.avatar_frames),
        (15, &owned.animated_avatars),
        (16, &owned.steam_deck_keyboard_skins),
        (17, &owned.steam_deck_startup_movies),
    ] {
        for item in items {
            if item.communityitemid() == 0 {
                continue;
            }
            let key = point_reward_item_key(item, class);
            types.entry(item.communityitemid()).and_modify(|old| {
                if *old != key {
                    *old = None;
                }
            }).or_insert(key);
        }
    }
    types
}

fn point_reward_inventory(
    owned: PointRewardOwnedTypes,
    equipped: Option<&CPlayerGetProfileItemsEquippedResponse>,
) -> Vec<PointRewardInventoryEntry> {
    let in_use = equipped.map(|q| [
        (3, q.profile_background.as_ref()),
        (13, q.mini_profile_background.as_ref()),
        (14, q.avatar_frame.as_ref()),
        (15, q.animated_avatar.as_ref()),
    ]);
    owned.into_iter().filter_map(|(id, key)| {
        let key = key?;
        let equipped = in_use.as_ref().is_some_and(|items| items.iter().any(|&(class, item)| {
            item.is_some_and(|item| item.communityitemid() == id
                && point_reward_item_key(item, class) == Some(key))
        }));
        Some(PointRewardInventoryEntry { key, equipped })
    }).collect()
}

/// Your profile's editable details, privacy, owned items, themes, and featured badge.
pub async fn load(web: &Web, conn: &Connection, language: &str) -> Result<ProfileEdit, String> {
    let body = crate::market::page(web, &format!("{COMMUNITY}/profiles/{}/edit/info", web.me)).await?;
    let mut e = parse_complete_general(&body)?;
    let startup_owner = web.me;
    let startup_owner_matches = || startup_owner != 0
        && conn.is_logged_on() && conn.steam_id() == startup_owner;
    let startup_request_scoped = startup_owner_matches();
    let mut reward_types = None;
    let owned: Result<CPlayerGetProfileItemsOwnedResponse, _> = conn
        .call("Player.GetProfileItemsOwned#1", &CPlayerGetProfileItemsOwnedRequest { language: Some(language.to_string()), ..Default::default() })
        .await;
    if let Ok(o) = owned {
        let full = |s: &str| if s.is_empty() { String::new() } else { model::art::community_item(s) };
        let list = |l: &[ProfileItem]| -> Vec<ProfileItemChoice> {
            l.iter()
                .map(|i| ProfileItemChoice {
                    id: i.communityitemid(),
                    name: Some(i.item_title().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| i.name().to_string()),
                    image: Some(i.image_small()).filter(|s| !s.is_empty()).or(Some(i.image_large())).map(model::art::community_item).unwrap_or_default(),
                    app_id: i.appid(),
                    large: full(i.image_large()),
                    movie: full(i.movie_mp4()),
                    app_name: String::new(),
                })
                .collect()
        };
        e.backgrounds = list(&o.profile_backgrounds);
        e.mini_backgrounds = list(&o.mini_profile_backgrounds);
        e.frames = list(&o.avatar_frames);
        e.animated_avatars = list(&o.animated_avatars);
        if startup_request_scoped && startup_owner_matches() {
            e.startup_movies = startup_movies(&o.steam_deck_startup_movies);
            e.startup_movies_owner = startup_owner;
            reward_types = Some(point_reward_owned_types(&o));
        }
        // Which game each item comes from, by name.
        let mut apps: Vec<u32> = e
            .backgrounds
            .iter()
            .chain(&e.mini_backgrounds)
            .chain(&e.frames)
            .chain(&e.animated_avatars)
            .chain(&e.startup_movies)
            .map(|i| i.app_id)
            .filter(|a| *a != 0)
            .collect();
        apps.sort_unstable();
        apps.dedup();
        if !apps.is_empty() {
            if let Ok(names) = crate::pics::names(conn, &apps).await {
                let names: std::collections::HashMap<u32, String> = names.into_iter().collect();
                for i in e
                    .backgrounds
                    .iter_mut()
                    .chain(e.mini_backgrounds.iter_mut())
                    .chain(e.frames.iter_mut())
                    .chain(e.animated_avatars.iter_mut())
                    .chain(e.startup_movies.iter_mut())
                {
                    i.app_name = names.get(&i.app_id).cloned().unwrap_or_default();
                }
            }
        }
    }
    let equipped: Result<CPlayerGetProfileItemsEquippedResponse, _> = conn
        .call("Player.GetProfileItemsEquipped#1", &CPlayerGetProfileItemsEquippedRequest { steamid: Some(web.me), language: Some(language.to_string()) })
        .await;
    if let Ok(q) = &equipped {
        let id = |i: &Option<ProfileItem>| i.as_ref().map(|i| i.communityitemid()).unwrap_or(0);
        e.equipped = [id(&q.profile_background), id(&q.mini_profile_background), id(&q.avatar_frame), id(&q.animated_avatar)];
        e.background_full = q.profile_background.as_ref().is_some_and(|i| i.equipped_flags() & 1 != 0);
    }
    let badge: Result<CPlayerGetFavoriteBadgeResponse, _> =
        conn.call("Player.GetFavoriteBadge#1", &CPlayerGetFavoriteBadgeRequest { steamid: Some(web.me) }).await;
    if let Ok(b) = badge {
        e.favorite_badge = if b.has_favorite_badge() { b.badgeid() } else { 0 };
    }
    // Subsequent awaits may outlive the login; the surrounding LoginEvents
    // gate also retires old reads before publishing to State.
    if !startup_owner_matches() {
        e.startup_movies.clear();
        e.startup_movies_owner = 0;
        e.startup_movies_epoch = 0;
    } else if let Some(types) = reward_types {
        e.point_reward_inventory = point_reward_inventory(types, equipped.as_ref().ok());
    }
    Ok(e)
}

/// Minimal General projection, independent of Privacy and owned items.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GeneralValues {
    pub name: String, pub real: String, pub url: String, pub summary: String, pub hide: bool,
    pub location: (String, String, String, String),
}

impl GeneralValues {
    pub fn read(e: &ProfileEdit) -> Self {
        Self { name: e.persona_name.clone(), real: e.real_name.clone(), url: e.custom_url.clone(),
            summary: e.summary.clone(), hide: e.hide_awards,
            location: (e.country.clone(), e.state.clone(), e.city.clone(), e.location_text.clone()) }
    }
    pub fn apply(&self, e: &mut ProfileEdit) {
        e.persona_name.clone_from(&self.name); e.real_name.clone_from(&self.real);
        e.custom_url.clone_from(&self.url); e.summary.clone_from(&self.summary);
        e.hide_awards = self.hide;
        e.country.clone_from(&self.location.0); e.state.clone_from(&self.location.1);
        e.city.clone_from(&self.location.2); e.location_text.clone_from(&self.location.3);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GeneralTicket { pub owner: model::SteamId, pub epoch: u64, pub serial: u64 }

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GeneralOutcome { Accepted, Rejected(String), Unconfirmed }

/// The browser edit/info data, not an owned-items/privacy RPC or a display
/// name cached in the client. Do not accept a missing edit form as a read.
pub async fn read_general(web: &Web) -> Result<GeneralValues, String> {
    let body = crate::market::page(web, &format!("{COMMUNITY}/profiles/{}/edit/info", web.me)).await?;
    Ok(GeneralValues::read(&parse_complete_general(&body)?))
}

/// Both initial editor drafts and post-write readback need an authoritative
/// full form. An absent location key isn't the user's explicit empty value.
fn parse_complete_general(body: &str) -> Result<ProfileEdit, String> {
    let d = data_attr(body, "data-profile-edit").ok_or("Profile details unavailable")?;
    let loc = d.get("LocationData");
    if d.get("strPersonaName")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().is_empty())
        || ["strRealName", "strCustomURL", "strSummary"]
            .iter()
            .any(|k| d.get(*k).and_then(Value::as_str).is_none())
        || ["locCountryCode", "locStateCode"].iter().any(|k| {
            loc.and_then(|v| v.get(*k))
                .and_then(Value::as_str)
                .is_none()
        })
        || !loc
            .and_then(|v| num(v, "locCityCode"))
            .is_some_and(|v| v >= 0)
        || !matches!(
            d.get("ProfilePreferences")
                .and_then(|v| num(v, "hide_profile_awards")),
            Some(0 | 1)
        )
    {
        return Err("Incomplete profile details".into());
    }
    Ok(parse_edit_details(&d))
}

fn general_form(session_id: &str, e: &ProfileEdit) -> [(&'static str, String); 17] {
    [
        ("sessionID", session_id.into()),
        ("type", "profileSave".into()),
        ("weblink_1_title", String::new()),
        ("weblink_1_url", String::new()),
        ("weblink_2_title", String::new()),
        ("weblink_2_url", String::new()),
        ("weblink_3_title", String::new()),
        ("weblink_3_url", String::new()),
        ("personaName", e.persona_name.clone()),
        ("real_name", e.real_name.clone()),
        ("customURL", e.custom_url.clone()),
        ("country", e.country.clone()),
        ("state", e.state.clone()),
        ("city", e.city.clone()),
        ("summary", e.summary.clone()),
        (
            "hide_profile_awards",
            if e.hide_awards { "1" } else { "0" }.into(),
        ),
        ("json", "1".into()),
    ]
}

async fn post_general(web: &Web, e: &ProfileEdit) -> Result<(reqwest::StatusCode, Value), String> {
    let form = general_form(&web.session_id, e);
    let r = web
        .http
        .post(format!("{COMMUNITY}/profiles/{}/edit/", web.me))
        .header("Referer", format!("{COMMUNITY}/profiles/{}/edit/info", web.me))
        .form(&form)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = r.status();
    let v: Value = r.json().await.unwrap_or(Value::Null);
    Ok((status, v))
}

/// Preserve the traditional API and messages for existing callers.
pub async fn save_info(web: &Web, e: &ProfileEdit) -> Result<(), String> {
    let (status, v) = post_general(web, e).await?;
    match num(&v, "success") {
        Some(1) => Ok(()),
        _ => Err(Some(text(&v, "errmsg")).filter(|m| !m.is_empty()).map(|m| strip_tags(&m)).unwrap_or_else(|| format!("Steam answered {status}"))),
    }
}

pub async fn save_general(web: &Web, value: &GeneralValues) -> GeneralOutcome {
    let mut e = ProfileEdit::default();
    value.apply(&mut e);
    let Ok((status, v)) = post_general(web, &e).await else { return GeneralOutcome::Unconfirmed; };
    general_outcome(status, &v)
}

fn general_outcome(status: reqwest::StatusCode, v: &Value) -> GeneralOutcome {
    if !status.is_success() { return GeneralOutcome::Unconfirmed; }
    match num(v, "success") {
        Some(1) => GeneralOutcome::Accepted,
        Some(_) => GeneralOutcome::Rejected(strip_tags(&text(v,"errmsg"))),
        None => GeneralOutcome::Unconfirmed,
    }
}

fn strip_tags(s: &str) -> String {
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
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Save privacy settings (1 private, 2 friends only, 3 public; comments:
/// 0 friends only, 1 public, 2 private).
pub async fn save_privacy(web: &Web, p: &ProfilePrivacy) -> Result<(), String> {
    if !complete_privacy(*p) { return Err("Steam returned no verified profile privacy settings.".into()); }
    let privacy = serde_json::json!({
        "PrivacyProfile": p.profile,
        "PrivacyInventory": p.inventory,
        "PrivacyInventoryGifts": p.gifts,
        "PrivacyOwnedGames": p.games,
        "PrivacyPlaytime": p.playtime,
        "PrivacyFriendsList": p.friends,
    });
    let r = web
        .http
        .post(format!("{COMMUNITY}/profiles/{}/ajaxsetprivacy/", web.me))
        .header("Referer", format!("{COMMUNITY}/profiles/{}/edit/settings", web.me))
        .form(&[("sessionid", web.session_id.clone()), ("Privacy", privacy.to_string()), ("eCommentPermission", p.comments.to_string())])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = r.status();
    let v: Value = r.json().await.unwrap_or(Value::Null);
    match num(&v, "success") {
        Some(1) => Ok(()),
        _ => Err(format!("Steam answered {status}")),
    }
}

/// Read an avatar file safely before uploading (refuses symlinks/non-regular
/// files, never blocks on FIFOs, and enforces `MAX_AVATAR_BYTES` on the open fd).
pub fn read_avatar_file(path: &std::path::Path) -> Result<(Vec<u8>, String), String> {
    use std::io::Read;
    let pre = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if pre.file_type().is_symlink() || !pre.is_file() {
        return Err("Avatar path must be a regular image file".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (pre.file_attributes() & 0x0400) != 0 {
            return Err("Avatar path must be a regular image file".into());
        }
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = opts.open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("Avatar path must be a regular image file".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (meta.file_attributes() & 0x0400) != 0 {
            return Err("Avatar path must be a regular image file".into());
        }
    }
    if meta.len() > MAX_AVATAR_BYTES as u64 {
        return Err("Avatar file is too large (max 16 MB)".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_AVATAR_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_AVATAR_BYTES {
        return Err("Avatar file is too large (max 16 MB)".into());
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "avatar.jpg".into());
    Ok((bytes, name))
}

fn avatar_mime(bytes: &[u8]) -> Result<&'static str, String> {
    if bytes.is_empty() {
        return Err("Avatar file is empty".into());
    }
    if bytes.len() > MAX_AVATAR_BYTES {
        return Err("Avatar file is too large (max 16 MB)".into());
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Ok("image/png");
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return Ok("image/jpeg");
    }
    Err("Choose a valid JPEG or PNG image".into())
}

/// Upload a picture as your avatar (JPEG or PNG).
pub async fn upload_avatar(web: &Web, bytes: Vec<u8>, file_name: &str) -> Result<(), String> {
    let mime = avatar_mime(&bytes)?;
    let part = reqwest::multipart::Part::bytes(bytes).file_name(file_name.to_string()).mime_str(mime).map_err(|e| e.to_string())?;
    let form = reqwest::multipart::Form::new()
        .part("avatar", part)
        .text("type", "player_avatar_image")
        .text("sId", web.me.to_string())
        .text("sessionid", web.session_id.clone())
        .text("doSub", "1")
        .text("json", "1");
    let r = web
        .http
        .post(format!("{COMMUNITY}/actions/FileUploader/"))
        .header("Referer", format!("{COMMUNITY}/profiles/{}/edit/avatar", web.me))
        .multipart(form)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = r.status();
    let v: Value = r.json().await.unwrap_or(Value::Null);
    if v.get("success").and_then(|s| s.as_bool()) == Some(true) {
        Ok(())
    } else {
        Err(Some(text(&v, "message")).filter(|m| !m.is_empty()).unwrap_or_else(|| format!("Steam answered {status}")))
    }
}

/// Which kind of profile item: 0 background, 1 mini profile background,
/// 2 avatar frame, 3 animated avatar. `id` 0 takes it off.
pub async fn equip(conn: &Connection, kind: u8, id: u64) -> Result<(), String> {
    let item = Some(id);
    let r = match kind {
        0 => conn.call::<_, CPlayerSetProfileBackgroundResponse>("Player.SetProfileBackground#1", &CPlayerSetProfileBackgroundRequest { communityitemid: item }).await.map(|_| ()),
        1 => conn.call::<_, CPlayerSetMiniProfileBackgroundResponse>("Player.SetMiniProfileBackground#1", &CPlayerSetMiniProfileBackgroundRequest { communityitemid: item }).await.map(|_| ()),
        2 => conn.call::<_, CPlayerSetAvatarFrameResponse>("Player.SetAvatarFrame#1", &CPlayerSetAvatarFrameRequest { communityitemid: item }).await.map(|_| ()),
        _ => conn.call::<_, CPlayerSetAnimatedAvatarResponse>("Player.SetAnimatedAvatar#1", &CPlayerSetAnimatedAvatarRequest { communityitemid: item }).await.map(|_| ()),
    };
    r.map_err(|e| e.to_string())
}

/// Steam's "Full Screen" (flag 1) or "Original Size" for a background.
pub async fn set_background_full(conn: &Connection, id: u64, full: bool) -> Result<(), String> {
    conn.call::<_, CPlayerSetEquippedProfileItemFlagsResponse>(
        "Player.SetEquippedProfileItemFlags#1",
        &CPlayerSetEquippedProfileItemFlagsRequest { communityitemid: Some(id), flags: Some(full as u32) },
    )
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Feature a community badge on your profile (0 takes it off).
pub async fn set_favorite_badge(conn: &Connection, badge: u32) -> Result<(), String> {
    conn.call::<_, CPlayerSetFavoriteBadgeResponse>("Player.SetFavoriteBadge#1", &CPlayerSetFavoriteBadgeRequest { badgeid: Some(badge), communityitemid: None })
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub async fn set_theme(conn: &Connection, theme: &str) -> Result<(), String> {
    conn.call::<_, CPlayerSetProfileThemeResponse>("Player.SetProfileTheme#1", &CPlayerSetProfileThemeRequest { theme_id: Some(theme.to_string()) })
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn valid_location_segment(seg: &str) -> Result<String, String> {
    if seg.is_empty() || seg == "." || seg == ".." || seg.contains(['/', '\\', '?', '#', '%']) || seg.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("invalid location code".into());
    }
    Ok(crate::market::encode(seg))
}

fn locations_url(country: Option<&str>, state: Option<&str>) -> Result<reqwest::Url, String> {
    let raw = match (country, state) {
        (Some(c), Some(s)) => format!("{COMMUNITY}/actions/QueryLocations/{}/{}", valid_location_segment(c)?, valid_location_segment(s)?),
        (Some(c), None) => format!("{COMMUNITY}/actions/QueryLocations/{}", valid_location_segment(c)?),
        _ => format!("{COMMUNITY}/actions/QueryLocations/"),
    };
    crate::market::validate_steam_url(&raw, "steamcommunity.com")
}

/// Countries (or a country's states, or a state's cities) for the location
/// pickers: (code, name).
pub async fn locations(web: Option<&Web>, country: Option<&str>, state: Option<&str>) -> Result<Vec<(String, String)>, String> {
    let url = locations_url(country, state)?;
    let fallback = crate::http();
    let http = web.map(|w| &w.http).unwrap_or(&fallback);
    let v: Value = http.get(url).send().await.map_err(|e| e.to_string())?.json().await.map_err(|e| e.to_string())?;
    Ok(parse_locations(&v))
}

pub fn parse_locations(v: &Value) -> Vec<(String, String)> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| {
            let code = ["countrycode", "statecode", "cityid"].iter().find_map(|k| x.get(*k).map(|c| c.as_str().map(String::from).unwrap_or_else(|| c.to_string())))?;
            let name = ["countryname", "statename", "cityname"].iter().find_map(|k| x.get(*k).and_then(|n| n.as_str()))?.to_string();
            Some((code, name))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn w52_point_reward_inventory_joins_types_not_instance_ids_and_verifies_equipped() {
        use super::*;
        let item = |id, ty, class, app| ProfileItem {
            communityitemid: Some(id), appid: Some(app), item_type: ty, item_class: Some(class),
            ..Default::default()
        };
        let owned = CPlayerGetProfileItemsOwnedResponse {
            avatar_frames: vec![
                item(81, Some(7), 14, 440),
                item(81, Some(7), 14, 440),
                item(7, None, 14, 440),
                item(90, Some(8), 14, 440),
                item(90, Some(8), 14, 441),
                item(92, Some(9), 13, 440),
            ],
            ..Default::default()
        };
        let equipped = |id, ty, app| CPlayerGetProfileItemsEquippedResponse {
            avatar_frame: Some(item(id, ty, 14, app)), ..Default::default()
        };
        for (id, ty, app, expected) in [
            (81, Some(7), 440, true),
            (7, Some(7), 440, false),
            (81, Some(8), 440, false),
            (81, None, 440, false),
            (81, Some(7), 441, false),
        ] {
            let receipt = point_reward_inventory(
                point_reward_owned_types(&owned), Some(&equipped(id, ty, app)),
            );
            assert_eq!(receipt, vec![PointRewardInventoryEntry {
                key: PointRewardCommunityKey::new(440, 14, 7).unwrap(),
                equipped: expected,
            }]);
        }
        assert!(!point_reward_inventory(point_reward_owned_types(&owned), None)[0].equipped);
    }

    #[test]
    fn w49_startup_movies_are_full_owned_distinct_and_validated() {
        use super::*;
        let fixture = |id, app, movie: &str| ProfileItem {
            communityitemid: Some(id), appid: Some(app), item_class: Some(17),
            movie_mp4: Some(movie.into()), name: Some("Fixture".into()),
            image_small: Some(format!("items/{app}/poster.png")),
            ..Default::default()
        };
        let a = fixture(90, 42, "items/42/clip.mp4");
        let b = ProfileItem {
            movie_webm: Some("https://shared.fastly.steamstatic.com/community_assets/images/items/42/second.webm".into()),
            ..fixture(91, 42, "items/42/poster.png")
        };
        let c = fixture(92, 42, "items/42/clip.mp4");
        let conflicting = fixture(92, 42, "items/42/conflict.mp4");
        let bad = fixture(93, 42, "items/43/clip.mp4");
        let small_only = ProfileItem {
            movie_mp4_small: Some("items/42/small.mp4".into()),
            ..fixture(94, 42, "")
        };
        let wrong_category = ProfileItem { item_class: Some(16), ..fixture(95, 42, "items/42/clip.mp4") };
        let malformed_repeat = fixture(96, 42, "items/42/stable.mp4");
        let invalid_repeat = fixture(96, 42, "https://evil.invalid/clip.mp4");
        let items = startup_movies(&[a.clone(), b, a, c.clone(), conflicting, c,
            bad, small_only, wrong_category, malformed_repeat, invalid_repeat,
            fixture(0, 42, "items/42/clip.mp4")]);
        assert_eq!(items.iter().map(|i| i.id).collect::<Vec<_>>(), [90, 91]);
        assert!(items[0].movie.ends_with("/items/42/clip.mp4"));
        assert!(items[1].movie.ends_with("/items/42/second.webm"));
        assert!(items[0].image.ends_with("/items/42/poster.png"));
        assert_eq!(items[0].app_id, 42);
        assert_eq!(items[0].name, "Fixture");
    }

    #[test]
    fn m29yd_owned_identity_is_independent_of_validated_media_and_conflicts_fail_closed() {
        use super::{ProfileItem, startup_movie_inventory};
        let item = |id, app, mp4: &str, webm: &str| ProfileItem {
            communityitemid: Some(id), appid: Some(app), item_class: Some(17),
            movie_mp4: Some(mp4.into()), movie_webm: Some(webm.into()),
            ..Default::default()
        };
        let valid = item(1, 42, "items/42/a.mp4", "items/42/a.webm");
        let missing = item(2, 42, "", "");
        let crossed = item(3, 42, "items/43/a.mp4", "items/43/a.webm");
        let conflict = item(4, 42, "items/42/a.mp4", "");
        let invalid_repeat = item(4, 42, "", "");
        let wrong_app = item(5, 0, "", "");
        let wrong_class = ProfileItem { item_class: Some(16), ..item(6, 42, "", "") };
        let inventory = startup_movie_inventory(&[
            valid.clone(), missing.clone(), crossed, valid, conflict.clone(), invalid_repeat,
            conflict, wrong_app.clone(), wrong_class.clone(), item(0, 42, "", ""),
        ]).unwrap();
        assert_eq!(inventory.choices().iter().map(|i| i.id).collect::<Vec<_>>(), [1, 2, 3]);
        let entries = inventory.entries();
        assert!(entries[0].mp4().unwrap().ends_with("/42/a.mp4"));
        assert!(entries[0].webm().unwrap().ends_with("/42/a.webm"));
        assert!(entries[0].choice().movie.ends_with("/42/a.mp4"));
        for entry in &entries[1..] {
            assert!(!entry.media_available());
            assert!(entry.choice().movie.is_empty());
        }
        // Absence of media is not absence of ownership.
        assert_eq!(startup_movie_inventory(&[missing]).unwrap().choices()[0].id, 2);
        assert!(startup_movie_inventory(&[]).unwrap().choices().is_empty());
        assert_eq!(startup_movie_inventory(&[wrong_app, wrong_class]),
            Err(model::StartupMovieFailure::InvalidInventory));
        let a = item(7, 42, "items/42/a.mp4", "");
        let b = item(7, 42, "items/42/b.mp4", "");
        assert_eq!(startup_movie_inventory(&[a, b]), Err(model::StartupMovieFailure::InvalidInventory));
        let bad_a = item(8, 42, "items/43/a.mp4", "");
        let bad_b = item(8, 42, "items/44/b.mp4", "");
        assert_eq!(startup_movie_inventory(&[bad_a, bad_b]), Err(model::StartupMovieFailure::InvalidInventory));
    }

    #[tokio::test]
    async fn m29yd_cm_only_owned_worker_reports_empty_failure_timeout_and_transport_change() {
        use super::{CPlayerGetProfileItemsOwnedResponse, ProfileItem, read_startup_movie_inventory};
        use model::StartupMovieFailure::*;
        let timeout = std::time::Duration::from_secs(1);
        let empty = read_startup_movie_inventory(|| true, timeout, std::future::ready(
            Ok::<_, ()>(CPlayerGetProfileItemsOwnedResponse::default()))).await.unwrap();
        assert!(empty.choices().is_empty());
        let item = ProfileItem {
            communityitemid: Some(7), appid: Some(42), item_class: Some(17), ..Default::default()
        };
        // No Web/profile result, PICS, badge or equipped dependency is supplied.
        let receipt = read_startup_movie_inventory(|| true, timeout, std::future::ready(
            Ok::<_, ()>(CPlayerGetProfileItemsOwnedResponse {
                steam_deck_startup_movies: vec![item], ..Default::default()
            }))).await.unwrap();
        assert_eq!(receipt.choices()[0].id, 7);
        assert!(!receipt.entries()[0].media_available());
        assert_eq!(read_startup_movie_inventory(|| true, timeout,
            std::future::ready(Err::<CPlayerGetProfileItemsOwnedResponse, _>(()))).await,
            Err(RequestFailed));
        assert_eq!(read_startup_movie_inventory(|| true, std::time::Duration::ZERO,
            std::future::pending::<Result<CPlayerGetProfileItemsOwnedResponse, ()>>()).await,
            Err(Timeout));
        let live = std::cell::Cell::new(true);
        assert_eq!(read_startup_movie_inventory(|| live.get(), timeout, async {
            live.set(false);
            Ok::<_, ()>(CPlayerGetProfileItemsOwnedResponse::default())
        }).await, Err(TransportChanged));
        assert_eq!(read_startup_movie_inventory(|| false, timeout, async {
            panic!("stale request polled");
            #[allow(unreachable_code)]
            Ok::<_, ()>(CPlayerGetProfileItemsOwnedResponse::default())
        }).await, Err(TransportChanged));
    }

    #[test]
    fn w49_startup_movie_owner_and_legacy_serde_are_fail_closed() {
        use super::*;
        let mut edit = ProfileEdit::default();
        assert!(edit.owned_startup_movies(0).is_none());
        assert!(edit.owned_startup_movies(11).is_none());
        edit.startup_movies_owner = 11;
        assert!(edit.owned_startup_movies(11).is_none());
        edit.startup_movies_epoch = 8;
        assert_eq!(edit.owned_startup_movies(11), Some(&[][..]));
        assert!(edit.owned_startup_movies(22).is_none());
        let mut old = serde_json::to_value(&edit).unwrap();
        old.as_object_mut().unwrap().remove("startup_movies");
        old.as_object_mut().unwrap().remove("startup_movies_owner");
        old.as_object_mut().unwrap().remove("startup_movies_epoch");
        let old: ProfileEdit = serde_json::from_value(old).unwrap();
        assert!(old.startup_movies.is_empty());
        assert_eq!(old.startup_movies_owner, 0);
        assert_eq!(old.startup_movies_epoch, 0);
        assert!(old.owned_startup_movies(11).is_none());
    }

    #[test]
    fn w49_startup_movie_urls_reject_non_media_and_ambiguous_paths() {
        use model::art::{startup_movie_url, startup_movie_art_url};
        assert!(startup_movie_url(42, "items/42/movie.mp4").is_some());
        assert!(startup_movie_url(42, "https://shared.akamai.steamstatic.com/community_assets/images/items/42/movie.webm").is_some());
        for invalid in [
            "https://shared.akamai.steamstatic.com.evil/community_assets/images/items/42/movie.webm",
            "https://user@shared.akamai.steamstatic.com/community_assets/images/items/42/movie.webm",
            "https://shared.akamai.steamstatic.com:443/community_assets/images/items/42/movie.webm",
            "http://shared.akamai.steamstatic.com/community_assets/images/items/42/movie.mp4",
            "items/42/movie.mp4?x=1", "items/42/movie.mp4#x", "items/42/movie%2emp4",
            "items/42/../movie.mp4", "items/42/movie.png", "items/43/movie.mp4",
            "items/42/movie.mp4/", "items/42/.mp4", "items/42/movie name.mp4",
            "items/42/a\\movie.mp4", "file:///items/42/movie.mp4", "//items/42/movie.mp4",
        ] {
            assert!(startup_movie_url(42, invalid).is_none(), "{invalid}");
        }
        assert!(startup_movie_url(0, "items/0/movie.mp4").is_none());
        assert!(startup_movie_art_url(42, "items/42/poster.png").is_some());
        assert!(startup_movie_art_url(42, "items/42/movie.mp4").is_none());
    }

    #[test]
    fn reads_the_edit_page() {
        let body = r#"<div id="profile_edit_config" data-profile-edit="{&quot;strPersonaName&quot;:&quot;Pal &amp; Co&quot;,&quot;strCustomURL&quot;:&quot;pal&quot;,&quot;strRealName&quot;:&quot;&quot;,&quot;strSummary&quot;:&quot;hi&quot;,&quot;LocationData&quot;:{&quot;locCountry&quot;:&quot;Kazakhstan&quot;,&quot;locCountryCode&quot;:&quot;KZ&quot;,&quot;locState&quot;:&quot;&quot;,&quot;locStateCode&quot;:&quot;&quot;,&quot;locCity&quot;:&quot;&quot;,&quot;locCityCode&quot;:0},&quot;Privacy&quot;:{&quot;PrivacySettings&quot;:{&quot;PrivacyProfile&quot;:3,&quot;PrivacyInventory&quot;:2,&quot;PrivacyInventoryGifts&quot;:1,&quot;PrivacyOwnedGames&quot;:3,&quot;PrivacyPlaytime&quot;:3,&quot;PrivacyFriendsList&quot;:3},&quot;eCommentPermission&quot;:0},&quot;ProfilePreferences&quot;:{&quot;hide_profile_awards&quot;:1},&quot;ActiveTheme&quot;:{&quot;theme_id&quot;:&quot;Summer&quot;},&quot;rgAvailableThemes&quot;:[{&quot;theme_id&quot;:&quot;Summer&quot;,&quot;title&quot;:&quot;Summer&quot;}]}"></div>"#;
        let e = super::parse(body).unwrap();
        assert_eq!((e.persona_name.as_str(), e.custom_url.as_str(), e.country.as_str(), e.location_text.as_str()), ("Pal & Co", "pal", "KZ", "Kazakhstan"));
        assert_eq!((e.privacy.inventory, e.privacy.gifts, e.privacy.comments), (2, 1, 0));
        assert!(e.hide_awards);
        assert!(e.city.is_empty());
        assert_eq!(e.theme, "Summer");
        assert_eq!(e.themes, vec![("Summer".into(), "Summer".into())]);
        let l: serde_json::Value = serde_json::from_str(r#"[{"countrycode":"KZ","hasstates":1,"countryname":"Kazakhstan"},{"statecode":"02","statename":"Almaty"},{"cityid":1234,"cityname":"Almaty"}]"#).unwrap();
        assert_eq!(super::parse_locations(&l), vec![("KZ".into(), "Kazakhstan".into()), ("02".into(), "Almaty".into()), ("1234".into(), "Almaty".into())]);
    }

    #[test]
    fn privacy_requires_every_valid_value_and_never_defaults_to_public() {
        let mut privacy = serde_json::json!({
            "PrivacySettings": {
                "PrivacyProfile": "3", "PrivacyInventory": 2, "PrivacyInventoryGifts": 1,
                "PrivacyOwnedGames": 2, "PrivacyPlaytime": 1, "PrivacyFriendsList": 2
            },
            "eCommentPermission": 0
        });
        let valid = super::read_privacy(&privacy).expect("complete privacy receipt");
        assert!(super::complete_privacy(valid));
        assert_eq!((valid.gifts, valid.comments), (1, 0));
        privacy["PrivacySettings"]["PrivacyInventoryGifts"] = serde_json::json!(257);
        assert!(super::read_privacy(&privacy).is_none());
        privacy["PrivacySettings"]["PrivacyInventoryGifts"] = serde_json::Value::Null;
        assert!(super::read_privacy(&privacy).is_none());
        privacy["PrivacySettings"]["PrivacyInventoryGifts"] = serde_json::json!(1);
        privacy["eCommentPermission"] = serde_json::Value::Null;
        assert!(super::read_privacy(&privacy).is_none());
        assert!(!super::complete_privacy(model::ProfilePrivacy::default()));
        let missing = super::parse(r#"<div data-profile-edit="{&quot;strPersonaName&quot;:&quot;Fixture&quot;}"></div>"#).unwrap();
        assert_eq!(missing.persona_name, "Fixture");
        assert!(!super::complete_privacy(missing.privacy));
    }

    #[test]
    fn rejects_bad_location_segments() {
        assert!(super::locations_url(None, None).is_ok());
        assert!(super::locations_url(Some("US"), Some("WA")).is_ok());
        assert!(super::locations_url(Some(".."), None).is_err());
        assert!(super::locations_url(Some("US/../../admin"), None).is_err());
        assert!(super::locations_url(Some("US"), Some("%2e%2e")).is_err());
    }

    #[test]
    fn validates_avatar_upload_inputs() {
        assert!(super::avatar_mime(&[]).is_err());
        assert_eq!(super::avatar_mime(b"\x89PNG\r\n\x1a\nrest").unwrap(), "image/png");
        assert_eq!(super::avatar_mime(b"\xff\xd8\xff\xe0rest").unwrap(), "image/jpeg");
        assert!(super::avatar_mime(b"not an image").is_err());
        // Renamed non-image payload must not pass via extension fallback.
        assert!(super::avatar_mime(b"<html>not png</html>").is_err());
    }
}


#[cfg(test)]
mod general_form_tests {
    use super::*;
    use serde_json::json;

    fn editor_html(details: &Value) -> String {
        let attr = details
            .to_string()
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        format!("<div data-profile-edit=\"{attr}\"></div>")
    }

    fn details() -> Value {
        json!({
            "strPersonaName": "玩家・Zoë",
            "strRealName": "",
            "strCustomURL": "player-test",
            "strSummary": "日本語 & <示例> «été» 🧭",
            "LocationData": {
                "locCountryCode": "JP", "locStateCode": "13", "locCityCode": "810",
                "locCountry": "日本", "locState": "東京都", "locCity": "合成"
            },
            "ProfilePreferences": {"hide_profile_awards": 1},
            "ActiveTheme": {"theme_id": "sample"}
        })
    }

    #[test]
    fn initial_draft_waits_for_authoritative_form() {
        let mut partial = details();
        partial.as_object_mut().unwrap().remove("strSummary");
        assert!(parse_complete_general(&editor_html(&partial)).is_err());
        partial["strSummary"] = json!("");
        let recovered = parse_complete_general(&editor_html(&partial)).unwrap();
        assert_eq!(recovered.summary, "");
        assert_eq!(recovered.persona_name, "玩家・Zoë");
        assert_eq!(recovered.theme, "sample");
    }

    #[test]
    fn partial_location_readback_does_not_become_an_empty_or_modified_draft() {
        for key in ["locCountryCode", "locStateCode", "locCityCode"] {
            let mut partial = details();
            partial["LocationData"].as_object_mut().unwrap().remove(key);
            assert!(
                parse_complete_general(&editor_html(&partial)).is_err(),
                "omitted {key}"
            );
        }
        for city in [json!(null), json!(""), json!(-1), json!("x100")] {
            let mut partial = details();
            partial["LocationData"]["locCityCode"] = city;
            assert!(parse_complete_general(&editor_html(&partial)).is_err());
        }
        let complete = parse_complete_general(&editor_html(&details())).unwrap();
        assert_eq!(
            GeneralValues::read(&complete).location,
            (
                "JP".into(),
                "13".into(),
                "810".into(),
                "合成, 東京都, 日本".into()
            )
        );
    }

    #[test]
    fn request_changes_one_field_but_keeps_multilingual_and_explicit_blank_values() {
        let mut edit = parse_complete_general(&editor_html(&details())).unwrap();
        edit.privacy.friends = 2;
        let before = general_form("synthetic-session", &edit);
        let mut draft = GeneralValues::read(&edit);
        draft.summary = "Résumé 中文 & <演示> 🧭".into();
        draft.apply(&mut edit);
        let after = general_form("synthetic-session", &edit);
        for ((key, old), (same, new)) in before.iter().zip(&after) {
            assert_eq!(key, same);
            if *key == "summary" {
                assert_eq!(old, "日本語 & <示例> «été» 🧭");
                assert_eq!(new, "Résumé 中文 & <演示> 🧭");
            } else {
                assert_eq!(old, new, "{key}");
            }
        }
        assert!(after.iter().any(|(k, v)| *k == "real_name" && v.is_empty()));
        assert!(after.iter().any(|(k, v)| *k == "city" && v == "810"));
        assert_eq!((edit.privacy.friends, edit.theme.as_str()), (2, "sample"));
    }

    #[test]
    fn explicit_location_clear_is_serializable_after_partial_response() {
        let mut recovered = details();
        recovered["LocationData"] = json!({});
        assert!(parse_complete_general(&editor_html(&recovered)).is_err());
        recovered["LocationData"] = json!({
            "locCountryCode": "", "locStateCode": "", "locCityCode": 0
        });
        let edit = parse_complete_general(&editor_html(&recovered)).unwrap();
        let form = general_form("synthetic-session", &edit);
        for k in ["country", "state", "city"] {
            assert!(form.iter().any(|(f, v)| *f == k && v.is_empty()), "{k}");
        }
        assert!(
            form.iter()
                .any(|(k, v)| *k == "customURL" && v == "player-test")
        );
    }
}
