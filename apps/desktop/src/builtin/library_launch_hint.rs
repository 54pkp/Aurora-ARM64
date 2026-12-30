//! A cached mode is a preview. NoSteam also carries local preflight errors.
use client::LaunchMode;
use i18n::t;

pub(crate) fn preview(mode: Option<&LaunchMode>) -> String {
    match mode {
        Some(LaunchMode::OfficialSteam { anti_cheat }) => {
            if anti_cheat.is_empty() || anti_cheat == "Steam for Linux" {
                t!("Opening the official Steam client requires confirmation each time.").to_owned()
            } else {
                t!("Required for {name}. Aurora asks each time before opening the official Steam client.", name = anti_cheat)
            }
        }
        Some(LaunchMode::Aurora) => t!("Aurora game interface requested. In-game features are not confirmed.").to_owned(),
        Some(LaunchMode::HeadlessHost { .. }) => t!("The windowless Steam host is unavailable on this build.").to_owned(),
        Some(LaunchMode::NoSteam { reason }) if reason == "Native Linux version" => {
            t!("Linux build without Steam. On ARM64, x86 games also need a translator, guest libraries and graphics support.").to_owned()
        }
        Some(LaunchMode::NoSteam { reason }) => {
            // Only the two descriptions emitted by linux::Plan::describe
            // identify a plan. Never turn an unrecognized error into success.
            if let Some(tool) = reason.strip_prefix("Runs with ").map(str::trim).filter(|s| !s.is_empty()) {
                t!("{tool} without the Steam client. Launch requirements are checked when you press Play.", tool = tool)
            } else if reason.trim().is_empty() {
                pending()
            } else {
                compatibility_failure_hint(reason).unwrap_or_else(|| i18n::tr_dyn(reason))
            }
        }
        None => pending(),
    }
}

/// Display-only classification of the exact local preflight contracts.
/// Missing registration and a missing mount are distinct; the combined
/// preparation error deliberately remains ambiguous. Never treat them as a
/// successful plan or a request to reset a saved tool.
pub(crate) fn compatibility_failure_hint(reason: &str) -> Option<String> {
    let named = client::missing_compat_tool_name(reason).or_else(|| {
        let name = reason.strip_prefix("The selected Proton version '")?
            .strip_suffix("' is unavailable. Reconnect its library drive or select another version in Compatibility.")?;
        // Reuse the same validation contract for the snapshot resolver's key.
        let canonical = client::format_missing_compat_tool(name);
        client::missing_compat_tool_name(&canonical).is_some().then_some(name)
    });
    if let Some(name) = named {
        let name: String = name.chars().take(96).collect();
        return Some(format!("{} {}", t!("Selected compatibility tool '{name}' is unavailable. Reset to Automatic or choose an installed tool.", name = name),
            t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.")));
    }
    let text = match reason {
        "Storage changed. Select the library again." =>
            t!("Storage changed. Select the library again."),
        "The game folder or library manifest is unavailable." =>
            t!("Reconnect the original drive or mount the microSD card, then rescan its library in Storage before retrying."),
        "The selected game copy or compatibility tool is unavailable. Reconnect its library or check Compatibility." =>
            return Some(format!("{} {} / {}", t!("The selected game copy or compatibility tool is unavailable."),
                t!("Reconnect the original drive or mount the microSD card, then rescan its library in Storage before retrying."),
                t!("Refresh compatibility tools"))),
        "This compatibility tool needs x86 translation on ARM64. Enable FEX/binfmt or select an installed ARM64-native tool." =>
            t!("This compatibility tool needs x86 translation on ARM64. Enable FEX/binfmt or select an installed ARM64-native tool."),
        "This ARM64 compatibility tool cannot run on this x86-64 Linux host. Select an installed x86-64 tool in the game's Compatibility settings." =>
            t!("This ARM64 compatibility tool cannot run on this x86-64 Linux host. Select an installed x86-64 tool in the game's Compatibility settings."),
        "The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility."
        | "The selected Proton or compatibility tool is unavailable." =>
            t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility."),
        "The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools." =>
            t!("The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools."),
        "No compatible Proton installation was found. Check the library drive and installed tools." =>
            t!("No compatible Proton installation was found. Check the library drive and installed tools."),
        "The Proton version selected in Settings is unavailable. Check Settings or choose a version for this game." =>
            t!("The Proton version selected in Settings is unavailable. Check Settings or choose a version for this game."),
        _ if reason.starts_with("Selected compatibility tool '")
            || reason.starts_with("The selected Proton version '") =>
            t!("Saved compatibility tool unavailable. Choose Automatic or an installed tool, then refresh."),
        _ => return None,
    };
    Some(text.to_owned())
}

fn pending() -> String {
    // mode_peek requests a nonblocking refresh on a cache miss. No observation
    // is not a failed registry scan and must not suggest resetting a pin.
    format!("{} {}", t!("Checking…"),
        t!("Aurora checks the launch method when you press Play. Opening Steam requires confirmation each time."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_failures_keep_their_reason() {
        for error in [
            "The game executable is missing. Verify the game files.",
            "The installed game files do not match the saved platform. Open Compatibility and choose an installed version.",
            "The ARM64 Linux loader requested by this game is missing or has no execute bits set. Check the host runtime.",
            "Unrecognized future launch failure",
        ] {
            let mode = LaunchMode::NoSteam { reason: error.into() };
            assert_eq!(preview(Some(&mode)), i18n::tr_dyn(error));
        }
    }

    #[test]
    fn linux_preview_distinguishes_platform_from_translation_support() {
        let plan = LaunchMode::NoSteam { reason: "Native Linux version".into() };
        let text = preview(Some(&plan));
        assert!(text.contains("ARM64") && text.contains("x86"));
        let reason = "Synthetic loader error";
        let failed = LaunchMode::NoSteam { reason: reason.into() };
        assert_eq!(preview(Some(&failed)), i18n::tr_dyn(reason));
    }

    #[test]
    fn only_a_known_plan_can_describe_a_client_free_launch() {
        let text = |reason: &str| preview(Some(&LaunchMode::NoSteam { reason: reason.into() }));
        assert_eq!(text(""), preview(None));
        assert_eq!(text("Runs with "), i18n::tr_dyn("Runs with "));
        assert_ne!(text("Native Linux version"), preview(None));
        assert!(text("Runs with TestTool-123").contains("TestTool-123"));
    }

    #[test]
    fn w52_compat_missing_preview_keeps_exact_reason_and_pending_separate() {
        let text = |reason: &str| preview(Some(&LaunchMode::NoSteam { reason: reason.into() }));
        let missing = client::format_missing_compat_tool("Fixture-ARM64");
        let named = text(&missing);
        assert!(named.contains("Fixture-ARM64"));
        assert!(named.contains(t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.")));
        let invalid = text("The selected Proton version '/private/tool' is unavailable. Reconnect its library drive or select another version in Compatibility.");
        assert!(!invalid.contains("/private"));
        let library = text("The game folder or library manifest is unavailable.");
        assert_eq!(library, t!("Reconnect the original drive or mount the microSD card, then rescan its library in Storage before retrying."));
        let none = text("No compatible Proton installation was found. Check the library drive and installed tools.");
        assert_ne!(none, preview(None));
        assert_ne!(library, none);
        assert!(preview(None).contains(t!("Checking…")));
        let wrong = "This ARM64 compatibility tool cannot run on this x86-64 Linux host. Select an installed x86-64 tool in the game's Compatibility settings.";
        assert_eq!(text(wrong), t!("This ARM64 compatibility tool cannot run on this x86-64 Linux host. Select an installed x86-64 tool in the game's Compatibility settings."));
        assert!(compatibility_failure_hint("Unknown failure").is_none());
    }

    #[test]
    fn official_request_never_inherits_the_previous_games_label() {
        let protected = LaunchMode::OfficialSteam { anti_cheat: "TestSystem-42".into() };
        assert!(preview(Some(&protected)).contains("TestSystem-42"));
        for mode in [None, Some(&LaunchMode::Aurora), Some(&LaunchMode::HeadlessHost { steam_drm: true })] {
            assert!(!preview(mode).contains("TestSystem-42"));
        }
    }
}
