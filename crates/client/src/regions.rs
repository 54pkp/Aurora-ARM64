//! Download regions: every Steam content-server region, with the download
//! speed measured from this PC, sorted fastest first.
//!
//! Speed, not ping: the regions with the shortest connection times (and the
//! partner CDNs) each download the same real game chunk, one after another,
//! and are ranked by how fast that went. The chunk comes from a manifest in
//! Steam's `depotcache`; without one, the list falls back to ping order.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Steam region ids to look through. Each answers with servers in its own
/// region (or the nearest one), so together they cover every region.
const CELLS: std::ops::RangeInclusive<u32> = 1..=230;

/// Airport-style codes in server names -> city.
fn city(code: &str) -> String {
    let name = match code {
        "ams" => "Amsterdam", "atl" => "Atlanta", "bom" => "Mumbai", "can" => "Guangzhou", "cdg" | "par" => "Paris",
        "chi" | "ord" => "Chicago", "dfw" => "Dallas", "dxb" => "Dubai", "eze" => "Buenos Aires", "fra" => "Frankfurt",
        "gru" => "São Paulo", "hel" => "Helsinki", "hkg" => "Hong Kong", "iad" => "Washington, D.C.", "icn" | "sel" => "Seoul",
        "jnb" => "Johannesburg", "lax" => "Los Angeles", "lhr" | "lon" => "London", "lim" => "Lima", "mad" => "Madrid",
        "man" => "Manchester", "mel" => "Melbourne", "mia" => "Miami", "mil" | "mxp" => "Milan", "mow" | "svo" | "dme" => "Moscow",
        "nrt" | "tyo" | "hnd" => "Tokyo", "nyc" | "jfk" | "ewr" => "New York", "osa" | "kix" => "Osaka", "per" => "Perth",
        "prg" => "Prague", "scl" => "Santiago", "sea" => "Seattle", "sgp" | "sin" => "Singapore", "sto" | "arn" => "Stockholm",
        "syd" => "Sydney", "tpe" => "Taipei", "vie" => "Vienna", "waw" => "Warsaw", "led" => "Saint Petersburg", "ala" => "Almaty",
        "ist" => "Istanbul", "bkk" => "Bangkok", "kul" => "Kuala Lumpur", "mnl" => "Manila", "sjc" => "San Jose", "den" => "Denver",
        "yyz" => "Toronto", "yvr" => "Vancouver", "bog" => "Bogotá", "mex" => "Mexico City", "tlv" => "Tel Aviv", "cph" => "Copenhagen",
        "bru" => "Brussels", "zrh" => "Zurich", "dub" => "Dublin", "osl" => "Oslo", "lis" => "Lisbon", "bud" => "Budapest",
        "buh" | "otp" => "Bucharest", "kiv" => "Chișinău", "kbp" | "iev" => "Kyiv", "tas" => "Tashkent", "nqz" | "tse" => "Astana",
        "akl" => "Auckland", "bne" => "Brisbane", "hyd" => "Hyderabad", "maa" => "Chennai", "del" => "Delhi", "cgk" | "jkt" => "Jakarta",
        "sha" | "pvg" => "Shanghai", "pek" | "bjs" => "Beijing", "ctu" => "Chengdu", "szx" => "Shenzhen", "wuh" => "Wuhan",
        _ => return code.to_uppercase(),
    };
    name.to_string()
}

/// Expand previously unknown city codes only after the probe has selected
/// and deduplicated its targets. Keep the code to distinguish nearby cells.
fn region_label(code: &str) -> Option<String> {
    let code = code.trim().to_ascii_lowercase();
    let name = match code.as_str() {
        "pkx" => "Beijing", "tfu" => "Chengdu", "tsa" => "Taipei", "khh" => "Kaohsiung", "mfm" => "Macau",
        "fuk" => "Fukuoka", "pus" => "Busan", "sgn" => "Ho Chi Minh City", "han" => "Hanoi",
        "blr" => "Bengaluru", "sfo" => "San Francisco",
        "ckg" => "Chongqing", "hgh" => "Hangzhou", "nkg" => "Nanjing", "tsn" => "Tianjin", "xiy" | "sia" => "Xi'an", "csx" => "Changsha",
        "cgo" => "Zhengzhou", "tao" => "Qingdao", "tna" => "Jinan", "dlc" => "Dalian", "she" => "Shenyang", "hrb" => "Harbin",
        "cgq" => "Changchun", "foc" => "Fuzhou", "xmn" => "Xiamen", "kmg" => "Kunming", "nng" => "Nanning", "hfe" => "Hefei",
        "khn" => "Nanchang", "sjw" => "Shijiazhuang", "tyn" => "Taiyuan", "ngb" => "Ningbo", "wux" => "Wuxi", "urc" => "Urumqi",
        "lhw" => "Lanzhou", "kwe" => "Guiyang", "hak" => "Haikou",
        _ => return None,
    };
    Some(format!("{name} ({})", code.to_ascii_uppercase()))
}

/// Steam's partner CDNs, by host name.
fn cdn_name(host: &str) -> String {
    let partner = ["akamai", "fastly", "google", "alibaba", "edgenext", "cloudflare", "level3"].into_iter().find(|p| host.contains(p)).unwrap_or("CDN");
    let mut name = partner.to_string();
    if let Some(c) = name.get_mut(0..1) {
        c.make_ascii_uppercase();
    }
    format!("{name} (CDN)")
}

/// "cache5-fra2.steamcontent.com" -> "fra".
fn code(host: &str) -> Option<String> {
    let first = host.split('.').next()?;
    let part = first.split('-').nth(1)?;
    let letters: String = part.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    (letters.len() >= 3).then_some(letters.to_lowercase())
}

/// How many of the lowest-ping regions get a speed test (CDNs always do).
const SPEED_TESTS: usize = 10;

/// A chunk to test with: (depot, sha, compressed size), between 256 KB and
/// 4 MB, the biggest found in the first manifests of `<steam_root>/depotcache`.
fn test_chunk(steam_root: &std::path::Path) -> Option<(u32, Vec<u8>, u32)> {
    let mut files: Vec<_> = std::fs::read_dir(steam_root.join("depotcache")).ok()?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "manifest")).collect();
    files.sort();
    let mut best: Option<(u32, Vec<u8>, u32)> = None;
    for path in files.iter().take(40) {
        let Some(depot) = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.split('_').next()).and_then(|d| d.parse().ok()) else { continue };
        let Some(m) = std::fs::read(path).ok().and_then(|b| depot::Manifest::parse(&b).ok()) else { continue };
        for c in m.files.iter().flat_map(|f| &f.chunks) {
            if (256 << 10..=4 << 20).contains(&c.compressed) && best.as_ref().is_none_or(|b| c.compressed > b.2) {
                best = Some((depot, c.sha.clone(), c.compressed));
            }
        }
        if best.as_ref().is_some_and(|b| b.2 >= 1 << 20) {
            break;
        }
    }
    best
}

/// KB/s for downloading the test chunk from `host`, best of two on the same
/// connection (the first one also pays for TLS and TCP slow start); 0 if
/// the server didn't deliver it.
async fn speed(http: &reqwest::Client, host: &str, vhost: &str, https: bool, chunk: &(u32, Vec<u8>, u32)) -> u32 {
    let hex: String = chunk.1.iter().map(|b| format!("{b:02x}")).collect();
    let scheme = if https { "https" } else { "http" };
    let authority = if https && !vhost.is_empty() { vhost } else { host };
    let url = format!("{scheme}://{authority}/depot/{}/chunk/{hex}", chunk.0);
    let mut best = 0;
    for _ in 0..2 {
        let start = Instant::now();
        let req = if !https && !vhost.is_empty() && vhost != host {
            http.get(&url).header(reqwest::header::HOST, vhost)
        } else {
            http.get(&url)
        };
        let got = tokio::time::timeout(Duration::from_secs(8), async { req.send().await?.error_for_status()?.bytes().await }).await;
        let Ok(Ok(body)) = got else { break };
        if (body.len() as u32) < chunk.2 / 2 {
            break;
        }
        best = best.max((body.len() as f64 / 1024.0 / start.elapsed().as_secs_f64().max(0.001)) as u32);
    }
    best
}

fn build_probe_http() -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .user_agent("Valve/Steam HTTP Client 1.0")
        .timeout(Duration::from_secs(10));
    builder = match net::connection::resolve_steam_proxy() {
        net::connection::ProxyResolution::Direct => builder.no_proxy(),
        net::connection::ProxyResolution::Url(url) => match reqwest::Proxy::all(&url) {
            Ok(p) => builder.no_proxy().proxy(p),
            Err(_) => builder.no_proxy(),
        },
    };
    builder.build().unwrap_or_default()
}

type CellCatalog = BTreeMap<u32, (String, String, bool, u32)>;
type CdnCatalog = BTreeMap<String, (String, bool, u32)>;

fn collect_reply(v: &serde_json::Value, found: &mut CellCatalog, cdns: &mut CdnCatalog) {
    for s in v.pointer("/response/servers").and_then(|s| s.as_array()).into_iter().flatten() {
        if s.get("steam_china_only").and_then(|b| b.as_bool()).unwrap_or(false)
            || s.get("use_as_proxy").and_then(|b| b.as_bool()).unwrap_or(false)
        {
            continue;
        }
        // A directory cell must survive conversion intact; truncation can
        // replace a real region with a different server under the same key.
        let cell = s.get("cell_id").and_then(|c| c.as_u64())
            .and_then(|c| u32::try_from(c).ok()).unwrap_or(0);
        let host = s.get("host").and_then(|h| h.as_str()).unwrap_or_default().trim().to_string();
        let raw_vhost = s.get("vhost").and_then(|h| h.as_str()).unwrap_or_default().trim();
        let vhost = if raw_vhost.is_empty() { host.clone() } else { raw_vhost.to_string() };
        if !depot::cdn::valid_host(&host) || !depot::cdn::valid_host(&vhost) {
            continue;
        }
        let https = depot::HttpsSupport::parse(
            s.get("https_support").and_then(|h| h.as_str()).unwrap_or_default(),
        )
        .supports_https();
        let load = s.get("load").and_then(|l| l.as_u64()).unwrap_or(0) as u32;
        match s.get("type").and_then(|t| t.as_str()) {
            Some("SteamCache" | "OpenCache") if cell != 0 && code(&host).is_some() => {
                found.entry(cell).or_insert((host, vhost, https, load));
            }
            Some("CDN") if !host.is_empty() => {
                cdns.entry(host).or_insert((vhost, https, load));
            }
            _ => {}
        }
    }
}

fn normalize_regions(mut regions: Vec<model::DownloadRegion>) -> Vec<model::DownloadRegion> {
    // Labels are presentation. Keep the first ranked row for each selectable
    // policy key: a positive cell ID or the exact validated partner host.
    let mut cells = std::collections::HashSet::new();
    let mut hosts = std::collections::HashSet::new();
    regions.retain(|r| {
        if r.cell_id != 0 {
            cells.insert(r.cell_id)
        } else {
            depot::cdn::valid_host(&r.host) && hosts.insert(r.host.clone())
        }
    });
    for r in &mut regions {
        if r.cell_id == 0 {
            match r.name.as_str() {
                "CDN (CDN)" => r.name = "CDN".into(),
                "Edgenext (CDN)" => r.name = "EdgeNext (CDN)".into(),
                _ => {}
            }
        } else if let Some(name) = region_label(&r.code) {
            r.name = name;
        }
    }
    regions
}

fn catalog_rows(found: &CellCatalog, cdns: &CdnCatalog) -> Vec<model::DownloadRegion> {
    normalize_regions(found.iter().map(|(&cell_id, (host, _, _, load))| {
        let code = code(host).unwrap_or_default();
        model::DownloadRegion {
            cell_id, name: city(&code), code, host: host.clone(), load: *load,
            ping_ms: None, speed_kbps: None,
        }
    }).chain(cdns.iter().map(|(host, (_, _, load))| model::DownloadRegion {
        cell_id: 0, name: cdn_name(host), code: code(host).unwrap_or_default(),
        host: host.clone(), load: *load, ping_ms: None, speed_kbps: None,
    })).collect())
}

/// A directory phase is real only if it contains a validated selectable row.
/// The same parser supplies final targets, not another request or host source.
pub(crate) fn has_selectable_catalog(rows: &[model::DownloadRegion]) -> bool {
    rows.iter().any(|r| !r.name.is_empty() && depot::cdn::valid_host(&r.host)
        && (r.cell_id != 0 || !r.host.is_empty()))
}

#[derive(Default)]
struct EarlyCatalog { published: bool }

impl EarlyCatalog {
    fn observe(&mut self, reply: &serde_json::Value, publish: &mut impl FnMut(Vec<model::DownloadRegion>)) {
        if self.published { return; }
        let (mut cells, mut cdns) = (CellCatalog::new(), CdnCatalog::new());
        collect_reply(reply, &mut cells, &mut cdns);
        let rows = catalog_rows(&cells, &cdns);
        if has_selectable_catalog(&rows) {
            self.published = true;
            publish(rows);
        }
    }
}

async fn collect_completed_batch(
    mut replies: impl futures_util::Stream<Item = (usize, Option<serde_json::Value>)> + Unpin,
    early: &mut EarlyCatalog,
    publish: &mut impl FnMut(Vec<model::DownloadRegion>),
    found: &mut CellCatalog,
    cdns: &mut CdnCatalog,
) {
    use futures_util::StreamExt;
    let mut ordered = Vec::new();
    while let Some((index, reply)) = replies.next().await {
        if let Some(v) = reply {
            early.observe(&v, publish);
            ordered.push((index, v));
        }
    }
    ordered.sort_by_key(|(index, _)| *index);
    for (_, v) in ordered {
        collect_reply(&v, found, cdns);
    }
}

fn ping_rank(r: &model::DownloadRegion) -> (u32, u32) {
    (r.ping_ms.unwrap_or(u32::MAX), r.load)
}

/// Look up every region, time a connection to one server in each, then
/// measure download speed from the closest ones.
pub async fn probe(steam_root: Option<std::path::PathBuf>) -> Vec<model::DownloadRegion> {
    probe_with_catalog(steam_root, |_| {}).await
}

pub(crate) async fn probe_with_catalog(
    steam_root: Option<std::path::PathBuf>,
    mut publish: impl FnMut(Vec<model::DownloadRegion>),
) -> Vec<model::DownloadRegion> {
    let http = build_probe_http();
    let mut early = EarlyCatalog::default();
    // 1) Which regions exist: (host, vhost, https, load).
    let mut found: BTreeMap<u32, (String, String, bool, u32)> = BTreeMap::new();
    let mut cdns: BTreeMap<String, (String, bool, u32)> = BTreeMap::new();
    let cells: Vec<u32> = CELLS.collect();
    for chunk in cells.chunks(24) {
        let replies: futures_util::stream::FuturesUnordered<_> = chunk.iter().enumerate().map(|(index, cell)| {
            let http = http.clone();
            async move {
                let reply = async {
                    let v: serde_json::Value = http
                        .get("https://api.steampowered.com/IContentServerDirectoryService/GetServersForSteamPipe/v1/")
                        .query(&[("cell_id", cell.to_string()), ("max_servers", "3".into())])
                        .send()
                        .await
                        .ok()?
                        .json()
                        .await
                        .ok()?;
                    Some(v)
                }.await;
                (index, reply)
            }
        }).collect();
        // Same 24 requests in flight as before. Observe each completed reply
        // rather than await a possibly slow sibling. Final collection keeps the
        // original request order (and therefore the original target precedence).
        collect_completed_batch(replies, &mut early, &mut publish, &mut found, &mut cdns).await;
    }
    // 2) Time a TCP connection to each (best of three).
    let mut targets: Vec<(u32, String, String, bool, u32, Option<String>)> = found
        .into_iter()
        .map(|(cell, (host, vhost, https, load))| (cell, host, vhost, https, load, None))
        .collect();
    targets.extend(cdns.into_iter().map(|(host, (vhost, https, load))| {
        let label = cdn_name(&host);
        (0, host, vhost, https, load, Some(label))
    }));
    let timed = futures_util::future::join_all(targets.into_iter().map(|(cell, host, vhost, https, load, cdn)| async move {
        let port = if https { 443 } else { 80 };
        let connect_host = if https && !vhost.is_empty() { vhost.as_str() } else { host.as_str() };
        let mut best: Option<u32> = None;
        for _ in 0..3 {
            let start = Instant::now();
            let ok = tokio::time::timeout(Duration::from_secs(3), tokio::net::TcpStream::connect((connect_host, port))).await;
            if matches!(ok, Ok(Ok(_))) {
                let ms = start.elapsed().as_millis() as u32;
                best = Some(best.map_or(ms, |b| b.min(ms)));
            }
        }
        let code = code(&host).unwrap_or_default();
        let name = cdn.unwrap_or_else(|| city(&code));
        (
            model::DownloadRegion { cell_id: cell, name, code, host, load, ping_ms: best, speed_kbps: None },
            vhost,
            https,
        )
    }))
    .await;
    let mut out: Vec<(model::DownloadRegion, String, bool)> = timed;
    out.sort_by_key(|(r, _, _)| ping_rank(r));
    // 3) Download speed, one server at a time so they don't share the line.
    let chunk = match steam_root {
        Some(root) => tokio::task::spawn_blocking(move || test_chunk(&root)).await.ok().flatten(),
        None => None,
    };
    if let Some(chunk) = &chunk {
        let mut tested = 0;
        for (r, vhost, https) in out.iter_mut().filter(|(r, _, _)| r.ping_ms.is_some()) {
            if r.cell_id != 0 && tested >= SPEED_TESTS {
                continue;
            }
            tested += usize::from(r.cell_id != 0);
            r.speed_kbps = Some(speed(&http, &r.host, vhost, *https, chunk).await);
        }
        tracing::info!("download regions: speed-tested with a {} KB chunk of depot {}", chunk.2 / 1024, chunk.0);
        // Measured ones first, fastest first; then the untested ones in ping
        // order; servers that failed the test last.
        out.sort_by_key(|(r, _, _)| (r.speed_kbps == Some(0), r.speed_kbps.is_none(), std::cmp::Reverse(r.speed_kbps.unwrap_or(0))));
    }
    let regions: Vec<model::DownloadRegion> = out.into_iter().map(|(r, _, _)| r).collect();
    normalize_regions(regions)
}

#[cfg(test)]
mod tests {
    #[test]
    fn city_labels_preserve_codes_without_exposing_hosts_or_adding_probe_targets() {
        assert_eq!(super::region_label(" Hgh ").as_deref(), Some("Hangzhou (HGH)"));
        assert_eq!(super::region_label("tfu").as_deref(), Some("Chengdu (TFU)"));
        assert_eq!(super::region_label("PKX").as_deref(), Some("Beijing (PKX)"));
        assert!(super::region_label("unknown.example.invalid").is_none());
        assert!(super::region_label("zzz").is_none());
        assert!(super::code("cache1-cn-sha2.steamcontent.com").is_none());
        assert_eq!(super::city("sha"), super::city("pvg"));
    }

    #[test]
    fn w52_region_catalog_first_valid_reply_precedes_pending_tail() {
        use super::*;
        use futures_util::{FutureExt, StreamExt};
        let reply = |host: &str| serde_json::json!({"response":{"servers":[
            {"type":"SteamCache","cell_id":7,"host":host},
            {"type":"SteamCache","cell_id":8,"host":"cache1-lhr.steamcontent.com","use_as_proxy":true},
            {"type":"SteamCache","cell_id":9,"host":"cache1-hkg.steamcontent.com","steam_china_only":true},
            {"type":"SteamCache","cell_id":10,"host":"bad/path"}
        ]}});
        let (mut found, mut cdns, mut early) = (CellCatalog::new(), CdnCatalog::new(), EarlyCatalog::default());
        let mut batches = Vec::new();
        {
            let mut publish = |rows| batches.push(rows);
            let replies = futures_util::stream::iter([
                (0, Some(serde_json::json!({"response":{"servers":[]}}))),
                (1, Some(reply("bad/path"))),
                (2, Some(reply("cache1-fra.steamcontent.com"))),
                (3, Some(reply("cache2-fra.steamcontent.com"))),
            ]).chain(futures_util::stream::pending());
            assert!(collect_completed_batch(replies, &mut early, &mut publish, &mut found, &mut cdns)
                .now_or_never().is_none(), "slow tail is still pending");
        }
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].len(), 1);
        assert_eq!(batches[0][0].cell_id, 7);
        assert_eq!(batches[0][0].ping_ms, None);
        assert_eq!(batches[0][0].speed_kbps, None);
        assert!(found.is_empty(), "final collection is not yet finished");
        {
            let mut publish = |rows| batches.push(rows);
            let replies = futures_util::stream::iter([
                (1, Some(reply("cache2-fra.steamcontent.com"))),
                (0, Some(reply("cache1-fra.steamcontent.com"))),
            ]);
            assert!(collect_completed_batch(replies, &mut early, &mut publish, &mut found, &mut cdns)
                .now_or_never().is_some());
        }
        assert_eq!(batches.len(), 1);
        assert_eq!(found[&7].0, "cache1-fra.steamcontent.com", "final keeps original request order");
    }

    #[test]
    fn w53_region_catalog_keeps_exact_keys_across_refresh_rerank() {
        use super::*;
        use futures_util::FutureExt;

        let nrt = serde_json::json!({"type":"SteamCache","cell_id":11,"host":"cache1-nrt.steamcontent.com"});
        let hnd = serde_json::json!({"type":"SteamCache","cell_id":12,"host":"cache1-hnd.steamcontent.com"});
        let other_nrt = serde_json::json!({"type":"SteamCache","cell_id":11,"host":"cache2-nrt.steamcontent.com"});
        let partner_a = serde_json::json!({"type":"CDN","host":"edge-a.akamai.example"});
        let partner_b = serde_json::json!({"type":"CDN","host":"edge-b.akamai.example"});
        let invalid = serde_json::json!({"type":"CDN","host":"bad/path"});
        let reply = |servers: Vec<serde_json::Value>| serde_json::json!({"response":{"servers":servers}});
        let run = |replies: Vec<serde_json::Value>| {
            let (mut found, mut cdns) = (CellCatalog::new(), CdnCatalog::new());
            let mut early = EarlyCatalog::default();
            let mut initial = Vec::new();
            let source = futures_util::stream::iter(replies.into_iter().enumerate().map(|(i, v)| (i, Some(v))));
            collect_completed_batch(source, &mut early, &mut |rows| initial.push(rows), &mut found, &mut cdns)
                .now_or_never().expect("synthetic replies are immediately ready");
            (initial, catalog_rows(&found, &cdns))
        };
        let ids = |rows: &[model::DownloadRegion]| rows.iter().map(|r| r.cell_id).collect::<Vec<_>>();

        let (initial, first) = run(vec![reply(vec![nrt.clone()])]);
        assert_eq!(initial.len(), 1);
        assert_eq!(ids(&initial[0]), [11]);
        assert_eq!(ids(&first), [11]);

        let (initial, complete) = run(vec![
            reply(vec![]),
            reply(vec![hnd.clone()]),
            reply(vec![nrt.clone(), other_nrt, hnd.clone(), partner_a.clone(), partner_b.clone(), partner_a, invalid]),
        ]);
        assert_eq!(initial.len(), 1);
        assert_eq!(ids(&initial[0]), [12]);
        assert_eq!(ids(&complete), [11, 12, 0, 0]);
        assert_eq!((&*complete[0].name, &*complete[1].name), ("Tokyo", "Tokyo"));
        assert_eq!(complete[0].host, "cache1-nrt.steamcontent.com");
        assert_eq!(complete[2].name, complete[3].name);
        assert_eq!((&*complete[2].host, &*complete[3].host), ("edge-a.akamai.example", "edge-b.akamai.example"));
        assert!(complete.iter().all(|r| r.ping_ms.is_none() && r.speed_kbps.is_none()));

        // Feed synthetic probe outcomes to the same ranking and final
        // normalization as production. 11 can time out or simply be slower.
        for nrt_ping in [None, Some(51)] {
            let mut ranked = complete[..2].to_vec();
            ranked[0].ping_ms = nrt_ping;
            ranked[1].ping_ms = Some(15);
            let mut duplicate = ranked[0].clone();
            duplicate.load = u32::MAX;
            ranked.push(duplicate);
            ranked.sort_by_key(ping_rank);
            let final_rows = normalize_regions(ranked);
            assert_eq!(ids(&final_rows), [12, 11]);
            assert_eq!(final_rows[1].ping_ms, nrt_ping);
            assert_eq!(final_rows[1].speed_kbps, None);
        }

        // A new request cannot inherit 11 (or a partner) from earlier results.
        let (initial, missing) = run(vec![reply(vec![hnd])]);
        assert_eq!(ids(&initial[0]), [12]);
        assert_eq!(ids(&normalize_regions(missing)), [12]);
        let (initial, empty) = run(vec![reply(vec![])]);
        assert!(initial.is_empty());
        assert!(normalize_regions(empty).is_empty());
    }


    #[test]
    fn m46t_out_of_range_cell_cannot_publish_a_valid_selection() {
        use super::*;
        use futures_util::FutureExt;

        let bad = serde_json::json!({"response":{"servers":[
            {"type":"SteamCache","cell_id":u64::from(u32::MAX) + 8,"host":"cache2-fra.fixture.invalid"},
            {"type":"OpenCache","cell_id":u64::MAX,"host":"cache3-ams.fixture.invalid"}
        ]}});
        let good = serde_json::json!({"response":{"servers":[
            {"type":"SteamCache","cell_id":7,"host":"cache1-hgh.fixture.invalid"},
            {"type":"OpenCache","cell_id":u32::MAX,"host":"cache1-zzz.fixture.invalid"}
        ]}});
        let mut early=EarlyCatalog::default();
        let (mut found,mut cdns)=(CellCatalog::new(),CdnCatalog::new());
        let mut initial=Vec::new();
        collect_completed_batch(
            futures_util::stream::iter([(0,Some(bad)),(1,Some(good))]),
            &mut early,&mut |rows| initial.push(rows),&mut found,&mut cdns,
        ).now_or_never().expect("synthetic replies are immediately ready");

        let final_rows=catalog_rows(&found,&cdns);
        assert_eq!(initial.len(),1);
        for rows in [&initial[0],&final_rows] {
            let row=rows.iter().find(|r| r.cell_id==7).expect("expected exact key");
            assert_eq!((&*row.name,&*row.host),("Hangzhou (HGH)","cache1-hgh.fixture.invalid"));
            let boundary=rows.iter().find(|r| r.cell_id==u32::MAX).expect("exact u32 boundary");
            assert_eq!((&*boundary.name,&*boundary.host),("ZZZ","cache1-zzz.fixture.invalid"));
        }
    }

    #[test]
    fn m46t_refreshed_catalog_cannot_recreate_missing_cell_from_wrong_id() {
        use super::*;
        let reply=serde_json::json!({"response":{"servers":[
            {"type":"SteamCache","cell_id":u64::from(u32::MAX) + 12,"host":"cache9-nrt.fixture.invalid"},
            {"type":"SteamCache","cell_id":12,"host":"cache1-hnd.fixture.invalid"},
            {"type":"CDN","cell_id":u64::MAX,"host":"edge.fastly.fixture.invalid"}
        ]}});
        let (mut found,mut cdns)=(CellCatalog::new(),CdnCatalog::new());
        collect_reply(&reply,&mut found,&mut cdns);
        let rows=catalog_rows(&found,&cdns);
        assert!(rows.iter().all(|r| r.cell_id!=11),"removed saved cell 11 must stay absent");
        assert_eq!(rows.iter().map(|r| (r.cell_id,r.name.as_str())).collect::<Vec<_>>(),
            [(12,"Tokyo"),(0,"Fastly (CDN)")]);
        assert_eq!(rows[1].host,"edge.fastly.fixture.invalid");
    }

    #[test]
    fn reads_server_codes() {
        assert_eq!(super::code("cache5-fra2.steamcontent.com").as_deref(), Some("fra"));
        assert_eq!(super::city("ams"), "Amsterdam");
        assert_eq!(super::code("steampipe.akamaized.net"), None);
    }
}
