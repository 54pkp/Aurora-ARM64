//! Per-game "Compatibility & Runtime" properties section in Big Picture Manage.
//!
//! Displays:
//! 1. Detected binary type (Native ARM64 / Linux x86-64 via FEX / Windows x64 via Proton + FEX).
//! 2. Per-game Compatibility Tool selector (Automatic / discovered Proton / Wine Cellar versions).
//! 3. Per-game opt-in toggle for Aurora's offline-verified 32/64-bit Steamworks
//!    compatibility layer (`AURORA_ARM_GUEST_STEAMCLIENT`, default OFF, never
//!    bypasses DRM or anti-cheat, with clear explanation).
//!
//! Persists strictly under Aurora's local per-app config without mutating Steam's global config.

#[cfg(any(target_os = "linux", test))]
use client::device_emulation::{self, DeviceEmulationPolicy, DeviceEmulationPreset, DevicePreferenceChange};
#[cfg(any(target_os = "linux", test))]
use client::runtime_config::{
    BinaryKind, CompatToolEligibilityError, CompatToolOrigin, CompatToolRegistration, DiscoveredTool, EffectiveRuntime,
    GameRuntimeSnapshot, GuestSteamclientState, ProtonWaylandState, named_compat_tool_eligibility,
    tool_name_matches,
};
#[cfg(any(target_os = "linux", test))]
use i18n::t;
#[cfg(any(target_os = "linux", test))]
use crate::bigpicture::steam_ui::game_menus::{
    steam_compat_clean_label, steam_compat_discovered_label, steam_compat_tool_display_summary,
};

#[cfg(any(target_os = "linux", test))]
use super::{BigPicture, paint};
#[cfg(target_os = "linux")]
use super::{Frame, Page, compact_row, heading};
#[cfg(target_os = "linux")]
use client::runtime_config;
#[cfg(any(target_os = "linux", test))]
use egui::{Id, Rect, Ui, pos2, vec2};
#[cfg(target_os = "linux")]
use egui::Align2;
#[cfg(any(target_os = "linux", test))]
use model::AppId;
#[cfg(target_os = "linux")]
use model::{InstalledGame, OwnedApp};
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::time::Duration;
#[cfg(any(target_os = "linux", test))]
use std::time::Instant;
#[cfg(any(target_os = "linux", test))]
use ui::{icons, widgets as w};

// A failed save normally leaves the cached launch setting untouched. Only say
// it is active for this session if the launch configuration actually agrees.
#[cfg(any(target_os = "linux", test))]
fn guest_save_warning<T>(
    result: std::io::Result<T>,
    active_as_requested: impl FnOnce() -> bool,
) -> Option<extensions::Action> {
    let err = result.err()?;
    tracing::warn!(kind = ?err.kind(), "Failed to save per-game Steamworks guest preference");
    let message = if active_as_requested() {
        t!("Settings applied for this session, but failed to save to disk.")
    } else {
        t!("Settings changed or could not be saved. Go back and reopen.")
    };
    Some(extensions::Action::Toast(message.into()))
}

#[cfg(target_os = "linux")]
const PROBE_TTL: Duration = Duration::from_secs(10);

#[cfg(target_os = "linux")]
#[derive(Clone, PartialEq, Eq)]
struct ProbeKey {
    app_id: AppId,
    install_dir: PathBuf,
    global_proton: Option<String>,
}

#[cfg(target_os = "linux")]
struct MetadataProbe {
    owner: model::SteamId,
    app: AppId,
    override_tool: Option<String>,
    at: Instant,
    tools: Vec<DiscoveredTool>,
    registrations: Vec<CompatToolRegistration>,
    default: Option<DiscoveredTool>,
    observed: bool,
}

/// Cached per-game runtime inspection state inside `ManageState` (no per-frame disk I/O).
#[derive(Default)]
pub(super) struct Panel {
    #[cfg(target_os = "linux")]
    key: Option<ProbeKey>,
    #[cfg(any(target_os = "linux", test))]
    probed_at: Option<Instant>,
    #[cfg(target_os = "linux")]
    snapshot: Option<GameRuntimeSnapshot>,
    #[cfg(target_os = "linux")]
    metadata_probe: Option<MetadataProbe>,
    #[cfg(any(target_os = "linux", test))]
    tools_open: bool,
    #[cfg(any(target_os = "linux", test))]
    show_all_tools: bool,
    #[cfg(any(target_os = "linux", test))]
    known_choice_ids: Option<(AppId, Vec<Id>)>,
    #[cfg(any(target_os = "linux", test))]
    painted_choices: Vec<(InlineChoice, Id)>,
    #[cfg(any(target_os = "linux", test))]
    choice_input_ready: bool,
    #[cfg(any(target_os = "linux", test))]
    next_choice_generation: u64,
    #[cfg(target_os = "linux")]
    inline_scope: Option<(Id, Instant, Option<client::CloudReportSource>)>,
    #[cfg(target_os = "linux")]
    tweaks: Option<(AppId, Instant, bool)>,
    #[cfg(target_os = "linux")]
    emulation_open: bool,
    #[cfg(target_os = "linux")]
    device_readback: Option<(AppId, u64, DeviceEmulationPolicy)>,
}

impl Panel {
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn dismiss_tools(&mut self) -> bool {
        self.known_choice_ids = None;
        self.painted_choices.clear();
        std::mem::take(&mut self.tools_open)
    }

    /// Reset both cached probe and expanded UI when switching games or accounts.
    pub(super) fn clear(&mut self) {
        #[cfg(target_os = "linux")]
        {
            self.key = None;
            self.probed_at = None;
            self.snapshot = None;
            self.metadata_probe = None;
            self.tweaks = None;
            self.emulation_open = false;
            self.device_readback = None;
            self.inline_scope = None;
        }
        #[cfg(any(target_os = "linux", test))]
        {
            self.tools_open = false;
            self.show_all_tools = false;
            self.known_choice_ids = None;
            self.painted_choices.clear();
        }
    }

    /// Force a fresh read-only probe on next draw without collapsing the tool list.
    pub(super) fn invalidate(&mut self) {
        #[cfg(target_os = "linux")]
        {
            self.probed_at = None;
            self.snapshot = None;
            self.metadata_probe = None;
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn metadata_tool_choices(
        &mut self, owner: model::SteamId, app: AppId, native: bool, windows: bool,
    ) -> (Vec<ToolOption>, &[CompatToolRegistration], Option<&str>, bool) {
        if !windows {
            return (tool_choices(native, false, None, &[]), &[], None, false);
        }
        self.refresh_metadata_probe(owner, app);
        let Some(probe) = &self.metadata_probe else {
            return (tool_choices(native, windows, None, &[]), &[], None, false);
        };
        (tool_choices(native, windows, probe.default.as_ref().map(|tool| tool.display.as_str()), &probe.tools),
            &probe.registrations, probe.default.as_ref().map(|tool| tool.name.as_str()), probe.observed)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn metadata_unavailable_tool_rows(
        &mut self, owner: model::SteamId, app: AppId, native: bool, windows: bool,
        saved: Option<&str>, show_all: bool,
    ) -> Vec<UnavailableToolRow> {
        let (default, tools) = if windows {
            self.refresh_metadata_probe(owner, app);
            self.metadata_probe.as_ref()
                .map_or((None, &[][..]), |probe| (probe.default.as_ref().map(|tool| tool.display.as_str()), probe.tools.as_slice()))
        } else {
            (None, &[][..])
        };
        unavailable_tool_rows(native, windows, default, tools, saved, show_all, HOST_NEEDS_ARM64)
    }

    #[cfg(target_os = "linux")]
    fn refresh_metadata_probe(&mut self, owner: model::SteamId, app: AppId) {
        let override_tool = client::proton_override();
        if self.metadata_probe.as_ref().is_none_or(|probe| {
            probe.owner != owner || probe.app != app || probe.override_tool != override_tool || probe.at.elapsed() >= PROBE_TTL
        }) {
            // Capture the choices and their witnesses together, without
            // probing a fabricated installation path for a metadata-only app.
            let (tools, registrations, default, observed) = runtime_config::inspect_metadata_compat_tools(app);
            self.metadata_probe = Some(MetadataProbe {
                owner, app, override_tool, at: Instant::now(), tools, registrations, default, observed,
            });
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn ensure_snapshot(
        &mut self,
        app_id: AppId,
        installed: &InstalledGame,
        owned: Option<&OwnedApp>,
    ) -> &GameRuntimeSnapshot {
        let key = ProbeKey {
            app_id,
            install_dir: installed.install_dir.clone(),
            global_proton: client::proton_override(),
        };
        let fresh = self.key.as_ref() == Some(&key)
            && self.probed_at.is_some_and(|at| at.elapsed() < PROBE_TTL)
            && self.snapshot.as_ref().is_some_and(|snap| {
                snap.config == runtime_config::get(app_id)
            });
        if !fresh {
            self.snapshot = Some(runtime_config::inspect_game(owned, app_id, &installed.install_dir));
            self.key = Some(key);
            self.probed_at = Some(Instant::now());
        }
        self.snapshot.as_ref().unwrap()
    }
}

// Keep the Steam Properties summary on the same bounded snapshot as gap5's
// expanded picker; these operations only invalidate/probe local cached state.
#[cfg(target_os = "linux")]
impl super::ManageState {
    pub(crate) fn invalidate_steam_compat_snapshot(&mut self) {
        self.runtime.invalidate();
    }

    pub(crate) fn steam_compat_selection(
        &mut self, app_id: AppId, installed: &InstalledGame, owned: &OwnedApp,
        observed_global: Option<&str>,
    ) -> (String, Option<&'static str>) {
        let (summary, inherited, local_reason) = {
            let snap = self.runtime.ensure_snapshot(app_id, installed, Some(owned));
            (current_tool_summary(snap),
                inherited_global_tool_block(snap, observed_global, HOST_NEEDS_ARM64),
                compatibility_selection_note(snap, HOST_NEEDS_ARM64))
        };
        // The snapshot and this Properties visit must witness the same
        // global override. Do not let an invalidated read paint a reason.
        let inherited = inherited.filter(|_| {
            self.runtime.key.as_ref().is_some_and(|key| key.global_proton.as_deref() == observed_global)
                && client::proton_override().as_deref() == observed_global
        });
        (summary, inherited.map(InheritedGlobalToolBlock::note).or_else(|| {
            (self.runtime.key.as_ref().is_some_and(|key| key.global_proton.as_deref() == observed_global)
                && client::proton_override().as_deref() == observed_global).then_some(local_reason).flatten()
        }))
    }
}

/// Human-readable label for the detected executable architecture / translation target.
#[cfg(any(target_os = "linux", test))]
pub(super) fn binary_label(kind: BinaryKind) -> &'static str {
    match kind {
        BinaryKind::NativeArm64 => t!("Native ARM64"),
        BinaryKind::LinuxX86_64ViaFex => t!("Linux x86-64 via FEX"),
        BinaryKind::LinuxX86ViaFex => t!("Linux x86 via FEX"),
        BinaryKind::WindowsX64ViaProtonFex => t!("Windows x64 via Proton + FEX"),
        BinaryKind::WindowsX86ViaProtonFex => t!("Windows x86 via Proton + FEX"),
        BinaryKind::WindowsArm64ViaProton => t!("Windows ARM64 via Proton"),
        BinaryKind::LinuxScript => t!("Linux script launcher"),
        BinaryKind::Unknown => t!("Not detected"),
    }
}

/// One-line summary of the active runtime and whether it needs user attention.
#[cfg(any(target_os = "linux", test))]
pub(super) fn runtime_summary(effective: &EffectiveRuntime) -> (String, bool) {
    match effective {
        EffectiveRuntime::NativeArm64 => (t!("Native ARM64").to_owned(), false),
        EffectiveRuntime::LinuxViaFex { is_64bit: true } => (t!("Linux x86-64 via FEX").to_owned(), false),
        EffectiveRuntime::LinuxViaFex { is_64bit: false } => (t!("Linux x86 via FEX").to_owned(), false),
        EffectiveRuntime::LinuxScript => (t!("Linux script launcher").to_owned(), false),
        EffectiveRuntime::WindowsViaProton { tool_name, tool_display, .. } => {
            let display = clean_label(tool_display);
            if display.trim().is_empty() {
                (clean_label(tool_name), false)
            } else {
                (display, false)
            }
        }
        EffectiveRuntime::Unavailable { reason } => {
            let text = if let Some(name) = client::missing_compat_tool_name(reason) {
                missing_tool_message(&clean_label(name))
            } else if reason.starts_with("Selected compatibility tool '") {
                // Malformed tool metadata can contain a path or terminal controls.
                // Keep the recovery action readable rather than echoing the raw error.
                t!("Saved compatibility tool unavailable. Choose Automatic or an installed tool, then refresh.").to_owned()
            } else {
                crate::builtin::library::launch_hint::compatibility_failure_hint(reason)
                    .unwrap_or_else(|| i18n::tr_dyn(reason))
            };
            (text, true)
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn clean_label(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(96).collect()
}

// An invalid saved tool can be a stale path from another machine. Neither
// path components nor bidi direction controls belong in the recovery label.
#[cfg(any(target_os = "linux", test))]
fn saved_tool_label(raw: &str) -> Option<String> {
    if raw.contains(['/', '\\']) || raw.chars().any(|c| matches!(c,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')) {
        return None;
    }
    let label = clean_label(raw);
    (!label.trim().is_empty()).then_some(label)
}

/// Translate the template before inserting the untrusted tool label.
#[cfg(any(target_os = "linux", test))]
fn missing_tool_message(name: &str) -> String {
    t!("Selected compatibility tool '{name}' is unavailable. Reset to Automatic or choose an installed tool.", name = name)
}

/// One selectable option in the per-game Compatibility Tool picker.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ToolOption {
    pub(super) value: Option<String>,
    pub(super) label: String,
    pub(super) badge: &'static str,
}

#[cfg(any(target_os = "linux", test))]
const HOST_NEEDS_ARM64: bool = cfg!(all(target_os = "linux", target_arch = "aarch64"));

/// This is the label of the launch resolver's already eligible default
/// from this snapshot. Never turn it back into a registry key: unrelated
/// ARM64 and x86 registrations may legitimately share the display name.
#[cfg(any(target_os = "linux", test))]
fn available_default_display(display: Option<&str>) -> Option<&str> {
    display.filter(|display| steam_compat_clean_label(display).is_some())
}

/// Build the ordered list of per-game compatibility tool choices:
/// Automatic, optional Native / Default Proton, then discovered Proton and Wine Cellar versions.
#[cfg(any(target_os = "linux", test))]
pub(super) fn tool_choices(
    has_native_build: bool,
    has_windows_build: bool,
    default_tool_display: Option<&str>,
    tools: &[DiscoveredTool],
) -> Vec<ToolOption> {
    tool_choices_for_arch(has_native_build, has_windows_build, default_tool_display, tools, HOST_NEEDS_ARM64)
}

#[cfg(any(target_os = "linux", test))]
fn tool_choices_for_arch(
    has_native_build: bool,
    has_windows_build: bool,
    default_tool_display: Option<&str>,
    tools: &[DiscoveredTool],
    needs_arm64: bool,
) -> Vec<ToolOption> {
    let mut out = vec![ToolOption {
        value: None,
        label: t!("Automatic").to_owned(),
        badge: "",
    }];
    if has_native_build {
        out.push(ToolOption {
            value: Some(client::NATIVE.to_owned()),
            label: t!("Native (Linux)").to_owned(),
            badge: "",
        });
    }
    if !has_windows_build {
        return out;
    }
    if let Some(tool) =
        available_default_display(default_tool_display).and_then(steam_compat_clean_label)
    {
        out.push(ToolOption {
            value: Some(client::DEFAULT_PROTON.to_owned()),
            label: steam_compat_tool_display_summary(Some(client::DEFAULT_PROTON), Some(&tool), &[]),
            badge: "",
        });
    }
    for tool in tools {
        if named_compat_tool_eligibility(tools, &tool.name, needs_arm64).is_err() {
            continue;
        }
        let badge = match tool.origin {
            CompatToolOrigin::WineCellar => t!("Wine Cellar"),
            CompatToolOrigin::ValveProton | CompatToolOrigin::CustomCompatTool => "",
        };
        let label = steam_compat_discovered_label(&tool.display);
        out.push(ToolOption {
            value: Some(tool.name.trim().to_owned()),
            label,
            badge,
        });
    }
    out
}

/// A displayed unavailable row has no selection value or focus target.
#[cfg(any(target_os = "linux", test))]
pub(super) struct UnavailableToolRow {
    pub(super) label: String,
    pub(super) reason: &'static str,
}

#[cfg(any(target_os = "linux", test))]
fn unavailable_short_reason(error: CompatToolEligibilityError) -> &'static str {
    match error {
        CompatToolEligibilityError::Ambiguous => t!("Ambiguous compatibility tool registration"),
        CompatToolEligibilityError::IncompatibleArchitecture => t!("Not verified for ARM64"),
        _ => t!("Unavailable"),
    }
}

#[cfg(any(target_os = "linux", test))]
fn unavailable_tool_rows(
    native: bool,
    windows: bool,
    default: Option<&str>,
    tools: &[DiscoveredTool],
    saved: Option<&str>,
    show_all: bool,
    needs_arm64: bool,
) -> Vec<UnavailableToolRow> {
    let mut out = Vec::new();
    let named = |name: &str| {
        !name.trim().is_empty()
            && !tool_name_matches(name, client::NATIVE)
            && !tool_name_matches(name, client::DEFAULT_PROTON)
    };
    let mut shown: Vec<&str> = Vec::new();
    for tool in tools.iter().filter(|tool| named(&tool.name)) {
        let active = saved.is_some_and(|saved| tool_name_matches(saved, &tool.name));
        if !(active || show_all && windows) || shown.iter().any(|name| tool_name_matches(name, &tool.name)) {
            continue;
        }
        let reason = match named_compat_tool_eligibility(tools, &tool.name, needs_arm64) {
            Ok(_) if windows => continue,
            Ok(_) => t!("Unavailable"),
            Err(error) => unavailable_short_reason(error),
        };
        shown.push(&tool.name);
        out.push(UnavailableToolRow { label: steam_compat_discovered_label(&tool.display), reason });
    }

    if let Some(saved) = saved {
        let label = if tool_name_matches(saved, client::NATIVE) {
            (!native).then(|| t!("Native (Linux)").to_owned())
        } else if tool_name_matches(saved, client::DEFAULT_PROTON) {
            (!windows || available_default_display(default).is_none())
                .then(|| steam_compat_tool_display_summary(Some(client::DEFAULT_PROTON), None, &[]))
        } else if !shown.iter().any(|name| tool_name_matches(name, saved))
            && (!windows || named_compat_tool_eligibility(tools, saved, needs_arm64).is_err())
        {
            Some(saved_tool_label(saved).unwrap_or_else(|| t!("Unavailable").to_owned()))
        } else {
            None
        };
        if let Some(label) = label {
            out.push(UnavailableToolRow { label, reason: t!("Unavailable") });
        }
    }
    out
}

#[cfg(target_os = "linux")]
pub(super) fn snapshot_unavailable_tool_rows(
    snap: &GameRuntimeSnapshot, show_all: bool,
) -> Vec<UnavailableToolRow> {
    unavailable_tool_rows(
        snap.has_native_build, snap.has_windows_build, snap.default_tool_display.as_deref(),
        &snap.tools, snap.config.compat_tool.as_deref(), show_all, HOST_NEEDS_ARM64,
    )
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn current_tool_summary(snap: &GameRuntimeSnapshot) -> String {
    let default = available_default_display(snap.default_tool_display.as_deref())
        .filter(|_| snap.has_windows_build);
    let saved = snap.config.compat_tool.as_deref();
    if (saved.is_some() && !snap.resolution.selected_tool_valid)
        || (saved.is_some_and(|tool| tool_name_matches(tool, client::DEFAULT_PROTON)) && default.is_none())
    {
        return t!("Unavailable").to_owned();
    }
    steam_compat_tool_display_summary(saved, default, &snap.tools)
}

/// An Automatic preference can be valid while the globally inherited
/// registration fails. This is display-only, not a persisted choice.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InheritedGlobalToolBlock(CompatToolEligibilityError);

#[cfg(any(target_os = "linux", test))]
impl InheritedGlobalToolBlock {
    fn note(self) -> &'static str {
        use CompatToolEligibilityError::{Ambiguous, IncompatibleArchitecture, InvalidName, NotInstalled};
        use i18n::Lang;
        // Keep these short in the existing selector subtitle. The original
        // picker remains the action; the note also names where inheritance is set.
        let reasons = match i18n::language() {
            Lang::English => ["Settings tool unavailable", "Ambiguous Settings tool",
                "Settings tool not verified for ARM64", "Invalid tool in Settings"],
            Lang::Russian => ["Инструмент из настроек недоступен", "Неоднозначный инструмент в настройках",
                "Инструмент из настроек не проверен для ARM64", "Неверный инструмент в настройках"],
            Lang::French => ["Outil des paramètres indisponible", "Outil des paramètres ambigu",
                "Outil des paramètres non vérifié pour ARM64", "Outil des paramètres invalide"],
            Lang::Spanish => ["Herramienta de Ajustes no disponible", "Herramienta de Ajustes ambigua",
                "Herramienta de Ajustes sin verificar para ARM64", "Herramienta de Ajustes no válida"],
            Lang::SimplifiedChinese => ["设置中的兼容工具不可用", "设置中的工具注册有歧义",
                "设置中的工具未通过 ARM64 验证", "设置中的兼容工具无效"],
        };
        reasons[match self.0 {
            NotInstalled => 0,
            Ambiguous => 1,
            IncompatibleArchitecture => 2,
            InvalidName => 3,
        }]
    }
}

#[cfg(any(target_os = "linux", test))]
fn inherited_global_tool_block(
    snap: &GameRuntimeSnapshot, observed_global: Option<&str>, needs_arm64: bool,
) -> Option<InheritedGlobalToolBlock> {
    if snap.config.compat_tool.is_some() || !snap.resolution.selected_tool_valid
        || !snap.has_windows_build
    {
        return None;
    }
    let EffectiveRuntime::Unavailable { reason } = &snap.resolution.effective else { return None };
    let global = observed_global?.trim();
    if global.is_empty() {
        return None;
    }
    let issue = named_compat_tool_eligibility(&snap.tools, global, needs_arm64).err()?;
    // The backend snapshot has no structured reason field. Match only its
    // concrete Settings failure for this observed key, never a generic
    // launch error, a per-game failure or a failure for an older global key.
    // The displayed reason is typed registry evidence, not raw launch text.
    let uses_observed_global = match reason.strip_prefix("The Proton version '")
        .and_then(|tail| tail.strip_suffix("' selected in Settings is unavailable. Check Settings or choose a version for this game."))
    {
        Some(key) => key == global,
        None => issue == CompatToolEligibilityError::InvalidName
            && reason == "The Proton version selected in Settings is unavailable. Check Settings or choose a version for this game.",
    };
    uses_observed_global.then_some(InheritedGlobalToolBlock(issue))
}

/// A short selector note from this visit's actual snapshot, not from the
/// availability of another app or from the name of a cached candidate.
#[cfg(any(target_os = "linux", test))]
fn compatibility_selection_note(snap: &GameRuntimeSnapshot, needs_arm64: bool) -> Option<&'static str> {
    let EffectiveRuntime::Unavailable { reason } = &snap.resolution.effective else { return None };
    use crate::builtin::library::launch_hint::{compatibility_missing_tool_name, compatibility_recovery};
    if reason == "The installed game files do not match the saved platform. Open Compatibility and choose an installed version." {
        return Some(t!("The saved compatibility choice is unavailable for this installation."));
    }
    if let Some((_, copy)) = compatibility_recovery(reason, false) { return Some(copy); }
    if snap.resolution.selected_tool_valid || !snap.has_windows_build { return None; }
    let name = snap.config.compat_tool.as_deref()?;
    let named_failure = compatibility_missing_tool_name(reason).is_some_and(|reported| reported == name);
    if !named_failure || tool_name_matches(name, client::NATIVE) || tool_name_matches(name, client::DEFAULT_PROTON) {
        return None;
    }
    match named_compat_tool_eligibility(&snap.tools, name, needs_arm64).err()? {
        CompatToolEligibilityError::IncompatibleArchitecture => Some(t!("Not verified for ARM64")),
        CompatToolEligibilityError::Ambiguous => Some(t!("Ambiguous compatibility tool registration")),
        CompatToolEligibilityError::NotInstalled =>
            Some(t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.")),
        CompatToolEligibilityError::InvalidName =>
            Some(t!("Saved compatibility tool unavailable. Choose Automatic or an installed tool, then refresh.")),
    }
}

/// Show remediation even when the picker is collapsed or hosted by Steam Properties.
#[cfg(any(target_os = "linux", test))]
fn tool_remedy(snap: &GameRuntimeSnapshot) -> Option<String> {
    if let Some(reason) = compatibility_selection_note(snap, HOST_NEEDS_ARM64) {
        return Some(reason.to_owned());
    }
    let unavailable_default = snap.config.compat_tool.as_deref()
        .is_some_and(|tool| tool_name_matches(tool, client::DEFAULT_PROTON))
        && (!snap.has_windows_build || available_default_display(snap.default_tool_display.as_deref()).is_none());
    if unavailable_default {
        return Some(t!("Saved compatibility tool unavailable. Choose Automatic or an installed tool, then refresh.").to_owned());
    }
    if !snap.resolution.selected_tool_valid {
        if let Some(name) = snap.config.compat_tool.as_deref().and_then(saved_tool_label) {
            return Some(missing_tool_message(&name));
        }
        Some(t!("Saved compatibility tool unavailable. Choose Automatic or an installed tool, then refresh.").to_owned())
    } else if snap.has_windows_build && !snap.has_native_build && snap.tools.is_empty() {
        Some(t!("Install a compatible Proton tool, then refresh compatibility tools.").to_owned())
    } else {
        None
    }
}

/// Whether the user can toggle the per-game `AURORA_ARM_GUEST_STEAMCLIENT` option.
/// Turning OFF is always allowed; turning ON is refused when DRM or anti-cheat is detected.
#[cfg(any(target_os = "linux", test))]
pub(super) fn can_toggle_guest_layer(opted_in: bool, state: &GuestSteamclientState) -> bool {
    opted_in || (!state.is_blocked() && !matches!(state, GuestSteamclientState::NotApplicable))
}

/// Status text shown on the right of the `AURORA_ARM_GUEST_STEAMCLIENT` opt-in row.
#[cfg(any(target_os = "linux", test))]
pub(super) fn guest_toggle_status(opted_in: bool, state: &GuestSteamclientState) -> &'static str {
    match state {
        GuestSteamclientState::BlockedDrm => t!("Blocked (Steam DRM)"),
        GuestSteamclientState::BlockedAntiCheat(_) => t!("Blocked (Anti-Cheat)"),
        GuestSteamclientState::NotApplicable => t!("Windows games only"),
        GuestSteamclientState::Active => t!("On"),
        GuestSteamclientState::MissingVerifiedPair => t!("On (DLL pair not found)"),
        GuestSteamclientState::Off => {
            if opted_in {
                t!("On")
            } else {
                t!("Off")
            }
        }
    }
}

/// Optional contextual notice explaining why the opt-in guest layer is currently inactive.
#[cfg(any(target_os = "linux", test))]
pub(super) fn guest_status_notice(state: &GuestSteamclientState) -> Option<String> {
    match state {
        GuestSteamclientState::BlockedDrm => {
            Some(t!("Inactive: Steam DRM was detected for this game. Aurora never bypasses DRM.").to_owned())
        }
        GuestSteamclientState::BlockedAntiCheat(system) => Some(t!("Inactive: {system} was detected for this game. Aurora never bypasses anti-cheat.", system = clean_label(system))),
        GuestSteamclientState::MissingVerifiedPair => Some(
            t!("Inactive: offline-verified steamclient32.dll and steamclient64.dll were not found beside Aurora.")
                .to_owned(),
        ),
        _ => None,
    }
}

/// Whether the user can toggle the per-game Proton Wayland driver opt-in.
/// Turning OFF is always allowed; turning ON requires a Proton/Windows runtime.
#[cfg(any(target_os = "linux", test))]
pub(super) fn can_toggle_wayland_proton(opted_in: bool, state: ProtonWaylandState) -> bool {
    opted_in || !matches!(state, ProtonWaylandState::NotApplicable)
}

/// Status text shown on the right of the per-game Proton Wayland opt-in row.
#[cfg(any(target_os = "linux", test))]
pub(super) fn wayland_proton_status(opted_in: bool, state: ProtonWaylandState) -> &'static str {
    match state {
        ProtonWaylandState::Enabled => t!("On (Wayland)"),
        ProtonWaylandState::UnsupportedTool => t!("On (Xwayland fallback)"),
        ProtonWaylandState::NotApplicable => t!("Proton games only"),
        ProtonWaylandState::Off => {
            if opted_in {
                t!("On (Wayland)")
            } else {
                t!("Off (Xwayland)")
            }
        }
    }
}

/// Optional notice when Proton Wayland opt-in is enabled for an older/unrecognized Proton build.
#[cfg(any(target_os = "linux", test))]
pub(super) fn wayland_proton_notice(state: ProtonWaylandState) -> Option<String> {
    match state {
        ProtonWaylandState::UnsupportedTool => Some(
            t!("The selected Proton version may not support native Wayland; Xwayland remains available.")
                .to_owned(),
        ),
        _ => None,
    }
}

/// Selectable per-game handheld device emulation presets in Manage -> Compatibility.
#[cfg(any(target_os = "linux", test))]
pub(super) const SELECTABLE_DEVICE_PRESETS: [DeviceEmulationPreset; 4] = [
    DeviceEmulationPreset::NativeOdin3,
    DeviceEmulationPreset::SteamDeckOled,
    DeviceEmulationPreset::SteamDeckLcd,
    DeviceEmulationPreset::GenericLinuxHandheld,
];

/// Localized label for a per-game handheld device emulation preset.
#[cfg(any(target_os = "linux", test))]
pub(super) fn device_preset_label(preset: DeviceEmulationPreset) -> &'static str {
    match preset {
        DeviceEmulationPreset::NativeOdin3 => t!("Native Odin 3"),
        DeviceEmulationPreset::SteamDeckOled => t!("Steam Deck OLED"),
        DeviceEmulationPreset::SteamDeckLcd => t!("Steam Deck LCD"),
        DeviceEmulationPreset::GenericLinuxHandheld => t!("Generic Linux handheld"),
        DeviceEmulationPreset::Custom => t!("Custom"),
    }
}

/// The policy handed to us is the one the row actually painted; never read a
/// newer value as the expected value of an old user action.
#[cfg(any(target_os = "linux", test))]
fn save_inline_device_preference(
    app_id: AppId,
    painted: &DeviceEmulationPolicy,
    change: DevicePreferenceChange,
) -> std::io::Result<bool> {
    device_emulation::save_device_preference(app_id, painted, change)
}

#[cfg(target_os = "linux")]
fn change_inline_device(
    panel: &mut Panel, ui: &Ui, f: &mut Frame, id: AppId,
    painted: &DeviceEmulationPolicy, change: DevicePreferenceChange,
) {
    match save_inline_device_preference(id, painted, change) {
        Ok(_) => {
            panel.device_readback = None;
            panel.invalidate();
            ui.ctx().request_repaint();
        }
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
            panel.emulation_open = false;
            // An edit outside this UI need not have updated the process cache.
            // Use a strict disk read to paint the new baseline, without publishing
            // it or treating an unreadable file as a writable default.
            let revision = client::preferences_revision();
            panel.device_readback = device_emulation::read_device_preference_at(&device_emulation::store_path(), id)
                .ok().map(|actual| (id, revision, actual));
            f.actions.push(extensions::Action::Toast(t!("Settings changed. Open the picker again.").into()));
            ui.ctx().request_repaint();
        }
        Err(_) => f.actions.push(extensions::Action::Toast(t!("Could not save device emulation settings").into())),
    }
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn tool_entry_index(choices: &[ToolOption], saved: Option<&str>, valid: bool) -> Option<usize> {
    if valid && let Some(i) = choices.iter().position(|opt| choice_matches(saved, opt.value.as_deref())) {
        return Some(i);
    }
    choices.iter().position(|opt| opt.value.is_none())
}

#[cfg(any(target_os = "linux", test))]
fn choice_matches(saved: Option<&str>, option: Option<&str>) -> bool {
    match (saved, option) {
        (None, None) => true,
        (Some(a), Some(b)) => tool_name_matches(a, b),
        _ => false,
    }
}

/// Snapshot of the actual row, not an identity inferred from a friendly label.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct InlineChoice {
    key: Option<String>,
    label: String,
    badge: &'static str,
    expected: Option<String>,
    resolved: Option<String>,
    registration: Option<CompatToolRegistration>,
}

#[cfg(any(target_os = "linux", test))]
impl InlineChoice {
    fn painted(opt: &ToolOption, snap: &GameRuntimeSnapshot, needs_arm64: bool) -> Self {
        use client::runtime_config::{compat_tool_registration, requires_compat_tool_registration};
        let key = opt.value.as_deref();
        let resolved = if key == Some(client::DEFAULT_PROTON) {
            snap.default_tool_key.clone()
        } else {
            key.filter(|_| requires_compat_tool_registration(key)).map(str::to_owned)
        };
        // The displayed default is a symbolic mode. It must still name exactly
        // one eligible row, not merely have the same translated display text.
        let registration = resolved.as_deref()
            .filter(|name| snap.compat_catalog_observed
                && named_compat_tool_eligibility(&snap.tools, name, needs_arm64)
                    .is_ok_and(|live| live.name.as_str() == *name))
            .and_then(|name| compat_tool_registration(&snap.tool_registrations, Some(name)))
            .cloned();
        Self { key: opt.value.clone(), label: opt.label.clone(), badge: opt.badge,
            expected: snap.config.compat_tool.clone(), resolved, registration }
    }

    fn eligible(&self) -> bool {
        let key = self.key.as_deref();
        !(key == Some(client::DEFAULT_PROTON) || client::runtime_config::requires_compat_tool_registration(key))
            || self.registration.is_some()
    }

    /// Last observation inside the client's checked edit. A friendly-name-only
    /// change is harmless to focus, but cannot authorize an old confirmation.
    fn accepts_catalog(&self, tools: &[DiscoveredTool], registrations: &[CompatToolRegistration],
        default_key: Option<&str>, default_display: Option<&str>, observed: bool, needs_arm64: bool) -> bool {
        let key = self.key.as_deref();
        let resolved = if key == Some(client::DEFAULT_PROTON) { default_key } else { key };
        observed && self.registration.is_some() && resolved == self.resolved.as_deref()
            && resolved.is_some_and(|name| named_compat_tool_eligibility(tools, name, needs_arm64)
                .is_ok_and(|tool| tool.name.as_str() == name))
            && client::runtime_config::compat_tool_registration(registrations, resolved) == self.registration.as_ref()
            && tool_choices_for_arch(false, true, default_display, tools, needs_arm64).iter()
                .any(|row| row.value == self.key && row.label == self.label && row.badge == self.badge)
    }

    fn same_focus_owner(&self, other: &Self) -> bool {
        self.eligible() && other.eligible() && self.key == other.key
            && self.expected == other.expected && self.resolved == other.resolved
            && self.registration == other.registration
    }

    /// Call the single checked writer only after comparing the actual painted row
    /// with a fresh eligible snapshot. Reset remains possible even for a vanished pin.
    fn commit_if_current<T>(&self, fresh: &GameRuntimeSnapshot, needs_arm64: bool,
        write: impl FnOnce(&Self) -> std::io::Result<T>) -> std::io::Result<T> {
        let eligible = tool_choices_for_arch(fresh.has_native_build, fresh.has_windows_build,
            fresh.default_tool_display.as_deref(), &fresh.tools, needs_arm64);
        if !self.eligible() || !eligible.iter().any(|o| o.value == self.key && Self::painted(o, fresh, needs_arm64) == *self) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput,
                t!("The saved compatibility choice is unavailable for this installation.")));
        }
        write(self)
    }
}

#[cfg(target_os = "linux")]
fn confirm_tool_choice(
    id: AppId, installed: &InstalledGame, owned: Option<&OwnedApp>,
    choice: &InlineChoice, copy: Option<&client::CloudReportSource>, global: Option<&str>,
) -> std::io::Result<()> {
    let fresh = runtime_config::inspect_game(owned, id, &installed.install_dir);
    choice.commit_if_current(&fresh, HOST_NEEDS_ARM64, |shown| {
        let key = shown.key.as_deref();
        let saved = runtime_config::set_compat_tool_if_current_with_registration(
            id, shown.expected.as_deref(), key, shown.registration.as_ref(), || {
                // The client checks named physical registrations; also witness
                // the presented label and re-resolve a symbolic default here.
                if key == Some(client::DEFAULT_PROTON) || runtime_config::requires_compat_tool_registration(key) {
                    let (tools, registrations, default, observed) = runtime_config::inspect_metadata_compat_tools(id);
                    if !shown.accepts_catalog(&tools, &registrations, default.as_ref().map(|d| d.name.as_str()),
                        default.as_ref().map(|d| d.display.as_str()), observed, HOST_NEEDS_ARM64) {
                        return false;
                    }
                }
                global == client::proton_override().as_deref()
                    && copy.is_some_and(|copy| copy.app_id() == id && copy.still_current())
            })?;
        if saved.compat_tool != shown.key {
            return Err(std::io::Error::other(t!("The saved compatibility selection could not be verified.")));
        }
        Ok(())
    })
}

#[cfg(any(target_os = "linux", test))]
fn tool_opener_id(app_id: AppId) -> Id {
    Id::unique(("bp-manage-compat-tool", app_id))
}

#[cfg(any(target_os = "linux", test))]
impl Panel {
    fn choice_id(&self, key: Option<&str>) -> Option<Id> {
        self.painted_choices.iter().find(|(row, _)| row.key.as_deref() == key).map(|(_, id)| *id)
    }

    fn paint_choice_ids(&mut self, app: AppId, snap: &GameRuntimeSnapshot, opts: &[ToolOption],
        needs_arm64: bool, input_ready: bool, focused: Option<Id>) -> Option<Id> {
        // A contact begun on a blocked list cannot become an admitted edit
        // just because the same catalogue row is still visible when it ends.
        let same_admission = self.choice_input_ready == input_ready;
        self.choice_input_ready = input_ready;
        let same_app = self.known_choice_ids.as_ref().is_none_or(|(old, _)| *old == app);
        let old = std::mem::take(&mut self.painted_choices);
        let old_focus = old.iter().find(|(_, id)| same_app && Some(*id) == focused);
        self.painted_choices = opts.iter().enumerate().map(|(index, opt)| {
            let row = InlineChoice::painted(opt, snap, needs_arm64);
            // Even a renamed or reordered row needs a new input edge. Opaque
            // registration equality includes the directory, command and arguments.
            let id = old.get(index).filter(|(prev, _)| same_app && same_admission && prev == &row).map(|(_, id)| *id)
                .unwrap_or_else(|| {
                    self.next_choice_generation = self.next_choice_generation.wrapping_add(1);
                    Id::unique(("bp-manage-compat-choice", app, self.next_choice_generation))
                });
            (row, id)
        }).collect();
        // Rename/reorder within the same registration may carry *read-only*
        // focus, but never the old id that owns an in-flight pointer or A edge.
        let (prior, old_id) = old_focus?;
        self.painted_choices.iter()
            .find(|(new, new_id)| new_id != old_id && prior.same_focus_owner(new))
            .map(|(_, id)| *id)
    }
}

#[cfg(any(target_os = "linux", test))]
fn picker_row_metrics(scale: f32) -> (f32, f32) {
    let sub_h = paint::row_height(52.0, scale);
    let sub_gap = (6.0 * scale).max(4.0);
    (sub_h, sub_h + sub_gap)
}

#[cfg(any(target_os = "linux", test))]
fn toggle_tools_open(
    panel: &mut Panel,
    focus: &mut crate::bigpicture::focus::Focus,
    ctx: &egui::Context,
    id: AppId,
) -> bool {
    focus.take_press();
    panel.tools_open = !panel.tools_open;
    if !panel.tools_open {
        panel.known_choice_ids = None;
        panel.painted_choices.clear();
        focus.redirect_direction(tool_opener_id(id));
    } else {
        // A tool may have arrived while the picker was closed, even within
        // PROBE_TTL. The opening frame cannot confirm; refresh on the next paint.
        panel.probed_at = None;
    }
    ctx.request_repaint();
    panel.tools_open
}

#[cfg(any(target_os = "linux", test))]
#[allow(clippy::too_many_arguments)]
fn reconcile_picker_focus(
    panel: &mut Panel,
    focus: &mut crate::bigpicture::focus::Focus,
    ctx: &egui::Context,
    id: AppId,
    choices: &[ToolOption],
    saved: Option<&str>,
    valid: bool,
    just_opened: bool,
) {
    let current_ids: Vec<Id> = choices.iter().filter_map(|opt| panel.choice_id(opt.value.as_deref())).collect();
    let prev_focused_vanished = !just_opened
        && focus.current.is_some_and(|cur| {
            !current_ids.contains(&cur)
                && panel
                    .known_choice_ids
                    .as_ref()
                    .is_some_and(|(prev_app, prev_ids)| *prev_app == id && prev_ids.contains(&cur))
        });
    if just_opened || prev_focused_vanished {
        // Focus only: opening or reloading a shrunk list must never rewrite the saved pin.
        let index = if prev_focused_vanished {
            choices.iter().position(|opt| opt.value.is_none())
        } else {
            tool_entry_index(choices, saved, valid)
        };
        let target = index.and_then(|i| current_ids.get(i).copied()).unwrap_or_else(|| tool_opener_id(id));
        if prev_focused_vanished {
            focus.take_press();
        }
        focus.redirect_direction(target);
        ctx.request_repaint();
    }
    panel.known_choice_ids = Some((id, current_ids));
}

#[cfg(any(target_os = "linux", test))]
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct UnavailableRowLayout {
    rect: Rect,
    text_rect: Rect,
    // Primary galley only; text_rect includes the optional detail below.
    line_count: usize,
    next_y: f32,
}

#[cfg(any(target_os = "linux", test))]
#[allow(clippy::too_many_arguments)]
fn paint_unavailable_tool_rows(
    ui: &Ui,
    x: f32,
    y: &mut f32,
    width: f32,
    min_height: f32,
    step: f32,
    scale: f32,
    rows: Vec<UnavailableToolRow>,
) -> Vec<UnavailableRowLayout> {
    let mut layouts = Vec::with_capacity(rows.len());
    let pad_x = 14.0 * scale;
    let pad_y = 10.0 * scale;
    let text_w = (width - 2.0 * pad_x).max(1.0);
    let font = w::font(17.5 * scale);
    let fg = ui.visuals().widgets.noninteractive.fg_stroke.color;
    let row_gap = (step - min_height).max(0.0);
    for row in rows {
        let text = format!("{} - {}", row.label, row.reason);
        let layout = |text: &str, rows| {
            paint::wrapped_galley(ui.painter(), text, font.clone(), fg, text_w, rows)
        };
        let compact = layout(&text, 2);
        // Keep the two-line primary row. If it cannot fit the explanation,
        // give that explanation its own read-only detail below the name.
        let (main, detail) = if compact.elided {
            (layout(&row.label, 2), Some(layout(row.reason, usize::MAX)))
        } else {
            (compact, None)
        };
        let mut text_size = main.size();
        let line_count = main.rows.len();
        let detail_gap = 2.0 * scale;
        if let Some(detail) = &detail {
            text_size.x = text_size.x.max(detail.size().x);
            text_size.y += detail_gap + detail.size().y;
        }
        let row_h = min_height.max(text_size.y + 2.0 * pad_y);
        let rect = Rect::from_min_size(pos2(x, *y), vec2(width, row_h));
        let text_y = *y + ((row_h - text_size.y) * 0.5).max(pad_y);
        let text_pos = pos2(x + pad_x, text_y);
        let text_rect = Rect::from_min_size(text_pos, text_size);
        let p = ui.painter().with_clip_rect(ui.clip_rect().intersect(rect));
        let detail_y = text_y + main.size().y + detail_gap;
        p.galley(text_pos, main, fg);
        if let Some(detail) = detail {
            p.galley(pos2(text_pos.x, detail_y), detail, fg);
        }
        *y += row_h + row_gap;
        layouts.push(UnavailableRowLayout {
            rect,
            text_rect,
            line_count,
            next_y: *y,
        });
    }
    layouts
}


#[cfg(any(target_os = "linux", test))]
fn paint_long_tool_label(ui: &Ui, rect: Rect, scale: f32, label: &str, status: &str) -> f32 {
    // The Steam action row uses a single elided line. Keep the full
    // sanitized version name visible below a clipped label, at a stable
    // position independent of focus. It is text only, never a second action.
    let pad = crate::bigpicture::steam_ui::modals::zoo::CONTEXT_MENU_PAD_CSS * scale;
    let status_w = if status.is_empty() { 0.0 } else {
        paint::text_width(ui.painter(), status, w::font(15.0 * scale))
            .min(((rect.width() - 2.0 * pad) * 0.42).max(1.0)) + 12.0 * scale
    };
    let available = (rect.width() - 2.0 * pad - 28.0 * scale - status_w).max(1.0);
    let label_w = paint::text_width(ui.painter(), label, w::font_medium(16.0 * scale))
        .max(paint::text_width(ui.painter(), label, w::font(16.0 * scale)));
    if label_w <= available { return 0.0; }
    let width = (rect.width() - 2.0 * pad).max(1.0);
    let fg = ui.visuals().widgets.noninteractive.fg_stroke.color;
    let mut job = egui::text::LayoutJob::simple(label.to_owned(), w::font(16.0 * scale), fg, width);
    job.wrap.break_anywhere = true;
    // Bounded input (the catalogue's 96-character sanitized display label)
    // and no one-line cap: retain the differentiating version suffix.
    let galley = ui.painter().layout_job(job);
    let margin = 4.0 * scale;
    let pos = pos2(rect.left() + pad, rect.bottom() + margin);
    let height = galley.size().y + 2.0 * margin;
    let detail = Rect::from_min_size(pos2(rect.left(), rect.bottom()), vec2(rect.width(), height));
    ui.painter().with_clip_rect(ui.clip_rect().intersect(detail)).galley(pos, galley, fg);
    height
}


#[cfg(any(target_os = "linux", test))]
struct PickerRenderReport {
    #[cfg(test)]
    opener_rect: Rect,
    #[cfg(test)]
    choice_rects: Vec<(Option<String>, Rect)>,
    #[cfg(test)]
    unavailable_layouts: Vec<UnavailableRowLayout>,
    confirmed_choice: Option<InlineChoice>,
}

#[cfg(any(target_os = "linux", test))]
#[allow(clippy::too_many_arguments)]
fn show_tool_picker_for_arch(
    bp: &mut BigPicture,
    ui: &Ui,
    id: AppId,
    snap: &GameRuntimeSnapshot,
    label: &str,
    value: &str,
    busy: bool,
    steam_skin: bool,
    show_no_proton_notice: bool,
    notice_color: egui::Color32,
    needs_arm64: bool,
    y: &mut f32,
    left: f32,
    width: f32,
    s: f32,
    row_h: f32,
    row_step: f32,
    mut render_row: impl FnMut(&mut BigPicture, &Ui, Id, Rect, &str, &str, &str) -> crate::bigpicture::focus::Hit,
) -> PickerRenderReport {
    let tool_icon = if snap
        .config
        .compat_tool
        .as_deref()
        .is_some_and(|tool| tool.trim().eq_ignore_ascii_case(client::NATIVE))
    {
        icons::LINUX
    } else {
        icons::WINDOWS
    };
    let opener_rect = Rect::from_min_size(pos2(left, *y), vec2(width, row_h));
    let mut just_opened = false;
    if render_row(bp, ui, tool_opener_id(id), opener_rect, tool_icon, label, value).activated {
        just_opened = toggle_tools_open(&mut bp.manage.runtime, &mut bp.focus, ui.ctx(), id);
    }
    *y += row_step;

    #[cfg(test)]
    let mut choice_rects = Vec::new();
    #[cfg(test)]
    let mut unavailable_layouts = Vec::new();
    let mut confirmed_choice = None;

    if bp.manage.runtime.tools_open {
        let indent = 20.0 * s;
        let sub_w = (width - indent).max(1.0);
        let (sub_h, sub_step) = picker_row_metrics(s);
        let show_all = !steam_skin || bp.manage.runtime.show_all_tools;
        let choices: Vec<_> = tool_choices_for_arch(
            snap.has_native_build,
            snap.has_windows_build,
            snap.default_tool_display.as_deref(),
            &snap.tools,
            needs_arm64,
        )
        .into_iter()
        .filter(|opt| {
            !steam_skin
                || show_all
                || opt.badge.is_empty()
                || choice_matches(snap.config.compat_tool.as_deref(), opt.value.as_deref())
        })
        .collect();
        if show_no_proton_notice {
            // A native title can still offer Windows as an alternative: inform the
            // expanded picker without flagging a healthy automatic native runtime.
            *y = paint::wrapped(
                ui.painter(),
                pos2(left + indent, *y),
                t!("No installed Proton versions found."),
                w::font(17.5 * s),
                notice_color,
                sub_w,
                usize::MAX,
            )
            .bottom()
                + 10.0 * s;
        }
        let previous = bp.manage.runtime.painted_choices.iter().map(|(_, id)| *id).collect::<Vec<_>>();
        if let Some(anchor) = bp.manage.runtime.paint_choice_ids(id, snap, &choices, needs_arm64, !busy, bp.focus.current) {
            bp.focus.take_press();
            bp.focus.redirect_direction(anchor);
            ui.ctx().request_repaint();
        }
        reconcile_picker_focus(
            &mut bp.manage.runtime,
            &mut bp.focus,
            ui.ctx(),
            id,
            &choices,
            snap.config.compat_tool.as_deref(),
            snap.resolution.selected_tool_valid,
            just_opened,
        );
        for (index, opt) in choices.into_iter().enumerate() {
            let row_id = bp.manage.runtime.painted_choices[index].1;
            let selected = choice_matches(snap.config.compat_tool.as_deref(), opt.value.as_deref());
            let status = if steam_skin {
                if selected {
                    t!("Selected").to_owned()
                } else {
                    String::new()
                }
            } else if selected {
                if opt.badge.is_empty() {
                    t!("Selected").to_owned()
                } else {
                    format!("{} · {}", opt.badge, t!("Selected"))
                }
            } else {
                opt.badge.to_owned()
            };
            let icon = if selected {
                if steam_skin || snap.resolution.selected_tool_valid {
                    icons::CHECK
                } else {
                    icons::WARNING
                }
            } else {
                icons::GEAR
            };
            let rect = Rect::from_min_size(pos2(left + indent, *y), vec2(sub_w, sub_h));
            let hit = render_row(bp, ui, row_id, rect, icon, &opt.label, &status);
            // Offscreen logical focus can request a scroll reveal, but it
            // must not turn an unseen choice into a preference write.
            if hit.activated
                && hit.response.as_ref().is_some_and(|response|
                    response.enabled() && response.interact_rect.contains_rect(rect))
                && !just_opened
                && !busy
                && !selected
            {
                let (painted, _) = &bp.manage.runtime.painted_choices[index];
                if previous.contains(&row_id) && painted.eligible() {
                    confirmed_choice = Some(painted.clone());
                }
            }
            #[cfg(test)]
            choice_rects.push((opt.value, rect));
            *y += sub_step;
            if steam_skin {
                *y += paint_long_tool_label(ui, rect, s, &opt.label, &status);
            }
        }
        let rows = unavailable_tool_rows(
            snap.has_native_build,
            snap.has_windows_build,
            snap.default_tool_display.as_deref(),
            &snap.tools,
            snap.config.compat_tool.as_deref(),
            show_all,
            needs_arm64,
        );
        let painted = paint_unavailable_tool_rows(ui, left + indent, y, sub_w, sub_h, sub_step, s, rows);
        #[cfg(test)]
        {
            unavailable_layouts = painted;
        }
        #[cfg(not(test))]
        let _ = painted;
    }

    PickerRenderReport {
        #[cfg(test)]
        opener_rect,
        #[cfg(test)]
        choice_rects,
        #[cfg(test)]
        unavailable_layouts,
        confirmed_choice,
    }
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn runtime_row(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: Id, rect: Rect,
    icon: &str, label: &str, value: &str) -> crate::bigpicture::focus::Hit {
    if bp.is_steam_skin() {
        let selected = value == t!("Selected") || value.ends_with(t!("Selected"));
        crate::bigpicture::steam_ui::modals::zoo::zoo_action_row(
            ui,
            &mut bp.focus,
            id,
            rect,
            ui.clip_rect().intersect(f.view),
            Some(icon),
            label,
            value,
            selected,
            false,
            f.s,
        )
    } else {
        compact_row(bp,ui,f,id,rect,icon,label,value)
    }
}

/// Skin-scoped presentation plan for `GameManage -> Compatibility` (`RE-8` Part C).
/// Under `SteamGameMode`, exposes strictly the official 2-row `Steam Play` section
/// (`tb1d2.properties.compatibility.png`) with human-readable `display_name` and
/// hides Aurora-specific diagnostic/preview/guest-layer cards. Under `AuroraDefault`,
/// preserves all existing runtime inspection and opt-in sections 100%.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CompatDisplayPlan {
    pub(super) section_heading: String,
    pub(super) select_tool_label: String,
    pub(super) selected_tool_display: String,
    pub(super) show_all_label: String,
    pub(super) show_aurora_diagnostics: bool,
    pub(super) show_guest_steamclient_block: bool,
    pub(super) show_wayland_driver_block: bool,
    pub(super) show_device_options_block: bool,
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn compat_display_plan(steam_skin: bool, snap: &GameRuntimeSnapshot) -> CompatDisplayPlan {
    let selected_tool_display = current_tool_summary(snap);
    if steam_skin {
        CompatDisplayPlan {
            section_heading: i18n::steam_loc_or("#Settings_SteamPlay_SteamPlay", "Steam Play"),
            select_tool_label: i18n::steam_loc_or(
                "#AppProperties_Compat_SelectTool",
                "Select compatibility tool",
            ),
            selected_tool_display,
            show_all_label: i18n::steam_loc_or(
                "#Settings_SteamPlay_ShowAll",
                t!("Show all compatibility tools"),
            ),
            show_aurora_diagnostics: false,
            show_guest_steamclient_block: false,
            show_wayland_driver_block: false,
            show_device_options_block: false,
        }
    } else {
        CompatDisplayPlan {
            section_heading: t!("Compatibility & Runtime").to_owned(),
            select_tool_label: t!("Compatibility tool").to_owned(),
            selected_tool_display,
            show_all_label: t!("Show all compatibility tools").to_owned(),
            show_aurora_diagnostics: true,
            show_guest_steamclient_block: true,
            show_wayland_driver_block: true,
            show_device_options_block: true,
        }
    }
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
pub(super) fn show(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    id: AppId,
    installed: &InstalledGame,
    owned: Option<&OwnedApp>,
    busy: bool,
    y: &mut f32,
    left: f32,
    width: f32,
    external_tool_picker: bool,
) {
    let s = f.s;
    let row_h = paint::row_height(58.0, s);
    let row_step = row_h + 8.0 * s;
    let snap = bp.manage.runtime.ensure_snapshot(id, installed, owned).clone();
    let steam_skin = bp.is_steam_skin();
    let plan = compat_display_plan(steam_skin, &snap);
    // Bind this displayed catalogue to its actual game/user/visit, not a new
    // same-path installation captured for the first time on activation.
    let global = client::proton_override();
    let owner = f.app.state.steam_id;
    let epoch = f.app.state.launch_epoch;
    let scope_key = Id::unique(("manage-inline-catalog", owner, epoch, id, &installed.install_dir, &installed.library,
        bp.page_focus_epoch, bp.page_since.to_bits(), &global));
    let panel = &mut bp.manage.runtime;
    if !external_tool_picker && let Some(at) = panel.probed_at
        && panel.inline_scope.as_ref().is_none_or(|(key, timed, _)| *key != scope_key || *timed != at) {
        let copy = (installed.app_id == id).then(||
            client::CloudReportSource::capture(owner, epoch, id, &installed.install_dir)).flatten();
        if panel.inline_scope.as_ref().is_none_or(|(key, _, old)| *key != scope_key || old != &copy) {
            panel.painted_choices.clear(); // retain old focused IDs solely for non-activating recovery
        }
        panel.inline_scope = Some((scope_key, at, copy));
    }
    let copy = panel.inline_scope.as_ref().filter(|(key, _, _)| *key == scope_key)
        .and_then(|(_, _, source)| source.clone());

    if !plan.show_aurora_diagnostics {
        // Official `SteamGameMode` `GameManage -> Compatibility` (`tb1d2.properties.compatibility.png`):
        // strictly 2-row `Steam Play` section (when not already rendered by `game_menus.rs`).
        // Never emit Aurora `Launch preview`, `Compatibility & Runtime` (`Detected binary` /
        // `Active runtime`), or `AURORA_ARM_GUEST_STEAMCLIENT` diagnostic blocks under `SteamGameMode`.
        if external_tool_picker {
            return;
        }
        *y += 14.0 * s;
        crate::bigpicture::steam_ui::modals::zoo::paint_zoo_section_heading(
            ui.painter(),
            left,
            y,
            width,
            &plan.section_heading,
            false,
            s,
        );
        let picker = show_tool_picker_for_arch(
            bp,
            ui,
            id,
            &snap,
            &plan.select_tool_label,
            &plan.selected_tool_display,
            busy || copy.is_none(),
            true,
            false,
            f.t.text_dim,
            HOST_NEEDS_ARM64,
            y,
            left,
            width,
            s,
            row_h,
            row_step,
            |bp, ui, row_id, rect, icon, label, value| {
                runtime_row(bp, ui, f, row_id, rect, icon, label, value)
            },
        );
        if let Some(chosen) = picker.confirmed_choice {
            if let Err(err) = confirm_tool_choice(id, installed, owned, &chosen, copy.as_ref(), global.as_deref()) {
                f.actions.push(extensions::Action::Toast(t!(
                    "Compatibility tool could not be saved: {err}",
                    err = err.to_string()
                )));
            }
            bp.compat_cache = None;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                bp.odin_display_cache = None;
                client::odin_display::forget_launch_preview(id, &installed.install_dir);
            }
            bp.manage.runtime.invalidate();
            ui.ctx().request_repaint();
        }

        if let Some(reason) = tool_remedy(&snap) {
            *y = paint::wrapped(ui.painter(), pos2(left + 4.0 * s, *y), &reason,
                w::font(16.5 * s), f.t.text_dim, width - 8.0 * s, usize::MAX).bottom() + 8.0 * s;
            if runtime_row(bp, ui, f, Id::unique(("bp-manage-compat-refresh", id)),
                Rect::from_min_size(pos2(left, *y), vec2(width, row_h)),
                icons::REFRESH, t!("Refresh compatibility tools"), "").activated && !busy
            {
                bp.compat_cache = None;
                bp.manage.runtime.invalidate();
                ui.ctx().request_repaint();
            }
            *y += row_step;
            if runtime_row(bp, ui, f, Id::unique(("bp-manage-compat", id)),
                Rect::from_min_size(pos2(left, *y), vec2(width, row_h)),
                icons::MONITOR, t!("Display & advanced compatibility"), "").activated && !busy
            {
                bp.open(Page::Compatibility(id), f.now);
            }
            *y += row_step;
        }

        let show_all_rect = Rect::from_min_size(pos2(left, *y), vec2(width, row_h));
        if crate::bigpicture::steam_ui::modals::zoo::zoo_toggle_row(
            ui,
            &mut bp.focus,
            Id::unique(("bp-manage-compat-show-all", id)),
            show_all_rect,
            ui.clip_rect().intersect(f.view),
            &plan.show_all_label,
            None,
            bp.manage.runtime.show_all_tools,
            false,
            s,
        )
        .activated
        {
            bp.manage.runtime.show_all_tools = !bp.manage.runtime.show_all_tools;
            ui.ctx().request_repaint();
        }
        *y += row_step;
        return;
    }

    *y += 14.0 * s;
    heading(ui, f, y, &plan.section_heading);

    // 1. Detected binary type + resolved effective runtime readout card (AuroraDefault only).
    let (text_primary, text_dim, text_warn, text_faint) =
        (f.t.text, f.t.text_dim, f.t.away, f.t.text_faint);
    let card_h = 84.0 * s;
    let card = Rect::from_min_size(pos2(left, *y), vec2(width, card_h));
    ui.painter().rect_filled(card, paint::radius(10.0 * s), f.t.surface);
    let inner_x = left + 18.0 * s;
    let right_x = card.right() - 18.0 * s;
    let label_w = (width * 0.36).max(160.0 * s);
    let label_w = label_w.min((width - 48.0 * s).max(1.0) * 0.48);
    let value_w = (width - label_w - 48.0 * s).max(1.0);
    paint::line(
        ui.painter(),
        pos2(inner_x, *y + 14.0 * s),
        Align2::LEFT_TOP,
        t!("Detected binary"),
        w::font_medium(18.0 * s),
        text_dim,
        label_w,
    );
    paint::line(
        ui.painter(),
        pos2(right_x, *y + 14.0 * s),
        Align2::RIGHT_TOP,
        binary_label(snap.resolution.binary),
        w::font_semibold(19.0 * s),
        text_primary,
        value_w,
    );
    let (rt_text, rt_warn) = runtime_summary(&snap.resolution.effective);
    paint::line(
        ui.painter(),
        pos2(inner_x, *y + 48.0 * s),
        Align2::LEFT_TOP,
        t!("Active runtime"),
        w::font_medium(18.0 * s),
        text_dim,
        label_w,
    );
    paint::line(
        ui.painter(),
        pos2(right_x, *y + 48.0 * s),
        Align2::RIGHT_TOP,
        &rt_text,
        w::font_semibold(18.5 * s),
        if rt_warn { text_warn } else { text_dim },
        value_w,
    );
    *y = card.bottom() + 12.0 * s;

    // 2. Per-game Compatibility Tool selector (Automatic / Proton / Wine Cellar).
    let remedy = tool_remedy(&snap);
    if let Some(text) = remedy.as_deref() {
        *y = paint::wrapped(ui.painter(), pos2(left + 4.0 * s, *y), text,
            w::font_medium(17.5 * s), text_warn, width - 8.0 * s, usize::MAX).bottom() + 8.0 * s;
    }
    // Keep recovery reachable in both skins, independently of the tool picker.
    if !snap.resolution.selected_tool_valid && snap.config.compat_tool.is_some() {
        if runtime_row(bp, ui, f, Id::unique(("bp-manage-compat-reset", id)),
            Rect::from_min_size(pos2(left, *y), vec2(width, row_h)),
            icons::REFRESH, t!("Reset to Automatic"), "").activated && !busy
        {
            match runtime_config::set_compat_tool_if_current(id, snap.config.compat_tool.as_deref(), None) {
                Ok(_) => {
                    bp.compat_cache = None;
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        bp.odin_display_cache = None;
                        client::odin_display::forget_launch_preview(id, &installed.install_dir);
                    }
                    bp.manage.runtime.invalidate();
                    ui.ctx().request_repaint();
                }
                Err(err) => {
                    f.actions.push(extensions::Action::Toast(t!("Compatibility tool could not be saved: {err}", err = err.to_string())));
                }
            }
        }
        *y += row_step;
    }
    if !external_tool_picker {
        let tool_value = current_tool_summary(&snap);
        let picker = show_tool_picker_for_arch(
            bp,
            ui,
            id,
            &snap,
            t!("Compatibility tool"),
            &tool_value,
            busy || copy.is_none(),
            false,
            remedy.is_none() && snap.has_windows_build && snap.tools.is_empty(),
            text_dim,
            HOST_NEEDS_ARM64,
            y,
            left,
            width,
            s,
            row_h,
            row_step,
            |bp, ui, row_id, rect, icon, label, value| {
                runtime_row(bp, ui, f, row_id, rect, icon, label, value)
            },
        );
        if let Some(chosen) = picker.confirmed_choice {
            if let Err(err) = confirm_tool_choice(id, installed, owned, &chosen, copy.as_ref(), global.as_deref()) {
                f.actions.push(extensions::Action::Toast(t!(
                    "Compatibility tool could not be saved: {err}",
                    err = err.to_string()
                )));
            }
            bp.compat_cache = None;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                bp.odin_display_cache = None;
                client::odin_display::forget_launch_preview(id, &installed.install_dir);
            }
            bp.manage.runtime.invalidate();
            ui.ctx().request_repaint();
        }
    }
    let inline_refresh = !external_tool_picker && bp.manage.runtime.tools_open;
    if remedy.is_some() || inline_refresh {
        let (x, w, h, step) = if inline_refresh {
            let (sub_h, _) = picker_row_metrics(s);
            (left + 20.0 * s, (width - 20.0 * s).max(1.0), sub_h, sub_h + 12.0 * s)
        } else {
            (left, width, row_h, row_step)
        };
        if runtime_row(bp, ui, f, Id::unique(("bp-manage-compat-refresh", id)),
            Rect::from_min_size(pos2(x, *y), vec2(w, h)),
            icons::REFRESH, t!("Refresh compatibility tools"), "").activated
        {
            bp.compat_cache = None;
            bp.manage.runtime.invalidate();
            ui.ctx().request_repaint();
        }
        *y += step;
    }

    // 3. Per-game opt-in toggle for Aurora's offline-verified 32/64-bit Steamworks guest layer (AuroraDefault only).
    if plan.show_guest_steamclient_block {
    let opted_in = snap.config.arm_guest_steamclient;
    let guest_state = &snap.resolution.guest_steamclient;
    let guest_icon = if guest_state.is_blocked() {
        icons::SHIELD
    } else if guest_state.is_active() {
        icons::CHECK
    } else {
        icons::PLUGS
    };
    let guest_status = guest_toggle_status(opted_in, guest_state);
    let guest_rect = Rect::from_min_size(pos2(left, *y), vec2(width, row_h));
    let guest_hit = runtime_row(
        bp,
        ui,
        f,
        Id::unique(("bp-manage-arm-guest-dll", id)),
        guest_rect,
        guest_icon,
        t!("Steamworks guest layer (ARM64 opt-in)"),
        guest_status,
    );
    if guest_hit.activated
        && !busy
        && can_toggle_guest_layer(opted_in, guest_state)
    {
        let requested = !opted_in;
        if let Some(warning) = guest_save_warning(
            runtime_config::set_arm_guest_steamclient(id, requested),
            || runtime_config::arm_guest_steamclient_opted_in(id) == requested,
        ) {
            f.actions.push(warning);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        client::odin_display::forget_launch_preview(id, &installed.install_dir);
        bp.manage.runtime.invalidate();
    }
    *y += row_step;

    // Clear safety and scope explanation for AURORA_ARM_GUEST_STEAMCLIENT.
    if let Some(notice) = guest_status_notice(guest_state) {
        *y = paint::wrapped(
            ui.painter(),
            pos2(left + 4.0 * s, *y),
            &notice,
            w::font_medium(17.5 * s),
            text_warn,
            width - 8.0 * s,
            usize::MAX,
        )
        .bottom()
            + 8.0 * s;
    }
    *y = paint::wrapped(
        ui.painter(),
        pos2(left + 4.0 * s, *y),
        t!("Opt-in per game (default Off). Uses Aurora's offline-verified 32/64-bit Steamworks compatibility layer (AURORA_ARM_GUEST_STEAMCLIENT) for compatible Windows games. Never bypasses Steam DRM or anti-cheat, and never modifies Steam's global config."),
        w::font(17.0 * s),
        text_dim,
        width - 8.0 * s,
        usize::MAX,
    )
    .bottom()
        + 10.0 * s;
    }

    // 4. Per-game opt-in toggle for Proton's native Wayland driver (PROTON_ENABLE_WAYLAND=1, AuroraDefault only).
    if plan.show_wayland_driver_block {
    let wayland_opted_in = snap.config.prefer_wayland_proton;
    let wayland_state = snap.resolution.proton_wayland;
    let wayland_icon = match wayland_state {
        ProtonWaylandState::Enabled => icons::CHECK,
        ProtonWaylandState::UnsupportedTool => icons::WARNING,
        _ => icons::MONITOR,
    };
    let wayland_status = wayland_proton_status(wayland_opted_in, wayland_state);
    let wayland_rect = Rect::from_min_size(pos2(left, *y), vec2(width, row_h));
    let wayland_hit = runtime_row(
        bp,
        ui,
        f,
        Id::unique(("bp-manage-proton-wayland", id)),
        wayland_rect,
        wayland_icon,
        t!("Proton Wayland driver (PROTON_ENABLE_WAYLAND)"),
        wayland_status,
    );
    if wayland_hit.activated
        && !busy
        && can_toggle_wayland_proton(wayland_opted_in, wayland_state)
    {
        if runtime_config::set_prefer_wayland_proton(id, !wayland_opted_in).is_err() {
            f.actions.push(extensions::Action::Toast(t!("Could not save the display preference for this game. Try again.").to_owned()));
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            bp.odin_display_cache = None;
            client::odin_display::forget_launch_preview(id, &installed.install_dir);
        }
        bp.manage.runtime.invalidate();
    }
    *y += row_step;

    if let Some(notice) = wayland_proton_notice(wayland_state) {
        *y = paint::wrapped(
            ui.painter(),
            pos2(left + 4.0 * s, *y),
            &notice,
            w::font_medium(17.5 * s),
            text_warn,
            width - 8.0 * s,
            usize::MAX,
        )
        .bottom()
            + 8.0 * s;
    }
    *y = paint::wrapped(
        ui.painter(),
        pos2(left + 4.0 * s, *y),
        t!("Opt-in per game (default Off). Enables PROTON_ENABLE_WAYLAND=1 for compatible Proton builds such as Proton 11 ARM64 while preserving Auto-HDR, game language, and Xwayland fallback."),
        w::font(17.0 * s),
        text_dim,
        width - 8.0 * s,
        usize::MAX,
    )
    .bottom()
        + 10.0 * s;
    }

    if plan.show_device_options_block {
        show_device_options(bp, ui, f, id, busy, y, left, width);
    }

    // 6. Link to Display & full Compatibility page (Wayland/Xwayland + review flow).
    if runtime_row(
        bp,
        ui,
        f,
        Id::unique(("bp-manage-compat", id)),
        Rect::from_min_size(pos2(left, *y), vec2(width, row_h)),
        icons::MONITOR,
        t!("Display & advanced compatibility"),
        "",
    )
    .activated
    {
        bp.open(Page::Compatibility(id), f.now);
    }
    *y += row_step;

    *y = paint::wrapped(
        ui.painter(),
        pos2(left + 4.0 * s, *y),
        t!("Changes are saved locally for this game only and do not modify Steam's global configuration."),
        w::font(16.5 * s),
        text_faint,
        width - 8.0 * s,
        usize::MAX,
    )
    .bottom()
        + 12.0 * s;
}

/// A preference for a library title, not a binary probe. May run before installation.
#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
pub(super) fn show_device_options(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame,
    id: AppId, busy: bool, y: &mut f32, left: f32, width: f32) {
    let s = f.s;
    let row_h = paint::row_height(58.0, s);
    let row_step = row_h + 8.0 * s;
    // 5. Per-game handheld Device Emulation Preset selector (Aurora JSON only, preserves face_layout & custom_env).
    let revision = client::preferences_revision();
    let policy = bp.manage.runtime.device_readback.as_ref().filter(|(app, rev, _)| (*app, *rev) == (id, revision))
        .map(|(_, _, readback)| readback.clone()).unwrap_or_else(|| device_emulation::effective_policy(id));
    let current_preset = policy.preset;
    let preset_label = device_preset_label(current_preset);
    if runtime_row(
        bp,
        ui,
        f,
        Id::unique(("bp-manage-device-emulation", id)),
        Rect::from_min_size(pos2(left, *y), vec2(width, row_h)),
        icons::CONTROLLER,
        t!("Device emulation preset"),
        preset_label,
    )
    .activated
    {
        bp.manage.runtime.emulation_open = !bp.manage.runtime.emulation_open;
    }
    *y += row_step;

    if bp.manage.runtime.emulation_open {
        let indent = 20.0 * s;
        let sub_w = (width - indent).max(1.0);
        let (sub_h, sub_step) = picker_row_metrics(s);
        for preset in SELECTABLE_DEVICE_PRESETS {
            let selected = current_preset == preset;
            let icon = if selected { icons::CHECK } else { icons::GEAR };
            let status = if selected { t!("Selected") } else { "" };
            if runtime_row(
                bp,
                ui,
                f,
                Id::unique(("bp-manage-device-emulation-choice", id, preset)),
                Rect::from_min_size(pos2(left + indent, *y), vec2(sub_w, sub_h)),
                icon,
                device_preset_label(preset),
                status,
            )
            .activated
                && !busy
                && !selected
            {
                change_inline_device(&mut bp.manage.runtime, ui, f, id, &policy,
                    DevicePreferenceChange::Preset(preset));
            }
            *y += sub_step;
        }
        *y += 6.0 * s;
    }

    if !bp.is_steam_skin() { return; }
    #[cfg(target_arch = "aarch64")]
    {
        use crate::bigpicture::settings::game_input;
        let value = game_input::virtual_target_row_value(id);
        if runtime_row(bp, ui, f, Id::unique(("bp-manage-virtual-target", id)),
            Rect::from_min_size(pos2(left,*y),vec2(width,row_h)), icons::CONTROLLER,
            t!("Virtual controller target"), &value).activated && !busy {
            let before = game_input::per_game_virtual_target_override(id);
            if game_input::cycle_virtual_target_with_global(id,1) == before {
                f.actions.push(extensions::Action::Toast(t!("Could not save controller settings.").into()));
            }
            ui.ctx().request_repaint();
        }
        *y += row_step;
    }
    use device_emulation::FaceButtonLayout::{Nintendo, Xbox};
    let next_face = match policy.face_layout { None => Some(Xbox), Some(Xbox) => Some(Nintendo), Some(Nintendo) => None };
    let current_face = match policy.face_layout {
        None => t!("Use controller settings"), Some(Xbox) => "Xbox (ABXY)", Some(Nintendo) => "Nintendo (BAYX)",
    };
    if runtime_row(bp, ui, f, Id::unique(("bp-manage-device-face", id)),
        Rect::from_min_size(pos2(left,*y),vec2(width,row_h)), icons::CONTROLLER,
        t!("Button label override"), current_face).activated && !busy {
        change_inline_device(&mut bp.manage.runtime, ui, f, id, &policy,
            DevicePreferenceChange::Face(next_face));
    }
    *y += row_step;
    let cache = &mut bp.manage.runtime.tweaks;
    if cache.as_ref().is_none_or(|(app, at,_)| *app != id || at.elapsed() >= PROBE_TTL) {
        *cache = Some((id,Instant::now(),client::perf_profile::read_armada_tweaks_active(Some(id))));
    }
    crate::bigpicture::steam_ui::primitives::sp_row_info(ui.painter(),
        Rect::from_min_size(pos2(left,*y),vec2(width,row_h)), t!("Armada game tweaks (read-only)"),
        if cache.as_ref().is_some_and(|(_,_,on)| *on) {t!("Active")} else {t!("No active tweak detected")},s);
    *y += row_step;
}

#[cfg(test)]
mod tests {
    use super::*;
    use client::runtime_config::{AppRuntimeConfig, RuntimeResolution, SCHEMA_VERSION};

    #[test]
    fn guest_save_failure_warns_without_claiming_an_unapplied_session_change() {
        let fail = || std::io::Result::<()>::Err(std::io::ErrorKind::PermissionDenied.into());
        assert!(matches!(guest_save_warning(fail(), || false), Some(extensions::Action::Toast(s))
            if s == t!("Settings changed or could not be saved. Go back and reopen.")));
        assert!(matches!(guest_save_warning(fail(), || true), Some(extensions::Action::Toast(s))
            if s == t!("Settings applied for this session, but failed to save to disk.")));
        assert!(guest_save_warning(Ok(()), || panic!("no readback on success")).is_none());
    }

    fn sample_tools() -> Vec<DiscoveredTool> {
        vec![
            DiscoveredTool {
                name: "proton_11-arm64".into(),
                display: "Proton 11.0 (ARM64)".into(),
                origin: CompatToolOrigin::ValveProton,
                arm64: true,
            },
            DiscoveredTool {
                name: "WC-Proton-10".into(),
                display: "Wine Cellar Proton 10".into(),
                origin: CompatToolOrigin::WineCellar,
                arm64: true,
            },
        ]
    }

    fn config_with_tool(tool: Option<&str>) -> AppRuntimeConfig {
        AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: tool.map(str::to_owned),
            arm_guest_steamclient: false,
            prefer_wayland_proton: false,
            resolution_override: None,
            apply_resolution_to_internal: false,
        }
    }

    fn snapshot_with(
        config: AppRuntimeConfig,
        tools: Vec<DiscoveredTool>,
        default_tool_display: Option<&str>,
        effective: EffectiveRuntime,
        binary: BinaryKind,
    ) -> GameRuntimeSnapshot {
        GameRuntimeSnapshot {
            config,
            tools,
            tool_registrations: Vec::new(),
            default_tool_display: default_tool_display.map(str::to_owned),
            default_tool_key: None,
            compat_catalog_observed: true,
            has_native_build: true,
            has_windows_build: true,
            resolution: RuntimeResolution {
                binary,
                effective,
                guest_steamclient: GuestSteamclientState::Off,
                proton_wayland: ProtonWaylandState::Off,
                selected_tool_valid: true,
            },
        }
    }

    #[test]
    fn w52_game_compat_inherited_reports_registry_block_without_changing_automatic() {
        use client::runtime_config::{ResolveInput, resolve_runtime};
        use CompatToolEligibilityError::{Ambiguous, IncompatibleArchitecture, InvalidName, NotInstalled};
        let fixture_tool = |name: &str, arm64| DiscoveredTool {
            name: name.to_owned(), display: name.to_owned(),
            origin: CompatToolOrigin::CustomCompatTool, arm64,
        };
        let a = fixture_tool("fixture-tool-a", true);
        let b = fixture_tool("fixture-tool-b", true);
        let x86 = fixture_tool(&a.name, false);
        let fixture = |saved: Option<&str>, global: Option<&str>, tools: Vec<DiscoveredTool>,
                       native: bool, windows: bool, forced: bool| {
            let config = config_with_tool(saved);
            let binary = if windows && (!native || forced) {
                BinaryKind::WindowsX64ViaProtonFex
            } else if native {
                BinaryKind::NativeArm64
            } else {
                BinaryKind::Unknown
            };
            let resolution = resolve_runtime(&ResolveInput {
                binary, has_native_build: native, has_windows_build: windows,
                config: &config, global_proton: global, discovered_tools: &tools,
                steam_default_tool: None, steam_forced_tool: forced, has_steam_drm: false,
                anti_cheat: None, verified_guest_pair_present: false,
            }, true);
            GameRuntimeSnapshot {
                config, tools, tool_registrations: Vec::new(), default_tool_display: None,
                default_tool_key: None, compat_catalog_observed: true,
                has_native_build: native, has_windows_build: windows, resolution,
            }
        };

        // Windows-only and the Steam-forced Windows route must both preserve
        // Automatic while an alternative admitted registration is available.
        for (native, forced) in [(false, false), (true, true)] {
            for (global, tools, expected) in [
                (a.name.as_str(), vec![b.clone()], NotInstalled),
                (a.name.as_str(), vec![a.clone(), a.clone(), b.clone()], Ambiguous),
                (a.name.as_str(), vec![x86.clone(), b.clone()], IncompatibleArchitecture),
                (client::NATIVE, vec![b.clone()], InvalidName),
            ] {
                let snap = fixture(None, Some(global), tools, native, true, forced);
                assert!(snap.resolution.selected_tool_valid);
                assert_eq!(snap.config.compat_tool, None);
                assert_eq!(current_tool_summary(&snap), t!("Automatic"));
                assert_eq!(inherited_global_tool_block(&snap, Some(global), true),
                    Some(InheritedGlobalToolBlock(expected)));
                assert!(inherited_global_tool_block(&snap, Some(&b.name), true).is_none(),
                    "a late read for the old global choice must not be applied");
            }
        }

        let pin = fixture(Some(&b.name), Some(&a.name), vec![b.clone()], false, true, false);
        assert_eq!(pin.config.compat_tool.as_deref(), Some(b.name.as_str()));
        assert_eq!(current_tool_summary(&pin), b.display);
        let stale_pin = fixture(Some(&a.name), Some(&b.name), vec![b.clone()], false, true, false);
        assert_eq!(current_tool_summary(&stale_pin), t!("Unavailable"));
        for (snap, observed) in [
            (pin, Some(a.name.as_str())),
            (stale_pin, Some(b.name.as_str())),
            (fixture(Some(client::DEFAULT_PROTON), Some(&a.name), vec![b.clone()], false, true, false), Some(a.name.as_str())),
            (fixture(None, Some(&a.name), vec![b.clone()], true, true, false), Some(a.name.as_str())),
            (fixture(None, Some(&a.name), vec![b.clone()], false, false, false), Some(a.name.as_str())),
            (fixture(None, Some(&a.name), vec![a.clone(), b.clone()], false, true, false), Some(a.name.as_str())),
            (fixture(None, None, vec![], false, true, false), Some(a.name.as_str())),
        ] {
            assert!(inherited_global_tool_block(&snap, observed, true).is_none());
        }
    }

    #[test]
    fn w52_compat_missing_detail_uses_current_registry_and_preserves_pin() {
        let name = "Fixture-tool";
        let reason = format!("The selected Proton version '{name}' is unavailable. Reconnect its library drive or select another version in Compatibility.");
        let mut snap = snapshot_with(config_with_tool(Some(name)), vec![], None,
            EffectiveRuntime::Unavailable { reason: reason.clone() }, BinaryKind::Unknown);
        snap.has_native_build = false;
        snap.resolution.selected_tool_valid = false;
        assert_eq!(compatibility_selection_note(&snap, true),
            Some(t!("The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.")));
        let mut tool = sample_tools().remove(0);
        tool.name = name.into();
        tool.arm64 = false;
        snap.tools = vec![tool.clone()];
        assert_eq!(compatibility_selection_note(&snap, true), Some(t!("Not verified for ARM64")));
        let choices = tool_choices_for_arch(false, true, None, &snap.tools, true);
        assert!(!choices.iter().any(|choice| choice.value.as_deref() == Some(name)));
        tool.arm64 = true;
        snap.tools = vec![tool.clone(), tool.clone()];
        assert_eq!(compatibility_selection_note(&snap, true), Some(t!("Ambiguous compatibility tool registration")));
        snap.tools = vec![tool];
        assert_eq!(compatibility_selection_note(&snap, true), None);
        snap.resolution.effective = EffectiveRuntime::Unavailable { reason: "The game folder or library manifest is unavailable.".into() };
        assert_eq!(compatibility_selection_note(&snap, true),
            Some(t!("Reconnect the original drive or mount the microSD card, then rescan its library in Storage before retrying.")));
        assert_eq!(snap.config.compat_tool.as_deref(), Some(name));
        snap.config.compat_tool = None;
        snap.resolution.selected_tool_valid = true;
        snap.resolution.effective = EffectiveRuntime::Unavailable { reason: "No compatible Proton installation was found. Check the library drive and installed tools.".into() };
        assert_eq!(compatibility_selection_note(&snap, true),
            Some(t!("No compatible Proton installation was found. Check the library drive and installed tools.")));
        assert_eq!(snap.config.compat_tool, None);
        for (reason, copy) in [
            ("no launch option for this system", t!("No launch option for this OS")),
            ("The selected removable library is unavailable. Reconnect the same SD card or drive, then return to the game and retry.",
                t!("The selected removable library is unavailable. Reconnect the same SD card or drive, then return to the game and retry.")),
        ] {
            snap.config.compat_tool = Some(name.into());
            snap.resolution.effective = EffectiveRuntime::Unavailable { reason: reason.into() };
            assert_eq!(compatibility_selection_note(&snap, true), Some(copy));
            assert_eq!(snap.config.compat_tool.as_deref(), Some(name));
        }
    }

    #[test]
    fn invalid_pins_offer_fallback_without_disclosing_the_path_or_rewriting_it() {
        for saved in ["/private/mount/Proton", r"D:\private\Proton", "GE\u{202e}spoof"] {
            let mut snap = snapshot_with(config_with_tool(Some(saved)), vec![], None,
                EffectiveRuntime::Unavailable { reason: String::new() }, BinaryKind::Unknown);
            snap.resolution.selected_tool_valid = false;
            let generic = t!("Saved compatibility tool unavailable. Choose Automatic or an installed tool, then refresh.");
            assert_eq!(tool_remedy(&snap).as_deref(), Some(generic));
            assert_eq!(current_tool_summary(&snap), t!("Unavailable"));
            let choices = tool_choices(false, true, None, &[]);
            let focus = tool_entry_index(&choices, Some(saved), false).unwrap();
            assert!(choices[focus].value.is_none());
            assert_eq!(snap.config.compat_tool.as_deref(), Some(saved));
        }
    }

    #[test]
    fn wave9b_tool_remedy_and_display_preference_stay_per_title() {
        use client::runtime_config::{load_from, save_to};
        let mut snap = snapshot_with(config_with_tool(None), vec![], None,
            EffectiveRuntime::NativeArm64, BinaryKind::NativeArm64);
        assert_eq!(tool_remedy(&snap), None); // Automatic native games do not need Proton.
        snap.has_native_build = false;
        let missing = tool_remedy(&snap).unwrap();
        snap.resolution.selected_tool_valid = false;
        assert_ne!(tool_remedy(&snap), Some(missing));
        snap.config.compat_tool = Some("GE-\u{7}Proton 测试".into());
        assert_eq!(tool_remedy(&snap), Some(missing_tool_message("GE-Proton 测试")));
        snap.config.compat_tool = Some(" \u{7}".into());
        assert_eq!(tool_remedy(&snap).as_deref(), Some(t!("Saved compatibility tool unavailable. Choose Automatic or an installed tool, then refresh.")));
        snap.resolution.selected_tool_valid = true;
        snap.tools = sample_tools();
        assert_eq!(tool_remedy(&snap), None);

        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config_with_tool(Some("WC-Proton-10"));
        cfg.prefer_wayland_proton = true;
        save_to(dir.path(), 10, &cfg).unwrap();
        let saved = load_from(dir.path(), 10);
        assert!(saved.prefer_wayland_proton);
        assert_eq!(saved.compat_tool.as_deref(), Some("WC-Proton-10"));
        assert!(!load_from(dir.path(), 11).prefer_wayland_proton);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        assert!(dir.path().join("app-config").join("10.json").is_file());
    }

    #[test]
    fn binary_labels_cover_arm64_fex_and_proton_targets() {
        assert_eq!(binary_label(BinaryKind::NativeArm64), t!("Native ARM64"));
        assert_eq!(binary_label(BinaryKind::LinuxX86_64ViaFex), t!("Linux x86-64 via FEX"));
        assert_eq!(binary_label(BinaryKind::WindowsX64ViaProtonFex), t!("Windows x64 via Proton + FEX"));
        assert_eq!(binary_label(BinaryKind::Unknown), t!("Not detected"));
    }

    #[test]
    fn wave21b_both_picker_paths_focus_automatic_without_changing_stale_choices() {
        let mut rows = tool_choices(true, true, Some("Proton"), &sample_tools());
        rows.swap(0, 1); // Use the semantic Automatic option, not a presumed ordinal.
        let missing = Some("removed version");
        assert_eq!(tool_entry_index(&rows, missing, false), Some(1));
        assert_eq!(tool_entry_index(&rows, missing, true), Some(1));
        assert_eq!(tool_entry_index(&rows, Some(client::NATIVE), false), Some(1));
        assert_eq!(tool_entry_index(&rows, Some(client::NATIVE), true), Some(0));
        assert_eq!(tool_entry_index(&[], missing, false), None);
    }

    #[test]
    fn tool_choices_include_auto_proton_and_wine_cellar_badge() {
        let tools = sample_tools();
        let win_only = tool_choices(false, true, Some("Proton 11.0 (ARM64)"), &tools);
        assert_eq!(win_only.len(), 4);
        assert_eq!(win_only[0].value, None);
        assert_eq!(win_only[1].value.as_deref(), Some(client::DEFAULT_PROTON));
        assert_eq!(win_only[2].value.as_deref(), Some("proton_11-arm64"));
        assert_eq!(win_only[2].badge, "");
        assert_eq!(win_only[3].value.as_deref(), Some("WC-Proton-10"));
        assert_eq!(win_only[3].badge, t!("Wine Cellar"));

        // Linux-only install hides Windows tools.
        let linux_only = tool_choices(true, false, Some("Proton 11.0 (ARM64)"), &tools);
        assert_eq!(linux_only.len(), 2);
        assert_eq!(linux_only[1].value.as_deref(), Some(client::NATIVE));
    }

    #[test]
    fn w52_resolved_default_and_named_arm_survive_shared_display_and_reordering() {
        let arm = DiscoveredTool {
            name: "fixture-arm".into(), display: "Fixture default".into(),
            origin: CompatToolOrigin::ValveProton, arm64: true,
        };
        let x86 = DiscoveredTool {
            name: "fixture-x86".into(), arm64: false, ..arm.clone()
        };
        for tools in [[arm.clone(), x86.clone()], [x86.clone(), arm.clone()]] {
            let rows = tool_choices_for_arch(false, true, Some(&arm.display), &tools, true);
            let keys = rows.iter().map(|row| row.value.as_deref()).collect::<Vec<_>>();
            assert_eq!(keys, [None, Some(client::DEFAULT_PROTON), Some("fixture-arm")]);
            assert_eq!(tool_entry_index(&rows, Some("fixture-arm"), true), Some(2));
            let inactive = unavailable_tool_rows(
                false, true, Some(&arm.display), &tools, Some("fixture-x86"), true, true,
            );
            assert_eq!(inactive.len(), 1);
            assert_eq!(inactive[0].reason, t!("Not verified for ARM64"));
        }

        // A new resolver snapshot after removal has no eligible default.
        let rows = tool_choices_for_arch(false, true, None, std::slice::from_ref(&x86), true);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].value.is_none());
        assert!(available_default_display(Some("   ")).is_none());
    }

    #[test]
    fn guest_toggle_blocks_opt_in_on_drm_and_anticheat_but_allows_turning_off() {
        assert!(can_toggle_guest_layer(false, &GuestSteamclientState::Off));
        assert!(!can_toggle_guest_layer(false, &GuestSteamclientState::BlockedDrm));
        assert!(!can_toggle_guest_layer(
            false,
            &GuestSteamclientState::BlockedAntiCheat("Easy Anti-Cheat".into()),
        ));
        assert!(!can_toggle_guest_layer(false, &GuestSteamclientState::NotApplicable));

        // Even if a game later gained DRM/anti-cheat, turning the saved flag OFF remains allowed.
        assert!(can_toggle_guest_layer(true, &GuestSteamclientState::BlockedDrm));
        assert!(can_toggle_guest_layer(
            true,
            &GuestSteamclientState::BlockedAntiCheat("BattlEye".into()),
        ));
        assert!(guest_status_notice(&GuestSteamclientState::BlockedDrm).is_some());
        assert!(
            guest_status_notice(&GuestSteamclientState::BlockedAntiCheat("VAC".into()))
                .is_some_and(|msg| msg.contains("VAC"))
        );
        assert!(guest_status_notice(&GuestSteamclientState::MissingVerifiedPair).is_some());
        assert!(guest_status_notice(&GuestSteamclientState::Off).is_none());
    }

    #[test]
    fn runtime_summary_handles_every_runtime_and_sanitizes_labels() {
        assert_eq!(
            runtime_summary(&EffectiveRuntime::NativeArm64),
            (t!("Native ARM64").to_owned(), false)
        );
        assert_eq!(
            runtime_summary(&EffectiveRuntime::LinuxViaFex { is_64bit: true }),
            (t!("Linux x86-64 via FEX").to_owned(), false)
        );
        assert_eq!(
            runtime_summary(&EffectiveRuntime::LinuxViaFex { is_64bit: false }),
            (t!("Linux x86 via FEX").to_owned(), false)
        );
        assert_eq!(
            runtime_summary(&EffectiveRuntime::LinuxScript),
            (t!("Linux script launcher").to_owned(), false)
        );

        let long = format!("Proton\x07\x1b 11 {}", "x".repeat(140));
        let (label, warn) = runtime_summary(&EffectiveRuntime::WindowsViaProton {
            tool_name: "proton_11".into(),
            tool_display: long,
            is_64bit: Some(true),
        });
        assert!(!warn);
        assert!(!label.chars().any(char::is_control));
        assert_eq!(label.chars().count(), 96);
        assert_eq!(
            runtime_summary(&EffectiveRuntime::WindowsViaProton {
                tool_name: "\x01proton_11".into(),
                tool_display: "\x02".into(),
                is_64bit: None,
            }),
            ("proton_11".to_owned(), false)
        );

        let long_name = "測".repeat(120);
        let named_reason = format!("Selected compatibility tool '{long_name}' is unavailable. Reset to Automatic or choose an installed tool.");
        let (label, warn) = runtime_summary(&EffectiveRuntime::Unavailable { reason: named_reason });
        assert!(warn);
        let capped = "測".repeat(96);
        assert_eq!(label, t!("Selected compatibility tool '{name}' is unavailable. Reset to Automatic or choose an installed tool.", name = capped));

        let (reason, warn) = runtime_summary(&EffectiveRuntime::Unavailable {
            reason: "No installed Proton".into(),
        });
        assert!(warn);
        assert!(!reason.is_empty());
    }

    #[test]
    fn malformed_missing_tool_reason_never_echoes_a_private_path() {
        for name in ["/private/tool", "bad\nname", " "] {
            let reason = format!("Selected compatibility tool '{name}' is unavailable. Reset to Automatic or choose an installed tool.");
            let (text, warn) = runtime_summary(&EffectiveRuntime::Unavailable { reason });
            assert!(warn);
            assert_eq!(text, t!("Saved compatibility tool unavailable. Choose Automatic or an installed tool, then refresh."));
        }
    }

    #[test]
    fn tool_choices_filter_reserved_duplicates_and_platformless_installs() {
        let tools = vec![
            DiscoveredTool {
                name: " custom-tool ".into(),
                display: "My\x07 Tool".into(),
                origin: CompatToolOrigin::CustomCompatTool,
                arm64: false,
            },
            DiscoveredTool {
                name: "custom-tool".into(),
                display: "Duplicate".into(),
                origin: CompatToolOrigin::ValveProton,
                arm64: true,
            },
            DiscoveredTool {
                name: client::NATIVE.into(),
                display: "Reserved".into(),
                origin: CompatToolOrigin::ValveProton,
                arm64: false,
            },
            DiscoveredTool {
                name: "@PROTON".into(),
                display: "Reserved too".into(),
                origin: CompatToolOrigin::ValveProton,
                arm64: false,
            },
            DiscoveredTool {
                name: "empty-display".into(),
                display: " \x01 ".into(),
                origin: CompatToolOrigin::WineCellar,
                arm64: true,
            },
            DiscoveredTool {
                name: "wc".into(),
                display: "Wine Cellar Proton\x07 10".into(),
                origin: CompatToolOrigin::WineCellar,
                arm64: true,
            },
        ];

        // The picker receives an already architecture-eligible resolver default,
        // not an arbitrary display string to look up in the registration list.
        // Use an actual, unique ARM64-capable registration and exercise both
        // architecture paths even when the host is Windows.
        let resolved = named_compat_tool_eligibility(&tools, "wc", true).unwrap();
        let default = Some(resolved.display.as_str());
        for both in [
            tool_choices(true, true, default, &tools),
            tool_choices_for_arch(true, true, default, &tools, false),
            tool_choices_for_arch(true, true, default, &tools, true),
        ] {
            assert_eq!(both.len(), 5);
            assert_eq!(both[0].value, None);
            assert_eq!(both[1].value.as_deref(), Some(client::NATIVE));
            assert_eq!(both[2].value.as_deref(), Some(client::DEFAULT_PROTON));
            assert_eq!(both[2].label, steam_compat_tool_display_summary(Some(client::DEFAULT_PROTON), Some("Wine Cellar Proton 10"), &[]));
            assert_eq!(both[3].value.as_deref(), Some("empty-display"));
            assert_eq!(both[3].label, t!("Unavailable"));
            assert_eq!(both[3].badge, t!("Wine Cellar"));
            assert_eq!(both[4].value.as_deref(), Some("wc"));
            assert_eq!(both[4].label, "Wine Cellar Proton 10");
            assert_eq!(both[4].badge, t!("Wine Cellar"));
        }
        let stale = unavailable_tool_rows(true, true, None, &tools, Some("CUSTOM-TOOL"), false, true);
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].label, "My Tool");
        assert_eq!(stale[0].reason, t!("Ambiguous compatibility tool registration"));

        let linux_only = tool_choices(true, false, default, &tools);
        assert_eq!(linux_only.len(), 2);
        assert_eq!(linux_only[1].value.as_deref(), Some(client::NATIVE));

        let no_builds = tool_choices(false, false, default, &tools);
        assert_eq!(no_builds.len(), 1);
        assert_eq!(no_builds[0].value, None);

        let win_only = tool_choices(false, true, None, &tools);
        assert_eq!(win_only.len(), 3);
        assert_eq!(win_only[1].value.as_deref(), Some("empty-display"));
        assert!(win_only.iter().all(|opt| opt.value.as_deref() != Some(client::DEFAULT_PROTON)));

        let no_default_label = tool_choices(true, true, None, &tools);
        assert!(no_default_label.iter().all(|opt| opt.value.as_deref() != Some(client::DEFAULT_PROTON)));
        let blank_default = tool_choices(true, true, Some(" \x01 "), &tools);
        assert!(blank_default.iter().all(|opt| opt.value.as_deref() != Some(client::DEFAULT_PROTON)));
    }

    #[test]
    fn w41_show_all_and_active_stale_are_display_only_on_arm64() {
        let arm = DiscoveredTool {
            name: "proton_11-arm64".into(), display: "Proton Native".into(),
            origin: CompatToolOrigin::ValveProton, arm64: true,
        };
        let x86 = DiscoveredTool {
            name: "proton_11".into(), display: "Proton Legacy".into(),
            origin: CompatToolOrigin::ValveProton, arm64: false,
        };
        let tools = [arm, x86];
        let actions = tool_choices_for_arch(true, true, Some("Proton Native"), &tools, true);
        assert_eq!(actions.iter().map(|row| row.value.as_deref()).collect::<Vec<_>>(),
            [None, Some(client::NATIVE), Some(client::DEFAULT_PROTON), Some("proton_11-arm64")]);
        assert!(unavailable_tool_rows(true, true, None, &tools, None, false, true).is_empty());
        for (show_all, saved) in [(true, None), (false, Some("4628710"))] {
            let rows = unavailable_tool_rows(true, true, None, &tools, saved, show_all, true);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].label, "Proton Legacy");
            assert_eq!(rows[0].reason, t!("Not verified for ARM64"));
        }
        let removed = unavailable_tool_rows(true, true, None, &[], Some("removed-tool"), false, true);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].label, "removed-tool");
        assert_eq!(removed[0].reason, t!("Unavailable"));
        assert_eq!(tool_entry_index(&actions, Some("removed-tool"), false), Some(0));
    }

    #[test]
    fn w112_compatibility_installed_removed_default_reentry_agree_with_picker() {
        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                let key = "custom-proton-key";
                let display = "Custom Proton (ARM64)";
                let tool = DiscoveredTool {
                    name: key.into(),
                    display: display.into(),
                    origin: CompatToolOrigin::CustomCompatTool,
                    arm64: true,
                };
                let mut snap = snapshot_with(
                    config_with_tool(Some(key)), vec![tool.clone()], Some(display),
                    EffectiveRuntime::NativeArm64, BinaryKind::NativeArm64,
                );
                let options = |s: &GameRuntimeSnapshot| tool_choices(
                    s.has_native_build, s.has_windows_build, s.default_tool_display.as_deref(), &s.tools,
                );
                let selected = |s: &GameRuntimeSnapshot, rows: &[ToolOption]| {
                    tool_entry_index(rows, s.config.compat_tool.as_deref(), s.resolution.selected_tool_valid).unwrap()
                };
                let rows = options(&snap);
                assert_eq!(rows[selected(&snap, &rows)].label, current_tool_summary(&snap));
                assert_eq!(current_tool_summary(&snap), display);
                snap.tools.clear();
                snap.resolution.selected_tool_valid = false;
                let rows = options(&snap);
                assert_eq!(rows[selected(&snap, &rows)].value, None);
                assert_eq!(current_tool_summary(&snap), t!("Unavailable"));
                assert_eq!(snap.config.compat_tool.as_deref(), Some(key));

                // Re-discovered metadata can be unusable even when the key exists.
                snap.resolution.selected_tool_valid = true;
                snap.tools.push(DiscoveredTool { display: " \u{7}\u{202e} ".into(), ..tool.clone() });
                let rows = options(&snap);
                let current = &rows[selected(&snap, &rows)];
                assert_eq!(current.value.as_deref(), Some(key));
                assert_eq!(current.label, current_tool_summary(&snap));
                assert_eq!(current.label, t!("Unavailable"));

                snap.tools = vec![tool];
                assert_eq!(current_tool_summary(&snap), display);
                assert_eq!(snap.config.compat_tool.as_deref(), Some(key));
                // A deliberate new Automatic/default selection is reflected in both views.
                snap.config.compat_tool = None;
                let rows = options(&snap);
                assert_eq!(current_tool_summary(&snap), rows[selected(&snap, &rows)].label);
                assert_eq!(current_tool_summary(&snap), t!("Automatic"));
                snap.config.compat_tool = Some(client::DEFAULT_PROTON.into());
                let rows = options(&snap);
                assert_eq!(current_tool_summary(&snap), rows[selected(&snap, &rows)].label);
                snap.resolution.selected_tool_valid = false;
                assert_eq!(current_tool_summary(&snap), t!("Unavailable"));
                assert_eq!(snap.config.compat_tool.as_deref(), Some(client::DEFAULT_PROTON));
                let plan = compat_display_plan(true, &snap);
                assert_eq!(plan.selected_tool_display, t!("Unavailable"));
                assert!(!plan.show_aurora_diagnostics && !plan.show_guest_steamclient_block
                    && !plan.show_wayland_driver_block && !plan.show_device_options_block);
            });
        }
    }

    #[test]
    fn current_tool_summary_resolves_sentinels_aliases_and_stale_names() {
        let tools = sample_tools();
        let snap = |tool: Option<&str>, default: Option<&str>| {
            snapshot_with(
                config_with_tool(tool),
                tools.clone(),
                default,
                EffectiveRuntime::NativeArm64,
                BinaryKind::NativeArm64,
            )
        };

        assert_eq!(current_tool_summary(&snap(None, Some("Proton 11.0 (ARM64)"))), t!("Automatic"));
        assert_eq!(
            current_tool_summary(&snap(Some(client::NATIVE), None)),
            t!("Native (Linux)")
        );
        assert_eq!(current_tool_summary(&snap(Some("@NATIVE"), None)), t!("Native (Linux)"));
        assert_eq!(
            current_tool_summary(&snap(Some("@proton"), Some("Proton 11.0 (ARM64)"))),
            steam_compat_tool_display_summary(Some(client::DEFAULT_PROTON), Some("Proton 11.0 (ARM64)"), &[])
        );
        assert_eq!(current_tool_summary(&snap(Some(client::DEFAULT_PROTON), None)), t!("Unavailable"));
        assert_eq!(current_tool_summary(&snap(Some(client::DEFAULT_PROTON), Some("  "))), t!("Unavailable"));
        assert_eq!(
            current_tool_summary(&snap(Some("PROTON11_ARM64"), None)),
            "Proton 11.0 (ARM64)"
        );
        assert_eq!(
            current_tool_summary(&snap(Some("wc-proton-10"), None)),
            "Wine Cellar Proton 10"
        );
        assert_eq!(
            current_tool_summary(&snap(Some("Removed\x07-Proton"), None)),
            t!("Unavailable")
        );
    }

    #[test]
    fn choice_matches_handles_aliases_case_and_platform_mismatches() {
        assert!(choice_matches(None, None));
        assert!(!choice_matches(Some("x"), None));
        assert!(!choice_matches(None, Some("x")));
        assert!(!choice_matches(Some("x"), Some("y")));
        assert!(choice_matches(Some("proton11_arm64"), Some("proton_11-arm64")));
        assert!(choice_matches(Some("PROTON_11_ARM64"), Some("proton-11-arm64")));
        assert!(choice_matches(Some("proton_experimental_arm64"), Some("proton-experimental-arm64")));
        assert!(choice_matches(Some("4628740"), Some("proton_11-arm64")));
        assert!(!choice_matches(Some("proton_11"), Some("proton_11-arm64")));
        assert!(!choice_matches(Some("proton_11-arm64"), Some("proton_11")));
    }

    #[test]
    fn guest_status_helpers_cover_every_state_and_clean_notices() {
        assert_eq!(guest_toggle_status(false, &GuestSteamclientState::Off), t!("Off"));
        assert_eq!(guest_toggle_status(true, &GuestSteamclientState::Off), t!("On"));
        assert_eq!(guest_toggle_status(false, &GuestSteamclientState::Active), t!("On"));
        assert_eq!(
            guest_toggle_status(false, &GuestSteamclientState::MissingVerifiedPair),
            t!("On (DLL pair not found)")
        );
        assert_eq!(
            guest_toggle_status(false, &GuestSteamclientState::BlockedDrm),
            t!("Blocked (Steam DRM)")
        );
        assert_eq!(
            guest_toggle_status(false, &GuestSteamclientState::BlockedAntiCheat("EAC".into())),
            t!("Blocked (Anti-Cheat)")
        );
        assert_eq!(
            guest_toggle_status(false, &GuestSteamclientState::NotApplicable),
            t!("Windows games only")
        );

        assert!(can_toggle_guest_layer(false, &GuestSteamclientState::Off));
        assert!(can_toggle_guest_layer(false, &GuestSteamclientState::Active));
        assert!(can_toggle_guest_layer(false, &GuestSteamclientState::MissingVerifiedPair));
        assert!(!can_toggle_guest_layer(false, &GuestSteamclientState::NotApplicable));

        assert!(guest_status_notice(&GuestSteamclientState::Active).is_none());
        assert!(guest_status_notice(&GuestSteamclientState::Off).is_none());
        assert!(guest_status_notice(&GuestSteamclientState::MissingVerifiedPair).is_some());
        let notice =
            guest_status_notice(&GuestSteamclientState::BlockedAntiCheat("EA\x07C".into())).unwrap();
        assert!(notice.contains("EAC"));
    }

    #[test]
    fn binary_labels_cover_every_detected_kind() {
        assert_eq!(binary_label(BinaryKind::LinuxX86ViaFex), t!("Linux x86 via FEX"));
        assert_eq!(binary_label(BinaryKind::WindowsX86ViaProtonFex), t!("Windows x86 via Proton + FEX"));
        assert_eq!(binary_label(BinaryKind::WindowsArm64ViaProton), t!("Windows ARM64 via Proton"));
        assert_eq!(binary_label(BinaryKind::LinuxScript), t!("Linux script launcher"));
    }

    #[test]
    fn wayland_proton_helpers_cover_every_state_and_guard_native_games() {
        assert_eq!(
            wayland_proton_status(false, ProtonWaylandState::Off),
            t!("Off (Xwayland)")
        );
        assert_eq!(
            wayland_proton_status(true, ProtonWaylandState::Off),
            t!("On (Wayland)")
        );
        assert_eq!(
            wayland_proton_status(true, ProtonWaylandState::Enabled),
            t!("On (Wayland)")
        );
        assert_eq!(
            wayland_proton_status(true, ProtonWaylandState::UnsupportedTool),
            t!("On (Xwayland fallback)")
        );
        assert_eq!(
            wayland_proton_status(false, ProtonWaylandState::NotApplicable),
            t!("Proton games only")
        );

        assert!(can_toggle_wayland_proton(false, ProtonWaylandState::Off));
        assert!(can_toggle_wayland_proton(true, ProtonWaylandState::Enabled));
        assert!(can_toggle_wayland_proton(true, ProtonWaylandState::UnsupportedTool));
        assert!(!can_toggle_wayland_proton(false, ProtonWaylandState::NotApplicable));
        // Turning a previously-enabled flag OFF stays allowed even if switched to Native.
        assert!(can_toggle_wayland_proton(true, ProtonWaylandState::NotApplicable));

        assert!(wayland_proton_notice(ProtonWaylandState::Off).is_none());
        assert!(wayland_proton_notice(ProtonWaylandState::Enabled).is_none());
        assert!(wayland_proton_notice(ProtonWaylandState::NotApplicable).is_none());
        assert!(wayland_proton_notice(ProtonWaylandState::UnsupportedTool).is_some());
    }

    #[test]
    fn device_emulation_preset_labels_and_preserving_save_do_not_clobber_fields() {
        assert_eq!(device_preset_label(DeviceEmulationPreset::NativeOdin3), t!("Native Odin 3"));
        assert_eq!(device_preset_label(DeviceEmulationPreset::SteamDeckOled), t!("Steam Deck OLED"));
        assert_eq!(device_preset_label(DeviceEmulationPreset::SteamDeckLcd), t!("Steam Deck LCD"));
        assert_eq!(
            device_preset_label(DeviceEmulationPreset::GenericLinuxHandheld),
            t!("Generic Linux handheld")
        );
        assert_eq!(device_preset_label(DeviceEmulationPreset::Custom), t!("Custom"));
        assert_eq!(SELECTABLE_DEVICE_PRESETS.len(), 4);

        // The writer publishes its process-wide cache. Exercise the real entry
        // point inside an exact child libtest with a fresh disposable profile.
        // Never redirect the parent process, or touch a real configuration.
        const CHILD: &str = "AURORA_M33A_MANAGE_DEVICE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let name = std::thread::current().name().unwrap().to_owned();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--test-threads=1", "--nocapture"]).env(CHILD, "1")
                .output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
            return;
        }
        let profile = client::store::begin_demo_preview(["--demo", "--no-local", "--no-auto-login"])
            .unwrap().unwrap();
        let path = device_emulation::store_path();
        assert_eq!(path.parent(), Some(profile.path()));
        let app = 553420;
        let policy = DeviceEmulationPolicy {
            preset: DeviceEmulationPreset::SteamDeckOled,
            face_layout: Some(device_emulation::FaceButtonLayout::Nintendo),
            custom_env: std::collections::BTreeMap::from([("FOO".to_owned(), "bar".to_owned())]),
        };
        let mut entry = serde_json::to_value(&policy).unwrap();
        entry["future"] = serde_json::json!({"keep": [1, 2]});
        let neighbor = serde_json::json!({"extra": {"opaque": true}});
        std::fs::write(&path, serde_json::to_vec(&serde_json::json!({
            "553420": entry, "17": neighbor
        })).unwrap()).unwrap();
        let mut before = policy;
        for change in [
            DevicePreferenceChange::Preset(DeviceEmulationPreset::GenericLinuxHandheld),
            DevicePreferenceChange::Face(None),
            DevicePreferenceChange::Preset(DeviceEmulationPreset::NativeOdin3),
        ] {
            let rev = client::preferences_revision();
            assert!(save_inline_device_preference(app, &before, change).unwrap());
            assert_eq!(client::preferences_revision(), rev + 1);
            let saved = device_emulation::read_device_preference_at(&path, app).unwrap();
            let mut expected = before.clone();
            match change {
                DevicePreferenceChange::Preset(p) => expected.preset = p,
                DevicePreferenceChange::Face(face) => expected.face_layout = face,
            }
            assert_eq!(saved, expected);
            assert_eq!(device_emulation::effective_policy(app), saved);
            let bytes = std::fs::read(&path).unwrap();
            let actual: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(actual["553420"]["future"], entry["future"]);
            assert_eq!(actual["17"], neighbor);
            assert_eq!(save_inline_device_preference(app, &before, change).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock);
            assert!(!save_inline_device_preference(app, &saved, change).unwrap());
            assert_eq!(client::preferences_revision(), rev + 1);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            before = saved;
        }
    }

    #[test]
    fn re8_steam_skin_uses_display_name_and_hides_aurora_diagnostics_while_aurora_default_keeps_them() {
        let tools = vec![
            DiscoveredTool {
                name: "proton-cachyos-11.0-arm64".into(),
                display: "Proton 11.0 CachyOS (ARM64)".into(),
                origin: CompatToolOrigin::CustomCompatTool,
                arm64: true,
            },
            DiscoveredTool {
                name: "GE-Proton11-7-aarch64".into(),
                display: "GE-Proton11-7-aarch64".into(),
                origin: CompatToolOrigin::WineCellar,
                arm64: true,
            },
        ];
        let snap = snapshot_with(
            config_with_tool(Some("proton-cachyos-11.0-arm64")),
            tools.clone(),
            Some("Proton Stable"),
            EffectiveRuntime::WindowsViaProton {
                tool_name: "proton-cachyos-11.0-arm64".into(),
                tool_display: "Proton 11.0 CachyOS (ARM64)".into(),
                is_64bit: Some(true),
            },
            BinaryKind::WindowsX64ViaProtonFex,
        );

        // SteamGameMode: official 2-row Steam Play with display_name (never raw slug) and zero Aurora debug cards.
        let steam_plan = compat_display_plan(true, &snap);
        assert_eq!(steam_plan.section_heading, i18n::steam_loc_or("#Settings_SteamPlay_SteamPlay", "Steam Play"));
        assert_eq!(
            steam_plan.select_tool_label,
            i18n::steam_loc_or("#AppProperties_Compat_SelectTool", "Select compatibility tool")
        );
        assert_eq!(
            steam_plan.show_all_label,
            i18n::steam_loc_or("#Settings_SteamPlay_ShowAll", t!("Show all compatibility tools"))
        );
        assert_eq!(steam_plan.selected_tool_display, "Proton 11.0 CachyOS (ARM64)");
        assert!(!steam_plan.selected_tool_display.contains("proton-cachyos-11.0-arm64"));
        assert!(!steam_plan.show_aurora_diagnostics);
        assert!(!steam_plan.show_guest_steamclient_block);
        assert!(!steam_plan.show_wayland_driver_block);
        assert!(!steam_plan.show_device_options_block);

        // AuroraDefault: preserves all diagnostic / AURORA_ARM_GUEST_STEAMCLIENT / Wayland / device sections.
        let aurora_plan = compat_display_plan(false, &snap);
        assert_eq!(aurora_plan.section_heading, t!("Compatibility & Runtime"));
        assert_eq!(aurora_plan.selected_tool_display, "Proton 11.0 CachyOS (ARM64)");
        assert!(aurora_plan.show_aurora_diagnostics);
        assert!(aurora_plan.show_guest_steamclient_block);
        assert!(aurora_plan.show_wayland_driver_block);
        assert!(aurora_plan.show_device_options_block);

        // Automatic & GE-Proton display resolution.
        let auto_snap = snapshot_with(
            config_with_tool(None),
            tools.clone(),
            Some("Proton Stable"),
            EffectiveRuntime::NativeArm64,
            BinaryKind::NativeArm64,
        );
        assert_eq!(compat_display_plan(true, &auto_snap).selected_tool_display, t!("Automatic"));
        let ge_snap = snapshot_with(
            config_with_tool(Some("GE-Proton11-7-aarch64")),
            tools,
            None,
            EffectiveRuntime::WindowsViaProton {
                tool_name: "GE-Proton11-7-aarch64".into(),
                tool_display: "GE-Proton11-7-aarch64".into(),
                is_64bit: Some(true),
            },
            BinaryKind::WindowsX64ViaProtonFex,
        );
        assert_eq!(compat_display_plan(true, &ge_snap).selected_tool_display, "GE-Proton11-7-aarch64");
    }

    fn headless_render_row(
        bp: &mut BigPicture,
        ui: &Ui,
        view: Rect,
        s: f32,
        row_id: Id,
        rect: Rect,
        icon: &str,
        label: &str,
        value: &str,
    ) -> crate::bigpicture::focus::Hit {
        if bp.is_steam_skin() {
            let selected = value == t!("Selected") || value.ends_with(t!("Selected"));
            crate::bigpicture::steam_ui::modals::zoo::zoo_action_row(
                ui,
                &mut bp.focus,
                row_id,
                rect,
                ui.clip_rect().intersect(view),
                Some(icon),
                label,
                value,
                selected,
                false,
                s,
            )
        } else {
            bp.focus.item(
                ui,
                row_id,
                rect,
                ui.clip_rect().intersect(view),
                crate::bigpicture::focus::Place::Page,
            )
        }
    }

    // Inert, incomplete headers and a local manifest exercise the real registry
    // parser without launching a tool or reading any installed catalog.
    fn picker_candidate(
        root: &std::path::Path, folder: &str, name: &str, label: &str, command: &str, machine: u16,
    ) -> local::compat::CompatTool {
        let dir = root.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let mut h = [0_u8; 120];
        h[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        h[16..18].copy_from_slice(&3u16.to_le_bytes());
        h[18..20].copy_from_slice(&machine.to_le_bytes());
        h[20..24].copy_from_slice(&1u32.to_le_bytes());
        h[32..40].copy_from_slice(&64u64.to_le_bytes());
        h[52..54].copy_from_slice(&64u16.to_le_bytes());
        h[54..56].copy_from_slice(&56u16.to_le_bytes());
        h[56..58].copy_from_slice(&1u16.to_le_bytes());
        std::fs::write(dir.join(command), h).unwrap();
        std::fs::write(dir.join("toolmanifest.vdf"),
            format!(r#""manifest" {{ "commandline" "{command} %verb%" }}"#)).unwrap();
        local::compat::CompatTool { name: name.into(), display: label.into(), dir,
            app_id: None, runtime_app: None }
    }

    #[test]
    fn m35g_properties_visible_tool_survives_hidden_peer_but_not_replacement_or_missing_runtime() {
        use super::super::{Gap5Catalog, Gap5Tools, Gap5Work, gap5_project_tool_labels, gap5_registered_choices};
        use client::runtime_config::inline_picker_fixture::{catalog, compare_and_set};
        const KEY: &str = "m35g-visible";
        const PEER: &str = "m35g-hidden";
        const TITLE: &str = "Same display";
        const RUNTIME: AppId = 702;
        let tmp = tempfile::tempdir().unwrap();
        let tool = |folder: &str| {
            let mut row = picker_candidate(tmp.path(), folder, KEY, TITLE, "entry", 183);
            row.runtime_app = Some(RUNTIME);
            row
        };
        let peer = picker_candidate(tmp.path(), "wine-cellar/peer", PEER, TITLE, "entry", 183);
        let make = |rows| {
            let (tools, registrations) = catalog(rows);
            let mut snap = snapshot_with(config_with_tool(None), tools, None,
                EffectiveRuntime::NativeArm64, BinaryKind::WindowsX64ViaProtonFex);
            snap.tool_registrations = registrations;
            snap
        };
        let sheet = |snap: &GameRuntimeSnapshot, show_all| {
            let choices = tool_choices_for_arch(false, true, None, &snap.tools, true);
            let (visible, registrations) = gap5_registered_choices(
                choices, &snap.tool_registrations, None, show_all, false,
            );
            Gap5Tools {
                owner: 7, id: 42, path: Some("fixture/game".into()), current: None,
                properties_generation: 9, initial_index: 0, armed: true,
                options: gap5_project_tool_labels(visible), registrations,
                catalog: Gap5Catalog { windows: true, observed: snap.compat_catalog_observed,
                    show_all, ..Gap5Catalog::default() },
            }
        };
        let first = tool("first");
        let original = make(vec![first.clone()]);
        let live = make(vec![first, peer.clone()]);
        let changed = make(vec![tool("replaced"), peer.clone()]);
        let removed = make(vec![peer]);
        let shown = sheet(&original, false);
        let arrived = sheet(&live, false);
        let wide = sheet(&live, true);
        let key = Some(KEY);
        assert_eq!(shown.options, arrived.options);
        assert!(shown.selection_still_eligible(&arrived, key));
        assert!(arrived.selection_still_eligible(&shown, key));
        assert!(!shown.selection_still_eligible(&wide, key));
        assert!(arrived.registration(Some(PEER)).is_none());
        assert!(wide.registration(Some(PEER)).is_some());
        let replaced = sheet(&changed, false);
        assert!(shown.same_visible_selection(&replaced, key));
        assert!(!shown.selection_still_eligible(&replaced, key));
        assert!(!shown.selection_still_eligible(&sheet(&removed, false), key));

        // This dependency is checked independently of the registration stamp.
        let idle = |_: AppId| (None, false, false);
        assert_eq!(arrived.dependency_work(key, idle), Gap5Work::Idle);
        let mut missing = sheet(&live, false);
        missing.catalog.missing_runtime_entries.insert(RUNTIME + 1);
        assert!(!missing.dependency_work(key, idle).blocks_choice());
        missing.catalog.missing_runtime_entries.insert(RUNTIME);
        assert!(shown.selection_still_eligible(&missing, key));
        assert_eq!(missing.dependency_work(key, idle), Gap5Work::MissingRuntime);
        assert!(missing.dependency_work(key, idle).blocks_choice());

        let stamp = shown.registration(key);
        let mut stored = None;
        for (snapshot, current_scope) in [(&changed, true), (&removed, true), (&live, false)] {
            assert!(compare_and_set(&mut stored, None, key, stamp, snapshot, true, current_scope).is_err());
            assert_eq!(stored, None);
        }
        compare_and_set(&mut stored, None, key, stamp, &live, true, true).unwrap();
        assert_eq!(stored.as_deref(), key);
        assert!(compare_and_set(&mut stored, None, key, stamp, &live, true, true).is_err());
        assert_eq!(stored.as_deref(), key);
    }

    #[test]
    fn w53_inline_registration_replacement_retires_old_a_and_touch_before_checked_save() {
        use client::runtime_config::inline_picker_fixture::{catalog, compare_and_set};
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use egui::{Event, Modifiers, PointerButton};
        const APP: AppId = 553420;
        const KEY: &str = "m33a-fixture";
        const PEER: &str = "m33a-peer";
        const LABEL: &str = "Synthetic shared title";

        // Read-only evidence in a temporary directory. These incomplete ELF
        // fixtures are never launched. Do not enumerate any installed tools.
        let tmp = tempfile::tempdir().unwrap();
        let candidate = |folder: &str, name: &str, label: &str, command: &str, machine: u16| {
            picker_candidate(tmp.path(), folder, name, label, command, machine)
        };
        let peer = candidate("peer", PEER, LABEL, "entry", 183);
        let make = |mut candidates: Vec<local::compat::CompatTool>, default: &str| {
            candidates.push(peer.clone());
            let (tools, registrations) = catalog(candidates);
            let display = tools.iter().find(|d| d.name == default).map(|d| d.display.clone());
            let mut snap = snapshot_with(config_with_tool(Some("old-absent-pin")), tools,
                display.as_deref(), EffectiveRuntime::NativeArm64, BinaryKind::WindowsX64ViaProtonFex);
            snap.tool_registrations = registrations;
            snap.default_tool_key = Some(default.into());
            snap
        };
        let a = make(vec![candidate("a", KEY, LABEL, "entry", 183)], KEY);
        let b = make(vec![candidate("b", KEY, LABEL, "entry", 183)], KEY);
        let c = make(vec![candidate("b", KEY, LABEL, "other-entry", 183)], KEY);
        let renamed = make(vec![candidate("b", KEY, "Renamed display", "other-entry", 183)], KEY);
        let mut reordered = renamed.clone();
        reordered.tools.reverse();
        let removed = make(vec![], PEER);
        let ambiguous = make(vec![candidate("a", KEY, LABEL, "entry", 183),
            candidate("b", KEY, LABEL, "other-entry", 183)], PEER);
        let incompatible = make(vec![candidate("x86", KEY, LABEL, "entry", 62)], PEER);
        let mut rebound = b.clone();
        rebound.default_tool_key = Some(PEER.into());

        fn frame(ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
            bp: &mut BigPicture, snap: &GameRuntimeSnapshot, s: f32, press: bool,
            events: Vec<Event>) -> PickerRenderReport {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 900.0));
            let mut report = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events,
                ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, press);
                let mut y = 32.0;
                let steam = bp.is_steam_skin();
                let h = paint::row_height(58.0, s);
                report = Some(show_tool_picker_for_arch(bp, ui, APP, snap, "Tool", "",
                    false, steam, false, ui.visuals().weak_text_color(), true,
                    &mut y, 24.0, 680.0, s, h, h + 6.0,
                    |bp, ui, id, rect, icon, label, status|
                        headless_render_row(bp, ui, screen, s, id, rect, icon, label, status)));
                bp.focus.end(&[tool_opener_id(APP)], tool_opener_id(APP));
            });
            textures.finish(&mut out);
            report.expect("actual picker frame")
        }
        let edge = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        for (from, to, key, same_owner, selectable) in [
            (&a, &b, KEY, false, true),   // same key and label, different directory
            (&b, &c, KEY, false, true),   // same directory and key, different command
            (&c, &renamed, KEY, true, true), (&renamed, &reordered, KEY, true, true),
            (&b, &removed, KEY, false, false), (&b, &ambiguous, KEY, false, false),
            (&b, &incompatible, KEY, false, false), (&a, &b, client::DEFAULT_PROTON, false, true),
            (&b, &rebound, client::DEFAULT_PROTON, false, true), // same label, new resolved key
        ] {
            for (touch, skin, s) in [(false, ActiveSkin::AuroraDefault, 1.0_f32),
                (true, ActiveSkin::SteamGameMode, 1.42_f32)] {
                let ctx = egui::Context::default();
                let mut tex = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.skin.set_skin(skin);
                bp.sync_skin_with_ctx(&ctx);
                bp.focus.current = Some(tool_opener_id(APP));
                let first = frame(&ctx, &mut tex, &mut bp, from, s, true, vec![]);
                assert!(bp.manage.runtime.tools_open && first.confirmed_choice.is_none());
                let target = |r: &PickerRenderReport| r.choice_rects.iter()
                    .find(|(k, _)| k.as_deref() == Some(key)).map(|(_, rect)| rect.center());
                let at = target(&first).expect("original selectable row");
                let old = bp.manage.runtime.choice_id(Some(key)).unwrap();
                bp.focus.current = Some(old);
                if touch {
                    let down = frame(&ctx, &mut tex, &mut bp, from, s, false,
                        vec![Event::PointerMoved(at), edge(at, true)]);
                    assert!(down.confirmed_choice.is_none());
                }
                let changed = frame(&ctx, &mut tex, &mut bp, to, s, !touch, vec![]);
                assert!(changed.confirmed_choice.is_none(), "old A cannot activate a replacement");
                assert_ne!(bp.manage.runtime.choice_id(Some(key)), Some(old));
                if !touch {
                    let anchor = if same_owner {Some(key)} else {None};
                    assert_eq!(bp.focus.current, bp.manage.runtime.choice_id(anchor));
                } else {
                    let held = frame(&ctx, &mut tex, &mut bp, to, s, false, vec![]);
                    assert!(held.confirmed_choice.is_none());
                    let up = frame(&ctx, &mut tex, &mut bp, to, s, false, vec![edge(at, false)]);
                    assert!(up.confirmed_choice.is_none(), "held contact outlived the old row");
                }
                assert_eq!(to.config.compat_tool, from.config.compat_tool);
                if !selectable {
                    assert!(target(&changed).is_none(), "ineligible row is not selectable");
                    continue;
                }
                let point = target(&changed).unwrap();
                let fresh = if touch {
                    let down = frame(&ctx, &mut tex, &mut bp, to, s, false,
                        vec![Event::PointerMoved(point), edge(point, true)]);
                    assert!(down.confirmed_choice.is_none());
                    frame(&ctx, &mut tex, &mut bp, to, s, false, vec![edge(point, false)])
                } else {
                    bp.focus.current = bp.manage.runtime.choice_id(Some(key));
                    frame(&ctx, &mut tex, &mut bp, to, s, true, vec![])
                };
                let shown = fresh.confirmed_choice.expect("fresh independent activation");
                assert_eq!(shown.key.as_deref(), Some(key));
                let mut stored = from.config.compat_tool.clone();
                let mut saves = 0;
                let mut save = |preview: &GameRuntimeSnapshot, live: &GameRuntimeSnapshot, scope: bool| {
                    shown.commit_if_current(preview, true, |row| {
                        let allowed = scope && row.accepts_catalog(&live.tools, &live.tool_registrations,
                            live.default_tool_key.as_deref(), live.default_tool_display.as_deref(),
                            live.compat_catalog_observed, true);
                        compare_and_set(&mut stored, row.expected.as_deref(), row.key.as_deref(),
                            row.registration.as_ref(), live, true, allowed)?;
                        saves += 1;
                        Ok(())
                    })
                };
                assert!(save(to, to, false).is_err(), "scope changed just before CAS");
                // A changed name must be rejected even if the same registration
                // survived. A pure reorder has already retired the input id.
                if !same_owner || from.tools.iter().find(|d| d.name == key) != to.tools.iter().find(|d| d.name == key) {
                    assert!(save(from, to, true).is_err(), "stale displayed row");
                    assert!(save(to, from, true).is_err(), "late change inside checked edit");
                }
                save(to, to, true).unwrap();
                assert!(save(to, to, true).is_err(), "the old expected pin cannot be replayed");
                assert_eq!(saves, 1);
                assert_eq!(stored.as_deref(), Some(key));
            }
        }
    }

    #[test]
    fn w53_picker_reload_vanished_choice_restores_focus_without_mutating_pin() {
        use crate::bigpicture::focus::Place;
        use crate::bigpicture::steam_skin_switch::ActiveSkin;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let app: AppId = 553420;
        let top_id = Id::unique(("bp-manage-fav", app));
        let tab_id = Id::unique("tab-library");
        let opener_id = tool_opener_id(app);
        let show_all_id = Id::unique(("bp-manage-compat-show-all", app));

        for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
            let steam_skin = skin == ActiveSkin::SteamGameMode;
            for lang in i18n::Lang::ALL {
                crate::builtin::with_language(lang, || {
                    for s in [1.0_f32, 1.25, 1.42, 1.5] {
                        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 900.0));
                        let view = Rect::from_min_size(pos2(24.0, 48.0), vec2(960.0, 820.0));
                        let mut bp = BigPicture::default();
                        bp.skin.set_skin(skin);
                        bp.sync_skin_with_ctx(&ctx);
                        bp.focus.current = Some(opener_id);

                        let row_h = paint::row_height(58.0, s);
                        let row_step = row_h + 8.0 * s;
                        let mut snap = snapshot_with(
                            config_with_tool(Some("WC-Proton-10")),
                            sample_tools(),
                            Some("Proton 11.0 (ARM64)"),
                            EffectiveRuntime::WindowsViaProton {
                                tool_name: "WC-Proton-10".into(),
                                tool_display: "Wine Cellar Proton 10".into(),
                                is_64bit: Some(true),
                            },
                            BinaryKind::WindowsX64ViaProtonFex,
                        );
                        let plan = compat_display_plan(steam_skin, &snap);

                        // Frame 1: open picker via press on opener; focus moves to saved valid choice without activating it.
                        let mut out = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                            |ui| {
                                bp.focus.begin(ui, None, true);
                                bp.focus.item(ui, top_id, Rect::from_min_size(pos2(24.0, 48.0), vec2(600.0, row_h)), view, Place::Page);
                                let mut y = 120.0;
                                let report = show_tool_picker_for_arch(
                                    &mut bp, ui, app, &snap, &plan.select_tool_label, &plan.selected_tool_display,
                                    false, steam_skin, false, ui.visuals().weak_text_color(), true,
                                    &mut y, 24.0, 600.0, s, row_h, row_step,
                                    |bp, ui, row_id, rect, icon, label, value| {
                                        headless_render_row(bp, ui, view, s, row_id, rect, icon, label, value)
                                    },
                                );
                                assert!(bp.manage.runtime.tools_open);
                                assert!(report.confirmed_choice.is_none());
                                bp.focus.end(&[top_id], tab_id);
                                assert_eq!(bp.focus.current, bp.manage.runtime.choice_id(Some("WC-Proton-10")));
                            },
                        );
                        textures.finish(&mut out);
                        let requested = out.viewport_output.values().any(|vp| vp.repaint_delay == std::time::Duration::ZERO);
                        assert!(requested, "opening picker must request repaint");

                        // Frame 2: reload removes WC-Proton-10 while focus is on it (even with a same-frame press).
                        // Focus must fall back to Automatic, never top_id, without mutating saved pin or activating Automatic.
                        bp.manage.runtime.invalidate();
                        snap.tools.retain(|t| t.name != "WC-Proton-10");
                        snap.resolution.selected_tool_valid = false;
                        let mut out = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                            |ui| {
                                bp.focus.begin(ui, None, true);
                                bp.focus.item(ui, top_id, Rect::from_min_size(pos2(24.0, 48.0), vec2(600.0, row_h)), view, Place::Page);
                                let mut y = 120.0;
                                let report = show_tool_picker_for_arch(
                                    &mut bp, ui, app, &snap, &plan.select_tool_label, &plan.selected_tool_display,
                                    false, steam_skin, false, ui.visuals().weak_text_color(), true,
                                    &mut y, 24.0, 600.0, s, row_h, row_step,
                                    |bp, ui, row_id, rect, icon, label, value| {
                                        headless_render_row(bp, ui, view, s, row_id, rect, icon, label, value)
                                    },
                                );
                                assert!(report.confirmed_choice.is_none(), "vanished-choice redirect must not activate Automatic");
                                bp.focus.end(&[top_id], tab_id);
                                assert_eq!(bp.focus.current, bp.manage.runtime.choice_id(None));
                                assert_eq!(snap.config.compat_tool.as_deref(), Some("WC-Proton-10"));
                            },
                        );
                        textures.finish(&mut out);
                        let requested = out.viewport_output.values().any(|vp| vp.repaint_delay == std::time::Duration::ZERO);
                        assert!(requested, "vanished choice focus restore must request repaint");

                        // Frame 3: SteamGameMode turning Show all OFF hides focused Wine Cellar choice -> falls back to Automatic.
                        if steam_skin {
                            snap.tools = sample_tools();
                            snap.config.compat_tool = None;
                            snap.resolution.selected_tool_valid = true;
                            bp.manage.runtime.show_all_tools = true;
                            let mut out = ctx.run_ui(
                                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                                |ui| {
                                    bp.focus.begin(ui, None, false);
                                    bp.focus.item(ui, top_id, Rect::from_min_size(pos2(24.0, 48.0), vec2(600.0, row_h)), view, Place::Page);
                                    let mut y = 120.0;
                                    let _ = show_tool_picker_for_arch(
                                        &mut bp, ui, app, &snap, &plan.select_tool_label, &plan.selected_tool_display,
                                        false, true, false, ui.visuals().weak_text_color(), true,
                                        &mut y, 24.0, 600.0, s, row_h, row_step,
                                        |bp, ui, row_id, rect, icon, label, value| {
                                            headless_render_row(bp, ui, view, s, row_id, rect, icon, label, value)
                                        },
                                    );
                                    // Reinstalled rows start a fresh identity. Focus it independently
                                    // before filtering it away in the next frame.
                                    bp.focus.current = bp.manage.runtime.choice_id(Some("WC-Proton-10"));
                                    assert!(bp.focus.current.is_some());
                                    bp.focus.end(&[top_id], tab_id);
                                    assert_eq!(bp.focus.current, bp.manage.runtime.choice_id(Some("WC-Proton-10")));
                                },
                            );
                            textures.finish(&mut out);

                            bp.manage.runtime.show_all_tools = false;
                            let mut out = ctx.run_ui(
                                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                                |ui| {
                                    bp.focus.begin(ui, None, false);
                                    bp.focus.item(ui, top_id, Rect::from_min_size(pos2(24.0, 48.0), vec2(600.0, row_h)), view, Place::Page);
                                    let mut y = 120.0;
                                    let _ = show_tool_picker_for_arch(
                                        &mut bp, ui, app, &snap, &plan.select_tool_label, &plan.selected_tool_display,
                                        false, true, false, ui.visuals().weak_text_color(), true,
                                        &mut y, 24.0, 600.0, s, row_h, row_step,
                                        |bp, ui, row_id, rect, icon, label, value| {
                                            headless_render_row(bp, ui, view, s, row_id, rect, icon, label, value)
                                        },
                                    );
                                    bp.focus.end(&[top_id], tab_id);
                                    assert_eq!(bp.focus.current, bp.manage.runtime.choice_id(None));
                                },
                            );
                            textures.finish(&mut out);
                        }

                        // Frame 4: non-choice focus (e.g. Show all) is never stolen when choices shrink,
                        // and empty choice list falls back to bp-manage-compat-tool.
                        bp.focus.current = Some(show_all_id);
                        let mut out = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                            |ui| {
                                bp.focus.begin(ui, None, false);
                                reconcile_picker_focus(
                                    &mut bp.manage.runtime, &mut bp.focus, ui.ctx(), app,
                                    &[], None, false, false,
                                );
                                assert_eq!(bp.focus.current, Some(show_all_id));
                                let wc_id = Id::unique(("retired-fixture-choice", app));
                                bp.manage.runtime.known_choice_ids = Some((app, vec![wc_id]));
                                bp.focus.current = Some(wc_id);
                                reconcile_picker_focus(
                                    &mut bp.manage.runtime, &mut bp.focus, ui.ctx(), app,
                                    &[], None, false, false,
                                );
                                assert_eq!(bp.focus.current, Some(opener_id));
                            },
                        );
                        textures.finish(&mut out);
                    }
                });
            }
        }
    }

    #[test]
    fn w53_picker_toggle_open_close_reanchors_focus_and_requests_repaint() {
        use crate::bigpicture::focus::Place;
        use crate::bigpicture::steam_skin_switch::ActiveSkin;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let app: AppId = 730;
        let top_id = Id::unique(("bp-manage-fav", app));
        let tab_id = Id::unique("tab-library");
        let opener_id = tool_opener_id(app);

        for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
            let steam_skin = skin == ActiveSkin::SteamGameMode;
            for s in [0.75_f32, 1.0, 1.25, 1.42, 1.5] {
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 900.0));
                let view = Rect::from_min_size(pos2(24.0, 48.0), vec2(960.0, 820.0));
                let mut bp = BigPicture::default();
                bp.skin.set_skin(skin);
                bp.sync_skin_with_ctx(&ctx);
                bp.focus.current = Some(opener_id);

                let row_h = paint::row_height(58.0, s);
                let row_step = row_h + 8.0 * s;
                let snap = snapshot_with(
                    config_with_tool(Some("proton_11-arm64")),
                    sample_tools(),
                    Some("Proton 11.0 (ARM64)"),
                    EffectiveRuntime::WindowsViaProton {
                        tool_name: "proton_11-arm64".into(),
                        tool_display: "Proton 11.0 (ARM64)".into(),
                        is_64bit: Some(true),
                    },
                    BinaryKind::WindowsX64ViaProtonFex,
                );
                let plan = compat_display_plan(steam_skin, &snap);

                let mut retired_choice = None;
                for cycle in 0..3 {
                    // A repainted closed page can already hold a fresh-in-time
                    // catalogue from before an install, including after Back.
                    bp.manage.runtime.probed_at = Some(Instant::now());
                    let mut out = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| {
                            bp.focus.begin(ui, None, true);
                            bp.focus.item(ui, top_id, Rect::from_min_size(pos2(24.0, 48.0), vec2(600.0, row_h)), view, Place::Page);
                            let mut y = 120.0;
                            let report = show_tool_picker_for_arch(
                                &mut bp, ui, app, &snap, &plan.select_tool_label, &plan.selected_tool_display,
                                false, steam_skin, false, ui.visuals().weak_text_color(), true,
                                &mut y, 24.0, 600.0, s, row_h, row_step,
                                |bp, ui, row_id, rect, icon, label, value| {
                                    headless_render_row(bp, ui, view, s, row_id, rect, icon, label, value)
                                },
                            );
                            assert!(bp.manage.runtime.tools_open);
                            assert!(bp.manage.runtime.probed_at.is_none(),
                                "an explicit open must schedule a fresh tool catalogue");
                            assert!(report.confirmed_choice.is_none());
                            assert!(report.opener_rect.height() >= paint::MIN_HIT_TARGET_PX);
                            for (_, rect) in &report.choice_rects {
                                assert!(rect.height() >= paint::MIN_HIT_TARGET_PX);
                            }
                            bp.focus.end(&[top_id], tab_id);
                            assert_eq!(bp.focus.current, bp.manage.runtime.choice_id(Some("proton_11-arm64")));
                        },
                    );
                    textures.finish(&mut out);
                    assert!(out.viewport_output.values().any(|vp| vp.repaint_delay == std::time::Duration::ZERO));

                    let current_choice = bp.manage.runtime.choice_id(Some("proton_11-arm64")).unwrap();
                    assert_ne!(Some(current_choice), retired_choice);
                    if cycle == 0 {
                        retired_choice = Some(current_choice);
                        // The Back route retires the current input IDs. The next
                        // catalogue can contain the same labels without reviving them.
                        #[cfg(target_os = "linux")]
                        {
                            bp.manage.app_id = Some(app);
                            assert!(bp.manage.cancel_inline_confirm(&mut bp.focus));
                        }
                        #[cfg(not(target_os = "linux"))]
                        {
                            assert!(bp.manage.runtime.dismiss_tools());
                            bp.focus.redirect_direction(opener_id);
                        }
                        assert!(bp.manage.runtime.painted_choices.is_empty());
                        assert!(bp.manage.runtime.known_choice_ids.is_none());
                        assert_eq!(bp.focus.current, Some(opener_id));
                        continue;
                    }

                    // Close cycle: activate opener again -> closes, anchors focus to opener_id, requests repaint.
                    bp.focus.current = Some(opener_id);
                    let mut out = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| {
                            bp.focus.begin(ui, None, true);
                            bp.focus.item(ui, top_id, Rect::from_min_size(pos2(24.0, 48.0), vec2(600.0, row_h)), view, Place::Page);
                            let mut y = 120.0;
                            let report = show_tool_picker_for_arch(
                                &mut bp, ui, app, &snap, &plan.select_tool_label, &plan.selected_tool_display,
                                false, steam_skin, false, ui.visuals().weak_text_color(), true,
                                &mut y, 24.0, 600.0, s, row_h, row_step,
                                |bp, ui, row_id, rect, icon, label, value| {
                                    headless_render_row(bp, ui, view, s, row_id, rect, icon, label, value)
                                },
                            );
                            assert!(!bp.manage.runtime.tools_open);
                            assert!(bp.manage.runtime.known_choice_ids.is_none());
                            assert!(report.choice_rects.is_empty());
                            bp.focus.end(&[top_id], tab_id);
                            assert_eq!(bp.focus.current, Some(opener_id));
                        },
                    );
                    textures.finish(&mut out);
                    assert!(out.viewport_output.values().any(|vp| vp.repaint_delay == std::time::Duration::ZERO));
                }
            }
        }
    }

    #[test]
    fn m46q_long_unavailable_tool_keeps_reason_visible() {
        for (width, scale) in [(220.0, 1.0), (220.0, 1.42), (220.0, 1.5)] {
            let ctx = egui::Context::default();
            let mut y = 10.0;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(500.0, 500.0))),
                ..Default::default()
            }, |ui| {
                let layouts = paint_unavailable_tool_rows(ui, 12.0, &mut y, width,
                    52.0 * scale, 58.0 * scale, scale,
                    vec![
                        UnavailableToolRow { label: format!("Tool {}", "WideRuntime ".repeat(8)),
                            reason: "Not verified for ARM64" },
                        UnavailableToolRow { label: "Short tool".into(), reason: "Unavailable" },
                    ]);
                assert_eq!(layouts.len(), 2);
                assert!(layouts[0].text_rect.min.y >= layouts[0].rect.min.y + 10.0 * scale - 0.01);
                assert!(layouts[0].text_rect.max.y <= layouts[0].rect.max.y - 10.0 * scale + 0.01);
                assert!(layouts[0].next_y <= layouts[1].rect.top());
            });
            let painted: Vec<String> = output.shapes.iter().filter_map(|s| {
                if let egui::epaint::Shape::Text(t) = &s.shape {
                    Some(t.galley.rows.iter().flat_map(|r| r.glyphs.iter().map(|g| g.chr)).collect::<String>())
                } else { None }
            }).collect();
            crate::test_textures::finish_frame(&ctx, &mut output);
            assert!(painted.iter().any(|text| text.contains("Tool")), "{painted:?}");
            assert!(painted.iter().any(|text| text.replace(' ', "").contains("NotverifiedforARM64")),
                "the recovery reason must survive a long runtime label: {painted:?}");
            assert!(painted.iter().any(|text| text == "Short tool - Unavailable"), "{painted:?}");
        }
    }

    #[test]
    fn w53_unavailable_tool_rows_two_line_no_clip_across_locales_and_scales() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let app: AppId = 400;

        let tools = vec![
            DiscoveredTool {
                name: "proton_11-arm64".into(),
                display: "Proton 11.0 (ARM64)".into(),
                origin: CompatToolOrigin::ValveProton,
                arm64: true,
            },
            DiscoveredTool {
                name: "proton_legacy_x86".into(),
                display: "Proton Legacy Experimental Build x86-64".into(),
                origin: CompatToolOrigin::CustomCompatTool,
                arm64: false,
            },
            DiscoveredTool {
                name: "ambiguous-tool".into(),
                display: "Custom Compatibility Layer Registration Alpha".into(),
                origin: CompatToolOrigin::CustomCompatTool,
                arm64: true,
            },
            DiscoveredTool {
                name: "ambiguous-tool".into(),
                display: "Custom Compatibility Layer Registration Beta".into(),
                origin: CompatToolOrigin::ValveProton,
                arm64: true,
            },
        ];

        for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
            let steam_skin = skin == ActiveSkin::SteamGameMode;
            for lang in i18n::Lang::ALL {
                crate::builtin::with_language(lang, || {
                    for s in [0.75_f32, 1.0, 1.25, 1.42, 1.5] {
                        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 1200.0));
                        let view = Rect::from_min_size(pos2(24.0, 48.0), vec2(720.0, 1100.0));
                        let mut bp = BigPicture::default();
                        bp.skin.set_skin(skin);
                        bp.sync_skin_with_ctx(&ctx);
                        bp.manage.runtime.tools_open = true;
                        bp.manage.runtime.show_all_tools = true;

                        let snap = snapshot_with(
                            config_with_tool(None),
                            tools.clone(),
                            Some("Proton 11.0 (ARM64)"),
                            EffectiveRuntime::WindowsViaProton {
                                tool_name: "proton_11-arm64".into(),
                                tool_display: "Proton 11.0 (ARM64)".into(),
                                is_64bit: Some(true),
                            },
                            BinaryKind::WindowsX64ViaProtonFex,
                        );
                        let plan = compat_display_plan(steam_skin, &snap);
                        let row_h = paint::row_height(58.0, s);
                        let row_step = row_h + 8.0 * s;
                        let col_w = 340.0 * s.max(1.0);

                        let mut out = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                            |ui| {
                                bp.focus.begin(ui, None, false);
                                let mut y = 80.0;
                                let report = show_tool_picker_for_arch(
                                    &mut bp, ui, app, &snap, &plan.select_tool_label, &plan.selected_tool_display,
                                    false, steam_skin, false, ui.visuals().weak_text_color(), true,
                                    &mut y, 24.0, col_w, s, row_h, row_step,
                                    |bp, ui, row_id, rect, icon, label, value| {
                                        headless_render_row(bp, ui, view, s, row_id, rect, icon, label, value)
                                    },
                                );
                                assert_eq!(report.unavailable_layouts.len(), 2);
                                assert!(
                                    report.unavailable_layouts.iter().any(|r| r.line_count == 2),
                                    "expected at least one 2-line unavailable row for lang={lang:?} scale={s}"
                                );
                                let pad_y = 10.0 * s;
                                for (idx, layout) in report.unavailable_layouts.iter().enumerate() {
                                    assert!(layout.line_count <= 2);
                                    assert!(layout.rect.height() >= paint::MIN_HIT_TARGET_PX);
                                    assert!(
                                        layout.text_rect.top() >= layout.rect.top() + pad_y - 0.5,
                                        "top clipped for lang={lang:?} scale={s}: {:?} vs {:?}",
                                        layout.text_rect, layout.rect
                                    );
                                    assert!(
                                        layout.text_rect.bottom() <= layout.rect.bottom() - pad_y + 0.5,
                                        "bottom clipped for lang={lang:?} scale={s}: {:?} vs {:?}",
                                        layout.text_rect, layout.rect
                                    );
                                    if idx > 0 {
                                        let prev = report.unavailable_layouts[idx - 1];
                                        assert!(
                                            prev.rect.bottom() < layout.rect.top(),
                                            "overlapping rows for lang={lang:?} scale={s}"
                                        );
                                        assert!(prev.next_y <= layout.rect.top() + 0.01);
                                    }
                                }
                                assert!(y >= report.unavailable_layouts.last().unwrap().rect.bottom());
                            },
                        );
                        textures.finish(&mut out);
                    }
                });
            }
        }
    }

    #[test]
    fn m49x_picker_admission_edges_retire_old_ids_through_catalogue_loss_and_reentry() {
        let mut panel = Panel::default();
        let mut snap = snapshot_with(config_with_tool(Some("WC-Proton-10")), sample_tools(), None,
            EffectiveRuntime::NativeArm64, BinaryKind::WindowsX64ViaProtonFex);
        let app = 553420;
        let mut paint = |panel: &mut Panel, app, snap: &GameRuntimeSnapshot, ready, focus| {
            let opts = tool_choices_for_arch(snap.has_native_build, snap.has_windows_build,
                snap.default_tool_display.as_deref(), &snap.tools, true);
            let anchor = panel.paint_choice_ids(app, snap, &opts, true, ready, focus);
            panel.known_choice_ids = Some((app, panel.painted_choices.iter().map(|(_, id)| *id).collect()));
            anchor
        };
        panel.tools_open = true;
        paint(&mut panel, app, &snap, true, None);
        let active = panel.choice_id(None).unwrap();
        let installed_pin = panel.choice_id(Some("WC-Proton-10")).unwrap();

        // The async operation blocks a still-visible, otherwise eligible
        // mode row. A previously held edge and an edge begun while blocked
        // must both lose their owning GUI ID on the admission transitions.
        let anchor = paint(&mut panel, app, &snap, false, Some(active));
        let blocked = panel.choice_id(None).unwrap();
        assert_ne!(blocked, active);
        assert_eq!(anchor, Some(blocked));
        paint(&mut panel, app, &snap, false, Some(blocked));
        assert_eq!(panel.choice_id(None), Some(blocked), "stable blocked list must not churn IDs");
        let anchor = paint(&mut panel, app, &snap, true, Some(blocked));
        let fresh = panel.choice_id(None).unwrap();
        assert_ne!(fresh, blocked);
        assert_ne!(fresh, active);
        assert_eq!(anchor, Some(fresh));

        // A missing selected version remains a saved pin, not an Automatic
        // write. A compatible version may reappear without selecting itself.
        snap.tools.retain(|t| t.name != "WC-Proton-10");
        snap.resolution.selected_tool_valid = false;
        paint(&mut panel, app, &snap, true, None);
        assert!(panel.choice_id(Some("WC-Proton-10")).is_none());
        assert_eq!(snap.config.compat_tool.as_deref(),Some("WC-Proton-10"));
        snap.tools = sample_tools();
        snap.resolution.selected_tool_valid = true;
        paint(&mut panel, app, &snap, true, None);
        assert_ne!(panel.choice_id(Some("WC-Proton-10")),Some(installed_pin));
        assert_eq!(snap.config.compat_tool.as_deref(),Some("WC-Proton-10"));
        let previous = panel.choice_id(None).unwrap();

        // Cancel (the actual Back path uses dismiss_tools) discards the old
        // row and its input ownership. Another title must use its own IDs.
        assert!(panel.dismiss_tools());
        assert!(panel.known_choice_ids.is_none() && panel.painted_choices.is_empty());
        panel.tools_open = true;
        paint(&mut panel, app+1,&snap,true,None);
        let other = panel.choice_id(None).unwrap();
        assert_ne!(other,previous);
        paint(&mut panel, app,&snap,true,Some(other));
        assert_ne!(panel.choice_id(None),Some(other));
        assert_eq!(snap.config.compat_tool.as_deref(),Some("WC-Proton-10"));
    }


    #[test]
    fn m49x_blocked_pointer_release_and_cancel_do_not_confirm_after_catalogue_refresh() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use egui::{Event, Modifiers, PointerButton};
        const APP: AppId = 553420;
        let edge = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let mut snap = snapshot_with(config_with_tool(Some("WC-Proton-10")), sample_tools(), None,
            EffectiveRuntime::NativeArm64, BinaryKind::WindowsX64ViaProtonFex);
        snap.resolution.selected_tool_valid = false;
        snap.tools.retain(|t| t.name != "WC-Proton-10");
        for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.skin.set_skin(skin);
            bp.sync_skin_with_ctx(&ctx);
            bp.focus.current = Some(tool_opener_id(APP));
            let s = if skin == ActiveSkin::SteamGameMode { 1.42_f32 } else { 1.0_f32 };
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 900.0));
            let mut frame = |bp: &mut BigPicture, snap: &GameRuntimeSnapshot, busy, press, events| {
                let mut report = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events,
                    ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, press);
                    let mut y = 32.0;
                    let h = paint::row_height(58.0, s);
                    let steam = bp.is_steam_skin();
                    report = Some(show_tool_picker_for_arch(bp, ui, APP, snap, "Tool", "",
                        busy, steam, false, ui.visuals().weak_text_color(), true,
                        &mut y, 24.0, 680.0, s, h, h+6.0,
                        |bp, ui, id, rect, icon, label, status|
                            headless_render_row(bp, ui, screen, s, id, rect, icon, label, status)));
                    bp.focus.end(&[tool_opener_id(APP)], tool_opener_id(APP));
                });
                textures.finish(&mut out);
                report.expect("actual full picker frame")
            };
            let opened = frame(&mut bp, &snap, true, true, vec![]);
            assert!(bp.manage.runtime.tools_open && opened.confirmed_choice.is_none());
            let auto = opened.choice_rects.iter().find(|(key, _)| key.is_none()).unwrap().1.center();
            let blocked_id = bp.manage.runtime.choice_id(None).unwrap();
            let down = frame(&mut bp, &snap, true, false, vec![Event::PointerMoved(auto),edge(auto,true)]);
            assert!(down.confirmed_choice.is_none());
            let up = frame(&mut bp, &snap, false, false, vec![edge(auto,false)]);
            assert!(up.confirmed_choice.is_none(), "a release from the blocked list cannot reset a saved pin");
            assert_ne!(bp.manage.runtime.choice_id(None),Some(blocked_id));
            assert_eq!(snap.config.compat_tool.as_deref(),Some("WC-Proton-10"));

            let mut returned = snap.clone();
            returned.tools = sample_tools();
            returned.resolution.selected_tool_valid = true;
            // Close via Back while the reappearing list is pending; opener is
            // restored by the parent cancel route and old choices are retired.
            assert!(bp.manage.runtime.dismiss_tools());
            bp.focus.redirect_direction(tool_opener_id(APP));
            let closed = frame(&mut bp, &returned, false, false, vec![]);
            assert!(closed.confirmed_choice.is_none() && !bp.manage.runtime.tools_open);
            let reopened = frame(&mut bp, &returned, false, true, vec![]);
            assert!(reopened.confirmed_choice.is_none() && bp.manage.runtime.tools_open);
            let auto = reopened.choice_rects.iter().find(|(key,_)| key.is_none()).unwrap().1.center();
            let down = frame(&mut bp, &returned, false, false, vec![Event::PointerMoved(auto),edge(auto,true)]);
            assert!(down.confirmed_choice.is_none());
            let up = frame(&mut bp, &returned, false, false, vec![edge(auto,false)]);
            let confirmation = up.confirmed_choice.expect("fresh Automatic action is still available");
            assert!(confirmation.key.is_none());
            let mut writes = 0;
            confirmation.commit_if_current(&returned,true, |_| {writes+=1;Ok(())}).unwrap();
            assert_eq!(writes,1);
            assert_eq!(returned.config.compat_tool.as_deref(),Some("WC-Proton-10"));
        }
    }


    #[test]
    fn m51u_steam_picker_long_version_keeps_suffix_and_retired_input_separate() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use egui::{Event, Modifiers, PointerButton};
        use client::runtime_config::inline_picker_fixture::{catalog, compare_and_set};
        const APP: AppId = 553420;
        const KEY: &str = "m51u-real-a";
        const OTHER: &str = "m51u-real-b";
        let tmp = tempfile::tempdir().unwrap();
        let prefix = "Compatibility Runtime Extended Stable Distribution Experimental";
        let a_label = format!("{prefix} VERSION-A");
        let b_label = format!("{prefix} VERSION-B");
        let snap = |folder: &str, include_a: bool, arm64: bool| {
            let mut rows = vec![picker_candidate(tmp.path(), "other", OTHER, &b_label, "entry", 183)];
            if include_a {
                rows.push(picker_candidate(tmp.path(), folder, KEY, &a_label, "entry", if arm64 {183} else {62}));
            }
            let (tools, registrations) = catalog(rows);
            let mut snap = snapshot_with(config_with_tool(Some("absent-pin")), tools, None,
                EffectiveRuntime::NativeArm64, BinaryKind::WindowsX64ViaProtonFex);
            snap.tool_registrations = registrations;
            snap.resolution.selected_tool_valid = false;
            snap
        };
        let first = snap("old", true, true);
        let changed = snap("replacement", true, true);
        let vanished = snap("replacement", false, true);
        let unsupported = snap("x86", true, false);
        let edge = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        for touch in [false, true] {
            for refreshed in [&changed, &vanished, &unsupported] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.skin.set_skin(ActiveSkin::SteamGameMode);
                bp.sync_skin_with_ctx(&ctx);
                bp.focus.current = Some(tool_opener_id(APP));
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 1400.0));
                let mut frame = |bp: &mut BigPicture, snap: &GameRuntimeSnapshot, press, events| {
                    let mut report = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                        bp.focus.begin(ui, None, press);
                        let mut y = 24.0;
                        let s = 1.42;
                        let h = paint::row_height(58.0, s);
                        report = Some(show_tool_picker_for_arch(bp, ui, APP, snap, "Tool", "",
                            false, true, false, ui.visuals().weak_text_color(), true,
                            &mut y, 24.0, 340.0, s, h, h+8.0,
                            |bp, ui, id, rect, icon, label, status| headless_render_row(bp, ui, screen, s, id, rect, icon, label, status)));
                        bp.focus.end(&[tool_opener_id(APP)], tool_opener_id(APP));
                    });
                    textures.finish(&mut out);
                    // Glyphs are the painted text (not LayoutJob's full input).
                    let ink: Vec<String> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) => Some(text.galley.rows.iter().flat_map(|r|
                            r.glyphs.iter().map(|g| g.chr)).collect::<String>()),
                        _ => None,
                    }).collect();
                    (report.unwrap(), ink)
                };
                let (open, ink) = frame(&mut bp, &first, true, vec![]);
                assert!(open.confirmed_choice.is_none() && bp.manage.runtime.tools_open);
                assert!(ink.iter().any(|s| s.contains("VERSION-A")), "{ink:?}");
                assert!(ink.iter().any(|s| s.contains("VERSION-B")), "{ink:?}");
                let old_id = bp.manage.runtime.choice_id(Some(KEY)).unwrap();
                let at = open.choice_rects.iter().find(|(k,_)| k.as_deref()==Some(KEY)).unwrap().1.center();
                bp.focus.current = Some(old_id);
                if touch {
                    assert!(frame(&mut bp, &first, false, vec![Event::PointerMoved(at),edge(at,true)]).0.confirmed_choice.is_none());
                }
                assert!(frame(&mut bp, refreshed, !touch, vec![]).0.confirmed_choice.is_none());
                assert_ne!(bp.manage.runtime.choice_id(Some(KEY)), Some(old_id));
                assert_eq!(bp.manage.runtime.choice_id(Some(KEY)).is_some(), std::ptr::eq(refreshed,&changed));
                if !touch { assert_eq!(bp.focus.current, bp.manage.runtime.choice_id(None)); }
                // B retires all action IDs. Release from a closed visit owns
                // neither the opener nor a new same-name tool.
                #[cfg(target_os = "linux")]
                {
                    bp.manage.app_id = Some(APP);
                    assert!(bp.manage.cancel_inline_confirm(&mut bp.focus));
                }
                #[cfg(not(target_os = "linux"))]
                {
                    assert!(bp.manage.runtime.dismiss_tools());
                    bp.focus.redirect_direction(tool_opener_id(APP));
                }
                assert_eq!(bp.focus.current,Some(tool_opener_id(APP)));
                assert!(bp.manage.runtime.painted_choices.is_empty());
                let events = if touch {vec![edge(at,false)]} else {vec![]};
                assert!(frame(&mut bp, refreshed, false, events).0.confirmed_choice.is_none());
                assert!(!bp.manage.runtime.tools_open);
                let (new_open,_) = frame(&mut bp, &changed, true, vec![]);
                assert!(new_open.confirmed_choice.is_none());
                assert_ne!(bp.manage.runtime.choice_id(Some(KEY)),Some(old_id));
                let point = new_open.choice_rects.iter().find(|(k,_)| k.as_deref()==Some(KEY)).unwrap().1.center();
                let current = if touch {
                    assert!(frame(&mut bp, &changed, false, vec![Event::PointerMoved(point),edge(point,true)]).0.confirmed_choice.is_none());
                    frame(&mut bp, &changed, false, vec![edge(point,false)]).0
                } else {
                    bp.focus.current = bp.manage.runtime.choice_id(Some(KEY));
                    frame(&mut bp, &changed, true, vec![]).0
                };
                let choice = current.confirmed_choice.expect("fresh explicit reselect");
                assert_eq!(choice.key.as_deref(),Some(KEY));
                let mut saved = first.config.compat_tool.clone();
                assert!(choice.commit_if_current::<()>(&first,true, |_| panic!("replacement must never write")).is_err());
                assert!(choice.commit_if_current::<()>(&unsupported,true, |_| panic!("wrong architecture")).is_err());
                // The game's exact current source/scope is checked again
                // by the real CAS even for a still-valid catalogue row.
                assert!(choice.commit_if_current(&changed,true, |row| {
                    compare_and_set(&mut saved,row.expected.as_deref(),row.key.as_deref(),
                        row.registration.as_ref(),&changed,true,false)
                }).is_err());
                assert_eq!(saved, first.config.compat_tool);
                choice.commit_if_current(&changed,true, |row| {
                    let accepts = row.accepts_catalog(&changed.tools, &changed.tool_registrations,
                        None,None,true,true);
                    compare_and_set(&mut saved,row.expected.as_deref(),row.key.as_deref(),row.registration.as_ref(),&changed,true, accepts)
                }).unwrap();
                assert_eq!(saved.as_deref(),Some(KEY));
                assert!(choice.commit_if_current(&changed,true, |row| {
                    compare_and_set(&mut saved,row.expected.as_deref(),row.key.as_deref(),
                        row.registration.as_ref(),&changed,true,true)
                }).is_err(), "old saved-value witness cannot be used twice");
                assert_eq!(saved.as_deref(),Some(KEY));
            }
        }
    }


    #[test]
    fn m53p_inline_picker_confirms_only_a_visible_choice_after_return() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        const APP: AppId = 553420;
        let snap = snapshot_with(config_with_tool(Some(client::NATIVE)), Vec::new(), None,
            EffectiveRuntime::NativeArm64, BinaryKind::WindowsX64ViaProtonFex);

        for (skin, scale) in [(ActiveSkin::SteamGameMode, 1.42), (ActiveSkin::AuroraDefault, 1.5)] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            bp.skin.set_skin(skin);
            bp.sync_skin_with_ctx(&ctx);
            let opener = tool_opener_id(APP);
            bp.focus.current = Some(opener);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 420.0));
            let frame = |bp: &mut BigPicture, top, bottom, confirm| {
                let mut report = None;
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                    ..Default::default() }, |ui| {
                    let view = Rect::from_min_max(pos2(12.0, 0.0), pos2(628.0, bottom));
                    ui.set_clip_rect(view);
                    bp.focus.begin(ui, None, confirm);
                    let mut y = top;
                    let h = paint::row_height(58.0, scale);
                    let steam = bp.is_steam_skin();
                    report = Some(show_tool_picker_for_arch(bp, ui, APP, &snap, "Compatibility tool", "",
                        false, steam, false, ui.visuals().weak_text_color(), true,
                        &mut y, 24.0, 520.0, scale, h, h+8.0,
                        |bp, ui, id, rect, icon, label, status|
                            headless_render_row(bp, ui, view, scale, id, rect, icon, label, status)));
                    bp.focus.end(&[opener], opener);
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                report.expect("actual picker frame")
            };

            assert!(frame(&mut bp, 28.0, 420.0, true).confirmed_choice.is_none());
            assert!(bp.manage.runtime.tools_open);
            let automatic = bp.manage.runtime.choice_id(None).expect("eligible Automatic row");
            bp.focus.current = Some(automatic);
            assert!(frame(&mut bp, 28.0, 420.0, false).confirmed_choice.is_none());
            let hidden = frame(&mut bp, 28.0, 95.0, true);
            assert!(hidden.choice_rects.iter().any(|(key, rect)| key.is_none() && rect.top() > 95.0));
            assert_eq!(bp.focus.current, Some(automatic), "keep logical focus for the parent scroll");
            assert!(hidden.confirmed_choice.is_none(), "logical focus on a clipped row is not permission to save");

            assert!(bp.manage.runtime.dismiss_tools());
            bp.focus.redirect_direction(opener);
            assert!(frame(&mut bp, 28.0, 420.0, false).confirmed_choice.is_none());
            assert_eq!(bp.focus.current, Some(opener));
            assert!(frame(&mut bp, 28.0, 420.0, true).confirmed_choice.is_none());
            let fresh_auto = bp.manage.runtime.choice_id(None).unwrap();
            assert_ne!(fresh_auto, automatic, "Back retires the old choice ID");
            bp.focus.current = Some(fresh_auto);
            assert!(frame(&mut bp, 28.0, 420.0, false).confirmed_choice.is_none());
            let choice = frame(&mut bp, 28.0, 420.0, true).confirmed_choice.expect("fresh visible confirm");
            let mut writes = 0;
            choice.commit_if_current(&snap, true, |_| { writes += 1; Ok(()) }).unwrap();
            assert!(choice.key.is_none());
            assert_eq!(writes, 1, "only the fresh visible A reaches the checked writer");
        }
    }

    #[test]
    fn m57q_runtime_picker_retires_old_game_contact_and_tracks_exact_current_registration() {
        use egui::{Event, Modifiers, PointerButton};
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use client::runtime_config::inline_picker_fixture::{catalog, compare_and_set};
        const A: AppId = 553420;
        const B: AppId = 553421;
        const KEY: &str = "m57q-fixture-a";
        const PEER: &str = "m57q-fixture-b";
        let tmp = tempfile::tempdir().unwrap();
        let make = |folder: &str, include: bool| {
            let mut rows = vec![picker_candidate(tmp.path(), "peer", PEER, "Same runtime label", "entry", 183)];
            if include {
                rows.push(picker_candidate(tmp.path(), folder, KEY, "Same runtime label", "entry", 183));
            }
            let (tools, registrations) = catalog(rows);
            let mut snap = snapshot_with(config_with_tool(Some("old-pin")), tools, None,
                EffectiveRuntime::NativeArm64, BinaryKind::WindowsX64ViaProtonFex);
            snap.tool_registrations = registrations;
            snap.resolution.selected_tool_valid = false;
            snap
        };
        let first = make("first", true);
        let missing = make("first", false);
        let replacement = make("replacement", true);
        let edge = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        for (skin, scale) in [(ActiveSkin::SteamGameMode, 1.42_f32), (ActiveSkin::AuroraDefault, 1.5_f32)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.skin.set_skin(skin);
            bp.sync_skin_with_ctx(&ctx);
            bp.focus.current = Some(tool_opener_id(A));
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1040.0, 1000.0));
            let mut frame = |bp: &mut BigPicture, app, snap: &GameRuntimeSnapshot, press, events| {
                let mut report = None;
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events,
                    ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, press);
                    let mut y = 32.0;
                    let h = paint::row_height(58.0, scale);
                    let steam = bp.is_steam_skin();
                    report = Some(show_tool_picker_for_arch(bp, ui, app, snap, "Tool", "",
                        false, steam, false, ui.visuals().weak_text_color(), true,
                        &mut y, 24.0, 760.0, scale, h, h + 8.0,
                        |bp, ui, id, rect, icon, label, status|
                            headless_render_row(bp, ui, screen, scale, id, rect, icon, label, status)));
                    bp.focus.end(&[tool_opener_id(app)], tool_opener_id(app));
                });
                textures.finish(&mut output);
                report.expect("actual inline picker")
            };
            let point = |r: &PickerRenderReport, key| r.choice_rects.iter()
                .find(|(k,_)| k.as_deref() == Some(key)).unwrap().1.center();
            let open = frame(&mut bp, A, &first, true, vec![]);
            assert!(open.confirmed_choice.is_none() && bp.manage.runtime.tools_open);
            let old = bp.manage.runtime.choice_id(Some(KEY)).unwrap();
            let at = point(&open, KEY);
            bp.focus.current = Some(old);
            assert!(frame(&mut bp, A, &first, false, vec![Event::PointerMoved(at),edge(at,true)]).confirmed_choice.is_none());
            // Defensive app boundary even before the caller's normal clear:
            // identical registry/labels cannot reuse a different game's ID.
            let switched = frame(&mut bp, B, &first, false, vec![]);
            assert!(switched.confirmed_choice.is_none());
            let new_id = bp.manage.runtime.choice_id(Some(KEY)).unwrap();
            assert_ne!(new_id, old);
            assert!(frame(&mut bp, B, &first, false, vec![edge(at,false)]).confirmed_choice.is_none());
            // A selected vanished tool retires its focus rather than
            // proposing a same-label peer at the same ordinal.
            bp.focus.current = Some(new_id);
            let gone = frame(&mut bp, B, &missing, true, vec![]);
            assert!(gone.confirmed_choice.is_none());
            assert!(bp.manage.runtime.choice_id(Some(KEY)).is_none());
            assert_eq!(bp.focus.current, bp.manage.runtime.choice_id(None));
            assert_eq!(missing.config.compat_tool.as_deref(), Some("old-pin"));
            // B is the actual parent cancel policy: retire every row ID and
            // restore the current title's opener, not the old saved pin.
            #[cfg(target_os = "linux")]
            {
                bp.manage.app_id = Some(B);
                assert!(bp.manage.cancel_inline_confirm(&mut bp.focus));
            }
            #[cfg(not(target_os = "linux"))]
            {
                assert!(bp.manage.runtime.dismiss_tools());
                bp.focus.redirect_direction(tool_opener_id(B));
            }
            assert_eq!(bp.focus.current, Some(tool_opener_id(B)));
            assert!(bp.manage.runtime.painted_choices.is_empty());
            assert!(frame(&mut bp, B, &replacement, false, vec![]).confirmed_choice.is_none());
            let reopened = frame(&mut bp, B, &replacement, true, vec![]);
            assert!(reopened.confirmed_choice.is_none());
            let fresh_id = bp.manage.runtime.choice_id(Some(KEY)).unwrap();
            assert_ne!(fresh_id, old);
            assert_ne!(fresh_id, new_id);
            let at = point(&reopened, KEY);
            assert!(frame(&mut bp, B, &replacement, false, vec![Event::PointerMoved(at),edge(at,true)]).confirmed_choice.is_none());
            let fresh = frame(&mut bp, B, &replacement, false, vec![edge(at,false)])
                .confirmed_choice.expect("fresh exact same-label replacement");
            assert_eq!(fresh.key.as_deref(), Some(KEY));
            assert_ne!(fresh.key.as_deref(), Some(PEER));
            let mut saved_a = first.config.compat_tool.clone();
            let mut saved_b = replacement.config.compat_tool.clone();
            assert!(fresh.commit_if_current::<()>(&first, true, |_| panic!("old registration must not write")).is_err());
            assert!(fresh.commit_if_current::<()>(&missing, true, |_| panic!("missing tool must not write")).is_err());
            let mut writes = 0;
            assert!(fresh.commit_if_current(&replacement,true, |row| {
                compare_and_set(&mut saved_a,row.expected.as_deref(),row.key.as_deref(),
                    row.registration.as_ref(),&replacement,true,false)
            }).is_err(), "old app/source scope must not write");
            fresh.commit_if_current(&replacement,true,|row|{
                let accepts=row.accepts_catalog(&replacement.tools,&replacement.tool_registrations,
                    None,None,true,true);
                compare_and_set(&mut saved_b,row.expected.as_deref(),row.key.as_deref(),
                    row.registration.as_ref(),&replacement,true,accepts)?;
                writes+=1;
                Ok(())
            }).unwrap();
            assert_eq!(writes,1);
            assert_eq!(saved_a.as_deref(),Some("old-pin"));
            assert_eq!(saved_b.as_deref(),Some(KEY));
            assert!(fresh.commit_if_current(&replacement,true, |row| {
                compare_and_set(&mut saved_b,row.expected.as_deref(),row.key.as_deref(),
                    row.registration.as_ref(),&replacement,true,true)
            }).is_err(), "confirmation's observed value is single-use");
            // Normal game switch clear also closes and retires current choices.
            bp.manage.runtime.clear();
            assert!(!bp.manage.runtime.tools_open && bp.manage.runtime.painted_choices.is_empty());
        }
    }

}
