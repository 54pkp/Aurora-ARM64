//! Game inventories (ISteamInventory in our steamclient): the player's items
//! for one game and its item definitions, through Steam's Inventory service
//! like Steam's client does. Changes (drops, consuming, crafting) happen only
//! when the game asks for them.

use crate::ipc::protocol::{InvItem, InventoryOp, PropValue, Reply};
use model::AppId;
use net::{Connection, eresult};
use proto::*;

fn code(e: &net::Error) -> i32 {
    match e {
        net::Error::EResult(c, _) => *c,
        _ => eresult::FAIL,
    }
}

fn text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn number<T: std::str::FromStr + Default>(o: &serde_json::Map<String, serde_json::Value>, key: &str) -> T {
    o.get(key).map(text).and_then(|s| s.parse().ok()).unwrap_or_default()
}

/// Items from the service's `item_json` (plus removed ones, flagged).
pub fn items(item_json: &str, removed: &[u64]) -> Vec<InvItem> {
    let list: Vec<serde_json::Value> = serde_json::from_str(item_json).unwrap_or_default();
    let mut out: Vec<InvItem> = list
        .iter()
        .filter_map(|v| v.as_object())
        .map(|o| {
            let quantity: u32 = number(o, "quantity");
            // "state" lists flags by name; tradability comes as a timestamp/flag.
            let state = o.get("state").map(text).unwrap_or_default();
            let mut flags = 0u16;
            if state.contains("notrade") || o.get("tradable").is_some_and(|t| t == &serde_json::Value::Bool(false)) {
                flags |= 1;
            }
            if quantity == 0 {
                flags |= 0x200;
            }
            InvItem {
                id: number(o, "itemid"),
                def: number(o, "itemdefid"),
                quantity: quantity.min(u16::MAX as u32) as u16,
                flags,
                props: o.iter().map(|(k, v)| (k.clone(), text(v))).collect(),
            }
        })
        .collect();
    for id in removed {
        if !out.iter().any(|i| i.id == *id) {
            out.push(InvItem { id: *id, flags: 0x100, props: vec![("itemid".into(), id.to_string())], ..Default::default() });
        }
    }
    out
}

fn reply(r: Result<CInventoryResponse, net::Error>) -> Reply {
    match r {
        Ok(r) => Reply::Inventory { eresult: eresult::OK, items: items(r.item_json(), &r.removeditemids), ticket: r.ticket().to_vec() },
        Err(e) => {
            tracing::info!("inventory: {e}");
            Reply::Inventory { eresult: code(&e), items: Vec::new(), ticket: Vec::new() }
        }
    }
}

fn now() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as u32).unwrap_or(0)
}

/// Validate the requested shape only. The Inventory service remains authoritative
/// for ownership, exchange rules, granted drops, and allowed item properties.
fn valid_game_op(op: &InventoryOp) -> bool {
    let valid_item = |id: u64| id != 0 && id != u64::MAX;
    match op {
        InventoryOp::Consume { item, quantity } => valid_item(*item) && *quantity > 0,
        InventoryOp::Exchange { generate, destroy } => *generate > 0 && !destroy.is_empty()
            && destroy.iter().all(|(id, qty)| valid_item(*id) && *qty > 0),
        InventoryOp::Transfer { source, quantity, dest } => valid_item(*source) && *source != *dest && *quantity > 0,
        InventoryOp::Drop { def } => *def > 0,
        InventoryOp::Modify(rows) => !rows.is_empty() && rows.iter().all(|(id, name, val)| valid_item(*id)
            && !name.is_empty() && !matches!(val, Some(PropValue::Float(f)) if !f.is_finite())),
        _ => true,
    }
}

pub async fn run(conn: &Connection, app_id: AppId, me: u64, op: InventoryOp) -> Reply {
    if app_id == 0 || me == 0 || !valid_game_op(&op) {
        return Reply::Inventory { eresult: 8, items: Vec::new(), ticket: Vec::new() };
    }
    let all = || CInventoryGetInventoryRequest { appid: Some(app_id), steamid: Some(me) };
    match op {
        InventoryOp::All => reply(conn.call("Inventory.GetInventory#1", &all()).await),
        InventoryOp::ByIds(ids) => match conn.call::<_, CInventoryResponse>("Inventory.GetInventory#1", &all()).await {
            Ok(r) => {
                let mut list = items(r.item_json(), &[]);
                list.retain(|i| ids.contains(&i.id));
                Reply::Inventory { eresult: eresult::OK, items: list, ticket: r.ticket().to_vec() }
            }
            Err(e) => Reply::Inventory { eresult: code(&e), items: Vec::new(), ticket: Vec::new() },
        },
        InventoryOp::Consume { item, quantity } => reply(
            conn.call(
                "Inventory.ConsumeItem#1",
                &CInventoryConsumeItemRequest { appid: Some(app_id), itemid: Some(item), quantity: Some(quantity), steamid: Some(me), ..Default::default() },
            )
            .await,
        ),
        InventoryOp::Exchange { generate, destroy } => reply(
            conn.call(
                "Inventory.ExchangeItem#1",
                &CInventoryExchangeItemRequest {
                    appid: Some(app_id),
                    steamid: Some(me),
                    materialsitemid: destroy.iter().map(|d| d.0).collect(),
                    materialsquantity: destroy.iter().map(|d| d.1).collect(),
                    outputitemdefid: Some(generate as u64),
                },
            )
            .await,
        ),
        InventoryOp::Transfer { source, quantity, dest } if dest == 0 || dest == u64::MAX => reply(
            conn.call("Inventory.SplitItemStack#1", &CInventorySplitItemStackRequest { appid: Some(app_id), itemid: Some(source), quantity: Some(quantity), steamid: Some(me) }).await,
        ),
        InventoryOp::Transfer { source, quantity, dest } => reply(
            conn.call(
                "Inventory.CombineItemStacks#1",
                &CInventoryCombineItemStacksRequest { appid: Some(app_id), fromitemid: Some(source), destitemid: Some(dest), quantity: Some(quantity), steamid: Some(me) },
            )
            .await,
        ),
        InventoryOp::Drop { def } => {
            reply(conn.call("Inventory.ConsumePlaytime#1", &CInventoryConsumePlaytimeRequest { appid: Some(app_id), itemdefid: Some(def as u64) }).await)
        }
        InventoryOp::Promo(defs) => {
            let defs: Vec<u64> = if defs.is_empty() {
                match promo(conn, app_id, me).await {
                    Ok(d) => d.into_iter().map(|d| d as u64).collect(),
                    Err(e) => return Reply::Inventory { eresult: e, items: Vec::new(), ticket: Vec::new() },
                }
            } else {
                defs.into_iter().map(|d| d as u64).collect()
            };
            if defs.is_empty() {
                return Reply::Inventory { eresult: eresult::OK, items: Vec::new(), ticket: Vec::new() };
            }
            reply(conn.call("Inventory.AddPromoItem#1", &CInventoryAddItemRequest { appid: Some(app_id), itemdefid: defs, steamid: Some(me), notify: Some(true), ..Default::default() }).await)
        }
        InventoryOp::Generate(list) => reply(
            conn.call(
                "Inventory.DevGenerateItem#1",
                &CInventoryAddItemRequest {
                    appid: Some(app_id),
                    itemdefid: list.iter().map(|l| l.0 as u64).collect(),
                    itemquantity: list.iter().map(|l| l.1).collect(),
                    steamid: Some(me),
                    notify: Some(true),
                    ..Default::default()
                },
            )
            .await,
        ),
        InventoryOp::Modify(changes) => {
            use c_inventory_modify_items_request::ItemPropertyUpdate;
            let updates = changes
                .into_iter()
                .map(|(item, name, value)| {
                    let mut u = ItemPropertyUpdate { itemid: Some(item), property_name: Some(name), remove_property: Some(value.is_none()), ..Default::default() };
                    match value {
                        Some(PropValue::Str(s)) => u.property_value_string = Some(s),
                        Some(PropValue::Bool(b)) => u.property_value_bool = Some(b),
                        Some(PropValue::Int(i)) => u.property_value_int = Some(i),
                        Some(PropValue::Float(f)) => u.property_value_float = Some(f),
                        None => {}
                    }
                    u
                })
                .collect();
            reply(conn.call("Inventory.SafeModifyItems#1", &CInventoryModifyItemsRequest { appid: Some(app_id), steamid: Some(me), updates, timestamp: Some(now()) }).await)
        }
    }
}

async fn promo(conn: &Connection, app_id: AppId, me: u64) -> Result<Vec<i32>, i32> {
    conn.call::<_, CInventoryGetEligiblePromoItemDefIDsResponse>("Inventory.GetEligiblePromoItemDefIDs#1", &CInventoryGetEligiblePromoItemDefIDsRequest { appid: Some(app_id), steamid: Some(me) })
        .await
        .map(|r| r.itemdefids.into_iter().map(|d| d as i32).collect())
        .map_err(|e| code(&e))
}

pub async fn promo_items(conn: &Connection, app_id: AppId, me: u64) -> Reply {
    match promo(conn, app_id, me).await {
        Ok(defs) => Reply::PromoItems { eresult: eresult::OK, defs },
        Err(eresult) => Reply::PromoItems { eresult, defs: Vec::new() },
    }
}

use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_META_BYTES: usize = 64 * 1024;
const MAX_ARCHIVE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CACHE_BYTES: usize = MAX_ARCHIVE_BYTES + 1024;

/// Item definition digests from Steam are hex hashes (e.g. SHA-1 / MD5).
pub fn is_valid_digest(d: &str) -> bool {
    !d.is_empty() && d.len() <= 128 && d.bytes().all(|b| b.is_ascii_hexdigit())
}

type DefinitionRows = Vec<(i32, Vec<(String, String)>)>;

/// Only a recognized, fully parsed archive is an authoritative snapshot.
/// An empty array is valid; a missing array or a malformed row isn't one.
fn defs(app_id: AppId, json: &str) -> Option<DefinitionRows> {
    let json = json.trim_end_matches(|c: char| c == '\0' || c.is_whitespace()).trim_start().trim_start_matches('\u{feff}');
    let val: serde_json::Value = serde_json::from_str(json).ok()?;
    let same_app = |v: &serde_json::Value| {
        v.get("appid").is_none_or(|id| text(id).parse::<AppId>().ok() == Some(app_id))
    };
    if !same_app(&val) { return None; }
    let list = val.as_array().or_else(|| val.get("items")?.as_array()).or_else(|| {
        let response = val.get("response")?;
        if !same_app(response) { return None; }
        response.get("items")?.as_array()
    })?;
    list.iter().map(|row| {
        let o = row.as_object()?;
        if !same_app(row) { return None; }
        let id = text(o.get("itemdefid")?).parse::<i32>().ok()?;
        Some((id, o.iter().map(|(k, v)| (k.clone(), text(v))).collect()))
    }).collect()
}

/// Parse `digest` from `IInventoryService/GetItemDefMeta/v1` JSON response.
fn parse_web_digest(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let d = v.get("response")?.get("digest")?.as_str()?;
    is_valid_digest(d).then(|| d.to_string())
}

async fn read_bounded(mut resp: reqwest::Response, max_bytes: usize) -> Option<String> {
    if let Some(len) = resp.content_length()
        && len > max_bytes as u64
    {
        return None;
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return None;
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf).ok()
}

/// The digest of the game's current item definitions. Tries Steam CM first
/// (with and without `routing_appid`), then falls back to `IInventoryService/GetItemDefMeta/v1`
/// using a web access token generated for the signed-in account.
async fn digest(conn: &Connection, app_id: AppId, me: u64, refresh_token: &str) -> Option<String> {
    let req = CInventoryGetItemDefMetaRequest { appid: Some(app_id) };
    let header = CMsgProtoBufHeader { target_job_name: Some("Inventory.GetItemDefMeta#1".into()), routing_appid: Some(app_id), ..Default::default() };
    if let Ok(m) = conn
        .request_with(net::emsg::SERVICE_METHOD_CALL_FROM_CLIENT, header, &req)
        .await
        .and_then(|p| p.check()?.body::<CInventoryGetItemDefMetaResponse>())
        && is_valid_digest(m.digest())
    {
        return Some(m.digest().to_string());
    }
    if let Ok(m) = conn.call::<_, CInventoryGetItemDefMetaResponse>("Inventory.GetItemDefMeta#1", &req).await
        && is_valid_digest(m.digest())
    {
        return Some(m.digest().to_string());
    }
    if !refresh_token.is_empty() && me != 0 {
        let token_req = CAuthenticationAccessTokenGenerateForAppRequest {
            refresh_token: Some(refresh_token.to_string()),
            steamid: Some(me),
            ..Default::default()
        };
        if let Ok(tok) = conn.call::<_, CAuthenticationAccessTokenGenerateForAppResponse>("Authentication.GenerateAccessTokenForApp#1", &token_req).await
            && !tok.access_token().is_empty()
        {
            if let Ok(resp) = crate::http()
                .get("https://api.steampowered.com/IInventoryService/GetItemDefMeta/v1/")
                .timeout(Duration::from_secs(15))
                .query(&[("access_token", tok.access_token()), ("appid", &app_id.to_string())])
                .send()
                .await
                && resp.status().is_success()
                && let Some(body) = read_bounded(resp, MAX_META_BYTES).await
                && let Some(d) = parse_web_digest(&body)
            {
                return Some(d);
            }
        }
    }
    tracing::info!("item definitions of {app_id}: could not obtain item-def digest");
    None
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedDefs {
    digest: String,
    body: String,
}

fn cache_path(cache_dir: &Path, app_id: AppId) -> PathBuf {
    cache_dir.join(format!("itemdefs_{app_id}.json"))
}

fn load_cached_defs(cache_dir: &Path, app_id: AppId) -> Option<CachedDefs> {
    let path = cache_path(cache_dir, app_id);
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_CACHE_BYTES as u64 {
        return None;
    }
    let raw = std::fs::read_to_string(&path).ok()?;
    let cached: CachedDefs = serde_json::from_str(&raw).ok()?;
    (cached.body.len() <= MAX_ARCHIVE_BYTES && is_valid_digest(&cached.digest)).then_some(cached)
}

fn save_cached_defs(cache_dir: &Path, app_id: AppId, digest: &str, body: &str) {
    if !is_valid_digest(digest) || body.len() > MAX_ARCHIVE_BYTES {
        return;
    }
    let _ = std::fs::create_dir_all(cache_dir);
    let path = cache_path(cache_dir, app_id);
    // Each concurrent fetch writes its own temp file before atomically replacing
    // this app's cache; an interrupted write leaves the previous archive intact.
    if let Ok(json) = serde_json::to_vec(&CachedDefs { digest: digest.into(), body: body.into() })
        && json.len() <= MAX_CACHE_BYTES
        && let Ok(mut tmp) = tempfile::NamedTempFile::new_in(cache_dir)
        && std::io::Write::write_all(tmp.as_file_mut(), &json).is_ok()
    {
        let _ = tmp.persist(path);
    }
}

/// The game's item definitions (the archive is public, keyed by its digest,
/// cached on disk by `(app_id, digest)` so repeated launches and offline mode work).
pub async fn item_defs(conn: &Connection, app_id: AppId, me: u64, refresh_token: &str, cache_dir: &Path) -> Reply {
    let current = digest(conn, app_id, me, refresh_token).await;
    item_defs_with(cache_dir, app_id, current.as_deref(), fetch_archive).await
}

async fn fetch_archive(app_id: AppId, digest: String) -> Option<(reqwest::StatusCode, Option<String>)> {
    let url = format!("https://api.steampowered.com/IGameInventory/GetItemDefArchive/v0001?appid={app_id}&digest={digest}");
    let resp = match crate::http().get(url).timeout(Duration::from_secs(15)).send().await {
        Ok(r) => r,
        Err(e) => { tracing::info!("item definitions of {app_id}: {e}"); return None; }
    };
    let status = resp.status();
    let body = if status.is_success() { read_bounded(resp, MAX_ARCHIVE_BYTES).await } else { None };
    Some((status, body))
}

// The injected boundary is only the public HTTP transport. Tests exercise the
// real cache, status/size checks, parsing, persistence and wire reply.
async fn item_defs_with<F: std::future::Future<Output = Option<(reqwest::StatusCode, Option<String>)>>>(
    cache_dir: &Path, app_id: AppId, current: Option<&str>, fetch: impl FnOnce(AppId, String) -> F,
) -> Reply {
    let mut cached = load_cached_defs(cache_dir, app_id)
        .and_then(|c| Some((c.digest, defs(app_id, &c.body)?)));
    if let Some(digest) = current.filter(|d| is_valid_digest(d)) {
        if let Some((_, rows)) = cached.take_if(|(d, _)| d.as_str() == digest) {
            return Reply::ItemDefs { app_id: Some(app_id), stale: false, defs: rows };
        }
        if let Some((status, Some(body))) = fetch(app_id, digest.into()).await
            && status.is_success() && body.len() <= MAX_ARCHIVE_BYTES
            && let Some(rows) = defs(app_id, &body)
        {
            // Preserve legitimate empty archives and never tag old data with a new digest.
            save_cached_defs(cache_dir, app_id, digest, &body);
            return Reply::ItemDefs { app_id: Some(app_id), stale: false, defs: rows };
        }
    }
    match cached {
        Some((_, rows)) => Reply::ItemDefs { app_id: Some(app_id), stale: true, defs: rows },
        None => Reply::Err { message: "item definitions unavailable".into() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_mutations_preserve_the_requested_quantity_and_shape() {
        for invalid in [InventoryOp::Consume { item: 9, quantity: 0 },
            InventoryOp::Exchange { generate: 1, destroy: vec![] },
            InventoryOp::Transfer { source: 7, quantity: 4, dest: 7 }, InventoryOp::Drop { def: 0 },
            InventoryOp::Modify(vec![(7, "quality".into(), Some(PropValue::Float(f32::NAN)))])] {
            assert!(!valid_game_op(&invalid));
        }
        for op in [InventoryOp::Consume { item: 9, quantity: 1 },
            InventoryOp::Exchange { generate: 3, destroy: vec![(9, 2)] },
            InventoryOp::Transfer { source: 7, quantity: 4, dest: u64::MAX }, InventoryOp::Drop { def: 17 },
            InventoryOp::Modify(vec![(7, "label".into(), None)])] {
            let wire = serde_json::to_vec(&op).unwrap();
            assert!(valid_game_op(&serde_json::from_slice(&wire).unwrap()));
        }
    }

    #[test]
    fn definition_framing_preserves_utf8_properties() {
        let raw = r#"{"items":null,"response":{"items":[{"itemdefid":20,"name":"披风"}]}}"#;
        let d = defs(480, &format!("\u{feff}{raw}\0 \n")).unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].0, 20);
        assert!(d[0].1.contains(&("name".into(), "披风".into())));
        for empty in ["[]", r#"{"items":[]}"#, r#"{"response":{"items":[]}}"#] {
            assert_eq!(defs(480, empty), Some(vec![]));
        }
        for invalid in ["{", "null", "{}", r#"{"response":{"items":null}}"#,
            r#"[{"itemdefid":1},{}]"#, r#"[{"appid":481,"itemdefid":20}]"#] {
            assert!(defs(480, invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn parses_items_and_defs() {
        let j = r#"[{"accountid":"1","itemid":"1001","quantity":3,"originalitemid":"1001","itemdefid":"10","appid":480,"acquired":"20240101T000000Z","state":"","origin":"playtime"}]"#;
        let it = items(j, &[77]);
        assert_eq!((it[0].id, it[0].def, it[0].quantity, it[0].flags), (1001, 10, 3, 0));
        assert!(it[0].props.contains(&("origin".to_string(), "playtime".to_string())));
        assert_eq!((it[1].id, it[1].flags), (77, 0x100));
        let d = defs(480, "[{\"itemdefid\":10,\"name\":\"Hat\",\"tradable\":true}]\0").unwrap();
        assert_eq!(d[0].0, 10);
        assert!(d[0].1.contains(&("tradable".to_string(), "true".to_string())));
        // Also parses wrapped response form.
        let wrapped = defs(480, r#"{"response":{"items":[{"itemdefid":"20","name":"Cape"}]}}"#).unwrap();
        assert_eq!(wrapped.len(), 1);
        assert_eq!(wrapped[0].0, 20);
    }

    #[test]
    fn validates_digest_and_caches_defs() {
        assert!(is_valid_digest("0123456789abcdefABCDEF"));
        assert!(!is_valid_digest(""));
        assert!(!is_valid_digest("abc&appid=999"));
        assert!(!is_valid_digest("../etc/passwd"));
        assert_eq!(parse_web_digest(r#"{"response":{"modified":1,"digest":"deadbeef"}}"#).as_deref(), Some("deadbeef"));
        assert_eq!(parse_web_digest(r#"{"response":{"digest":"../bad"}}"#), None);

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let body = r#"[{"itemdefid":42,"name":"Sword"}]"#;
        save_cached_defs(dir, 480, "deadbeef", body);
        let loaded = load_cached_defs(dir, 480).unwrap();
        assert_eq!(loaded.digest, "deadbeef");
        let parsed = defs(480, &loaded.body).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, 42);
        assert!(load_cached_defs(dir, 481).is_none());
        save_cached_defs(dir, 480, "c0ffee", "[]");
        let loaded = load_cached_defs(dir, 480).unwrap();
        assert_eq!(loaded.digest, "c0ffee");
        assert_eq!(defs(480, &loaded.body), Some(vec![]));
    }

    #[tokio::test]
    async fn itemdef_archive_failures_keep_prior_known_properties() {
        use reqwest::StatusCode;
        use std::future::ready;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let app = 149_480;
        let known = r#"[{"itemdefid":20,"name":"披风","tags":"rare"}]"#;
        let expected = defs(app, known).unwrap();
        let fetch = |status, body: &'static str| move |_: AppId, _: String| ready(Some((status, Some(body.to_owned()))));
        let verify = |reply, game, stale_expected, expected: &DefinitionRows| match reply {
            Reply::ItemDefs { app_id, stale, defs } => {
                assert_eq!(app_id, Some(game));
                assert_eq!(stale, stale_expected);
                assert_eq!(&defs, expected);
            }
            other => panic!("unexpected reply: {other:?}"),
        };
        verify(item_defs_with(dir, app, Some("aa"), fetch(StatusCode::OK, known)).await, app, false, &expected);
        verify(item_defs_with(dir, app, Some("bb"), |requested, digest| {
            assert_eq!(requested, app);
            assert_eq!(digest, "bb");
            ready(Some((StatusCode::OK, Some("{".into()))))
        }).await, app, true, &expected);
        assert_eq!(load_cached_defs(dir, app).unwrap().digest, "aa");
        verify(item_defs_with(dir, app, Some("bb"), fetch(StatusCode::BAD_GATEWAY, "[]")).await, app, true, &expected);
        assert!(matches!(item_defs_with(dir, app + 1, Some("aa"), fetch(StatusCode::OK, "{")).await, Reply::Err { .. }));
        // Same announced digest as the failed fetch: the explicit retry gets an
        // authoritative empty archive, which persists across offline launches.
        verify(item_defs_with(dir, app, Some("bb"), fetch(StatusCode::OK, r#"{"items":[]}"#)).await, app, false, &vec![]);
        assert_eq!(load_cached_defs(dir, app).unwrap().digest, "bb");
        let no_fetch = |_: AppId, _: String| async { panic!("valid cache hit must not issue HTTP") };
        verify(item_defs_with(dir, app, Some("bb"), no_fetch).await, app, false, &vec![]);
        verify(item_defs_with(dir, app, None, no_fetch).await, app, true, &vec![]);
        // Corrupt cache with a matching key must not mask a valid remote archive.
        save_cached_defs(dir, app, "bb", "{");
        verify(item_defs_with(dir, app, Some("bb"), fetch(StatusCode::OK, known)).await, app, false, &expected);
    }
}
