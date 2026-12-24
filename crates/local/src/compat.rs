//! Steam Play compatibility tools on Linux (Proton and friends): which ones
//! are installed, which one a game is set to use, and the Steam Linux
//! Runtime a tool asks to run inside. Read from the Steam install, the same
//! files Steam itself uses.

use model::AppId;
use std::path::{Path, PathBuf};

const PROTON_EXPERIMENTAL: AppId = 1_493_710;
const PROTON_EXPERIMENTAL_ARM64: AppId = 4_427_310;
const PROTON_11: AppId = 4_628_710;
const PROTON_11_ARM64: AppId = 4_628_740;
const STEAMRT4_ARM64: AppId = 4_185_400;

#[derive(Debug, Clone, PartialEq)]
pub struct CompatTool {
    /// Original Proton appmanifest ID. Custom registrations have no app ID.
    pub app_id: Option<AppId>,
    /// Internal name, as in config.vdf's CompatToolMapping (`proton_11`,
    /// `GE-Proton10-34`, `proton-cachyos-native`).
    pub name: String,
    /// Name to show (`Proton 11.0`).
    pub display: String,
    /// Folder holding the `proton` script.
    pub dir: PathBuf,
    /// Steam Linux Runtime app the tool asks to run inside (toolmanifest.vdf
    /// `require_tool_appid`), if any.
    pub runtime_app: Option<AppId>,
}

impl CompatTool {
    pub fn script(&self) -> PathBuf {
        self.dir.join("proton")
    }

    pub fn is_arm64(&self) -> bool {
        self.arm64()
    }

    /// True when this tool was discovered inside a Wine Cellar directory.
    pub fn is_wine_cellar(&self) -> bool {
        self.app_id.is_none()
            && self.dir.components().any(|c| {
                c.as_os_str().to_str().is_some_and(|s| {
                    s.eq_ignore_ascii_case("wine-cellar") || s.eq_ignore_ascii_case("winecellar")
                })
            })
    }

    fn arm64(&self) -> bool {
        match self.app_id {
            Some(PROTON_EXPERIMENTAL_ARM64 | PROTON_11_ARM64) => return true,
            Some(PROTON_EXPERIMENTAL | PROTON_11) => return false,
            _ => {}
        }
        self.runtime_app == Some(STEAMRT4_ARM64)
            || [&self.name, &self.display].iter().any(|s| {
                let s = s.to_ascii_lowercase();
                s.contains("arm64") || s.contains("aarch64")
            })
            || self.dir.join("files/bin-arm64/wine").is_file()
            || self.dir.join("files/lib/wine/aarch64-unix").is_dir()
    }
}

fn read_vdf(path: &Path) -> Option<vdf::Obj> {
    let bytes = std::fs::read(path).ok()?;
    let text = crate::steam_settings::decode_vdf_lossy(&bytes)?;
    vdf::parse(&text).ok()
}

fn runtime_of(dir: &Path) -> Option<AppId> {
    let m = read_vdf(&dir.join("toolmanifest.vdf"))?;
    m.obj("manifest")?.u64("require_tool_appid").map(|v| v as AppId)
}

// Text only. Never use a translated label or install folder to infer
// a registration key, host architecture or launch preference.
fn display_label(name: &str, fallback: &str, arm64: bool) -> String {
    let name = name.trim();
    let label = if name.is_empty() { fallback } else { name };
    let lower = label.to_ascii_lowercase();
    if arm64 && !lower.contains("arm64") && !lower.contains("aarch64") {
        format!("{label} (ARM64)")
    } else {
        label.to_string()
    }
}

/// Candidate directories for custom Steam Play compatibility tools and Wine Cellar.
fn compat_tool_dirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![root.join("compatibilitytools.d")];
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join(".local").join("share"))
        });
    if let Some(base) = data_home {
        dirs.push(base.join("wine-cellar"));
        dirs.push(base.join("Steam").join("compatibilitytools.d"));
    }
    dirs.push(PathBuf::from("/usr/share/steam/compatibilitytools.d"));
    dirs.push(PathBuf::from("/usr/local/share/steam/compatibilitytools.d"));
    dirs.push(PathBuf::from("/usr/share/wine-cellar"));
    let mut unique = Vec::with_capacity(dirs.len());
    for dir in dirs {
        if !unique.iter().any(|existing| existing == &dir) {
            unique.push(dir);
        }
    }
    unique
}

/// Every installed tool: Valve's Proton apps in the Steam libraries, then
/// custom tools in `compatibilitytools.d` and Wine Cellar directories.
pub fn compat_tools(root: &Path) -> Vec<CompatTool> {
    compat_tools_in(root, compat_tool_dirs(root))
}

fn compat_tools_in(root: &Path, dirs: impl IntoIterator<Item = PathBuf>) -> Vec<CompatTool> {
    let mut out = Vec::new();
    for lib in crate::library_folders(root).unwrap_or_default() {
        let apps = lib.join("steamapps");
        let Ok(entries) = std::fs::read_dir(&apps) else { continue };
        for e in entries.flatten() {
            let file = e.file_name().to_string_lossy().to_string();
            if !(file.starts_with("appmanifest_") && file.ends_with(".acf")) {
                continue;
            }
            let Some(m) = read_vdf(&e.path()) else { continue };
            let Some(state) = m.obj("AppState") else { continue };
            let name = state.str("name").unwrap_or_default();
            let app_id = state.u64("appid").and_then(|id| AppId::try_from(id).ok())
                .or_else(|| file.strip_prefix("appmanifest_")?.strip_suffix(".acf")?.parse().ok());
            let internal = match app_id {
                Some(PROTON_EXPERIMENTAL | PROTON_EXPERIMENTAL_ARM64) => "proton_experimental".to_string(),
                Some(PROTON_11 | PROTON_11_ARM64) => "proton_11".to_string(),
                _ => match valve_internal_name(name) {
                    Some(n) => n,
                    None => continue,
                },
            };
            let Some(installdir) = state.str("installdir").filter(|s| crate::is_valid_folder_name(s)) else { continue };
            let dir = apps.join("common").join(installdir);
            if dir.join("proton").is_file() {
                let mut tool = CompatTool { app_id, name: internal, display: name.to_string(), runtime_app: runtime_of(&dir), dir };
                // Steam's ARM keys use two different separators. Keep the x86
                // keys intact so explicit selections survive a second install.
                let native_arm = tool.is_arm64();
                if native_arm {
                    if tool.name == "proton_experimental" {
                        tool.name = "proton-experimental-arm64".into();
                    } else {
                        tool.name.push_str("-arm64");
                    }
                }
                tool.display = display_label(name, &tool.name, native_arm);
                out.push(tool);
            }
        }
    }
    for base in dirs {
        let Ok(entries) = std::fs::read_dir(&base) else { continue };
        for e in entries.flatten() {
            let folder = e.path();
            let Some(folder_name) = folder.file_name().and_then(|n| n.to_str()).filter(|n| crate::is_valid_folder_name(n)).map(str::to_owned) else {
                continue;
            };
            let vdf_path = folder.join("compatibilitytool.vdf");
            if let Some(m) = read_vdf(&vdf_path) {
                let Some(tools) = m.obj("compatibilitytools").and_then(|c| c.obj("compat_tools")) else { continue };
                for (name, v) in tools.iter() {
                    let Some(t) = v.as_obj() else { continue };
                    let dir = match t.str("install_path") {
                        None | Some(".") => folder.clone(),
                        Some(sub) if crate::is_valid_folder_name(sub) => folder.join(sub),
                        Some(_) => continue,
                    };
                    if !dir.join("proton").is_file() || out.iter().any(|x: &CompatTool| x.name.eq_ignore_ascii_case(name)) {
                        continue;
                    }
                    let mut tool = CompatTool {
                        app_id: None,
                        name: name.to_string(),
                        display: String::new(),
                        runtime_app: runtime_of(&dir),
                        dir,
                    };
                    let native_arm = tool.arm64();
                    tool.display = display_label(t.str("display_name").unwrap_or_default(), name, native_arm);
                    out.push(tool);
                }
            } else if std::fs::symlink_metadata(&vdf_path).is_err()
                && folder.symlink_metadata().is_ok_and(|m| m.is_dir())
                && folder.join("proton").is_file()
                && !out.iter().any(|x: &CompatTool| x.name.eq_ignore_ascii_case(&folder_name))
            {
                let mut tool = CompatTool {
                    app_id: None,
                    name: folder_name.clone(),
                    display: String::new(),
                    runtime_app: runtime_of(&folder),
                    dir: folder,
                };
                let native_arm = tool.arm64();
                tool.display = display_label(&folder_name, &folder_name, native_arm);
                out.push(tool);
            }
        }
    }
    out
}

/// Steam's internal name for one of its own Proton apps, from the app name:
/// "Proton 11.0" -> proton_11, "Proton - Experimental" -> proton_experimental,
/// "Proton 9.0 (Beta)" -> proton_9, "Proton Hotfix" -> proton_hotfix.
fn valve_internal_name(app_name: &str) -> Option<String> {
    let rest = app_name.strip_prefix("Proton")?.trim();
    let lower = rest.trim_start_matches('-').trim().to_lowercase();
    if lower.starts_with("experimental") {
        return Some("proton_experimental".into());
    }
    if lower.starts_with("hotfix") {
        return Some("proton_hotfix".into());
    }
    let major: String = lower.chars().take_while(|c| c.is_ascii_digit()).collect();
    if major.is_empty() {
        return None;
    }
    // Proton 3.x and 4.x used dotted names (proton_316, proton_411).
    let minor: String = lower[major.len()..].trim_start_matches('.').chars().take_while(|c| c.is_ascii_digit()).collect();
    match major.parse::<u32>() {
        Ok(m) if m < 5 && !minor.is_empty() => Some(format!("proton_{major}{minor}")),
        _ => Some(format!("proton_{major}")),
    }
}

/// The tool set for `app` in Steam / Armada Control (`config.vdf`
/// `CompatToolMapping`, read-only), and whether it was chosen for this game
/// specifically (`false` = the global `"0"` default for all games).
pub fn mapped_tool(root: &Path, app: AppId) -> Option<(String, bool)> {
    let cfg = read_vdf(&root.join("config").join("config.vdf"))?;
    let map = cfg.path(&["InstallConfigStore", "Software", "Valve", "Steam", "CompatToolMapping"])?;
    let name_of = |key: &str| {
        map.obj(key)
            .and_then(|o| o.str("name"))
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(String::from)
    };
    name_of(&app.to_string()).map(|n| (n, true)).or_else(|| name_of("0").map(|n| (n, false)))
}

/// Whether the player forced a tool on this game in Steam (e.g. Proton for
/// a game that also has a Linux version).
pub fn forced_tool(root: &Path, app: AppId) -> bool {
    app != 0 && mapped_tool(root, app).is_some_and(|(_, own)| own)
}

/// The tool to run `app` with: its own choice in Steam, else Steam's
/// default, else the best installed Proton (Experimental, then the newest).
pub fn tool_for(root: &Path, app: AppId) -> Option<CompatTool> {
    let tools = compat_tools(root);
    let mapped = mapped_tool(root, app);
    select_tool(tools, mapped.as_ref().map(|(name, _)| name.as_str()), cfg!(target_arch = "aarch64"))
}

/// Look up the exact registration first, including a user's custom tool.
pub fn named_tool(root: &Path, name: &str) -> Option<CompatTool> {
    find_tool(&compat_tools(root), name).cloned()
}

fn arm64_alias_app_id(name: &str) -> Option<AppId> {
    // Only map explicit ARM64 key variants (written by Steam or Armada Control);
    // never collapse x86 keys like `proton_11` or `proton_experimental` onto ARM64.
    match name.to_ascii_lowercase().as_str() {
        "proton11_arm64" | "proton_11_arm64" | "proton-11-arm64" | "proton_11-arm64" => Some(PROTON_11_ARM64),
        "proton_experimental_arm64"
        | "proton_experimental-arm64"
        | "proton-experimental-arm64"
        | "protonexperimental_arm64" => Some(PROTON_EXPERIMENTAL_ARM64),
        _ => None,
    }
}

fn find_tool<'a>(tools: &'a [CompatTool], name: &str) -> Option<&'a CompatTool> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    tools.iter().find(|t| t.name.eq_ignore_ascii_case(name)).or_else(|| {
        let id = arm64_alias_app_id(name).or_else(|| name.parse().ok())?;
        tools.iter().find(|t| t.app_id == Some(id))
    })
}

fn select_tool(tools: Vec<CompatTool>, mapped: Option<&str>, arm64: bool) -> Option<CompatTool> {
    if let Some(t) = mapped.and_then(|name| find_tool(&tools, name)) {
        return Some(t.clone());
    }
    // Only the automatic choice prefers the host architecture. Otherwise an
    // x86 Experimental install could outrank even a native stable release.
    let rank = |t: &CompatTool| {
        let native = t.is_arm64() == arm64;
        if matches!(t.name.as_str(), "proton_experimental" | "proton-experimental-arm64") {
            return (native, 2, 0);
        }
        let name = t.name.strip_suffix("-arm64").unwrap_or(&t.name);
        let n: u32 = name.strip_prefix("proton_").and_then(|v| v.parse().ok()).unwrap_or(0);
        (native, u8::from(n > 0), n)
    };
    tools.into_iter().max_by_key(rank)
}

/// Install folder of any app (e.g. a Steam Linux Runtime), from its
/// appmanifest in whichever library holds it.
pub fn app_dir(root: &Path, app: AppId) -> Option<PathBuf> {
    crate::library_folders(root).unwrap_or_default().into_iter().find_map(|lib| {
        let apps = lib.join("steamapps");
        let m = read_vdf(&apps.join(format!("appmanifest_{app}.acf")))?;
        let installdir = m.obj("AppState")?.str("installdir").filter(|s| crate::is_valid_folder_name(s))?;
        let dir = apps.join("common").join(installdir);
        dir.is_dir().then_some(dir)
    })
}

/// The game's Proton prefix folder, `<library>/steamapps/compatdata/<app>`
/// (Steam keeps it in the library the game is installed in).
pub fn compat_data(install_dir: &Path, app: AppId) -> Option<PathBuf> {
    let leaf = install_dir.file_name()?.to_str()?;
    if !crate::is_valid_folder_name(leaf) {
        return None;
    }
    if !install_dir.components().all(|c| matches!(c, std::path::Component::Prefix(_) | std::path::Component::RootDir | std::path::Component::Normal(_))) {
        return None;
    }
    let common = install_dir.parent()?;
    let steamapps = common.parent()?;
    Some(steamapps.join("compatdata").join(app.to_string()))
}

/// The game's Wine/Proton prefix folder (`<library>/steamapps/compatdata/<app>/pfx`),
/// falling back to `compatdata/<app>` if `pfx` doesn't exist yet, when either
/// exists on disk.
pub fn prefix_dir(install_dir: &Path, app: AppId) -> Option<PathBuf> {
    let data = compat_data(install_dir, app)?;
    let pfx = data.join("pfx");
    if pfx.is_dir() {
        Some(pfx)
    } else if data.is_dir() {
        Some(data)
    } else {
        None
    }
}

/// The Windows user folder inside a game's Proton prefix, where its saves
/// go (`…/pfx/drive_c/users/steamuser`).
///
/// Resolves deterministically pre-launch as soon as the game's library
/// `steamapps` directory (or `compatdata/<app>`) exists, so initial Steam Cloud
/// downloads can stage saves before Proton initializes the prefix on first run.
pub fn prefix_user_dir(install_dir: &Path, app: AppId) -> Option<PathBuf> {
    let data = compat_data(install_dir, app)?;
    let dir = data.join("pfx").join("drive_c").join("users").join("steamuser");
    if dir.is_dir() {
        return Some(dir);
    }
    let steamapps = data.parent()?.parent()?;
    (data.is_dir() || steamapps.is_dir()).then_some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localized_tool_labels_do_not_override_explicit_registration() {
        assert_eq!(display_label("  ", "proton_11-arm64", true), "proton_11-arm64");
        assert_eq!(display_label("GE aarch64", "tool", true), "GE aarch64");
        assert_eq!(display_label("  Proton 11.0 ", "tool", true), "Proton 11.0 (ARM64)");
        assert_eq!(display_label("", "GE-Proton10-34", false), "GE-Proton10-34");
        let tool = CompatTool {
            app_id: Some(PROTON_11_ARM64), name: "proton_11-arm64".into(),
            display: "Localized display only".into(), dir: PathBuf::new(), runtime_app: Some(STEAMRT4_ARM64),
        };
        let tools = [tool];
        assert!(find_tool(&tools, "Localized display only").is_none());
        assert!(find_tool(&tools, "proton_11").is_none());
        assert_eq!(find_tool(&tools, "proton11_arm64").unwrap().app_id, Some(PROTON_11_ARM64));
        assert!(!forced_tool(Path::new(""), 0));
    }

    #[test]
    fn valve_names() {
        assert_eq!(valve_internal_name("Proton 11.0").as_deref(), Some("proton_11"));
        assert_eq!(valve_internal_name("Proton 9.0 (Beta)").as_deref(), Some("proton_9"));
        assert_eq!(valve_internal_name("Proton - Experimental").as_deref(), Some("proton_experimental"));
        assert_eq!(valve_internal_name("Proton Hotfix").as_deref(), Some("proton_hotfix"));
        assert_eq!(valve_internal_name("Proton 3.16").as_deref(), Some("proton_316"));
        assert_eq!(valve_internal_name("Proton EasyAntiCheat Runtime"), None);
        assert_eq!(valve_internal_name("Steam Linux Runtime 3.0 (sniper)"), None);
    }

    #[test]
    fn proton_architecture_and_explicit_mappings() {
        let root = std::env::temp_dir().join(format!("aurora-proton-arch-{}-{:?}", std::process::id(), std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()));
        let apps = root.join("steamapps");
        // Identical display names, as seen when the architecture suffix is
        // absent. Both ARM and x86 versions must remain separately selectable.
        for (id, name, runtime) in [
            (1493710, "Proton Experimental", 4183110),
            (4427310, "Proton Experimental", 4185400),
            (4628710, "Proton 11.0", 4183110),
            (4628740, "Proton 11.0", 4185400),
            (1234567, "Proton 12.0", 4185400),
        ] {
            let dir = apps.join("common").join(id.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("proton"), b"").unwrap();
            std::fs::write(dir.join("toolmanifest.vdf"), format!(r#""manifest" {{ "require_tool_appid" "{runtime}" }}"#)).unwrap();
            std::fs::write(
                apps.join(format!("appmanifest_{id}.acf")),
                format!(r#""AppState" {{ "appid" "{id}" "name" "{name}" "installdir" "{id}" }}"#),
            ).unwrap();
        }
        let custom = root.join("compatibilitytools.d").join("cachyos");
        std::fs::create_dir_all(&custom).unwrap();
        std::fs::write(custom.join("proton"), b"").unwrap();
        std::fs::write(custom.join("toolmanifest.vdf"), r#""manifest" { "require_tool_appid" "4185400" }"#).unwrap();
        std::fs::write(
            custom.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "proton-cachyos-11.0-arm64" { "install_path" "." } } }"#,
        ).unwrap();

        let mut tools = compat_tools_in(&root, [root.join("compatibilitytools.d")]);
        assert_eq!(tools.len(), 6);
        for _ in 0..2 {
            assert_eq!(select_tool(tools.clone(), None, true).unwrap().app_id, Some(4427310));
            assert_eq!(select_tool(tools.clone(), None, false).unwrap().app_id, Some(1493710));
            for (key, id, runtime) in [
                ("proton_11", 4628710, 4183110),
                ("proton_11-arm64", 4628740, 4185400),
                ("proton11_arm64", 4628740, 4185400),
                ("proton_experimental", 1493710, 4183110),
                ("proton-experimental-arm64", 4427310, 4185400),
                ("4427310", 4427310, 4185400),
                ("proton_12-arm64", 1234567, 4185400),
            ] {
                let picked = select_tool(tools.clone(), Some(key), runtime != 4185400).unwrap();
                assert_eq!((picked.app_id, picked.runtime_app), (Some(id), Some(runtime)), "{key}");
            }
            let picked = select_tool(tools.clone(), Some("proton-cachyos-11.0-arm64"), false).unwrap();
            assert_eq!((picked.app_id, picked.dir), (None, custom.clone()));
            tools.reverse();
        }
        tools.retain(|t| !matches!(t.app_id, Some(4427310 | 1234567)));
        assert_eq!(select_tool(tools, None, true).unwrap().app_id, Some(4628740));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_unsafe_installdir_and_install_path() {
        let root = std::env::temp_dir().join(format!("sir-compat-unsafe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let apps = root.join("steamapps");
        let common = apps.join("common");
        std::fs::create_dir_all(&common).unwrap();
        // Plant `proton` in `steamapps/` so `common/..` would match `dir.join("proton").is_file()`!
        std::fs::write(apps.join("proton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            apps.join("appmanifest_1493710.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"1493710\"\n\t\"name\"\t\"Proton - Experimental\"\n\t\"installdir\"\t\"..\"\n}\n",
        )
        .unwrap();
        std::fs::write(
            apps.join("appmanifest_1628350.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"1628350\"\n\t\"name\"\t\"SteamLinuxRuntime_sniper\"\n\t\"installdir\"\t\"..\"\n}\n",
        )
        .unwrap();

        let custom = root.join("compatibilitytools.d");
        let escape_tool = custom.join("escape");
        std::fs::create_dir_all(&escape_tool).unwrap();
        std::fs::write(custom.join("proton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            escape_tool.join("compatibilitytool.vdf"),
            "\"compatibilitytools\"\n{\n\t\"compat_tools\"\n\t{\n\t\t\"EscapeProton\"\n\t\t{\n\t\t\t\"install_path\"\t\"..\"\n\t\t}\n\t}\n}\n",
        )
        .unwrap();

        let empty_tool = custom.join("empty-path");
        std::fs::create_dir_all(&empty_tool).unwrap();
        std::fs::write(empty_tool.join("proton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            empty_tool.join("compatibilitytool.vdf"),
            "\"compatibilitytools\"\n{\n\t\"compat_tools\"\n\t{\n\t\t\"EmptyPathProton\"\n\t\t{\n\t\t\t\"install_path\"\t\"\"\n\t\t}\n\t}\n}\n",
        )
        .unwrap();

        let valid_tool = custom.join("ge-proton");
        std::fs::create_dir_all(&valid_tool).unwrap();
        std::fs::write(valid_tool.join("proton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            valid_tool.join("compatibilitytool.vdf"),
            "\"compatibilitytools\"\n{\n\t\"compat_tools\"\n\t{\n\t\t\"GE-Proton-Test\"\n\t\t{\n\t\t\t\"install_path\"\t\".\"\n\t\t}\n\t}\n}\n",
        )
        .unwrap();

        let tools: Vec<_> = compat_tools(&root)
            .into_iter()
            .filter(|t| matches!(t.name.as_str(), "proton_experimental" | "EscapeProton" | "EmptyPathProton" | "GE-Proton-Test"))
            .collect();
        assert_eq!(tools.len(), 1, "accepted unsafe compat tools: {tools:?}");
        assert_eq!(tools[0].name, "GE-Proton-Test");
        assert!(app_dir(&root, 1628350).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prefix_dir_prefers_pfx_and_falls_back_to_compatdata() {
        let root = std::env::temp_dir().join(format!("sir-compat-prefix-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let install_dir = root.join("steamapps").join("common").join("SomeGame");
        std::fs::create_dir_all(&install_dir).unwrap();

        assert_eq!(prefix_dir(&install_dir, 420), None);

        let compat = root.join("steamapps").join("compatdata").join("420");
        std::fs::create_dir_all(&compat).unwrap();
        assert_eq!(prefix_dir(&install_dir, 420), Some(compat.clone()));

        // A non-directory `pfx` file must fall back to `compatdata/<app>`.
        let pfx = compat.join("pfx");
        std::fs::write(&pfx, b"").unwrap();
        assert_eq!(prefix_dir(&install_dir, 420), Some(compat.clone()));
        std::fs::remove_file(&pfx).unwrap();

        std::fs::create_dir_all(&pfx).unwrap();
        assert_eq!(prefix_dir(&install_dir, 420), Some(pfx));

        // Unsafe traversal components in `install_dir` are rejected.
        assert_eq!(prefix_dir(&root.join("steamapps").join("common").join(".."), 420), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn armada_compat_mapping_read_only_reuse_with_bom_and_aliases() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-armada-compat-{}-{nonce}", std::process::id()));
        let apps = root.join("steamapps");
        for (id, name, runtime) in [
            (PROTON_11, "Proton 11.0", 4183110),
            (PROTON_11_ARM64, "Proton 11.0", STEAMRT4_ARM64),
            (PROTON_EXPERIMENTAL_ARM64, "Proton Experimental", STEAMRT4_ARM64),
        ] {
            let dir = apps.join("common").join(id.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("proton"), b"").unwrap();
            std::fs::write(
                dir.join("toolmanifest.vdf"),
                format!(r#""manifest" {{ "require_tool_appid" "{runtime}" }}"#),
            )
            .unwrap();
            std::fs::write(
                apps.join(format!("appmanifest_{id}.acf")),
                format!(r#""AppState" {{ "appid" "{id}" "name" "{name}" "installdir" "{id}" }}"#),
            )
            .unwrap();
        }
        let custom = root.join("compatibilitytools.d").join("custom-arm64");
        std::fs::create_dir_all(custom.join("files/lib/wine/aarch64-unix")).unwrap();
        std::fs::write(custom.join("proton"), b"").unwrap();
        std::fs::write(
            custom.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "Custom-Proton-Test" { "install_path" "." } } }"#,
        )
        .unwrap();

        let cfg_dir = root.join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let cfg_path = cfg_dir.join("config.vdf");
        let mut raw = vec![0xEF, 0xBB, 0xBF];
        raw.extend_from_slice(
            br#""InstallConfigStore"
{
	"Software"
	{
		"Valve"
		{
			"Steam"
			{
				"UnrelatedBinary"	"bad-"#,
        );
        raw.extend_from_slice(&[0xFF, 0xFE]);
        raw.extend_from_slice(
            br#"-bytes"
				"CompatToolMapping"
				{
					"0"
					{
						"name"		"proton_experimental_arm64"
						"config"	""
						"priority"	"75"
					}
					"553420"
					{
						"name"		" proton_11_arm64 "
						"config"	""
						"priority"	"250"
					}
				}
			}
		}
	}
}
"#,
        );
        std::fs::write(&cfg_path, &raw).unwrap();

        assert_eq!(mapped_tool(&root, 553420), Some(("proton_11_arm64".into(), true)));
        assert_eq!(mapped_tool(&root, 999999), Some(("proton_experimental_arm64".into(), false)));
        assert!(forced_tool(&root, 553420));
        assert!(!forced_tool(&root, 999999));

        let tools = compat_tools_in(&root, [root.join("compatibilitytools.d")]);
        let tunic = select_tool(
            tools.clone(),
            mapped_tool(&root, 553420).as_ref().map(|(n, _)| n.as_str()),
            true,
        )
        .unwrap();
        assert_eq!(tunic.app_id, Some(PROTON_11_ARM64));
        assert!(tunic.is_arm64());

        let fallback = select_tool(
            tools.clone(),
            mapped_tool(&root, 999999).as_ref().map(|(n, _)| n.as_str()),
            true,
        )
        .unwrap();
        assert_eq!(fallback.app_id, Some(PROTON_EXPERIMENTAL_ARM64));
        assert!(fallback.is_arm64());

        assert_eq!(find_tool(&tools, "proton-11-arm64").unwrap().app_id, Some(PROTON_11_ARM64));
        assert_eq!(
            find_tool(&tools, "proton_experimental-arm64").unwrap().app_id,
            Some(PROTON_EXPERIMENTAL_ARM64)
        );
        // x86 registration stays separate from ARM64.
        let x86 = find_tool(&tools, "proton_11").unwrap();
        assert_eq!(x86.app_id, Some(PROTON_11));
        assert!(!x86.is_arm64());
        // ARM64 detection recognizes `files/lib/wine/aarch64-unix` even without an arm64 suffix.
        assert!(find_tool(&tools, "Custom-Proton-Test").unwrap().is_arm64());
        // Strict read-only reuse: config.vdf bytes must remain untouched.
        assert_eq!(std::fs::read(&cfg_path).unwrap(), raw);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn discovers_wine_cellar_versions_with_and_without_vdf() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-wine-cellar-{}-{nonce}", std::process::id()));
        let cellar = root.join("wine-cellar");
        let with_vdf = cellar.join("WC-Proton-9");
        let bare_arm = cellar.join("WineCellar-Proton-10-arm64");
        std::fs::create_dir_all(&with_vdf).unwrap();
        std::fs::create_dir_all(&bare_arm).unwrap();
        std::fs::write(with_vdf.join("proton"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            with_vdf.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "WC-Proton-9" { "install_path" "." "display_name" "Wine Cellar Proton 9" } } }"#,
        )
        .unwrap();
        std::fs::write(bare_arm.join("proton"), b"#!/bin/sh\n").unwrap();

        let tools = compat_tools_in(&root, [cellar]);
        assert_eq!(tools.len(), 2);
        let first = tools.iter().find(|t| t.name == "WC-Proton-9").expect("vdf Wine Cellar tool");
        assert_eq!(first.display, "Wine Cellar Proton 9");
        assert!(first.is_wine_cellar());
        assert!(!first.is_arm64());
        let second = tools.iter().find(|t| t.name == "WineCellar-Proton-10-arm64").expect("standalone Wine Cellar tool");
        assert!(second.is_wine_cellar());
        assert!(second.is_arm64());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prefix_user_dir_resolves_deterministically_pre_launch() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-prefix-prelaunch-{}-{nonce}", std::process::id()));
        let install_dir = root.join("steamapps").join("common").join("TUNIC");
        std::fs::create_dir_all(&install_dir).unwrap();
        let expected = root.join("steamapps").join("compatdata").join("553420").join("pfx").join("drive_c").join("users").join("steamuser");
        // Prefix does not exist yet, but steamapps does -> deterministic path returned.
        assert_eq!(prefix_user_dir(&install_dir, 553420), Some(expected));
        // Non-existent library root returns None.
        let missing = root.join("missing-lib").join("steamapps").join("common").join("TUNIC");
        assert_eq!(prefix_user_dir(&missing, 553420), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn malformed_truncated_and_nul_vdf_files_fail_resiliently_without_mutating() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-compat-malformed-{}-{nonce}", std::process::id()));
        let cfg_dir = root.join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let cfg_path = cfg_dir.join("config.vdf");

        for broken in [
            b"".as_slice(),
            &[0xFF, 0xFE],
            &[0xFF, 0xFE, 0x22],
            b"\"InstallConfigStore\" { \"Software\" { \"Valve\" {",
            b"\"InstallConfigStore\" { \"k\" \"a\0b\" }",
        ] {
            std::fs::write(&cfg_path, broken).unwrap();
            assert_eq!(mapped_tool(&root, 553420), None);
            assert!(!forced_tool(&root, 553420));
            assert_eq!(std::fs::read(&cfg_path).unwrap(), broken);
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Reads this machine's Steam install when there is one (no assertions
    /// that depend on what's installed).
    #[test]
    #[ignore]
    fn lists_installed_tools() {
        let Some(root) = crate::find_steam_root() else { return };
        for t in compat_tools(&root) {
            println!("{} | {} | {} | runtime {:?}", t.name, t.display, t.dir.display(), t.runtime_app);
        }
        println!("default for 0: {:?}", tool_for(&root, 0).map(|t| t.name));
    }
}
