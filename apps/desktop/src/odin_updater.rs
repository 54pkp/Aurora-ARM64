//! The Linux ARM64 workflow publishes archives, not desktop installers.
//! This module replaces the release updater at compile time on this target.

use egui::Ui;
use i18n::t;
use ui::{Theme, widgets as w};

const REPOSITORY: &str = "54pkp/Aurora-ARM64";
const BRANCH: &str = "codex/linux-arm64";
const ARCHIVE: &str = "Aurora-Linux-aarch64.tar.gz";
const WORKFLOW: &str = "54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yml@refs/heads/codex/linux-arm64";
const WORKFLOW_URL: &str = "github.com/54pkp/Aurora-ARM64/actions/workflows/linux-arm64.yml";

// Build labels only. They do not authenticate an archive or authorize an update.
// Never display an unchecked environment string or invent a local revision.
fn identity(workflow: Option<&str>, sha: Option<&'static str>) -> (&'static str, Option<&'static str>) {
    match (workflow, sha) {
        (Some(WORKFLOW), Some(s))
            if s.len() == 40
                && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && s.bytes().any(|b| b != b'0') =>
        {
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

fn details_for(
    version: &str,
    workflow: Option<&str>,
    sha: Option<&'static str>,
    run_number: Option<&str>,
    run_attempt: Option<&str>,
) -> [(String, String); 3] {
    let (source, revision) = identity(workflow, sha);
    let source = match revision.and_then(|_| run_label(run_number, run_attempt)) {
        Some(label) => format!("{source} · {label}"),
        None => source.to_owned(),
    };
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

fn client_manual_rows() -> [(&'static str, &'static str); 4] {
    [
        ("GitHub Actions", REPOSITORY),
        ("Linux ARM64", BRANCH),
        (t!("Base client archive"), ARCHIVE),
        (t!("Pending client update"), t!("None (manual replacement only)")),
    ]
}

fn system_driver_row() -> (&'static str, &'static str) {
    (
        t!("System and driver updates"),
        t!("Managed separately by the OS; Aurora never installs or reboots"),
    )
}

pub fn manual_check() -> [(&'static str, &'static str); 5] {
    let [repo, branch, archive, pending] = client_manual_rows();
    [repo, branch, archive, pending, system_driver_row()]
}

pub fn details() -> [(String, String); 3] {
    details_for(
        env!("CARGO_PKG_VERSION"),
        option_env!("GITHUB_WORKFLOW_REF"),
        option_env!("GITHUB_SHA"),
        option_env!("GITHUB_RUN_NUMBER"),
        option_env!("GITHUB_RUN_ATTEMPT"),
    )
}

pub fn about() -> extensions::Action {
    extensions::Action::Navigate {
        page: "settings".into(),
        arg: Some("about".into()),
    }
}

// Leave any desktop updater.json, queued installer and preferences untouched.
// Never auto-download, auto-replace, auto-reboot, or switch sessions.
pub const fn apply_pending_on_start() -> bool {
    false
}

/// Read-only invariant for the Odin 3 ARM64 manual updater: never applies
/// pending installers or mutates system files automatically.
#[allow(dead_code)]
pub const fn is_read_only_manual_updater() -> bool {
    !apply_pending_on_start()
}

/// Combined read-only diagnostic rows (`details()` + `manual_check()`) for
/// `Settings -> System` diagnostics without performing any network or disk I/O.
#[allow(dead_code)]
pub fn diagnostic_rows() -> Vec<(String, String)> {
    let mut rows = Vec::with_capacity(8);
    rows.extend(details());
    rows.extend(
        manual_check()
            .into_iter()
            .map(|(label, value)| (label.to_owned(), value.to_owned())),
    );
    rows
}

pub fn tick(_: &mut crate::app::SteamApp, _: &egui::Context) {}

pub fn settings_ui(ui: &mut Ui, t: &Theme) {
    w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(w::text_semibold(t!("Aurora client"), 14.0, t.text));
        ui.add_space(4.0);
        for (label, value) in details() {
            ui.label(w::text(format!("{label} · {value}"), 13.0, t.text));
        }
        ui.add_space(6.0);
        for (label, value) in client_manual_rows() {
            ui.label(w::text(format!("{label} · {value}"), 13.0, t.text));
        }
        ui.add(egui::Label::new(WORKFLOW_URL).wrap().selectable(true));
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
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(8.0);
        let (sys_label, sys_value) = system_driver_row();
        ui.label(w::text_semibold(sys_label, 14.0, t.text));
        ui.add_space(4.0);
        ui.label(w::text(sys_value, 13.0, t.text));
        ui.label(w::text(
            t!("OS, kernel, and graphics driver updates are managed separately by the system. Leaving or cancelling never downloads, replaces files, reboots, or switches sessions."),
            12.5,
            t.text_dim,
        ));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const REV: &str = "0123456789abcdef0123456789abcdef01234567";
    const ZERO_REV: &str = "0000000000000000000000000000000000000000";

    #[test]
    fn shows_only_matching_workflow_and_full_revision() {
        assert_eq!(identity(Some(WORKFLOW), Some(REV)), (REPOSITORY, Some("0123456789ab")));
        for invalid in [
            (Some(WORKFLOW), Some("950ada7")),
            (Some(WORKFLOW), Some("0123456789abcdef0123456789abcdef0123456g")),
            (Some(WORKFLOW), Some("0123456789ABCDEF0123456789ABCDEF01234567")),
            (Some(WORKFLOW), Some(ZERO_REV)),
            (Some(WORKFLOW), Some("0123456789abcdef0123456789abcdef0123456\n")),
            (Some(WORKFLOW), None),
            (None, Some(REV)),
            (
                Some("54pkp/Aurora-ARM64/.github/workflows/linux-arm64.yml@refs/heads/main"),
                Some(REV),
            ),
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
        assert_eq!(manual_check()[2].1, ARCHIVE);
    }

    #[test]
    fn details_separate_verified_ci_build_from_local_and_untrusted_builds() {
        let ci = details_for("0.9.1", Some(WORKFLOW), Some(REV), Some("42"), Some("3"));
        assert_eq!(ci[0].1, "0.9.1 · 0123456789ab");
        assert!(ci[1].1.starts_with(REPOSITORY));
        assert!(ci[1].1.contains("42"));
        assert!(ci[1].1.contains('3'));

        // Local builds never invent a commit revision or attach spoofed run counters.
        let local = details_for("0.9.1", None, None, Some("42"), Some("1"));
        assert_eq!(local[0].1, "0.9.1");
        assert!(!local[1].1.contains(REPOSITORY));
        assert!(!local[1].1.contains("42"));

        // Mismatched workflows or all-zero SHAs never appear as verified CI builds.
        let untrusted = details_for("0.9.1", Some(WORKFLOW), Some(ZERO_REV), Some("42"), Some("1"));
        assert_eq!(untrusted[0].1, "0.9.1");
        assert!(!untrusted[1].1.contains(REPOSITORY));
        assert!(!untrusted[1].1.contains("42"));
        assert_ne!(local[1].1, untrusted[1].1);
    }

    #[test]
    fn manual_check_separates_client_source_pending_state_and_system_drivers() {
        let rows = manual_check();
        let labels: HashSet<&str> = rows.iter().map(|(label, _)| *label).collect();
        assert_eq!(labels.len(), rows.len());
        assert!(rows.iter().all(|(label, value)| !label.is_empty() && !value.is_empty()));
        assert_eq!(rows[0].1, REPOSITORY);
        assert_eq!(rows[1].1, BRANCH);
        assert_eq!(rows[2].1, ARCHIVE);
        assert_ne!(rows[3].0, rows[4].0);
        assert_ne!(rows[3].1, rows[4].1);
        assert!(rows.iter().all(|(_, value)| !value.contains("mollie2999/Aurora")));
    }

    #[test]
    fn client_update_action_is_local_and_never_applies_pending() {
        assert!(!apply_pending_on_start());
        assert!(is_read_only_manual_updater());
        assert!(matches!(about(), extensions::Action::Navigate { page, arg }
            if page == "settings" && arg.as_deref() == Some("about")));
        assert!(details()[0].0.ends_with("Linux ARM64"));
    }

    #[test]
    fn diagnostic_rows_preserve_read_only_manual_check_invariants() {
        assert!(!apply_pending_on_start());
        let rows = diagnostic_rows();
        assert_eq!(rows.len(), 8);
        assert!(rows.iter().all(|(k, v)| !k.trim().is_empty() && !v.trim().is_empty()));
        assert!(rows.iter().any(|(_, v)| v == REPOSITORY));
        assert!(rows.iter().any(|(_, v)| v == BRANCH));
        assert!(rows.iter().any(|(_, v)| v == ARCHIVE));
        assert!(rows.iter().all(|(_, v)| !v.contains("mollie2999/Aurora")));
    }
}
