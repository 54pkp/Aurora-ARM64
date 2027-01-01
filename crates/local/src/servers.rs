//! Steam-compatible server browser Favorites & History persistence
//! (`userdata/<account_id>/7/remote/serverbrowser_hist.vdf`).

use std::fs;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};

const MAX_HISTORY: usize = 200;

/// A saved server entry in Favorites or History.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedServer {
    pub addr: String,
    pub name: String,
    pub app_id: u32,
    pub game_dir: String,
    pub last_played: u64,
}

/// Persisted Favorite & History server lists matching Steam's `serverbrowser_hist.vdf`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerBrowserLists {
    pub favorites: Vec<SavedServer>,
    pub history: Vec<SavedServer>,
}

/// Path to Steam's server browser VDF for `account_id`.
pub fn history_path(steam_root: &Path, account_id: u32) -> PathBuf {
    steam_root
        .join("userdata")
        .join(account_id.to_string())
        .join("7")
        .join("remote")
        .join("serverbrowser_hist.vdf")
}

/// Parse an `"ip:port"` IPv4 string into `(ip_u32, port)`.
pub fn parse_ipv4_port(addr: &str) -> Option<(u32, u16)> {
    let v4: SocketAddrV4 = addr.trim().parse().ok()?;
    Some((u32::from(*v4.ip()), v4.port()))
}

/// Format `(ip_u32, port)` into `"a.b.c.d:port"`.
pub fn format_ipv4_port(ip: u32, port: u16) -> String {
    format!("{}:{port}", Ipv4Addr::from(ip))
}

fn parse_entry_list(obj: &vdf::Obj) -> Vec<SavedServer> {
    let mut numbered: Vec<(usize, SavedServer)> = Vec::new();
    for (idx, (key, val)) in obj.iter().enumerate() {
        let Some(entry) = val.as_obj() else { continue };
        let Some(addr) = entry.str("address").map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let order = key.trim().parse::<usize>().unwrap_or(usize::MAX / 2 + idx);
        numbered.push((
            order,
            SavedServer {
                addr: addr.to_string(),
                name: entry.str("name").unwrap_or_default().to_string(),
                app_id: entry.u64("appid").and_then(|v| u32::try_from(v).ok()).unwrap_or(0),
                game_dir: entry.str("gamedir").unwrap_or_default().to_string(),
                last_played: entry.u64("LastPlayed").unwrap_or(0),
            },
        ));
    }
    numbered.sort_by_key(|(order, _)| *order);
    numbered.into_iter().map(|(_, s)| s).collect()
}

/// Parse a `serverbrowser_hist.vdf` text document.
pub fn parse_vdf(text: &str) -> std::result::Result<ServerBrowserLists, vdf::Error> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    if body.trim().is_empty() {
        return Ok(ServerBrowserLists::default());
    }
    let root = vdf::parse(body)?;
    let filters = root.obj("Filters").unwrap_or(&root);
    let favorites = filters.obj("Favorites").map(parse_entry_list).unwrap_or_default();
    let history = filters.obj("History").map(parse_entry_list).unwrap_or_default();
    Ok(ServerBrowserLists { favorites, history })
}

fn encode_entry_list(items: &[SavedServer]) -> vdf::Obj {
    let mut obj = vdf::Obj::default();
    for (i, s) in items.iter().enumerate() {
        let entry = vdf::Obj::default()
            .with("name", &s.name)
            .with("address", &s.addr)
            .with("LastPlayed", s.last_played.to_string())
            .with("appid", s.app_id.to_string())
            .with("gamedir", &s.game_dir);
        obj = obj.with_obj(&i.to_string(), entry);
    }
    obj
}

/// Serialize `lists` back into a `serverbrowser_hist.vdf` string, preserving any
/// sibling keys inside `"Filters"` (and any top-level sibling sections or UTF-8 BOM)
/// from `existing_text`.
pub fn write_vdf(lists: &ServerBrowserLists, existing_text: Option<&str>) -> String {
    let (bom, existing_body) = match existing_text {
        Some(t) => match t.strip_prefix('\u{feff}') {
            Some(rest) => ("\u{feff}", Some(rest)),
            None => ("", Some(t)),
        },
        None => ("", None),
    };
    let mut existing_root = existing_body
        .and_then(|t| vdf::parse(t).ok())
        .unwrap_or_default();
    let mut filters = existing_root.obj("Filters").cloned().unwrap_or_default();
    filters
        .0
        .retain(|(k, _)| !k.eq_ignore_ascii_case("Favorites") && !k.eq_ignore_ascii_case("History"));
    filters = filters
        .with_obj("Favorites", encode_entry_list(&lists.favorites))
        .with_obj("History", encode_entry_list(&lists.history));

    existing_root
        .0
        .retain(|(k, _)| !k.eq_ignore_ascii_case("Filters"));
    let root = existing_root.with_obj("Filters", filters);
    format!("{bom}{}", vdf::write(&root))
}

fn read_history(path: &Path) -> std::io::Result<Option<String>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if crate::is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing non-regular or symlinked serverbrowser_hist.vdf",
        ));
    }
    fs::read_to_string(path).map(Some)
}

fn parse_history(text: &str) -> std::io::Result<ServerBrowserLists> {
    parse_vdf(text).map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid server history"))
}

fn load_lists_strict(steam_root: &Path, account_id: u32) -> std::io::Result<ServerBrowserLists> {
    let text = read_history(&history_path(steam_root, account_id))?;
    parse_history(text.as_deref().unwrap_or_default())
}

/// Load `serverbrowser_hist.vdf` if present and non-symlinked.
pub fn load_lists(steam_root: &Path, account_id: u32) -> ServerBrowserLists {
    load_lists_strict(steam_root, account_id).unwrap_or_default()
}

fn verify_siblings_preserved(existing_text: Option<&str>, serialized: &str) -> std::io::Result<()> {
    let Some(existing_raw) = existing_text else {
        return Ok(());
    };
    let existing_body = existing_raw.strip_prefix('\u{feff}').unwrap_or(existing_raw);
    if existing_body.trim().is_empty() {
        return Ok(());
    }
    let before = vdf::parse(existing_body)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid existing serverbrowser_hist.vdf"))?;
    let after = vdf::parse(serialized.strip_prefix('\u{feff}').unwrap_or(serialized))
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "generated invalid serverbrowser_hist.vdf"))?;

    let before_top: Vec<_> = before
        .0
        .iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("Filters"))
        .collect();
    let after_top: Vec<_> = after
        .0
        .iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("Filters"))
        .collect();
    if before_top != after_top {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "serverbrowser_hist.vdf edit would drop top-level sibling sections",
        ));
    }
    if let Some(before_filters) = before.obj("Filters") {
        let Some(after_filters) = after.obj("Filters") else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "serverbrowser_hist.vdf missing Filters section",
            ));
        };
        let before_sibs: Vec<_> = before_filters
            .0
            .iter()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("Favorites") && !k.eq_ignore_ascii_case("History"))
            .collect();
        let after_sibs: Vec<_> = after_filters
            .0
            .iter()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("Favorites") && !k.eq_ignore_ascii_case("History"))
            .collect();
        if before_sibs != after_sibs {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "serverbrowser_hist.vdf edit would alter sibling Filters keys",
            ));
        }
    }
    Ok(())
}

/// Persist `serverbrowser_hist.vdf` atomically, refusing symlink targets.
pub fn save_lists(steam_root: &Path, account_id: u32, lists: &ServerBrowserLists) -> std::io::Result<()> {
    let path = history_path(steam_root, account_id);
    // A read-only view can fall back to an empty list. Edits must leave a damaged file intact.
    let existing = read_history(&path)?;
    if let Some(text) = existing.as_deref() {
        parse_history(text)?;
    }
    let Some(dir) = path.parent() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid serverbrowser_hist.vdf path",
        ));
    };
    fs::create_dir_all(dir)?;
    let content = write_vdf(lists, existing.as_deref());
    verify_siblings_preserved(existing.as_deref(), &content)?;
    crate::steam_settings::write_text_vdf_atomic(&path, &content)
}

/// Insert or update a server in Favorites, avoiding duplicate addresses.
pub fn add_favorite(steam_root: &Path, account_id: u32, server: SavedServer) -> std::io::Result<ServerBrowserLists> {
    let mut lists = load_lists_strict(steam_root, account_id)?;
    if let Some(existing) = lists.favorites.iter_mut().find(|s| s.addr == server.addr) {
        if !server.name.is_empty() {
            existing.name = server.name;
        }
        if server.app_id != 0 {
            existing.app_id = server.app_id;
        }
        if !server.game_dir.is_empty() {
            existing.game_dir = server.game_dir;
        }
        if server.last_played > 0 {
            existing.last_played = server.last_played;
        }
    } else {
        lists.favorites.push(server);
    }
    save_lists(steam_root, account_id, &lists)?;
    Ok(lists)
}

/// Remove a favorite matching `addr`.
pub fn remove_favorite(steam_root: &Path, account_id: u32, addr: &str) -> std::io::Result<ServerBrowserLists> {
    let mut lists = load_lists_strict(steam_root, account_id)?;
    lists.favorites.retain(|s| s.addr != addr);
    save_lists(steam_root, account_id, &lists)?;
    Ok(lists)
}

/// Prepend or update a server in History (capped at 200 newest-first).
pub fn record_history(steam_root: &Path, account_id: u32, mut server: SavedServer) -> std::io::Result<ServerBrowserLists> {
    let mut lists = load_lists_strict(steam_root, account_id)?;
    if let Some(prev) = lists.history.iter().find(|s| s.addr == server.addr).cloned() {
        if server.name.is_empty() {
            server.name = prev.name;
        }
        if server.app_id == 0 {
            server.app_id = prev.app_id;
        }
        if server.game_dir.is_empty() {
            server.game_dir = prev.game_dir;
        }
    }
    lists.history.retain(|s| s.addr != server.addr);
    lists.history.insert(0, server);
    lists.history.truncate(MAX_HISTORY);
    save_lists(steam_root, account_id, &lists)?;
    Ok(lists)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vdf_round_trip_case_insensitive_and_preserves_siblings() {
        let input = r#""Filters"
{
	"CustomKey"		"keep-me"
	"favorites"
	{
		"1"
		{
			"name"		"Second"
			"address"		"198.51.100.2:27016"
			"LastPlayed"		"100"
			"appid"		"730"
			"gamedir"		"csgo"
		}
		"0"
		{
			"name"		"First"
			"address"		"198.51.100.1:27015"
			"LastPlayed"		"200"
			"appid"		"440"
			"gamedir"		"tf"
		}
	}
	"history"
	{
		"0"
		{
			"name"		"Recent"
			"address"		"203.0.113.5:27015"
			"LastPlayed"		"300"
			"appid"		"730"
			"gamedir"		"csgo"
		}
	}
}
"#;
        let parsed = parse_vdf(input).unwrap();
        assert_eq!(parsed.favorites.len(), 2);
        assert_eq!(parsed.favorites[0].addr, "198.51.100.1:27015");
        assert_eq!(parsed.favorites[1].addr, "198.51.100.2:27016");
        assert_eq!(parsed.history.len(), 1);

        let serialized = write_vdf(&parsed, Some(input));
        assert!(serialized.contains("\"CustomKey\"\t\t\"keep-me\""));
        let reparsed = parse_vdf(&serialized).unwrap();
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn empty_history_round_trips_without_synthesizing_a_row() {
        let empty = ServerBrowserLists::default();
        for input in ["", "\u{feff} \n\t", r#""Filters" { "Favorites" {} "History" {} }"#] {
            assert_eq!(parse_vdf(input).unwrap(), empty);
            assert_eq!(parse_vdf(&write_vdf(&empty, Some(input))).unwrap(), empty);
        }
    }

    #[test]
    fn history_keeps_unicode_and_separate_ports_across_invalid_rows() {
        let input = r#""Filters"
{
    "History"
    {
        "10" { "address" "192.0.2.14:27016" "name" "峡谷 🎮" "appid" "730" "gamedir" "arena" "LastPlayed" "90" }
        "1" "not an object"
        "2" { "address" " 192.0.2.14:27015 " "name" "Café Север" "appid" "440" "gamedir" "arena2" "LastPlayed" "101" }
        "3" { "name" "missing address" }
        "4" { "address" "  " "name" "blank address" }
        "5" { "address" { "unexpected" "object" } }
    }
    "Favorites" {}
}
"#;
        let first = SavedServer {
            addr: "192.0.2.14:27015".into(),
            name: "Café Север".into(),
            app_id: 440,
            game_dir: "arena2".into(),
            last_played: 101,
        };
        let second = SavedServer {
            addr: "192.0.2.14:27016".into(),
            name: "峡谷 🎮".into(),
            app_id: 730,
            game_dir: "arena".into(),
            last_played: 90,
        };
        let expected = ServerBrowserLists {
            favorites: vec![],
            history: vec![first.clone(), second.clone()],
        };
        let parsed = parse_vdf(input).unwrap();
        assert_eq!(parsed, expected);
        let serialized = write_vdf(&parsed, Some(input));
        assert_eq!(parse_vdf(&serialized).unwrap(), expected);

        // Exercise the actual record/save/load entry points on a synthetic root.
        // Refreshing one port must not evict the sibling on the same host.
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("sir-server-port-history-{}-{stamp}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = history_path(&dir, 42);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, input).unwrap();
        assert_eq!(load_lists(&dir, 42), expected);
        let recorded = record_history(
            &dir,
            42,
            SavedServer { addr: second.addr.clone(), last_played: 202, ..Default::default() },
        )
        .unwrap();
        let updated = ServerBrowserLists {
            favorites: vec![],
            history: vec![SavedServer { last_played: 202, ..second }, first],
        };
        assert_eq!(recorded, updated);
        assert_eq!(load_lists(&dir, 42), updated);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn server_updates_preserve_incomplete_or_unreadable_history() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("sir-server-errors-{}-{stamp}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = history_path(&dir, 7);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        for invalid in [br#""Filters" { "Favorites" { "0" { "address""#.as_slice(), &[0xff, 0xfe]] {
            fs::write(&path, invalid).unwrap();
            let server = SavedServer { addr: "203.0.113.9:27015".into(), ..Default::default() };
            assert!(add_favorite(&dir, 7, server.clone()).is_err());
            assert!(remove_favorite(&dir, 7, &server.addr).is_err());
            assert!(record_history(&dir, 7, server).is_err());
            assert!(save_lists(&dir, 7, &ServerBrowserLists::default()).is_err());
            assert_eq!(fs::read(&path).unwrap(), invalid);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn add_remove_and_history_cap_work() {
        let dir = std::env::temp_dir().join(format!("sir-servers-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        add_favorite(
            &dir,
            42,
            SavedServer {
                addr: "198.51.100.10:27015".into(),
                name: "Test Fav".into(),
                app_id: 730,
                game_dir: "csgo".into(),
                last_played: 10,
            },
        )
        .unwrap();
        add_favorite(
            &dir,
            42,
            SavedServer {
                addr: "198.51.100.10:27015".into(),
                name: "Updated Fav".into(),
                app_id: 730,
                game_dir: "csgo".into(),
                last_played: 20,
            },
        )
        .unwrap();
        let after = load_lists(&dir, 42);
        assert_eq!(after.favorites.len(), 1);
        assert_eq!(after.favorites[0].name, "Updated Fav");

        remove_favorite(&dir, 42, "198.51.100.10:27015").unwrap();
        assert!(load_lists(&dir, 42).favorites.is_empty());

        for i in 0..210u32 {
            record_history(
                &dir,
                42,
                SavedServer {
                    addr: format!("10.0.0.{}:{}", i / 10, 27000 + i),
                    name: format!("S{i}"),
                    app_id: 730,
                    game_dir: "csgo".into(),
                    last_played: u64::from(i),
                },
            )
            .unwrap();
        }
        let hist = load_lists(&dir, 42).history;
        assert_eq!(hist.len(), MAX_HISTORY);
        assert_eq!(hist[0].name, "S209");

        let (ip, port) = parse_ipv4_port("192.0.2.15:27015").unwrap();
        assert_eq!(format_ipv4_port(ip, port), "192.0.2.15:27015");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_lists_preserves_utf8_bom_sibling_sections_and_leaves_zero_temp_files() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("sir-servers-bom-{}-{stamp}", std::process::id()));
        let path = history_path(&dir, 99);
        fs::create_dir_all(path.parent().unwrap()).unwrap();

        let initial = concat!(
            "\u{feff}",
            "\"UnrelatedRoot\"\n{\n\t\"KeepRootKey\"\t\t\"root-val\"\n}\n",
            "\"Filters\"\n{\n\t\"CustomFilterKey\"\t\t\"keep-sibling\"\n\t\"Favorites\"\n\t{\n\t}\n}\n",
        );
        fs::write(&path, initial).unwrap();

        add_favorite(
            &dir,
            99,
            SavedServer {
                addr: "198.51.100.77:27015".into(),
                name: "Aurora Server \"Alpha\"".into(),
                app_id: 730,
                game_dir: "csgo".into(),
                last_played: 12345,
            },
        )
        .unwrap();

        let persisted = fs::read_to_string(&path).unwrap();
        assert!(persisted.starts_with('\u{feff}'), "UTF-8 BOM must be preserved");
        assert!(persisted.contains("\"KeepRootKey\"\t\t\"root-val\""));
        assert!(persisted.contains("\"CustomFilterKey\"\t\t\"keep-sibling\""));
        let loaded = load_lists(&dir, 99);
        assert_eq!(loaded.favorites.len(), 1);
        assert_eq!(loaded.favorites[0].name, "Aurora Server \"Alpha\"");

        // Zero temp files left behind in remote/ directory.
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("serverbrowser_hist.vdf")]);

        let _ = fs::remove_dir_all(&dir);
    }
}
