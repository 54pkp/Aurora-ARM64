//! The Linux ARM64 workflow publishes archives, not desktop installers.
//! This module replaces the release updater at compile time on this target.

use egui::Ui;
use i18n::t;
use ui::{Theme, widgets as w};

const REPOSITORY: &str = "54pkp/Aurora-ARM64";
const WORKFLOW: &str = "54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yml@refs/heads/codex/linux-arm64";

// Build labels only. They do not authenticate an archive or authorize an update.
// Never display an unchecked environment string or invent a local revision.
fn identity(workflow: Option<&str>, sha: Option<&'static str>) -> (&'static str, Option<&'static str>) {
    match (workflow, sha) {
        (Some(WORKFLOW), Some(s)) if s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) => {
            (REPOSITORY, Some(&s[..12]))
        }
        (None, None) => (t!("Local build"), None),
        _ => (t!("Unknown"), None),
    }
}

pub fn details() -> [(String, String); 3] {
    let (source, revision) = identity(option_env!("GITHUB_WORKFLOW_REF"), option_env!("GITHUB_SHA"));
    let version = env!("CARGO_PKG_VERSION");
    let build = match revision {
        Some(short) => format!("{version} · {short}"),
        None => version.to_owned(),
    };
    [
        (format!("{} · Linux ARM64", t!("Aurora version")), build),
        (t!("Build source").into(), source.into()),
        (t!("Updates").into(), t!("Manual updates only").into()),
    ]
}

pub fn about() -> extensions::Action {
    extensions::Action::Navigate {
        page: "settings".into(),
        arg: Some("about".into()),
    }
}

// Leave any desktop updater.json, queued installer and preferences untouched.
pub const fn apply_pending_on_start() -> bool {
    false
}

pub fn tick(_: &mut crate::app::SteamApp, _: &egui::Context) {}

pub fn settings_ui(ui: &mut Ui, t: &Theme) {
    w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        for (label, value) in details() {
            ui.label(w::text(format!("{label} · {value}"), 13.0, t.text));
        }
        ui.add_space(6.0);
        ui.label(w::text(
            t!("The Linux ARM64 workflow in 54pkp/Aurora-ARM64 publishes the base client. Verify the build and SHA-256. Keep your current bundle for rollback."),
            12.5,
            t.text_dim,
        ));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const REV: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn shows_only_matching_workflow_and_full_revision() {
        assert_eq!(identity(Some(WORKFLOW), Some(REV)), (REPOSITORY, Some("0123456789ab")));
        for invalid in [
            (Some(WORKFLOW), Some("950ada7")),
            (Some(WORKFLOW), Some("0123456789abcdef0123456789abcdef0123456g")),
            (Some(WORKFLOW), Some("0123456789abcdef0123456789abcdef0123456\n")),
            (Some(WORKFLOW), None),
            (None, Some(REV)),
            (
                Some("other/repo/.github/workflows/linux-arm64.yml@refs/heads/codex/linux-arm64"),
                Some(REV),
            ),
        ] {
            assert_ne!(identity(invalid.0, invalid.1).0, REPOSITORY);
            assert!(identity(invalid.0, invalid.1).1.is_none());
        }
        assert_ne!(identity(None, None).0, REPOSITORY);
    }

    #[test]
    fn client_update_action_is_local_and_never_applies_pending() {
        assert!(!apply_pending_on_start());
        assert!(matches!(about(), extensions::Action::Navigate { page, arg }
            if page == "settings" && arg.as_deref() == Some("about")));
        assert!(details()[0].0.ends_with("Linux ARM64"));
    }
}
