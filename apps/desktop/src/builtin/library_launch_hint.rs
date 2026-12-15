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
                i18n::tr_dyn(reason)
            }
        }
        None => pending(),
    }
}

fn pending() -> String {
    t!("Aurora checks the launch method when you press Play. Opening Steam requires confirmation each time.").to_owned()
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
    fn official_request_never_inherits_the_previous_games_label() {
        let protected = LaunchMode::OfficialSteam { anti_cheat: "TestSystem-42".into() };
        assert!(preview(Some(&protected)).contains("TestSystem-42"));
        for mode in [None, Some(&LaunchMode::Aurora), Some(&LaunchMode::HeadlessHost { steam_drm: true })] {
            assert!(!preview(mode).contains("TestSystem-42"));
        }
    }
}
