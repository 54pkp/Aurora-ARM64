//! The server browser for games (ISteamMatchmakingServers in our
//! steamclient): Steam's master server list, like Steam's client asks it.

use crate::ipc::protocol::{GameServer, Reply};
use model::AppId;
use net::Connection;
use proto::*;

/// Steam's own cap for one list.
const MAX_SERVERS: u32 = 5000;

fn ipv4(a: &Option<CMsgIpAddress>) -> u32 {
    match a.as_ref().and_then(|a| a.ip.as_ref()) {
        Some(c_msg_ip_address::Ip::V4(v)) => *v,
        _ => 0,
    }
}

/// A string field, either inline or by index into the reply's string table.
fn text(inline: &str, index: Option<u32>, strings: &[String], default: &str) -> String {
    if !inline.is_empty() {
        return inline.to_string();
    }
    match index {
        Some(i) => strings.get(i as usize).cloned().unwrap_or_default(),
        None => default.to_string(),
    }
}

fn display_text(inline: &str, index: Option<u32>, strings: &[String], default: &str) -> String {
    // A missing table value does not replace a valid display default.
    // Keep an explicit empty entry and do not change launch metadata lookup.
    text(
        inline,
        index.filter(|i| (*i as usize) < strings.len()),
        strings,
        default,
    )
}

pub fn servers(r: &CMsgGmsClientServerQueryResponse) -> Vec<GameServer> {
    let d = r.default_server_data.clone().unwrap_or_default();
    let strings = &r.server_strings;
    r.servers
        .iter()
        .map(|s| {
            let pick = |a: Option<u32>, b: Option<u32>| a.or(b).unwrap_or(0);
            let flags = pick(s.flags, d.flags);
            GameServer {
                ip: if ipv4(&s.server_ip) != 0 { ipv4(&s.server_ip) } else { s.deprecated_server_ip() },
                query_port: pick(s.query_port, d.query_port) as u16,
                game_port: pick(s.game_port, d.game_port) as u16,
                steam_id: s.steam_id(),
                app_id: pick(s.app_id, d.app_id),
                name: display_text(s.name_str(), s.name_strindex, strings, &text(d.name_str(), d.name_strindex, strings, "")),
                map: display_text(s.map_str(), s.map_strindex, strings, &text(d.map_str(), d.map_strindex, strings, "")),
                game_dir: text(s.gamedir_str(), s.gamedir_strindex, strings, &text(d.gamedir_str(), d.gamedir_strindex, strings, "")),
                description: display_text(s.game_description_str(), s.game_description_strindex, strings, &text(d.game_description_str(), d.game_description_strindex, strings, "")),
                tags: text(s.gametype_str(), s.gametype_strindex, strings, &text(d.gametype_str(), d.gametype_strindex, strings, "")),
                version: pick(s.revision, d.revision),
                players: pick(s.players, d.players),
                max_players: pick(s.max_players, d.max_players),
                bots: pick(s.bots, d.bots),
                password: flags & 1 != 0,
                secure: flags & 2 != 0,
                ping: s.ping_estimate(),
            }
        })
        .collect()
}

pub async fn list(conn: &Connection, app_id: AppId, filter: &str, max: u32) -> Reply {
    match browse(conn, app_id, filter, max).await {
        Ok(servers) => Reply::Servers { servers },
        Err(e) => {
            tracing::info!("server list for {app_id}: {e}");
            Reply::Servers { servers: Vec::new() }
        }
    }
}

/// Query Steam's master server list returning a typed result for desktop UI browsing.
pub async fn browse(conn: &Connection, app_id: AppId, filter: &str, max: u32) -> Result<Vec<GameServer>, String> {
    let filter = if filter.contains("\\appid\\") || app_id == 0 {
        filter.to_string()
    } else {
        format!("\\appid\\{app_id}{filter}")
    };
    let req = CGameServersMasterServerQueryRequest {
        appid: Some(app_id),
        query_data: Some(CMsgClientGmsServerQuery {
            app_id: Some(app_id),
            filter_text: Some(filter),
            max_servers: Some(if max == 0 { MAX_SERVERS } else { max.min(MAX_SERVERS) }),
            ..Default::default()
        }),
    };
    let r = conn
        .call::<_, CGameServersMasterServerQueryResponse>("GameServers.MasterServerQuery#1", &req)
        .await
        .map_err(|e| e.to_string())?;
    decode_master_reply(r)
}

fn decode_master_reply(reply: CGameServersMasterServerQueryResponse) -> Result<Vec<GameServer>, String> {
    // A missing payload is not a confirmed empty list. Preserve the desktop
    // browser's existing error path so it can keep the last matching cache.
    let r = reply.query_response
        .ok_or_else(|| "Server list response was missing its query payload".to_string())?;
    if !r.error().is_empty() {
        return Err(r.error().to_string());
    }
    Ok(servers(&r))
}

/// Incremental A2S readback for a single browser request. Each part is
/// routed through the requesting browser rather than a global address cache.
#[derive(Clone, Debug)]
pub enum BrowserServerPart {
    Info(Result<crate::a2s::ServerInfo, String>),
    Players(Result<Vec<crate::a2s::ServerPlayer>, String>),
    Rules(Result<Vec<(String, String)>, String>),
}

/// Identity of a local browser row, not a network request or a saved-list key.
/// In particular, addr can use the query port for multiple distinct game ports.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ServerRowKey {
    app_id: AppId,
    addr: String,
    game_port: u16,
    query_port: u16,
}

impl From<&model::GameServerEntry> for ServerRowKey {
    fn from(entry: &model::GameServerEntry) -> Self {
        Self {
            app_id: entry.app_id,
            addr: entry.addr.clone(),
            game_port: entry.game_port,
            query_port: entry.query_port,
        }
    }
}

/// Convert a protocol [`GameServer`] row into a UI [`model::GameServerEntry`].
pub fn entry_from_wire(s: GameServer) -> model::GameServerEntry {
    let port = if s.query_port != 0 { s.query_port } else { s.game_port };
    let addr = local::servers::format_ipv4_port(s.ip, port);
    model::GameServerEntry {
        addr,
        ip: s.ip,
        game_port: s.game_port,
        query_port: s.query_port,
        steam_id: s.steam_id,
        app_id: s.app_id,
        name: s.name,
        map: s.map,
        game_dir: s.game_dir,
        description: s.description,
        players: s.players,
        max_players: s.max_players,
        bots: s.bots,
        password: s.password,
        secure: s.secure,
        ping_ms: s.ping,
        tags: s.tags,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_row_key_distinguishes_same_address_across_games_and_ports() {
        let original = model::GameServerEntry {
            app_id: 42,
            addr: "192.0.2.20:27015".into(),
            game_port: 27016,
            query_port: 27015,
            ..Default::default()
        };
        let mut refreshed = original.clone();
        refreshed.name = "Updated display name".into();
        refreshed.players = 8;
        assert_eq!(ServerRowKey::from(&original), ServerRowKey::from(&refreshed));

        let base = ServerRowKey::from(&original);
        for other in [
            model::GameServerEntry { app_id: 43, ..original.clone() },
            model::GameServerEntry { game_port: 27017, ..original.clone() },
            model::GameServerEntry { query_port: 27018, ..original.clone() },
            model::GameServerEntry { addr: "192.0.2.21:27015".into(), ..original.clone() },
        ] {
            assert_ne!(base, ServerRowKey::from(&other));
        }
    }

    #[test]
    fn strings_by_index_and_defaults() {
        use c_msg_gms_client_server_query_response::Server;
        let r = CMsgGmsClientServerQueryResponse {
            servers: vec![Server { query_port: Some(27015), name_strindex: Some(1), players: Some(3), ..Default::default() }],
            default_server_data: Some(Server { map_str: Some("de_dust2".into()), max_players: Some(10), flags: Some(2), ..Default::default() }),
            server_strings: vec!["x".into(), "My server".into()],
            ..Default::default()
        };
        let s = &servers(&r)[0];
        assert_eq!((s.name.as_str(), s.map.as_str(), s.players, s.max_players, s.secure, s.query_port), ("My server", "de_dust2", 3, 10, true, 27015));
    }

    #[test]
    fn master_projection_keeps_defaults_and_row_identity_with_missing_table_entry() {
        use c_msg_gms_client_server_query_response::Server;
        let indexed = Server {
            deprecated_server_ip: Some(0xc000_0214),
            game_port: Some(27016),
            name_strindex: Some(0),
            map_strindex: Some(1),
            players: Some(u32::MAX),
            ..Default::default()
        };
        let r = CMsgGmsClientServerQueryResponse {
            servers: vec![
                indexed.clone(),
                Server {
                    name_strindex: Some(u32::MAX),
                    map_strindex: Some(50),
                    gamedir_strindex: Some(51),
                    players: Some(3),
                    ..indexed.clone()
                },
                Server { name_strindex: Some(2), ..indexed.clone() },
                Server { name_str: Some("Inline title".into()), name_strindex: Some(90), ..indexed },
            ],
            default_server_data: Some(Server {
                query_port: Some(27015),
                app_id: Some(42),
                name_strindex: Some(3),
                map_str: Some("fallback_map".into()),
                gamedir_str: Some("default_dir".into()),
                max_players: Some(16),
                ..Default::default()
            }),
            server_strings: vec![
                "\u{7d42}\u{70b9}\u{5730}\u{56f3}".repeat(32),
                "custom_map".into(),
                String::new(),
                "\u{03a3}\u{03c4}\u{03b1}\u{03b8}\u{03bc}\u{03cc}\u{03c2}".into(),
            ],
            ..Default::default()
        };
        let rows: Vec<_> = servers(&r).into_iter().map(entry_from_wire).collect();
        assert_eq!(rows.len(), 4); // Desktop, not the wire decoder, owns list deduplication.
        assert_eq!((&rows[0].name, &rows[0].map), (&r.server_strings[0], &r.server_strings[1]));
        assert_eq!((rows[0].players, rows[0].max_players), (u32::MAX, 16));
        assert_eq!((rows[1].name.as_str(), rows[1].map.as_str()), (r.server_strings[3].as_str(), "fallback_map"));
        assert_eq!((rows[1].players, rows[1].max_players), (3, 16));
        assert_eq!(rows[0].game_dir, "default_dir");
        assert!(rows[1].game_dir.is_empty()); // Do not infer launch metadata.
        assert!(rows[2].name.is_empty()); // Explicit valid empty slot still wins.
        assert_eq!(rows[3].name, "Inline title");
        assert_eq!(rows[0].addr, "192.0.2.20:27015");
        let row = ServerRowKey::from(&rows[0]);
        assert!(rows.iter().all(|entry| ServerRowKey::from(entry) == row));
    }

    #[test]
    fn master_reply_distinguishes_missing_payload_confirmed_empty_and_failure() {
        let missing = decode_master_reply(CGameServersMasterServerQueryResponse::default());
        assert_eq!(missing.unwrap_err(), "Server list response was missing its query payload");

        let empty = decode_master_reply(CGameServersMasterServerQueryResponse {
            query_response: Some(CMsgGmsClientServerQueryResponse::default()),
        });
        assert!(empty.unwrap().is_empty());

        let failure = decode_master_reply(CGameServersMasterServerQueryResponse {
            query_response: Some(CMsgGmsClientServerQueryResponse {
                error: Some("synthetic upstream timeout".into()),
                ..Default::default()
            }),
        });
        assert_eq!(failure.unwrap_err(), "synthetic upstream timeout");
    }
}
