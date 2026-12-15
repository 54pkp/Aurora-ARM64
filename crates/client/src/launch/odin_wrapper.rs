//! Saved wrapper policy for standalone ARM library games. This checks the
//! command Aurora assembles, not what a game or a third-party tool may do
//! after launch. Never edit the stored options or retry via official Steam.
use super::{UserOptions, is_env_name};

const INVALID_TEXT: &str = "Launch Options contain a null character. Retype the options for this game and try again. Your settings were kept.";
const STEAM: &str = "Steam cannot run as a launch wrapper. Review Launch Options. Your settings were kept.";
const UNKNOWN: &str =
    "Aurora cannot verify this launch wrapper. Check Launch Options for commands before %command%. Your settings were kept.";
const VARIABLE: &str =
    "A launch variable could redirect the game. Check Launch Options and the session environment. Your settings were kept.";
const UNAVAILABLE: &str = "A system launch wrapper is missing or untrusted. Check Launch Options. Your settings were kept.";
const TARGET: &str = "The env wrapper cannot safely pass this executable path. Check Launch Options. Your settings were kept.";

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn prepare(options: UserOptions) -> Result<UserOptions, String> {
    use std::{os::unix::fs::MetadataExt, path::Path};

    check(
        options,
        |program| {
            // Pin the distro-installed entry itself. A matching basename in
            // PATH, a link to a different command or a writable copy won't do.
            let path = Path::new(program);
            path.canonicalize().is_ok_and(|p| p == path)
                && path
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.uid() == 0 && m.mode() & 0o022 == 0 && m.mode() & 0o001 != 0)
        },
        || std::env::var_os("GAMEMODERUNEXEC").is_some_and(|v| !v.is_empty()),
    )
    .map_err(String::from)
}

// Keep arguments after %command% opaque. Only pre-command tokens are
// executable wrappers. Neither shell quoting nor a leading env makes an
// unchecked second command safe.
fn check(
    mut options: UserOptions,
    trusted: impl Fn(&str) -> bool,
    gamemode_delegates: impl Fn() -> bool,
) -> Result<UserOptions, &'static str> {
    // Reject an unrepresentable argv or environment before preparing
    // the prefix. Never include the player's option values in the error.
    if options.args.iter().chain(&options.wrapper).any(|word| word.contains('\0'))
        || options.env.iter().any(|(_, value)| value.contains('\0'))
    {
        return Err(INVALID_TEXT);
    }
    for (key, value) in &options.env {
        variable(key, value)?;
    }
    let words = &mut options.wrapper;
    let mut i = 0;
    while i < words.len() {
        let path = match words[i].as_str() {
            "env" | "/usr/bin/env" | "/bin/env" => "/usr/bin/env",
            "mangohud" | "/usr/bin/mangohud" | "/bin/mangohud" => "/usr/bin/mangohud",
            "gamemoderun" | "/usr/bin/gamemoderun" | "/bin/gamemoderun" => "/usr/bin/gamemoderun",
            other => {
                let name = other.rsplit(['/', '\\']).next().unwrap_or_default().to_ascii_lowercase();
                return Err(match name.as_str() {
                    "steam" | "steam.exe" | "steam.sh" | "steamwebhelper" | "steamhost" => STEAM,
                    _ => UNKNOWN,
                });
            }
        };
        words[i] = path.into();
        i += 1;
        match path {
            "/usr/bin/env" => {
                if words.get(i).is_some_and(|s| s == "--") {
                    i += 1;
                }
                while let Some((key, value)) = words.get(i).and_then(|s| s.split_once('=')) {
                    if !is_env_name(key) {
                        return Err(UNKNOWN);
                    }
                    variable(key, value)?;
                    i += 1;
                }
            }
            "/usr/bin/mangohud" => {
                if words.get(i).is_some_and(|s| s == "--dlsym") {
                    i += 1;
                }
            }
            // GameMode can prepend an arbitrary executable via this variable.
            "/usr/bin/gamemoderun" if gamemode_delegates() => return Err(VARIABLE),
            _ => {}
        }
        if !trusted(path) {
            return Err(UNAVAILABLE);
        }
    }
    // odin_scope removes the login marker from Command after wrapping.
    // A nested env would otherwise put it back in the game. At this point
    // only validated env operands can be assignments. Keep game args intact.
    words.retain(|arg| !arg.starts_with("AURORA_ODIN_SESSION="));
    Ok(options)
}

fn variable(key: &str, value: &str) -> Result<(), &'static str> {
    // Check both leading assignments and env's own operands. Keep graphics,
    // display, locale and ordinary game variables in their original order.
    let redirects = match key {
        "GAMEMODERUNEXEC" | "BASH_ENV" | "ENV" | "LD_PRELOAD" | "LD_AUDIT" => !value.is_empty(),
        // A saved option or env wrapper cannot attest an Aurora guest library.
        "STEAMINRUST_STEAMCLIENT32" | "STEAMINRUST_STEAMCLIENT64" => !value.is_empty(),
        "PATH" | "STEAM_COMPAT_DATA_PATH" | "STEAM_COMPAT_CLIENT_INSTALL_PATH" | "STEAM_COMPAT_INSTALL_PATH" => true,
        "MANGOHUD_CONFIG" => value.split([',', ';', ':', '\n']).any(|item| {
            item.split_once('=')
                .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("exec"))
        }),
        _ => false,
    };
    if redirects { Err(VARIABLE) } else { Ok(()) }
}

/// An env invocation keeps interpreting NAME=VALUE operands even after --.
/// If the program itself were consumed, a game argument could become the
/// executable. Only the innermost wrapper sees the actual program path.
pub(super) fn check_target(options: &UserOptions, target: &std::ffi::OsStr) -> Result<(), &'static str> {
    let last = options.wrapper.iter().rev().find(|word| word.starts_with('/'));
    let path = target.as_encoded_bytes();
    if last.is_some_and(|word| word == "/usr/bin/env") && (path.contains(&b'=') || !path.starts_with(b"/")) {
        return Err(TARGET);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::{LaunchArgs, LaunchMode, STANDALONE_ARM};
    use std::process::Command;

    fn checked(text: &str) -> Result<UserOptions, &'static str> {
        check(UserOptions::parse(text), |_| true, || false)
    }

    #[test]
    fn env_cannot_restore_the_login_marker_after_scope_cleanup() {
        let text = "env -- AURORA_ODIN_SESSION=1 gamemoderun env AURORA_ODIN_SESSION= DISPLAY=:1 %command% AURORA_ODIN_SESSION=1";
        let original = UserOptions::parse(text);
        let prepared = checked(text).unwrap();
        assert_eq!(
            prepared.wrapper,
            ["/usr/bin/env", "--", "/usr/bin/gamemoderun", "/usr/bin/env", "DISPLAY=:1"]
        );
        assert_eq!(prepared.args, ["AURORA_ODIN_SESSION=1"]);
        assert_eq!(original.wrapper[2], "AURORA_ODIN_SESSION=1");
    }

    #[test]
    fn launch_host_policy_wrappers_check_every_executable() {
        for text in [
            "steam %command%",
            r#""/a folder/steam.sh" -silent %COMMAND%"#,
            "env FLAG=one /usr/bin/steam -applaunch 42 %command%",
            "/usr/bin/gamemoderun mangohud --dlsym env -- A=1 steam %command%",
            "mangohud steamwebhelper %command%",
            r#"env "C:\Program Files\Steam\Steam.exe" %command%"#,
        ] {
            assert_eq!(checked(text), Err(STEAM), "{text}");
        }
        for text in [
            "/tmp/mangohud %command%",
            "/usr/bin/../local/bin/gamemoderun %command%",
            "env sh -c somewhere %command%",
            "env -S 'steam -silent' %command%",
            "env --split-string=steam %command%",
            "env -- --chdir=/tmp mangohud %command%",
            "xdg-open steam://open %command%",
            "mangohud --unknown %command%",
            r#"gamemoderun "custom launcher" %command%"#,
            "unverified --private-value %command%",
        ] {
            assert_eq!(checked(text), Err(UNKNOWN), "{text}");
        }
    }

    #[test]
    fn launch_host_policy_wrappers_pin_the_whole_graphics_chain() {
        let options = checked(
            r#"MANGOHUD=1 DISABLE_LSFG_SGSR=0 DXVK_HDR=1 /bin/env -- "LABEL=a b" gamemoderun /usr/bin/mangohud --dlsym %command% -novid "slot two""#,
        )
        .unwrap();
        let mut fixture = Command::new("/fixture/proton");
        fixture.args(["waitforexitandrun", "/fixture/game.exe"]).args(&options.args);
        fixture.env("SteamAppId", "42").current_dir("/fixture");
        let cmd = options.wrap(fixture);
        assert_eq!(cmd.get_program(), "/usr/bin/env");
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            [
                "--",
                "LABEL=a b",
                "/usr/bin/gamemoderun",
                "/usr/bin/mangohud",
                "--dlsym",
                "/fixture/proton",
                "waitforexitandrun",
                "/fixture/game.exe",
                "-novid",
                "slot two"
            ]
        );
        assert_eq!(cmd.get_current_dir(), Some(std::path::Path::new("/fixture")));
        for (key, value) in [
            ("MANGOHUD", "1"),
            ("DISABLE_LSFG_SGSR", "0"),
            ("DXVK_HDR", "1"),
            ("SteamAppId", "42"),
        ] {
            assert!(cmd.get_envs().any(|(k, v)| k == key && v == Some(value.as_ref())));
        }
    }

    #[test]
    fn launch_host_policy_wrappers_reject_delegation_and_missing_inner_tools() {
        for text in [
            "GAMEMODERUNEXEC=steam gamemoderun %command%",
            "env GAMEMODERUNEXEC=steam gamemoderun %command%",
            "env PATH=/tmp mangohud %command%",
            "BASH_ENV=/tmp/script gamemoderun %command%",
            "env LD_PRELOAD=/tmp/lib.so %command%",
            "STEAM_COMPAT_CLIENT_INSTALL_PATH=/tmp %command%",
            "STEAMINRUST_STEAMCLIENT32=/fixture/steamclient.dll %command%",
            "env -- STEAMINRUST_STEAMCLIENT64=/fixture/steamclient64.dll %command%",
            "MANGOHUD_CONFIG=fps,exec=steam mangohud %command%",
            r#"MANGOHUD_CONFIG="fps, exec = steam" mangohud %command%"#,
        ] {
            assert_eq!(checked(text), Err(VARIABLE), "{text}");
        }
        let options = UserOptions::parse("env gamemoderun mangohud %command%");
        assert_eq!(check(options, |_| true, || true), Err(VARIABLE));
        let options = UserOptions::parse("env gamemoderun mangohud %command%");
        assert_eq!(check(options, |path| path != "/usr/bin/mangohud", || false), Err(UNAVAILABLE));
    }

    #[test]
    fn launch_host_policy_wrappers_keep_env_from_consuming_the_executable() {
        let options = checked("gamemoderun env -- KEY=value %command% steam").unwrap();
        assert_eq!(check_target(&options, "/fixture/native".as_ref()), Ok(()));
        assert_eq!(check_target(&options, "/fixture/a=b/native".as_ref()), Err(TARGET));
        assert_eq!(check_target(&options, "-S".as_ref()), Err(TARGET));
        let options = checked("env KEY=value mangohud %command% steam").unwrap();
        assert_eq!(check_target(&options, "/fixture/a=b/native".as_ref()), Ok(()));
    }

    #[test]
    fn invalid_text_stops_preparation_without_echoing_private_values() {
        for text in [
            "LABEL=private\0value %command%",
            "env LABEL=private\0value %command%",
            "%command% --slot private\0value",
            "private\0value",
        ] {
            let result = check(UserOptions::parse(text), |_| panic!(), || panic!());
            assert_eq!(result, Err(INVALID_TEXT));
            assert!(!result.unwrap_err().contains("private"));
        }
        assert!(checked(r#"env LABEL="测试 游戏" %command% "" --slot 0"#).is_ok());
    }

    #[test]
    fn launch_host_policy_wrappers_preserve_ordinary_options() {
        for text in [
            "",
            "-novid -fullscreen",
            "steam -silent",
            r#"%COMMAND% -label "env steam" --name=steam"#,
            r#"MANGOHUD=1 WINEDLLOVERRIDES="dinput8=n,b" PROTON_ENABLE_WAYLAND=1 %command% -dx11"#,
            "TU_DEBUG=sysmem FEX_APP_CONFIG=/fixture/profile.json %command%",
        ] {
            assert_eq!(checked(text), Ok(UserOptions::parse(text)), "{text}");
        }
    }

    #[test]
    fn launch_host_policy_wrappers_guard_both_installed_game_routes_only_on_arm() {
        let args = LaunchArgs::user("steam %command% -novid");
        let original = args.clone();
        let no_steam = LaunchMode::NoSteam {
            reason: "fixture".into(),
        };
        for mode in [no_steam, LaunchMode::Aurora] {
            assert_eq!(mode.validate_saved_options(&args).is_err(), STANDALONE_ARM);
        }
        let explicit = LaunchMode::OfficialSteam {
            anti_cheat: "fixture".into(),
        };
        assert_eq!(explicit.validate_saved_options(&args), Ok(()));
        assert_eq!(args, original);
        assert_eq!(UserOptions::for_game(&args.user).is_err(), STANDALONE_ARM);
        // The existing parser is still used unchanged for shortcuts.
        assert_eq!(UserOptions::parse(&args.user).wrapper, ["steam"]);
    }
}
