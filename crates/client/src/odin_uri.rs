//! Opt-in experiment for XDG resolvers running inside the game process.
//! It is a per-child association preference, NOT a sandbox or an authorization
//! decision. A home override, portal, D-Bus service or direct exec can bypass it.
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
#[cfg(test)]
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock, Weak};

pub const NOTICE: &str = "odin-game-requested-steam-link";
const SWITCH: &str = "--odin-game-uri";
const UNAVAILABLE: &str = "The experimental game link handler is unavailable.";
const CONFLICT: &str = "The env wrapper overrides the experimental link handler. Launch Options were preserved.";
const CONFIG: &str = "XDG_CONFIG_DIRS";
const DATA: &str = "XDG_DATA_DIRS";

/// Called before the usual URI parser or automatic sign-in. A marked call
/// always stops here, even if malformed or no Aurora listener is running.
/// No URI, credentials, app id, activation token or command is forwarded.
pub fn handle_invocation(mut args: impl Iterator<Item = OsString>, notify: impl FnOnce(&str)) -> bool {
    if args.next().as_deref() != Some(OsStr::new(SWITCH)) {
        return false;
    }
    let id = args.next().and_then(|s| s.to_str()?.parse::<u32>().ok());
    let uri = args.next();
    if id.is_some_and(|id| id > 0)
        && args.next().is_none()
        && uri.as_deref().and_then(OsStr::to_str).is_some_and(|s| {
            s.get(..8).is_some_and(|prefix| prefix.eq_ignore_ascii_case("steam://"))
                && s.len() > 8
                && !s.chars().any(char::is_control)
        })
    {
        notify(NOTICE);
    }
    true
}

pub fn enabled() -> bool {
    std::env::var_os("AURORA_ODIN_XDG_URI_PROBE").as_deref() == Some(OsStr::new("1"))
}

/// The desktop owns this guard until it exits. Only private runtime files
/// are written. No update-desktop-database, xdg-mime default or MIME edits.
pub struct Session {
    runtime: PathBuf,
    quoted_exe: String,
    profiles: Mutex<HashMap<u32, tempfile::TempDir>>,
}

static ACTIVE: OnceLock<Weak<Session>> = OnceLock::new();

impl Session {
    /// quoted_exe is the desktop entry argument made by arm_desktop::exec_path.
    pub fn begin(quoted_exe: String) -> std::io::Result<Arc<Self>> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute() && !path.as_os_str().as_encoded_bytes().contains(&b':'))
            .ok_or_else(|| std::io::Error::other(UNAVAILABLE))?;
        let owner = Arc::new(Self {
            runtime,
            quoted_exe,
            profiles: Mutex::default(),
        });
        ACTIVE
            .set(Arc::downgrade(&owner))
            .map_err(|_| std::io::Error::other(UNAVAILABLE))?;
        Ok(owner)
    }

    fn profile(&self, app: u32) -> std::io::Result<PathBuf> {
        let mut profiles = self.profiles.lock().map_err(|_| std::io::Error::other(UNAVAILABLE))?;
        if let Some(dir) = profiles.get(&app) {
            return Ok(dir.path().to_owned());
        }
        let dir = tempfile::Builder::new()
            .prefix("aurora-uri-")
            .tempdir_in(&self.runtime)?;
        let entry = render(app, &self.quoted_exe);
        let apps = dir.path().join("applications");
        std::fs::create_dir(&apps)?;
        std::fs::write(apps.join(entry.desktop_id), entry.desktop)?;
        std::fs::write(dir.path().join("mimeapps.list"), entry.mimeapps)?;
        let path = dir.path().to_owned();
        profiles.insert(app, dir);
        Ok(path)
    }
}

struct Entry {
    desktop_id: String,
    desktop: String,
    mimeapps: String,
}

fn render(app: u32, quoted_exe: &str) -> Entry {
    let desktop_id = format!("org.aurora.GameSteamLink{app}.desktop");
    let desktop = format!(
        "[Desktop Entry]\nType=Application\nName=Aurora\nNoDisplay=true\nTerminal=false\nStartupNotify=false\nDBusActivatable=false\n\
         Exec={quoted_exe} {SWITCH} {app} %u\nMimeType=x-scheme-handler/steam;\n"
    );
    let mapping = format!("x-scheme-handler/steam={desktop_id};\n");
    let mimeapps = format!("[Default Applications]\n{mapping}\n[Added Associations]\n{mapping}");
    Entry {
        desktop_id,
        desktop,
        mimeapps,
    }
}

/// Publish before the install-script runner marks steps attempted. Errors
/// stay ordinary setup errors and never become an official-client request.
pub(crate) fn ensure_profile(app: u32) -> Result<(), String> {
    if enabled() {
        if app == 0 {
            return Err(UNAVAILABLE.into());
        }
        let session = ACTIVE.get().and_then(Weak::upgrade).ok_or(UNAVAILABLE)?;
        session.profile(app).map_err(|_| UNAVAILABLE)?;
    }
    Ok(())
}

/// The command already carries the user's leading assignments. An env
/// operand evaluated later would replace our directories, so surface the
/// conflict instead of quietly ignoring their setting.
pub(crate) fn attach(app: u32, cmd: &mut Command, wrapper: &[String]) -> Result<(), String> {
    if !enabled() {
        return Ok(());
    }
    let session = ACTIVE.get().and_then(Weak::upgrade).ok_or(UNAVAILABLE)?;
    configure(
        app,
        cmd,
        wrapper,
        |app| session.profile(app),
        |var| std::env::var_os(var),
    )
    .map_err(String::from)
}

pub(crate) fn check_wrapper(wrapper: &[String]) -> Result<(), &'static str> {
    if wrapper.iter().any(|word| {
        word.split_once('=')
            .is_some_and(|(key, _)| matches!(key, CONFIG | DATA))
    }) {
        return Err(CONFLICT);
    }
    Ok(())
}

fn configure(
    app: u32,
    cmd: &mut Command,
    wrapper: &[String],
    profile: impl FnOnce(u32) -> std::io::Result<PathBuf>,
    inherited: impl Fn(&str) -> Option<OsString>,
) -> Result<(), &'static str> {
    if app == 0 {
        return Err(UNAVAILABLE);
    }
    check_wrapper(wrapper)?;
    let root = profile(app).map_err(|_| UNAVAILABLE)?;
    if !root.as_os_str().as_encoded_bytes().starts_with(b"/") || root.as_os_str().as_encoded_bytes().contains(&b':') {
        return Err(UNAVAILABLE);
    }
    let prepend = |name: &str, defaults: &str| {
        let prior = cmd
            .get_envs()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.map(OsStr::to_owned))
            .unwrap_or_else(|| inherited(name));
        let mut value = root.as_os_str().to_owned();
        value.push(":");
        value.push(
            prior
                .as_deref()
                .filter(|v| !v.is_empty())
                .unwrap_or(OsStr::new(defaults)),
        );
        value
    };
    let config = prepend(CONFIG, "/etc/xdg");
    let data = prepend(DATA, "/usr/local/share:/usr/share");
    cmd.env(CONFIG, config).env(DATA, data);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn child(key: &str, cmd: &Command) -> Option<OsString> {
        cmd.get_envs()
            .find(|(name, _)| *name == key)
            .and_then(|(_, v)| v.map(OsStr::to_owned))
    }

    fn fake_root(app: u32) -> std::io::Result<PathBuf> {
        Ok(PathBuf::from(format!("/fixture/runtime/{app}")))
    }

    /// Counterexamples, not a test of GLib, KDE, Wine or portal implementations.
    /// The model considers only exact [Default Applications] entries and the
    /// fixtures explicitly visible to this resolver.
    #[test]
    fn launch_host_policy_uri_precedence_model_exposes_uncovered_routes() {
        fn first<'a>(files: &[&'a str], key: &str, visible: &[&str]) -> Option<&'a str> {
            for file in files {
                let mut defaults = false;
                for line in file.lines() {
                    if line.starts_with('[') {
                        defaults = line == "[Default Applications]";
                    } else if defaults
                        && let Some((name, ids)) = line.split_once('=')
                        && name == key
                    {
                        if let Some(found) = ids.split(';').find(|s| visible.contains(s)) {
                            return Some(found);
                        }
                    }
                }
            }
            None
        }
        let app = render(42, r#""/fixture/not-executed""#);
        let fallback =
            "[Default Applications]\nx-scheme-handler/steam=client.desktop;\nx-scheme-handler/https=web.desktop;";
        let preference = "[Default Applications]\nx-scheme-handler/steam=client.desktop;";
        let child = [app.mimeapps.as_str(), fallback];
        let local = [preference, app.mimeapps.as_str(), fallback];
        let old = ["client.desktop", "web.desktop"];
        let all = [app.desktop_id.as_str(), "client.desktop", "web.desktop"];
        let scheme = "x-scheme-handler/steam";
        assert_eq!(first(&child, scheme, &all), Some(app.desktop_id.as_str()));
        assert_eq!(first(&child, "x-scheme-handler/https", &all), Some("web.desktop"));
        // A higher user association wins.
        assert_eq!(first(&local, scheme, &all), Some("client.desktop"));
        // A host service can resolve in its own environment.
        assert_eq!(first(&[fallback], scheme, &old), Some("client.desktop"));
        // A runtime may have the preference but lack the desktop file.
        assert_eq!(first(&child, scheme, &old), Some("client.desktop"));
    }

    #[test]
    fn launch_host_policy_uri_profiles_are_independent_and_steam_only() {
        let a = render(70300, r#""/fixture/Aurora 100%%/aurora""#);
        let b = render(553420, r#""/fixture/Aurora 100%%/aurora""#);
        assert_ne!(a.desktop_id, b.desktop_id);
        assert!(!a.mimeapps.contains(&b.desktop_id));
        assert!(!b.mimeapps.contains(&a.desktop_id));
        assert_eq!(a.mimeapps.matches("x-scheme-handler/steam=").count(), 2);
        assert!(
            a.desktop
                .lines()
                .any(|line| line == r#"Exec="/fixture/Aurora 100%%/aurora" --odin-game-uri 70300 %u"#)
        );
        assert!(a.desktop.lines().any(|line| line == "MimeType=x-scheme-handler/steam;"));
        assert!(a.desktop.contains("DBusActivatable=false"));
        for word in ["http", "file:", "steam://", "steam.desktop", "token", "password"] {
            assert!(!a.desktop.contains(word) && !a.mimeapps.contains(word));
        }
    }

    #[test]
    fn launch_host_policy_uri_preserves_paths_args_environment_and_browser() {
        for (id, entry) in [
            (70300, "native"),
            (553420, "runtime"),
            (553420, "prefix"),
            (553420, "reg"),
            (553420, "batch"),
        ] {
            let mut cmd = Command::new("/fixture/not-an-executable");
            cmd.current_dir("/fixture/game").arg(entry).arg("two words");
            let fields = [
                ("HOME", "/fixture/home"),
                ("XDG_CONFIG_HOME", "/fixture/cfg"),
                ("XDG_DATA_HOME", "/fixture/data"),
                ("XDG_RUNTIME_DIR", "/fixture/runtime"),
                ("XDG_CURRENT_DESKTOP", "sway"),
                ("DBUS_SESSION_BUS_ADDRESS", "fixture"),
                ("STEAM_COMPAT_DATA_PATH", "/fixture/compat"),
                ("STEAM_COMPAT_CLIENT_INSTALL_PATH", "/fixture/client"),
                ("WINEPREFIX", "/fixture/prefix"),
                ("SteamAppId", "42"),
                ("BROWSER", "/fixture/web"),
                ("FEX_APP_CONFIG", "/fixture/fex"),
            ];
            cmd.envs(fields);
            configure(id, &mut cmd, &[], fake_root, |_| None).unwrap();
            assert_eq!(cmd.get_program(), "/fixture/not-an-executable");
            assert_eq!(cmd.get_args().collect::<Vec<_>>(), [entry, "two words"]);
            assert_eq!(cmd.get_current_dir(), Some(Path::new("/fixture/game")));
            for (key, value) in fields {
                assert_eq!(child(key, &cmd), Some(value.into()));
            }
            assert_eq!(cmd.get_envs().count(), fields.len() + 2);
            assert_eq!(
                child(CONFIG, &cmd),
                Some(format!("/fixture/runtime/{id}:/etc/xdg").into())
            );
            assert_eq!(
                child(DATA, &cmd),
                Some(format!("/fixture/runtime/{id}:/usr/local/share:/usr/share").into())
            );
        }
    }

    #[test]
    fn launch_host_policy_uri_keeps_xdg_search_order_and_empty_defaults() {
        let mut cmd = Command::new("/fixture/nothing");
        cmd.env(CONFIG, "/fixture/one:/fixture/two");
        configure(7, &mut cmd, &[], fake_root, |_| {
            Some("/fixture/three:/fixture/four".into())
        })
        .unwrap();
        assert_eq!(
            child(CONFIG, &cmd),
            Some("/fixture/runtime/7:/fixture/one:/fixture/two".into())
        );
        assert_eq!(
            child(DATA, &cmd),
            Some("/fixture/runtime/7:/fixture/three:/fixture/four".into())
        );

        let mut empty = Command::new("/fixture/nothing");
        empty.env_remove(DATA);
        configure(8, &mut empty, &[], fake_root, |_| Some(OsString::new())).unwrap();
        assert_eq!(child(CONFIG, &empty), Some("/fixture/runtime/8:/etc/xdg".into()));
        assert_eq!(
            child(DATA, &empty),
            Some("/fixture/runtime/8:/usr/local/share:/usr/share".into())
        );
    }

    #[test]
    fn launch_host_policy_uri_profile_failures_are_visible_and_atomic() {
        let mut cmd = Command::new("/fixture/nothing");
        cmd.env(CONFIG, "/original");
        let fail = |_| Err(std::io::Error::other("fixture cannot publish"));
        assert_eq!(configure(1, &mut cmd, &[], fail, |_| None), Err(UNAVAILABLE));
        assert_eq!(
            configure(0, &mut cmd, &[], |_| panic!("invalid app"), |_| None),
            Err(UNAVAILABLE)
        );
        assert_eq!(
            configure(2, &mut cmd, &[], |_| Ok("/bad:root".into()), |_| None),
            Err(UNAVAILABLE)
        );
        for key in [CONFIG, DATA] {
            let wrapper = vec!["/usr/bin/env".into(), format!("{key}=/custom")];
            assert_eq!(
                configure(3, &mut cmd, &wrapper, |_| panic!("conflict"), |_| None),
                Err(CONFLICT)
            );
        }
        assert_eq!(child(CONFIG, &cmd), Some("/original".into()));
        assert_eq!(child(DATA, &cmd), None);
    }

    fn route(words: &[&str]) -> (bool, Vec<String>) {
        let mut notices = vec![];
        let stopped = handle_invocation(words.iter().map(OsString::from), |v| notices.push(v.to_owned()));
        (stopped, notices)
    }

    #[test]
    fn launch_host_policy_uri_never_forwards_a_game_action_or_raw_uri() {
        for url in [
            "steam://run/77",
            "steam://launch/77/extra",
            "steam://rungameid/77",
            "steam://open/games",
            "steam://install/77",
            "steam://uninstall/77",
            "steam://connect/fixture.invalid/fixture-only",
            "STeAm://unknown/foo?x=fixture-only",
        ] {
            let (stop, notices) = route(&[SWITCH, "42", url]);
            assert!(stop);
            assert_eq!(notices, [NOTICE]);
            assert!(!notices[0].contains("://") && !notices[0].contains("fixture"));
        }
        // A listener that is absent or ignores the notice must not cause
        // normal application startup, login, link parsing or URL fallback.
        assert!(handle_invocation(
            [SWITCH, "42", "steam://run/77"].into_iter().map(OsString::from),
            |_| {}
        ));
    }

    #[test]
    fn launch_host_policy_uri_malformed_marked_calls_stop_unmarked_calls_do_not() {
        for words in [
            vec![SWITCH],
            vec![SWITCH, "0", "steam://run/42"],
            vec![SWITCH, "42", "https://example.invalid/"],
            vec![SWITCH, "42", "steam://"],
            vec![SWITCH, "42", "steam://open\nother"],
            vec![SWITCH, "42", "steam://run/42", "--another-command"],
            vec![SWITCH, "42", "--adwaita-helper"],
        ] {
            assert_eq!(route(&words), (true, vec![]));
        }
        for words in [
            vec![],
            vec!["steam://rungameid/42"],
            vec!["--bigpicture"],
            vec!["--odin-menu-guard"],
        ] {
            assert_eq!(route(&words), (false, vec![]));
        }
    }
}
