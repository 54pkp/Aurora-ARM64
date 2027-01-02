//! A cached mode is a preview. NoSteam also carries local preflight errors.
use client::LaunchMode;
use i18n::t;

pub(crate) fn preview(mode: Option<&LaunchMode>) -> String {
    preview_for_surface(mode, false)
}

pub(crate) type LegacyModeSample = (std::time::Instant, LaunchMode, Option<String>);

#[derive(Clone, PartialEq, Eq)]
struct LegacyPreviewBinding {
    owner: model::SteamId,
    login: u64,
    catalog: u64,
    visit: u64,
    app: model::AppId,
    library: std::path::PathBuf,
    dir: std::path::PathBuf,
    updated: Option<u64>,
    preferences: u64,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    scan: u64,
}

#[derive(Clone)]
struct LegacyPreviewVisit {
    binding: LegacyPreviewBinding,
    frame: u64,
    ticket: std::sync::Arc<()>,
}

pub(crate) struct LegacyPreview {
    sample: Option<LegacyModeSample>,
    pub(crate) preferences: u64,
}

impl LegacyPreview {
    pub(crate) fn fresh_sample(&self) -> Option<&LegacyModeSample> {
        self.sample.as_ref().filter(|(expires, _, _)| {
            std::time::Instant::now() < *expires && self.preferences == client::preferences_revision()
        })
    }
}

fn legacy_preview_key(ui: &egui::Ui, surface: &'static str) -> egui::Id {
    egui::Id::unique(("legacy-current-copy-launch-preview", ui.ctx().viewport_id(), surface))
}

pub(crate) fn retire_legacy_preview(ui: &egui::Ui, surface: &'static str) {
    if ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard() {
        let key = legacy_preview_key(ui, surface);
        ui.ctx().data_mut(|data| data.remove::<LegacyPreviewVisit>(key));
    }
}

fn legacy_visit_ticket(
    old: Option<LegacyPreviewVisit>, binding: LegacyPreviewBinding, frame: u64,
) -> LegacyPreviewVisit {
    let ticket = old.filter(|prior| prior.binding == binding
        && (prior.frame == frame || prior.frame.checked_add(1) == Some(frame)))
        .map_or_else(|| std::sync::Arc::new(()), |prior| prior.ticket);
    LegacyPreviewVisit { binding, frame, ticket }
}

pub(crate) fn same_legacy_copy(a: &model::InstalledGame, b: &model::InstalledGame) -> bool {
    a.app_id == b.app_id && a.library == b.library && a.install_dir == b.install_dir
        && a.last_updated == b.last_updated && a.state == b.state
}

fn unique_legacy_copy(copy: &model::InstalledGame, rows: &[model::InstalledGame]) -> bool {
    let mut matches = rows.iter().filter(|row| row.app_id == copy.app_id
        && (row.library == copy.library || row.install_dir == copy.install_dir));
    matches.next().is_some_and(|row| same_legacy_copy(copy, row)) && matches.next().is_none()
}

pub(crate) fn legacy_preview_eligible(
    state: &client::State, local: &local::LocalState, id: model::AppId,
    copy: &model::InstalledGame, action: super::MainAction,
) -> bool {
    if action != super::MainAction::Play || copy.app_id != id
        || copy.state != model::InstallState::Installed || state.account == "demo"
        || state.phase != client::state::Phase::LoggedIn || !state.has_current_catalog_license(id)
        || state.playing.is_some() || state.launching.is_some()
        || model::art::is_shortcut_app_id(id)
        || super::family_launch_block(state, id).is_some()
        || matches!(state.current_cloud_presentation(id), Some(
            client::state::CurrentCloudPresentation::Syncing | client::state::CurrentCloudPresentation::Conflict))
    {
        return false;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { local.incomplete_scans.is_empty() && unique_legacy_copy(copy, &local.installations) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { unique_legacy_copy(copy, &local.games) }
}

pub(crate) fn observe_legacy_preview(
    ui: &egui::Ui, surface: &'static str, visit: u64, state: &client::State, local: &local::LocalState,
    id: model::AppId, copy: Option<&model::InstalledGame>, action: super::MainAction,
    visible: bool, offer_reset: bool,
) -> Option<LegacyPreview> {
    let ctx = ui.ctx();
    if ctx.current_pass_index() != 0 || ctx.will_discard() { return None; }
    let Some((copy, app)) = copy.filter(|copy| visible && ui.is_visible() && ui.is_enabled()
        && ctx.viewport_id() == egui::ViewportId::ROOT && legacy_preview_eligible(state, local, id, copy, action))
        .zip(state.apps.as_ref().and_then(|apps| apps.get(&id)).filter(|app| app.app_id == id && !app.is_dlc()))
    else {
        retire_legacy_preview(ui, surface);
        return None;
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let Ok(volume) = local.scanned_library(&copy.library) else {
        retire_legacy_preview(ui, surface);
        return None;
    };
    let preferences = client::preferences_revision();
    let binding = LegacyPreviewBinding {
        owner: state.steam_id, login: state.launch_epoch,
        catalog: state.current_catalog_license.as_ref().map_or(0, |row| row.turn),
        visit, app: id, library: copy.library.clone(), dir: copy.install_dir.clone(),
        updated: copy.last_updated, preferences,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        scan: local.scanned_volume_gen,
    };
    let key = legacy_preview_key(ui, surface);
    let frame = ctx.cumulative_frame_nr();
    let ticket = ctx.data_mut(|data| {
        let next = legacy_visit_ticket(data.get_temp(key), binding, frame);
        let ticket = next.ticket.clone();
        data.insert_temp(key, next);
        ticket
    });
    let sample = LaunchMode::peek_fresh_copy(app, copy,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] &volume,
        &ticket, offer_reset);
    // No probe or wait on the render thread; re-evaluate cold and aged results
    // only while the eligible source is drawn.
    let wake = sample.as_ref().map_or(std::time::Duration::from_millis(200),
        |(expires, _, _)| expires.saturating_duration_since(std::time::Instant::now()));
    ctx.request_repaint_after(wake);
    Some(LegacyPreview { sample, preferences })
}

pub(crate) fn legacy_preview_text(sample: Option<&LegacyModeSample>) -> String {
    if let Some((_, LaunchMode::NoSteam { reason }, None)) = sample
        && client::missing_compat_tool_name(reason).is_some()
    {
        // Do not advertise an Automatic reset without an observed per-game pin.
        return t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.").to_owned();
    }
    preview(sample.map(|(_, mode, _)| mode))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn legacy_reset_current(
    same_scope: bool, now: std::time::Instant, expires: std::time::Instant,
    preferences: u64, live_preferences: u64,
) -> bool {
    same_scope && now < expires && preferences == live_preferences
}

fn preview_for_surface(mode: Option<&LaunchMode>, detail: bool) -> String {
    match mode {
        Some(LaunchMode::OfficialSteam { anti_cheat }) => {
            let name = clean_hint_label(anti_cheat);
            let name = name.trim();
            if name.is_empty() || name == "Steam for Linux" {
                t!("Opening the official Steam client requires confirmation each time.").to_owned()
            } else {
                let name = route_display_label(name, detail);
                t!("Required for {name}. Aurora asks each time before opening the official Steam client.", name = name)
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
            let tool = reason.strip_prefix("Runs with ").map(clean_hint_label);
            if let Some(tool) = tool.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let tool = route_display_label(tool, detail);
                t!("{tool} without the Steam client. Launch requirements are checked when you press Play.", tool = tool)
            } else if reason.trim().is_empty() {
                pending()
            } else {
                compatibility_failure_hint(reason).unwrap_or_else(|| clean_hint_label(&i18n::tr_dyn(reason)))
            }
        }
        None => pending(),
    }
}

// Treat untrusted label text consistently on the library and detail routes.
// Keep letters (including RTL scripts) and joining characters unchanged.
fn visible_hint_char(c: char) -> bool {
    !c.is_control() && !matches!(c,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn clean_hint_label(label: &str) -> String {
    label.chars().filter(|&c| visible_hint_char(c)).collect()
}

// Keep room in the bounded Game Info card for wording that says a route
// still needs checking (or confirmation). Keep both ends of a long label:
// an architecture marker is often appended to the registered display name.
fn route_display_label(label: &str, detail: bool) -> std::borrow::Cow<'_, str> {
    const KEEP_START: usize = 224;
    const KEEP_END: usize = 31;
    if !detail || label.chars().nth(KEEP_START + KEEP_END + 1).is_none() {
        return std::borrow::Cow::Borrowed(label);
    }
    let end_of_start = label.char_indices().nth(KEEP_START).unwrap().0;
    let start_of_end = label.char_indices().rev().nth(KEEP_END - 1).unwrap().0;
    std::borrow::Cow::Owned(format!("{}\u{2026}{}", &label[..end_of_start], &label[start_of_end..]))
}

/// An update-required current copy has no launch route to advertise. This
/// passive reason never implies that a route, dependency, or Play is ready.
pub(crate) fn detail_update_required_preview() -> String {
    t!("An update is required before this game can launch. The launch method will be checked again after the update.").to_owned()
}

/// The current-copy native Game Info uses the same existing launch wording,
/// but a bounded passive reading surface. A cold/stale observation is never a
/// failure or a successful launch. Preserve localized known reasons and trim
/// control/directional formatting from any local opaque diagnostic text.
pub(crate) fn detail_copy_preview(mode:Option<&LaunchMode>)->String {
    preview_for_surface(mode, true).chars().filter(|&c| visible_hint_char(c)).take(1024).collect()
}

/// Only known local preflight contracts may select a recovery destination.
/// This is presentation data, never permission to launch, reset, or install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompatibilityRecovery { Tools, GameDetails }

pub(crate) fn compatibility_missing_tool_name(reason: &str) -> Option<&str> {
    client::missing_compat_tool_name(reason).or_else(|| {
        let name = reason.strip_prefix("The selected Proton version '")?
            .strip_suffix("' is unavailable. Reconnect its library drive or select another version in Compatibility.")?;
        // The snapshot resolver uses a different exact template. Apply the
        // actor's same name-validation contract before recognizing it.
        let canonical = client::format_missing_compat_tool(name);
        client::missing_compat_tool_name(&canonical).is_some().then_some(name)
    })
}

/// Nameless fixed display copy for a current local failure. Only the visible
/// authenticated popup may use a named receipt (and never prints its name).
/// The library/runtime preview may separately display its local saved name;
/// absent-card/toast callers request only fixed reasons, not dynamic metadata.
pub(crate) fn compatibility_recovery(
    reason: &str, allow_named: bool,
) -> Option<(CompatibilityRecovery, &'static str)> {
    use CompatibilityRecovery::{GameDetails, Tools};
    if allow_named && compatibility_missing_tool_name(reason).is_some() {
        return Some((Tools, t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.")));
    }
    const TOOL_REASONS: &[&str] = &[
        "The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.",
        "The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools.",
        "No compatible Proton installation was found. Check the library drive and installed tools.",
        "The Proton version selected in Settings is unavailable. Check Settings or choose a version for this game.",
        "The saved compatibility preference is invalid or stale. Open Compatibility and choose a valid tool.",
        "The installed game files do not match the saved platform. Open Compatibility and choose an installed version.",
        "This compatibility tool needs x86 translation on ARM64. Enable FEX/binfmt or select an installed ARM64-native tool.",
    ];
    const DETAIL_REASONS: &[&str] = &[
        "Storage changed. Select the library again.",
        "The game folder is unavailable. Check the library drive or SD card.",
        "The selected removable library is unavailable. Reconnect the same SD card or drive, then return to the game and retry.",
        "The game library manifest is missing or the library drive is unmounted. Reconnect the SD card or verify the game files.",
        "The game working folder is unavailable. Verify the game files.",
        "No installed game executable matches the available launch options. Check the library drive and verify the game files.",
        "The Steam library used for Proton is unavailable. Check the library folder.",
    ];
    match reason {
        "The selected Proton or compatibility tool is unavailable." =>
            Some((Tools, t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility."))),
        "The game folder or library manifest is unavailable." =>
            Some((GameDetails, t!("Reconnect the original drive or mount the microSD card, then rescan its library in Storage before retrying."))),
        "The selected game copy or compatibility tool is unavailable. Reconnect its library or check Compatibility." =>
            Some((GameDetails, t!("The selected game copy or compatibility tool is unavailable."))),
        // A launch option can be absent for reasons other than tools. Do not
        // fabricate a missing Proton install or an ARM64 candidate.
        "no launch option for this system" =>
            Some((GameDetails, t!("No launch option for this OS"))),
        _ => TOOL_REASONS.iter().copied().find(|key| *key == reason)
            .map(|key| (Tools, i18n::tr(key)))
            .or_else(|| DETAIL_REASONS.iter().copied().find(|key| *key == reason)
                .map(|key| (GameDetails, i18n::tr(key)))),
    }
}

/// Display-only preview of the exact local preflight contracts. Missing
/// registration and an unavailable mount are distinct; the combined case
/// remains ambiguous. A preview never authorizes preference mutation.
pub(crate) fn compatibility_failure_hint(reason: &str) -> Option<String> {
    if let Some(name) = compatibility_missing_tool_name(reason) {
        let name: String = name.chars().take(96).collect();
        return Some(format!("{} {}", t!("Selected compatibility tool '{name}' is unavailable. Reset to Automatic or choose an installed tool.", name = name),
            t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.")));
    }
    let text = match reason {
        "The selected game copy or compatibility tool is unavailable. Reconnect its library or check Compatibility." =>
            return Some(format!("{} {} / {}", t!("The selected game copy or compatibility tool is unavailable."),
                t!("Reconnect the original drive or mount the microSD card, then rescan its library in Storage before retrying."),
                t!("Refresh compatibility tools"))),
        "This ARM64 compatibility tool cannot run on this x86-64 Linux host. Select an installed x86-64 tool in the game's Compatibility settings." =>
            t!("This ARM64 compatibility tool cannot run on this x86-64 Linux host. Select an installed x86-64 tool in the game's Compatibility settings."),
        _ if reason.starts_with("Selected compatibility tool '")
            || reason.starts_with("The selected Proton version '") =>
            t!("Saved compatibility tool unavailable. Choose Automatic or an installed tool, then refresh."),
        _ => compatibility_recovery(reason, false)?.1,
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
    fn m52f_legacy_visit_retires_on_copy_owner_catalog_or_frame_change() {
        use std::sync::Arc;
        let binding = LegacyPreviewBinding {
            owner: 7, login: 2, catalog: 9, visit: 1, app: 42,
            library: "/fixture/first".into(), dir: "/fixture/first/game".into(),
            updated: Some(10), preferences: 1,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            scan: 3,
        };
        let first = legacy_visit_ticket(None, binding.clone(), 20);
        let next = legacy_visit_ticket(Some(first.clone()), binding.clone(), 21);
        assert!(Arc::ptr_eq(&first.ticket, &next.ticket));
        let gap = legacy_visit_ticket(Some(first.clone()), binding.clone(), 22);
        assert!(!Arc::ptr_eq(&first.ticket, &gap.ticket));
        for other in [
            LegacyPreviewBinding { dir: "/fixture/first/other".into(), ..binding.clone() },
            LegacyPreviewBinding { library: "/fixture/next".into(), ..binding.clone() },
            LegacyPreviewBinding { owner: 8, ..binding.clone() },
            LegacyPreviewBinding { login: 3, ..binding.clone() },
            LegacyPreviewBinding { catalog: 10, ..binding.clone() },
            LegacyPreviewBinding { preferences: 2, ..binding.clone() },
            LegacyPreviewBinding { visit: 2, ..binding.clone() },
        ] {
            let changed = legacy_visit_ticket(Some(first.clone()), other, 21);
            assert!(!Arc::ptr_eq(&first.ticket, &changed.ticket));
        }
    }

    #[test]
    fn m52f_fallback_reset_dies_at_expiry_and_requires_exact_scope() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let expiry = now + Duration::from_secs(1);
        assert!(legacy_reset_current(true, now, expiry, 4, 4));
        assert!(!legacy_reset_current(true, expiry, expiry, 4, 4));
        assert!(!legacy_reset_current(false, now, expiry, 4, 4));
        assert!(!legacy_reset_current(true, now, expiry, 4, 5));
        let mode = LaunchMode::NoSteam { reason: client::format_missing_compat_tool("Fixture-Pin") };
        let unbound = (expiry, mode.clone(), None);
        let bound = (expiry, mode, Some("Fixture-Pin".to_owned()));
        assert!(!legacy_preview_text(Some(&unbound)).contains("Fixture-Pin"));
        assert!(legacy_preview_text(Some(&bound)).contains("Fixture-Pin"));
        assert!(!legacy_preview_text(None).contains("Fixture-Pin"));
    }

    #[test]
    fn m35t_update_preview_does_not_advertise_a_ready_route() {
        let route=LaunchMode::NoSteam{reason:"Runs with Synthetic-Proton".into()};
        assert!(detail_copy_preview(Some(&route)).contains("Synthetic-Proton"));
        let blocked=detail_update_required_preview();
        assert_eq!(blocked,t!("An update is required before this game can launch. The launch method will be checked again after the update."));
        assert_ne!(blocked,detail_copy_preview(Some(&route)));
        assert_ne!(blocked,detail_copy_preview(None));
        assert!(!blocked.contains("Synthetic-Proton"));
    }

    #[test]
    fn w53_game_info_launch_preview_keeps_current_wording_and_bounds_opaque_text() {
        let known=LaunchMode::OfficialSteam{anti_cheat:"Synthetic".into()};
        assert_eq!(detail_copy_preview(Some(&known)),preview(Some(&known)));
        assert_eq!(detail_copy_preview(None),preview(None));
        let noisy=LaunchMode::NoSteam{reason:format!("{}\u{202e}\u{0000}","x".repeat(1600))};
        let text=detail_copy_preview(Some(&noisy));
        assert!(text.chars().count()<=1024 && !text.chars().any(|c|c.is_control()||c=='\u{202e}'));
    }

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
        assert_eq!(text("no launch option for this system"), t!("No launch option for this OS"));
        let removable = "The selected removable library is unavailable. Reconnect the same SD card or drive, then return to the game and retry.";
        assert_eq!(text(removable), i18n::tr(removable));
        assert_ne!(text(removable), none);
        assert_ne!(text(removable), preview(None));
        assert!(compatibility_recovery("Unknown failure", true).is_none());
    }

    #[test]
    fn official_request_never_inherits_the_previous_games_label() {
        let protected = LaunchMode::OfficialSteam { anti_cheat: "TestSystem-42".into() };
        assert!(preview(Some(&protected)).contains("TestSystem-42"));
        for mode in [None, Some(&LaunchMode::Aurora), Some(&LaunchMode::HeadlessHost { steam_drm: true })] {
            assert!(!preview(mode).contains("TestSystem-42"));
        }
    }

    #[test]
    fn w53_launch_preview_trims_anticheat_and_isolates_game_switch_pending() {
        let blank_ac = LaunchMode::OfficialSteam { anti_cheat: "   ".into() };
        assert_eq!(
            preview(Some(&blank_ac)),
            t!("Opening the official Steam client requires confirmation each time.")
        );
        let padded_ac = LaunchMode::OfficialSteam { anti_cheat: "  EAC-Fixture  ".into() };
        assert!(preview(Some(&padded_ac)).contains("EAC-Fixture"));
        assert!(!preview(Some(&padded_ac)).contains("  EAC-Fixture  "));

        // Switching from a game with a named missing tool to a pending/native game
        // must never retain the previous game's tool name.
        let missing = LaunchMode::NoSteam { reason: client::format_missing_compat_tool("Proton-Fixture-9") };
        assert!(preview(Some(&missing)).contains("Proton-Fixture-9"));
        assert!(!preview(None).contains("Proton-Fixture-9"));
        assert!(preview(None).contains(t!("Checking…")));
        let native = LaunchMode::NoSteam { reason: "Native Linux version".into() };
        assert!(!preview(Some(&native)).contains("Proton-Fixture-9"));

        // Absent-card/toast callers (allow_named = false) must not surface dynamic tool names.
        let canonical = client::format_missing_compat_tool("Proton-Fixture-9");
        assert!(compatibility_recovery(&canonical, false).is_none());
        let (dest, copy) = compatibility_recovery(&canonical, true).expect("named recovery allowed");
        assert_eq!(dest, CompatibilityRecovery::Tools);
        assert!(!copy.contains("Proton-Fixture-9"));

        let snapshot = "The selected Proton version 'Proton-Fixture-9' is unavailable. Reconnect its library drive or select another version in Compatibility.";
        assert_eq!(compatibility_missing_tool_name(snapshot), Some("Proton-Fixture-9"));
        assert!(compatibility_recovery(snapshot, false).is_none());
        assert_eq!(compatibility_recovery(snapshot, true).map(|(d, _)| d), Some(CompatibilityRecovery::Tools));

        let invalid_snapshot = "The selected Proton version '../evil' is unavailable. Reconnect its library drive or select another version in Compatibility.";
        assert!(compatibility_missing_tool_name(invalid_snapshot).is_none());
        assert!(compatibility_recovery(invalid_snapshot, true).is_none());
    }

    #[test]
    fn m46u_launch_hint_replaces_a_named_blocker_across_current_copy_transitions() {
        let old_tool = "Synthetic-Previous-Tool";
        let old_mode = LaunchMode::NoSteam { reason: client::format_missing_compat_tool(old_tool) };
        let old = detail_copy_preview(Some(&old_mode));
        assert!(old.contains(old_tool));
        let stored_update = detail_update_required_preview();
        let pending_after_update = detail_copy_preview(None);

        // A verified mandatory update is not a route or a cache miss.
        assert_eq!(
            stored_update,
            t!("An update is required before this game can launch. The launch method will be checked again after the update.")
        );
        assert_ne!(stored_update, pending_after_update);
        assert!(pending_after_update.contains(t!("Checking…")));
        for text in [&stored_update, &pending_after_update] {
            assert!(!text.contains(old_tool));
            assert!(!text.contains(t!("Selected compatibility tool '{name}' is unavailable. Reset to Automatic or choose an installed tool.", name = old_tool).as_str()));
        }

        // A live failure after a cold read remains specific, not a ready route.
        let missing_copy = LaunchMode::NoSteam { reason: "Storage changed. Select the library again.".into() };
        let absent = detail_copy_preview(Some(&missing_copy));
        assert_eq!(absent, t!("Storage changed. Select the library again."));
        assert_ne!(absent, pending_after_update);

        let confirmed = LaunchMode::NoSteam { reason: "Runs with Synthetic-New-Tool".into() };
        let fresh = detail_copy_preview(Some(&confirmed));
        assert!(fresh.contains("Synthetic-New-Tool"));
        assert!(!fresh.contains(old_tool));
        assert_ne!(fresh, stored_update);
        assert_ne!(fresh, absent);
        assert_eq!(detail_copy_preview(None), pending_after_update);
    }


    #[test]
    fn m48y_launch_hint_drops_embedded_direction_controls_on_both_surfaces() {
        // Arabic/Hebrew letters are real label text; only the injected controls
        // (including the standalone directional marks) should disappear.
        let clean = "Fixture-\u{0639}\u{05d0}-\u{7ba1}\u{7406}";
        let marked = "Fixture-\u{061c}\u{0639}\u{200e}\u{05d0}\u{200f}-\u{202e}\u{7ba1}\u{2069}\u{7406}\u{0000}";
        for (expected, actual) in [
            (
                LaunchMode::OfficialSteam { anti_cheat: clean.into() },
                LaunchMode::OfficialSteam { anti_cheat: marked.into() },
            ),
            (
                LaunchMode::NoSteam { reason: format!("Runs with {clean}") },
                LaunchMode::NoSteam { reason: format!("Runs with {marked}") },
            ),
            (
                LaunchMode::NoSteam { reason: format!("Opaque loader error: {clean}") },
                LaunchMode::NoSteam { reason: format!("Opaque loader error: {marked}") },
            ),
        ] {
            assert_eq!(preview(Some(&actual)), preview(Some(&expected)));
            assert_eq!(detail_copy_preview(Some(&actual)), detail_copy_preview(Some(&expected)));
        }
        let only_marks = LaunchMode::OfficialSteam { anti_cheat: "\u{061c}\u{200f}\u{0000}".into() };
        assert_eq!(preview(Some(&only_marks)), t!("Opening the official Steam client requires confirmation each time."));
        let no_tool = LaunchMode::NoSteam { reason: "Runs with \u{200f}".into() };
        assert_eq!(preview(Some(&no_tool)), i18n::tr_dyn("Runs with "));
    }

    #[test]
    fn m48y_detail_drops_marks_before_counting_visible_diagnostic_characters() {
        let reason = format!("{}{}tail", "\u{061c}\u{200e}\u{200f}\u{2066}\u{202e}\u{0000}".repeat(400), "\u{754c}".repeat(1024));
        let mode = LaunchMode::NoSteam { reason };
        let text = detail_copy_preview(Some(&mode));
        assert_eq!(text.chars().count(), 1024);
        assert!(text.chars().all(|c| c == '\u{754c}'), "directional marks must not consume the diagnostic's character budget");
        // Removing formatting after classifying the receipt must not launder an
        // unknown diagnostic into an apparent successful plan.
        let unrecognized = LaunchMode::NoSteam { reason: "Runs\u{200f} with Fixture".into() };
        assert_eq!(preview(Some(&unrecognized)), i18n::tr_dyn("Runs with Fixture"));
        assert_ne!(preview(Some(&unrecognized)), preview(Some(&LaunchMode::NoSteam { reason: "Runs with Fixture".into() })));
    }

    #[test]
    fn m49v_detail_long_runtime_label_keeps_verification_and_host_hint() {
        let head = format!("Fixture Proton 99.4 {}", "\u{754c}".repeat(224 - 20));
        assert_eq!(head.chars().count(), 224);
        let tail = " (ARM64)";
        let raw = format!("{head}{}{}{}", "\u{202e}\u{0000}", "x".repeat(1400), tail);
        let mode = LaunchMode::NoSteam { reason: format!("Runs with {raw}") };
        let label = format!("{head}{}{}{}", "\u{2026}", "x".repeat(31 - tail.len()), tail);
        let expected = t!("{tool} without the Steam client. Launch requirements are checked when you press Play.", tool = label);
        assert_eq!(detail_copy_preview(Some(&mode)), expected,
            "the display label must not crowd out the localized Play-time verification");
        assert!(preview(Some(&mode)).contains(&"x".repeat(1400)), "the Library label is unchanged");

        let normal = LaunchMode::NoSteam { reason: "Runs with Fixture Proton 99.4 (ARM64)".into() };
        assert_eq!(detail_copy_preview(Some(&normal)), preview(Some(&normal)));

        // The official-client route must keep its confirmation as well.
        let official = LaunchMode::OfficialSteam { anti_cheat: raw };
        let official_expected = t!("Required for {name}. Aurora asks each time before opening the official Steam client.", name = label);
        assert_eq!(detail_copy_preview(Some(&official)), official_expected);
    }

    #[test]
    fn m49v_detail_current_arm64_rejection_is_not_an_older_tool_or_ready_route() {
        let old = LaunchMode::NoSteam { reason: "Runs with Old Fixture Proton 99.4 (ARM64)".into() };
        let new = LaunchMode::NoSteam { reason: "Runs with Current Fixture Proton 11.0 (ARM64)".into() };
        let denied = "Selected Wine version is unavailable or conflicts with the per-game ARM64 Proton. Refresh the Wine selection or clear it.";
        let wrong = "This ARM64 compatibility tool cannot run on this x86-64 Linux host. Select an installed x86-64 tool in the game's Compatibility settings.";
        let show = |reason: &str| detail_copy_preview(Some(&LaunchMode::NoSteam { reason: reason.into() }));
        assert_eq!(show(denied), i18n::tr_dyn(denied));
        assert_eq!(show(wrong), i18n::tr_dyn(wrong));
        assert_ne!(show(denied), show(wrong));
        assert!(compatibility_recovery(denied, false).is_none());
        let pending = detail_copy_preview(None);
        let current = detail_copy_preview(Some(&new));
        assert!(detail_copy_preview(Some(&old)).contains("Old Fixture"));
        assert!(current.contains("Current Fixture Proton 11.0 (ARM64)"));
        for text in [pending, show(denied), show(wrong), current] {
            assert!(!text.contains("Old Fixture") && !text.contains("99.4"));
        }
    }
}
