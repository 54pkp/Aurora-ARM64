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

// Workflow counters distinguish builds that share the same package version.
// They are labels, never a version ordering or proof of an available update.
fn run_label(number: Option<&str>, attempt: Option<&str>) -> Option<String> {
    fn counter(value: &str) -> Option<u64> {
        let n = value.parse::<u64>().ok()?;
        (n > 0 && value == n.to_string()).then_some(n)
    }
    let run = counter(number?)?;
    let attempt = counter(attempt?)?;
    Some(t!("Run #{run} (attempt {attempt})", run = run, attempt = attempt))
}

pub fn manual_check() -> [(&'static str, &'static str); 3] {
    [
        ("GitHub Actions", REPOSITORY),
        ("Linux ARM64", "codex/linux-arm64"),
        (t!("Base client archive"), "Aurora-Linux-aarch64.tar.gz"),
    ]
}

pub fn details() -> [(String, String); 3] {
    let (source, revision) = identity(option_env!("GITHUB_WORKFLOW_REF"), option_env!("GITHUB_SHA"));
    let source = match revision.and_then(|_| run_label(option_env!("GITHUB_RUN_NUMBER"), option_env!("GITHUB_RUN_ATTEMPT"))) {
        Some(label) => format!("{source} · {label}"),
        None => source.to_owned(),
    };
    let version = env!("CARGO_PKG_VERSION");
    let build = match revision {
        Some(short) => format!("{version} · {short}"),
        None => version.to_owned(),
    };
    [
        (format!("{} · Linux ARM64", t!("Aurora version")), build),
        (t!("Build source").into(), source),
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
        for (label, value) in manual_check() {
            ui.label(w::text(format!("{label} · {value}"), 13.0, t.text));
        }
        ui.add(egui::Label::new("github.com/54pkp/Aurora-ARM64/actions/workflows/linux-arm64.yml").wrap().selectable(true));
        ui.label(w::text(
            t!("Check successful runs manually. Compare the commit and confirm the archive is still available. Aurora does not check online or install updates."),
            12.5,
            t.text_dim,
        ));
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
    fn run_and_attempt_are_canonical_positive_counters() {
        let first = run_label(Some("42"), Some("1")).unwrap();
        assert!(first.contains("42"));
        assert_ne!(Some(first), run_label(Some("42"), Some("2")));
        for bad in [None, Some(""), Some("0"), Some("-1"), Some("+4"), Some("04"),
            Some("1 "), Some("1\n"), Some("18446744073709551616")] {
            assert!(run_label(bad, Some("1")).is_none());
            assert!(run_label(Some("42"), bad).is_none());
        }
        assert_eq!(manual_check()[2].1, "Aurora-Linux-aarch64.tar.gz");
    }

    #[test]
    fn client_update_action_is_local_and_never_applies_pending() {
        assert!(!apply_pending_on_start());
        assert!(matches!(about(), extensions::Action::Navigate { page, arg }
            if page == "settings" && arg.as_deref() == Some("about")));
        assert!(details()[0].0.ends_with("Linux ARM64"));
    }
}
