//! Big Picture & Steam Deck settings: couch- and handheld-friendly sections on
//! the left, scrollable settings rows on the right. Left/Right step choices
//! (returning to the section rail from the leftmost value or non-choice rows),
//! A toggles/advances, and slow filesystem/hardware queries are TTL-cached.

use gap3::inventory as gap18_inventory;
use gap3::{
    HubProfile, HubPane, HubBookmark, ControllerHub, HUB_ENTRY, HUB_BACK, HUB_LAYOUT,
    HUB_QUICK, GAP2_HUB_HELP, gap18_stick_geometry,
    gap18_inventory_field, steam_controller_heading_rect,
    steam_controller_advanced_heading_rect, steam_controller_advanced_heading,
    paint_steam_controller_heading, controller_action_field,
};
use gap1a::rail::{
    steam_settings_reference_scale,
    steam_settings_paint_layout, steam_settings_heading_geometry,
    paint_steam_settings_columns, paint_unavailable_settings_category,
};
mod account;
use account::*;
pub(crate) use account::{
    clamp_bp_scale, clamp_scroll_speed, step_bp_scale, step_scroll_speed, step_button_hints,
};
mod notifications;
use notifications::*;
pub(crate) use notifications::{
    step_osk_theme, step_osk_position, step_osk_scale_pct, step_osk_opacity_pct,
    step_osk_trackpad_sensitivity_pct,
};
mod dropdowns;
use dropdowns::*;
pub(super) use dropdowns::{
    skin_dropdown_open, consume_skin_dropdown_back, settings_dropdown_visible,
    SkinDropdownFrame, capture_skin_dropdown, draw_settings_dropdown, consume_themes_back,
};
pub(crate) use dropdowns::{
    CHOICE_ARROW_HIT_WIDTH, current_active_skin, apply_live_skin, apply_live_skin_with_path,
    choice_arrow_geometry, step_index, choice_value_max_width,
};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) mod game_input;
mod system;
mod display;
mod power;
mod controller;
mod downloads;
mod security;
use system::{
    recording_slider_input_delta, start_hardware_probe, network_details_open, enter_network_details,
    close_network_details, apply_network_transition_focus, enter_bluetooth_overview,
    close_bluetooth_overview, apply_bluetooth_transition_focus, show_bluetooth_overview, draw_network_details_page,
};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use system::show_wifi_modal;
#[cfg(test)]
use system::{
    recording_mode_label, recording_quality_label, format_clock_diag_status, bluetooth_overview_cache,
    internet_account_row, draw_cached_network_details, internet_wifi_notice, aurora_default_wifi_rows,
};
use display::{
    save_display_color_to_path, load_accessibility_from_disk,
    ensure_display_color_loaded, accessibility_rows,
    DISPLAY_COLOR_DISCLOSURE, display_color_group_member,
};
use downloads::{
    show_eject_confirm_modal, open_storage_top_app,
    storage_details_open, enter_storage_details,
    close_storage_details, apply_storage_transition_focus, check_storage_return_row,
    draw_cached_storage_details,
};
use controller::{
    steam_controller_inventory_first, controller_calibration_row_id,
    controller_calibration_title, controller_calibration_scope, controller_calibration_active,
    panel_text, panel_title, panel_entry, panel_button, current_controller_panel,
    navigate_controller_panel, open_controller_calibration, open_controller_panel,
    open_hub_guide, apply_controller_calibration_transition, hub_title, hub_button,
    hub_bookmark, hub_focus, open_hub, enter_hub_pane, back_hub, hub_family_toggle, deadzone,
};
#[cfg(test)]
use controller::{
    controller_calibration_rows, controller_panel_rows, controller_cloud_row, hub_rows,
    controller_refresh_row,
};
#[cfg(test)]
use gap1a::rail::steam_settings_layout;
#[cfg(test)]
use gap3::gap18_action_bounds;
#[cfg(test)]
use downloads::{
    summarize_libraries, format_storage_detail, usable_storage_cache, storage_top_app_rows,
    open_storage_top_app_with, storage_details_entry_row, storage_details_view,
};
use security::family_pin_rows;
#[cfg(test)]
use display::{
    steam_display_rows, steam_display_with_color_disclosure, load_display_color_from_path,
    dock_scaling_label, display_resolution_rows,
};
#[cfg(test)]
use power::{
    step_power_sleep_preset, format_power_sleep_mins,
};
mod cloud_readout;
mod family_readout;
mod gap1a;
mod gap3;
pub(super) mod gap7;
pub(crate) use family_readout::FamilyReceiptStamp;
mod pad_details;
mod pad_test;
mod controller_wizard;
use controller_wizard::Panel as ControllerPanel;
pub(super) use pad_test::input_test;

use super::color_pass;
use super::focus::{Dir, Focus, Hit, Place};
#[path = "steam_ui/settings.rs"]
mod steam_theme_nav;
#[path = "steam_ui/settings_skin_dropdown.rs"]
mod skin_dropdown;
#[path = "steam_ui/settings_osk_position_dropdown.rs"]
mod osk_position_dropdown;
#[path = "steam_ui/settings_network_details.rs"]
mod network_details;
#[path = "steam_ui/settings_storage_details.rs"]
mod storage_details;
#[path = "steam_ui/settings_storage_top_apps.rs"]
mod storage_top_apps;
#[path = "steam_ui/settings_bluetooth_overview.rs"]
mod bluetooth_overview;
use super::osk_prefs::{self, OskInputLanguage, OskPositionMode, OskPreferences, OskThemePreset};
use super::steam_skin::SpMotion;
use super::steam_skin_settings;
use super::steam_skin_switch::{ActiveSkin, SkinPreferenceStore};
use super::steam_ui::primitives;
use super::system::{
    accessibility, armada_power, audio_mixer, bluez_manager, clock_recovery,
    display_ergonomics, dock_profile, family_pin, hardware_info, net_diag, notif_rules,
    panel_refresh,
    power::{ConfirmContext, ConfirmFocus, ConfirmModal, DestructiveAction, active_download_id},
    recording,
};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use net_diag::default_network_details;
use super::{BigPicture, ButtonHintMode, Frame, Page, paint};
use crate::builtin::downloads::{DownloadSettings, Downloads};
use crate::builtin::settings::{AppFlags, FpsCorner};
use client::Command;
use egui::{Align2, Color32, CornerRadius, Id, Painter, Rect, Ui, pos2, vec2};
use extensions::Action;
use i18n::t;
use model::PersonaState;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use ui::{icons, widgets as w};

#[derive(Clone, Eq, PartialEq)]
struct StorageEntry {
    path: PathBuf,
    free_bytes: Option<u64>,
    summary: local::ContentSummary,
    breakdown: local::storage_breakdown::LibraryStorageBreakdown,
    per_game: std::collections::BTreeMap<model::AppId, local::storage_breakdown::PerGameStorageBreakdown>,
    cached_copies: Vec<storage_details::CachedCopy>,
    orphaned: local::storage_breakdown::OrphanedStorageSummary,
    mount_summary: hardware_info::StorageMountSummary,
    verified_removable_mount: Option<PathBuf>,
}

#[derive(Clone, Debug, Default)]
struct AudioProbeSnapshot {
    wpctl: audio_mixer::WpctlStatusSnapshot,
    bt_cards: Vec<audio_mixer::BluetoothAudioCardInfo>,
}

/// Aurora-local preferred default install drive (never mutates Steam VDFs).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct StorageUiPrefs {
    default_library_path: Option<String>,
}

pub(crate) use display_ergonomics::PowerSleepPolicy;
pub(crate) use display_ergonomics::{POWER_SLEEP_POLICY_FILENAME, POWER_SLEEP_MAX_MINS};
pub(crate) const POWER_SLEEP_PRESETS_MINS: [u16; 6] = [0, 5, 10, 15, 30, 60];
const _: () = assert!(POWER_SLEEP_PRESETS_MINS[5] <= POWER_SLEEP_MAX_MINS);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
enum WifiModalState {
    Connect {
        ssid: String,
        security: net_diag::WifiSecurity,
        hidden: bool,
        psk: String,
        /// `0` = SSID field (for hidden networks), `1` = Password field.
        active_field: u8,
        osk_open: bool,
        open_network: bool,
        origin: Id,
        // A job receipt arrives asynchronously; never lose the field contents on rejection.
        submitted_at: Option<(Instant, Option<String>, bool)>,
        show_psk: bool,
        error: Option<String>,
    },
    ForgetConfirm {
        name: String,
        uuid: String,
        origin: Id,
        /// Default `false` (Cancel-default safety).
        focus_confirm: bool,
    },
}

struct BtPairModal {
    prompt: bluez_manager::BtPasskeyPrompt,
    origin: Id,
    fresh: bool,
    pointer_armed: bool,
}

#[derive(Clone, Debug)]
struct EjectConfirmState {
    drive_id: String,
    drive_label: String,
    mount_point: PathBuf,
    kind: local::storage_ops::StorageDriveKind,
    /// Default `false` (Cancel-default safety).
    focus_confirm: bool,
    error: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct HardwareProbeSnapshot {
    system: hardware_info::OdinSystemSummary,
    battery: hardware_info::BatteryHealthTelemetry,
    npu: hardware_info::ReadOnlyNpuSummary,
    charge_limit: armada_power::ChargeLimitSupport,
}

#[derive(Clone, Debug)]
struct ClockDiagSnapshot {
    timedatectl: Option<net_diag::TimedatectlInfo>,
    chrony: Option<net_diag::ChronyTrackingInfo>,
    http_utc: Option<u64>,
    status: clock_recovery::ClockRecoveryStatus,
    checked_unix: u64,
}

struct ClockProbeReceipt {
    diagnostic: ClockDiagSnapshot,
    readback: Option<(bool, String)>,
}

/// The shared cache publishes a value, not a generation handle. Fence private
/// results without synthesizing a suspend or treating a clock step as sync.
#[derive(Default)]
struct SettingsClockReadback {
    epoch: Option<u64>,
    wall_sample: Option<(Instant, u64)>,
    generation: u64,
    running: Option<u64>,
    needs_probe: bool,
    explicit: bool,
    local: Option<(bool, String)>,
    shared: Option<(bool, String)>,
    before_step: Option<(bool, String)>,
}

impl SettingsClockReadback {
    fn wall_step(&self, now: Instant, wall: Option<u64>) -> bool {
        let (Some((at, previous)), Some(wall)) = (self.wall_sample, wall) else { return false };
        let Some(elapsed) = now.checked_duration_since(at) else { return true };
        previous.saturating_add(elapsed.as_secs()).abs_diff(wall) > clock_recovery::DEFAULT_CLOCK_JUMP_THRESHOLD_SECS
    }

    fn fresh_at(&self, epoch: u64, now: Instant, wall: Option<u64>) -> bool {
        self.epoch.is_none_or(|previous| previous == epoch) && !self.wall_step(now, wall)
    }

    fn observe(&mut self, epoch: u64, now: Instant, wall: Option<u64>, shared: Option<(bool, String)>) -> bool {
        let new_epoch = self.epoch != Some(epoch);
        let step = !new_epoch && self.wall_step(now, wall);
        let old_shared = self.shared.clone();
        if new_epoch || self.before_step.as_ref() != shared.as_ref() { self.before_step = None; }
        if step && shared == self.shared { self.before_step = shared.clone(); }
        self.epoch = Some(epoch);
        if let Some(wall) = wall { self.wall_sample = Some((now, wall)); }
        self.shared = shared.filter(|value| self.before_step.as_ref() != Some(value));
        let changed_readback = old_shared != self.shared
            && (old_shared.is_some() || self.local.is_some() || self.running.is_some());
        if new_epoch || step || changed_readback {
            self.generation = self.generation.wrapping_add(1);
            self.local = None;
            self.needs_probe = (new_epoch || step) && self.shared.is_none();
            return true;
        }
        if self.shared.is_some() { self.needs_probe = false; }
        false
    }

    fn reserve(&mut self, explicit: bool) -> bool {
        if self.running.is_some() || (!explicit && !self.needs_probe) { return false; }
        self.running = Some(self.generation);
        self.explicit = explicit;
        self.needs_probe = false;
        true
    }

    fn finish(&mut self) -> bool {
        self.running.take() == Some(self.generation)
    }
}

#[derive(Clone, Debug, Default)]
struct BluetoothProbeSnapshot {
    adapter: bluez_manager::BluetoothAdapterState,
    rfkill: Vec<bluez_manager::RfkillEntry>,
    devices: Vec<bluez_manager::BluetoothDeviceInfo>,
    available: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct DisplayColorPersist {
    color_settings: color_pass::DisplayColorSettings,
    night_mode: display_ergonomics::NightModeConfig,
}

const DISPLAY_COLOR_FILENAME: &str = "display-color.json";
const ACCESSIBILITY_FILENAME: &str = "accessibility.json";
const CHARGE_LIMIT_FILENAME: &str = "charge_limit.json";
const STORAGE_PREFS_FILENAME: &str = "storage_prefs.json";

fn save_json_atomic(path: &std::path::Path, json: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

pub(super) fn persist_display_color_parts(
    color_settings: color_pass::DisplayColorSettings,
    night_mode: display_ergonomics::NightModeConfig,
) -> std::io::Result<()> {
    let path = client::store::config_dir().join(DISPLAY_COLOR_FILENAME);
    let data = DisplayColorPersist {
        color_settings,
        night_mode,
    };
    save_display_color_to_path(&path, &data)
}

/// The live display setting is already applied. Only persistence changes the notice.
pub(super) fn report_display_color_save(result: std::io::Result<()>, actions: &mut Vec<Action>) -> bool {
    if let Err(err) = result {
        tracing::warn!(kind = ?err.kind(), "failed to persist display color and night mode settings");
        actions.push(Action::Toast(t!("Settings applied for this session, but failed to save to disk.").into()));
        return false;
    }
    true
}

#[test]
fn display_color_parts_returns_io_failure_and_emits_one_toast() {
    // The preview root is process-wide. Run only this case in a child so no
    // other test or real profile can see the fixture, on Windows or Unix.
    const CHILD: &str = "AURORA_DISPLAY_COLOR_SAVE_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = concat!(module_path!(), "::display_color_parts_returns_io_failure_and_emits_one_toast");
        let name = name.split_once("::").unwrap().1; // libtest omits the crate name
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--test-threads=1"]).env(CHILD, "1").output().unwrap();
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success() && stdout.contains("1 passed"),
            "isolated test did not pass: {stdout} {}", String::from_utf8_lossy(&child.stderr));
        return;
    }
    let profile = client::store::begin_demo_preview(["--demo", "--no-local", "--no-auto-login"])
        .unwrap().expect("isolated preview profile");
    assert_eq!(client::store::config_dir(), profile.path());
    let path = profile.path().join(DISPLAY_COLOR_FILENAME);
    let mut actions = Vec::new();
    let mut color = color_pass::DisplayColorSettings::default();
    let mut night = display_ergonomics::NightModeConfig::default();
    assert!(report_display_color_save(persist_display_color_parts(color, night), &mut actions));
    assert!(actions.is_empty());
    let previous = std::fs::read(&path).unwrap();

    // An existing directory at the atomic writer's next temporary filename fails
    // even as root / Administrator and never truncates the prior good config.
    std::fs::create_dir(path.with_extension(format!("{}.1.tmp", std::process::id()))).unwrap();
    color.set_temperature_k(4200);
    night.enabled = true;
    let write = persist_display_color_parts(color, night);
    assert!(write.is_err());
    assert!(!report_display_color_save(write, &mut actions));
    assert!(matches!(actions.as_slice(), [Action::Toast(message)]
        if message == t!("Settings applied for this session, but failed to save to disk.")));
    assert_eq!(std::fs::read(path).unwrap(), previous);
    assert_eq!(color.temperature_k, 4200);
    assert!(night.enabled);
}

/// What Big Picture's settings remember while open (including cached probes).
#[derive(Default)]
pub struct SettingsState {
    family_readout: family_readout::FamilyReadout,
    /// Transient disclosure UI; contains no account, device or preference data.
    gap1a_fold_toggled: [bool; 4],
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) layout: super::screens::controller_layout::Picker,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) layout_view: super::screens::controller_view::ViewState,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) controller_templates: super::screens::controller_templates_preview::State,
    section: usize,
    section_initialized: bool,
    /// Local to this launcher session; no OS clock, timezone or RTC writes.
    gap2_clock_zone: usize,
    steam_theme_nav: steam_theme_nav::Navigation,
    skin_dropdown: skin_dropdown::SkinDropdown,
    osk_position_dropdown: osk_position_dropdown::PositionDropdown,
    osk_theme_dropdown: osk_position_dropdown::ThemeDropdown,
    listed_dropdown: ListedDropdown,
    network_details: network_details::Navigation,
    network_transition_focus: Option<(Id, Option<usize>)>,
    storage_detail_parent: Option<StorageDetailParent>,
    storage_transition_focus: Option<(Id, Option<usize>)>,
    storage_return_expected: Option<Id>,
    bluetooth_overview_parent: Option<BluetoothOverviewParent>,
    bluetooth_transition_focus: Option<(Id, Option<usize>)>,
    controller_hub: Option<ControllerHub>,
    gap18_advanced_parent: Option<HubBookmark>,
    controller_calibration_parent: Option<ControllerCalibrationParent>,
    controller_calibration_transition: Option<(Id, Option<usize>)>,
    /// Local display-page disclosure only, not a persisted color setting.
    display_color_expanded: bool,
    /// Installed themes (cached per visit).
    themes: Option<Vec<(Option<String>, String)>>,
    /// Cached storage probe (library free space + picture cache size).
    storage_cache: Option<(Instant, Vec<StorageEntry>, u64)>,
    /// In-flight background storage probe result receiver.
    storage_rx: Option<std::sync::mpsc::Receiver<(Vec<StorageEntry>, u64)>>,
    /// Cached controller detection snapshot (avoids per-frame polling).
    controller_cache: Option<(Instant, client::DetectionSnapshot)>,
    input_test: Option<pad_test::Test>,
    /// One follow-up after the reader starts or a hotplug, never an idle refresh loop.
    controller_follow_up: Option<Instant>,
    controller_count: Option<usize>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    preview_checked: bool,
    /// Cached Proton builds (Linux).
    #[cfg(target_os = "linux")]
    proton_cache: Option<(Instant, Vec<(String, String)>)>,
    /// "Sign out" was pressed once: needs a second press before this time.
    confirm_until: f64,
    /// Active sign-out confirmation guard (invalidates if a download starts).
    signout_guard: Option<ConfirmModal>,
    last_focus: Option<Id>,
    // Actual right-pane hits from the last root frame. Rail rows and the top
    // bar are also Place::Bar, so geometry/place alone cannot identify them.
    root_row_ids: Vec<Id>,
    // An unpainted parent (or another page) has no body to consume Back.
    // Unlike individual row IDs this survives a root reflow.
    root_rendered: bool,
    /// Last focused row index in the right pane for focus recovery on reflow.
    last_row_index: Option<usize>,
    // A manual scroll may leave focus offscreen until the next navigation.
    nav_paused: Option<Id>,
    rows_paused: Option<Id>,
    /// Semantic IDs of Choice rows that can still step left (don't jump to nav rail).
    choice_can_step_left: std::collections::HashSet<Id>,
    /// Semantic IDs of all Choice rows (for Right stepping).
    choice_ids: std::collections::HashSet<Id>,
    /// Pending step delta (-1 or +1) for a focused Choice row this frame.
    pending_step: Option<(Id, i32)>,
    /// Cached live skin preference store (loaded once from disk; persisted on toggle).
    skin_store: SkinPreferenceStore,
    skin_loaded: bool,
    /// Stage 2: Display color adjustment (Vibrancy, Color Temp, Presets, HDR guard).
    color_engine: color_pass::DisplayColorEngine,
    color_loaded: bool,
    /// Stage 2: Night Mode schedule and warmth configuration.
    night_mode: display_ergonomics::NightModeConfig,
    /// Stage 2: Odin 3 60/120Hz panel refresh & calibration status.
    panel_refresh_rate: Option<panel_refresh::OdinRefreshRate>,
    panel_cal_cache: Option<(Instant, Option<panel_refresh::PanelCalibrationStatus>)>,
    panel_cal_rx: Option<std::sync::mpsc::Receiver<Option<panel_refresh::PanelCalibrationStatus>>>,
    /// Stage 2: Accessibility & Notification policy.
    accessibility_cfg: accessibility::AccessibilityConfig,
    accessibility_loaded: bool,
    notif_policy: notif_rules::NotificationPolicy,
    notif_policy_loaded: bool,
    /// Stage 2: Docked / Handheld external display profile state machine & live hotplug probe.
    dock_machine: Option<dock_profile::DockStateMachine>,
    dock_probe_at: Option<Instant>,
    dock_revision: u64,
    dock_rx: Option<std::sync::mpsc::Receiver<(u64, dock_profile::DockStateMachine, Vec<dock_profile::ExternalDisplayProbe>)>>,
    /// Settings only borrows the recovery owner's in-memory anchor.
    clock_readback: SettingsClockReadback,
    clock_probe: Option<(Instant, ClockDiagSnapshot)>,
    clock_rx: Option<std::sync::mpsc::Receiver<ClockProbeReceipt>>,
    /// Stage 2: Strictly read-only Hardware / NPU / Battery async telemetry probe.
    hw_probe: Option<(Instant, HardwareProbeSnapshot)>,
    hw_rx: Option<std::sync::mpsc::Receiver<HardwareProbeSnapshot>>,
    /// Stage 2: Audio mixer UI preferences, live wpctl/pactl snapshot & device selection state.
    audio_prefs: audio_mixer::AudioUiPrefs,
    audio_prefs_loaded: bool,
    audio_snapshot: Option<(Instant, AudioProbeSnapshot)>,
    audio_rx: Option<std::sync::mpsc::Receiver<AudioProbeSnapshot>>,
    audio_output_idx: usize,
    audio_input_idx: usize,
    audio_input_muted: bool,
    audio_input_gain_pct: Option<u8>,
    /// Stage 2: BlueZ Bluetooth async snapshot & bounded 15s scan handle (SSH-safe hci*-only).
    bt_cache: Option<(Instant, BluetoothProbeSnapshot)>,
    bt_rx: Option<std::sync::mpsc::Receiver<BluetoothProbeSnapshot>>,
    bt_scan: Option<bluez_manager::BluetoothScanSession>,
    bt_pair_session: Option<std::sync::Arc<bluez_manager::BtPairSession>>,
    bt_pair_modal: Option<BtPairModal>,
    /// Wave 23: Live OSK preferences (`$XDG_CONFIG_HOME/aurora/osk_prefs.json`).
    osk_prefs: OskPreferences,
    osk_prefs_loaded: bool,
    /// Wave 23: Battery charge-limit policy (`60..=100%`, default `80%`).
    charge_limit_policy: armada_power::ChargeLimitPolicy,
    charge_limit_loaded: bool,
    /// Wave 26 Contract 1 (`A1`): AC/Battery auto-sleep & idle-dim policy (`power_sleep_policy.json`).
    power_sleep_policy: PowerSleepPolicy,
    power_sleep_loaded: bool,
    /// Wave 26: Aurora-local preferred default install drive & removable microSD eject confirmation.
    storage_prefs: StorageUiPrefs,
    storage_prefs_loaded: bool,
    eject_confirm: Option<EjectConfirmState>,
    /// Wave 26 (`A4`): Native Big Picture Wi-Fi password / hidden-SSID / forget modal state.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    wifi_modal: Option<WifiModalState>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    wifi_scanned_once: bool,
    /// P-P1-4: Async picture cache clear in flight.
    cache_clearing: bool,
    /// W06.07: Last observed process-wide wake epoch for immediate Night Mode re-evaluation.
    last_wake_epoch: u64,
    /// W24 P2-03: Last wake epoch for which `Settings -> Display` triggered a one-shot
    /// compositor feedback refresh (HDR + direct-scanout atomics).
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    last_feedback_wake_epoch: Option<u64>,
}

fn current_wake_epoch() -> u64 {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    {
        crate::odin_resume::recovery::global_wake_epoch()
    }
    #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
    {
        0
    }
}

impl SettingsState {
    pub(super) fn observe_family_event(
        &mut self, state: &client::State, event: &client::Event, received: Option<FamilyReceiptStamp>,
    ) {
        self.family_readout.observe(state, event, received, FamilyReceiptStamp::now());
    }

    fn cancel_bt_pair(&mut self) {
        if let Some(session) = self.bt_pair_session.take() {
            if let Some(modal) = self.bt_pair_modal.take() {
                session.answer(modal.prompt.id, bluez_manager::BtPairDecision::Reject);
            }
            session.cancel();
        }
        self.bt_pair_modal = None;
    }

    pub(super) fn stop_input_test(&mut self) {
        // Also called when Big Picture loses visibility or the window loses focus.
        self.cancel_bt_pair();
        self.input_test = None;
    }

    /// Begin ordinary Steam Settings at System without overriding deep links.
    fn initialize_section(&mut self, steam_skin: bool) -> bool {
        if !self.section_initialized {
            self.section_initialized = true;
            if steam_skin {
                self.section = SYSTEM;
            }
        }
        if !steam_skin && self.section == ACCESSIBILITY {
            // The dedicated category is only in SteamSkin. If the live skin
            // changes here, its original controls are still on Display.
            self.open_at(DISPLAY);
            return true;
        }
        false
    }

    /// Open on this section (previews, Quick Access shortcuts).
    pub fn open_at(&mut self, section: usize) {
        self.section_initialized = true;
        self.reset_themes_navigation();
        self.stop_input_test();
        self.section = section.min(sections().len().saturating_sub(1));
        if self.section != BLUETOOTH {
            self.bt_scan = None;
        }
        self.confirm_until = 0.0;
        self.signout_guard = None;
        self.eject_confirm = None;
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        { self.wifi_modal = None; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            if self.section == INTERNET {
                self.wifi_scanned_once = false;
            }
        }
        self.last_row_index = None;
        self.storage_cache = None;
        self.storage_rx = None;
        self.controller_cache = None;
        self.themes = None;
        #[cfg(target_os = "linux")]
        {
            self.proton_cache = None;
        }
    }

    #[cfg(test)]
    pub(super) fn opened_section_for_test(&self) -> usize {
        self.section
    }

    /// A new Settings visit starts on the selected rail, not the previous visit's body.
    /// The per-frame skin fallback must not call this visit-boundary reset.
    pub(super) fn reset_for_reopen(&mut self) {
        self.cancel_bt_pair();
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        { self.wifi_modal = None; }
        self.reset_themes_navigation();
        self.last_focus = None;
        self.last_row_index = None;
        self.root_row_ids.clear();
        self.root_rendered = false;
        self.nav_paused = None;
        self.rows_paused = None;
        self.choice_ids.clear();
        self.choice_can_step_left.clear();
        self.pending_step = None;
    }

    pub(super) fn reset_themes_navigation(&mut self) {
        self.steam_theme_nav.clear();
        self.skin_dropdown.clear();
        self.osk_position_dropdown.clear();
        self.osk_theme_dropdown.clear();
        self.listed_dropdown = ListedDropdown::default();
        self.network_details.clear();
        self.network_transition_focus = None;
        self.storage_detail_parent = None;
        self.storage_transition_focus = None;
        self.storage_return_expected = None;
        self.bluetooth_overview_parent = None;
        self.bluetooth_transition_focus = None;
        self.controller_hub = None;
        self.gap18_advanced_parent = None;
        self.controller_calibration_parent = None;
        self.controller_calibration_transition = None;
    }

    pub(super) fn color_settings(&self) -> color_pass::DisplayColorSettings {
        self.color_engine.settings
    }

    pub(super) fn night_mode_config(&self) -> display_ergonomics::NightModeConfig {
        self.night_mode
    }

    /// Lazily loads `accessibility.json` once without mutating `aurora_decky_live_*`
    /// temp keys (which are published by a single SSoT writer in `BigPicture::frame()`).
    pub(super) fn ensure_accessibility_loaded(&mut self) -> &accessibility::AccessibilityConfig {
        if !self.accessibility_loaded {
            self.accessibility_loaded = true;
            self.accessibility_cfg = load_accessibility_from_disk();
        }
        &self.accessibility_cfg
    }

    /// Sync live Display Color & Night Mode state with `egui::Context` temp storage
    /// (shared with Quick Access Menu) and evaluate the 2-Tier SDR color pipeline plan.
    ///
    /// Strictly bypasses whenever native HDR or Auto-HDR is active (`BypassedForHdr`).
    pub(super) fn active_color_pass_plan(
        &mut self,
        ctx: &egui::Context,
        clock_hm: &str,
    ) -> color_pass::ColorPassPlan {
        ensure_display_color_loaded(self, ctx);
        let _ = self.ensure_accessibility_loaded();
        if let Some(cfg) = ctx.data(|d| {
            d.get_temp::<display_ergonomics::NightModeConfig>(Id::unique("aurora_night_mode_config"))
        }) && cfg != self.night_mode
        {
            self.night_mode = cfg;
        }
        if let Some(eng) = ctx.data(|d| {
            d.get_temp::<color_pass::DisplayColorEngine>(Id::unique("aurora_display_color_engine"))
        }) && eng != self.color_engine
        {
            self.color_engine = eng;
        }

        let env_hdr_on = |key: &str| {
            std::env::var(key).ok().is_some_and(|v| {
                let s = v.trim();
                !s.is_empty()
                    && s != "0"
                    && !s.eq_ignore_ascii_case("false")
                    && !s.eq_ignore_ascii_case("off")
            })
        };
        let env_hdr = env_hdr_on("ENABLE_HDR_WSI")
            || env_hdr_on("DXVK_HDR")
            || env_hdr_on("PROTON_ENABLE_HDR");
        let dock_hdr = self.dock_machine.as_ref().is_some_and(|d| {
            matches!(d.active_plan().mode_state, dock_profile::DockMode::Docked { .. })
                && d.active_plan().auto_hdr_preserved
        });
        let hdr_or_auto_hdr_active = self.color_engine.hdr_guard.is_hdr_protected()
            || env_hdr
            || dock_hdr
            || color_pass::live_output_hdr_active();

        let wake_epoch = current_wake_epoch();
        let woke_recently = wake_epoch != self.last_wake_epoch;
        if woke_recently {
            self.last_wake_epoch = wake_epoch;
        }
        let minute_of_day = if woke_recently {
            Some(super::system::local_minute_of_day())
        } else {
            super::system::parse_hm_to_minute_of_day(clock_hm)
        };
        let night_active = self.night_mode.enabled
            && (!self.night_mode.use_schedule
                || minute_of_day.is_some_and(|m| self.night_mode.schedule.is_active_at(m)));
        let night_mode_strength = if night_active {
            let k = f32::from(self.night_mode.clamped_kelvin());
            let span = (color_pass::TEMPERATURE_DEFAULT_K - color_pass::TEMPERATURE_MIN_K) as f32;
            ((color_pass::TEMPERATURE_DEFAULT_K as f32 - k) / span).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let params = self
            .color_engine
            .to_pass_params(night_active, night_mode_strength)
            .with_colorblind(
                self.accessibility_cfg.colorblind_mode,
                self.accessibility_cfg.colorblind_strength,
            );
        color_pass::evaluate_color_pipeline_for_scanout(
            &params,
            hdr_or_auto_hdr_active,
            color_pass::live_compositor_supports_ctm(),
            color_pass::live_direct_scanout_active(),
        )
    }
}

pub(super) const GENERAL: usize = 0;
pub(super) const DOWNLOADS: usize = 1;
pub(super) const STORAGE: usize = 2;
pub(super) const LIBRARY: usize = 3;
pub(super) const NOTIFICATIONS: usize = 4;
pub(super) const CONTROLLER: usize = 5;
pub(super) const OVERLAY: usize = 6;
pub(super) const APPEARANCE: usize = 7;
pub(super) const ACCOUNT: usize = 8;
#[cfg(target_os = "linux")]
pub(super) const COMPATIBILITY: usize = 9;
#[cfg(target_os = "linux")]
pub(super) const SYSTEM: usize = 10;
#[cfg(not(target_os = "linux"))]
pub(super) const SYSTEM: usize = 9;
#[cfg(target_os = "linux")]
pub(super) const DISPLAY: usize = 11;
#[cfg(not(target_os = "linux"))]
pub(super) const DISPLAY: usize = 10;
#[cfg(target_os = "linux")]
pub(super) const AUDIO: usize = 12;
#[cfg(not(target_os = "linux"))]
pub(super) const AUDIO: usize = 11;
#[cfg(target_os = "linux")]
pub(super) const BLUETOOTH: usize = 13;
#[cfg(not(target_os = "linux"))]
pub(super) const BLUETOOTH: usize = 12;
#[cfg(target_os = "linux")]
pub(super) const INTERNET: usize = 14;
#[cfg(not(target_os = "linux"))]
pub(super) const INTERNET: usize = 13;
#[cfg(target_os = "linux")]
pub(super) const POWER: usize = 15;
#[cfg(not(target_os = "linux"))]
pub(super) const POWER: usize = 14;
#[cfg(target_os = "linux")]
pub(super) const SECURITY: usize = 16;
#[cfg(not(target_os = "linux"))]
pub(super) const SECURITY: usize = 15;
#[cfg(target_os = "linux")]
pub(super) const KEYBOARD: usize = 17;
#[cfg(not(target_os = "linux"))]
pub(super) const KEYBOARD: usize = 16;
#[cfg(target_os = "linux")]
pub(super) const GAME_RECORDING: usize = 18;
#[cfg(not(target_os = "linux"))]
pub(super) const GAME_RECORDING: usize = 17;
pub(super) const ACCESSIBILITY: usize = GAME_RECORDING + 1;
pub(super) const FRIENDS_CHAT: usize = ACCESSIBILITY + 1;
pub(super) const SETTINGS_HOME: usize = FRIENDS_CHAT + 1;
pub(super) const INTERFACE: usize = SETTINGS_HOME + 1;
pub(super) const CLOUD_READOUT: usize = INTERFACE + 1;
pub(super) const FAMILY_READOUT: usize = CLOUD_READOUT + 1;
pub(super) const STORE_SETTINGS: usize = FAMILY_READOUT + 1;
// Appended to the reference rail only; the legacy section table stays unchanged.
const REMOTE_READOUT: usize = STORE_SETTINGS + 1;

/// These local projections are specific to the Steam-style category rail.
fn is_new_local_steam_category(section: usize) -> bool {
    matches!(section, FRIENDS_CHAT | SETTINGS_HOME | INTERFACE | CLOUD_READOUT | FAMILY_READOUT | STORE_SETTINGS)
}

const CHARGE_LIMIT_STEPS_PCT: [u8; 9] = [60, 65, 70, 75, 80, 85, 90, 95, 100];
const RECORDING_MODES: [recording::RecordingMode; 3] = [
    recording::RecordingMode::Off,
    recording::RecordingMode::Manual,
    recording::RecordingMode::Background,
];
const RECORDING_QUALITIES: [recording::RecordingQuality; 3] = [
    recording::RecordingQuality::Low,
    recording::RecordingQuality::Medium,
    recording::RecordingQuality::High,
];
const RECORDING_BUFFER_STEPS_MIN: [u16; 7] = [5, 15, 30, 45, 60, 90, 120];
const RECORDING_STORAGE_STEPS_GB: [u16; 7] = [1, 4, 8, 16, 32, 48, 64];
const DISPLAY_VIBRANCY_STEPS: [f32; 16] = [
    0.5, 0.6, 0.7, 0.8, 0.9, 1.0, 1.1, 1.2, 1.3, 1.4, 1.5, 1.6, 1.7, 1.8, 1.9, 2.0,
];
const NIGHT_MODE_TEMP_STEPS_K: [u16; 9] = [2700, 3000, 3400, 3800, 4200, 4800, 5400, 6000, 6500];
const AUDIO_OUTPUT_KINDS: [audio_mixer::AudioDeviceKind; 5] = [
    audio_mixer::AudioDeviceKind::BuiltInSpeakers,
    audio_mixer::AudioDeviceKind::WiredHeadphones,
    audio_mixer::AudioDeviceKind::HdmiDisplayPort,
    audio_mixer::AudioDeviceKind::BluetoothA2dp,
    audio_mixer::AudioDeviceKind::UsbAudio,
];
const AUDIO_GAIN_STEPS_PCT: [u8; 16] = [
    0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120, 130, 140, 150,
];
const SAFE_VOLUME_STEPS_PCT: [u8; 11] = [50, 60, 70, 80, 90, 100, 110, 120, 130, 140, 150];

/// Explanatory toast copy when the user activates a disabled Toggle row.
pub(crate) fn disabled_toggle_toast(note: &str) -> String {
    let trimmed = note.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else {
        t!("This setting is currently locked and cannot be changed.")
        .to_string()
    }
}

/// PagedSettingsDialog (sp.css 91371): use the 20vw column, with a 240 logical
/// px minimum. On very narrow/high-zoom windows, preserve the detail pane.
pub(crate) fn steam_rail_width(total_w: f32, s: f32) -> f32 {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let total_w = if total_w.is_finite() && total_w > 0.0 { total_w } else { 0.0 };
    // total_w is already in viewport points: only the CSS px minimum scales.
    (total_w * 0.20).max(steam_skin_settings::MIN_RAIL_WIDTH * s).min(total_w * 0.34)
}

const SPEEDS_KBPS: [u32; 7] = [1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000];
const CONNECTIONS: [u32; 6] = [4, 8, 16, 24, 32, 48];

type SettingsEffect = Box<dyn FnOnce(&mut BigPicture, &mut Frame, &egui::Context)>;
enum Act {
    Effect(SettingsEffect),
    Themes(steam_theme_nav::ThemeIntent),
    EnterNetworkDetails,
    EnterBluetoothOverview,
    OpenControllerCalibration,
    OpenControllerPanel(ControllerPanel),
    ControllerPanelNext,
    BackControllerCalibration,
    TestController(pad_test::TestRequest),
    EnterStorageDetails(storage_details::ReadOnlyLibrarySelection),
    ManageStorageApp(model::AppId),
}

fn act(f: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context) + 'static) -> Act {
    Act::Effect(Box::new(f))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SystemGroup { Updates, ClientPackage, Clock, Device }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl SystemGroup {
    fn title(self) -> &'static str {
        match self {
            Self::Updates => t!("Software Updates"),
            Self::ClientPackage => t!("Client update package"),
            Self::Clock => t!("Launcher clock"),
            Self::Device => t!("Device and build information"),
        }
    }
}

enum Row {
    Toggle {
        key: String,
        label: String,
        note: String,
        on: bool,
        enabled: bool,
        act: Act,
    },
    Choice {
        key: String,
        label: String,
        note: String,
        value: String,
        at_start: bool,
        at_end: bool,
        slider_fraction: Option<f32>,
        wide_slider: Option<WideSlider>,
        step: StepAct,
    },
    Button {
        key: String,
        icon: &'static str,
        label: String,
        danger: bool,
        checked: bool,
        act: Act,
    },
    Info {
        label: String,
        value: String,
    },
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    SystemGroupHeading { group: SystemGroup },
    StorageBar {
        label: String,
        detail: String,
        segments: Vec<(f32, Color32)>,
    },
    ColorPreview {
        params: super::color_pass::DisplayColorParams,
        hdr_bypass: bool,
    },
}

fn toggle(key: impl Into<String>, label: &str, note: &str, on: bool, a: Act) -> Row {
    Row::Toggle { key: key.into(), label: label.into(), note: note.into(), on, enabled: true, act: a }
}

fn toggle_enabled(key: impl Into<String>, label: &str, note: &str, on: bool, enabled: bool, a: Act) -> Row {
    Row::Toggle { key: key.into(), label: label.into(), note: note.into(), on, enabled, act: a }
}

/// Map every Big Picture settings section index onto a unified [`steam_skin_settings::SteamSettingsCategory`].
pub(crate) fn section_to_steam_category(
    section: usize,
) -> steam_skin_settings::SteamSettingsCategory {
    use steam_skin_settings::SteamSettingsCategory as C;
    match section {
        GENERAL => C::General,
        DOWNLOADS => C::Downloads,
        STORAGE => C::Storage,
        LIBRARY => C::Library,
        NOTIFICATIONS => C::Notifications,
        CONTROLLER => C::Controller,
        OVERLAY => C::Overlay,
        APPEARANCE => C::Customization,
        ACCOUNT => C::Account,
        #[cfg(target_os = "linux")]
        COMPATIBILITY => C::Compatibility,
        SYSTEM => C::System,
        DISPLAY => C::Display,
        AUDIO => C::Audio,
        BLUETOOTH => C::Bluetooth,
        INTERNET => C::Internet,
        POWER => C::Power,
        SECURITY => C::Security,
        KEYBOARD => C::Keyboard,
        GAME_RECORDING => C::GameRecording,
        ACCESSIBILITY => C::Accessibility,
        FRIENDS_CHAT => C::FriendsChat,
        SETTINGS_HOME => C::Home,
        INTERFACE => C::Interface,
        CLOUD_READOUT => C::Cloud,
        FAMILY_READOUT => C::Family,
        REMOTE_READOUT => C::RemotePlay,
        STORE_SETTINGS => C::Store,
        _ => C::General,
    }
}

pub(crate) fn step_charge_limit_pct(current: u8, delta: i32) -> u8 {
    step_nearest_u8(
        &CHARGE_LIMIT_STEPS_PCT,
        armada_power::clamp_charge_limit_pct(current),
        delta,
    )
}

pub(crate) fn step_recording_mode(
    current: recording::RecordingMode,
    delta: i32,
) -> recording::RecordingMode {
    step_in(&RECORDING_MODES, current, delta)
}

pub(crate) fn step_recording_quality(
    current: recording::RecordingQuality,
    delta: i32,
) -> recording::RecordingQuality {
    step_in(&RECORDING_QUALITIES, current, delta)
}

pub(crate) fn step_recording_buffer_minutes(current: u16, delta: i32) -> u16 {
    step_nearest_u16(&RECORDING_BUFFER_STEPS_MIN, current.clamp(5, 120), delta)
}

pub(crate) fn step_recording_storage_gb(current: u16, delta: i32) -> u16 {
    step_nearest_u16(&RECORDING_STORAGE_STEPS_GB, current.clamp(1, 64), delta)
}

// Recording sliders represent persistent limits, not cyclic menu choices. Row
// activation and focus changes are deliberately not value-editing inputs.

/// Responsive section rail width: keeps Chinese and English section names
/// readable while preserving right-column space at 150% UI scale.
pub(crate) fn nav_column_width(total_w: f32, s: f32) -> f32 {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let total_w = if total_w.is_finite() && total_w > 0.0 { total_w } else { 0.0 };
    let max_w = (total_w * 0.32).min(380.0 * s);
    let min_w = (240.0 * s).min(max_w);
    (total_w * 0.26).clamp(min_w, max_w)
}

/// AuroraDefault keeps its usual rail, 30px gutter and capped content width when
/// there is room. In a narrow resize, padding and gutter yield to the actual pane.
fn default_settings_columns(view: Rect, pad: f32, scale: f32) -> (Rect, Rect) {
    let s = primitives::sanitize_scale(scale);
    let pad = pad.max(0.0).min(view.width().max(0.0) * 0.12);
    let left = view.left() + pad;
    let inner = (view.width() - 2.0 * pad).max(0.0);
    let nav = nav_column_width(inner, s);
    let remaining = (inner - nav).max(0.0);
    let gap = (30.0 * s).min(remaining * 0.25);
    let x = left + nav + gap;
    let width = (remaining - gap).min(1120.0 * s);
    (
        Rect::from_min_max(pos2(left, view.top()), pos2(left + nav, view.bottom())),
        Rect::from_min_max(pos2(x, view.top()), pos2(x + width, view.bottom())),
    )
}

/// Shared by the read-only network and storage detail pages so their rows
/// and controller/pointer targets use the same content span and height floor.
fn settings_detail_row(span: egui::Rangef, top: f32, height: f32, scale: f32) -> Rect {
    Rect::from_min_max(
        pos2(span.min, top),
        pos2(span.max.max(span.min), top + paint::row_height(height, scale)),
    )
}

/// A clipped picker must still have room for its header and one selectable row.
fn settings_picker_fits(screen: Rect, scale: f32) -> bool {
    let s = primitives::sanitize_scale(scale);
    primitives::rect_is_finite(screen) && screen.width() >= 120.0 * s && screen.height() >= 135.0 * s
}

/// Compute row height from wrapped label and note heights so multi-line
/// Chinese labels and descriptions never clip or truncate at 150% scale.
pub(crate) fn compute_row_height(label_h: f32, note_h: f32, has_note: bool, s: f32) -> f32 {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let min_h = (if has_note { 98.0 } else { 76.0 } * s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
    let content_h = if has_note {
        16.0 * s + label_h + 6.0 * s + note_h + 16.0 * s
    } else {
        18.0 * s + label_h + 18.0 * s
    };
    content_h.max(min_h)
}

/// Described Steam fields fit a 40px control plus 12px above/below it.
/// Short single-line rows keep their own density and absolute hit floor.
fn steam_field_height(label_h: f32, note_h: f32, has_note: bool, s: f32) -> f32 {
    let content = label_h + if has_note { 6.0 * s + note_h } else { 0.0 };
    let (padding, minimum) = if has_note {
        let reference = steam_settings_reference_scale(s);
        (2.0 * steam_skin_settings::SETTINGS_FIELD_PAD * reference, 64.0 * reference)
    } else {
        (20.0 * s, 48.0 * s)
    };
    (padding + content).max(minimum).max(steam_skin_settings::MIN_TOUCH_TARGET_PX)
}

/// Use the rail/selector calibration only for matching Steam launcher fields.
/// In-game Settings keeps its existing density and AuroraDefault never uses it.
fn steam_settings_control_scale(scale: f32, launcher: bool) -> f32 {
    if launcher {
        primitives::sanitize_scale(steam_settings_reference_scale(scale))
    } else {
        primitives::sanitize_scale(scale)
    }
}

fn steam_settings_card_gap(s: f32) -> f32 {
    steam_skin_settings::SETTINGS_CARD_GAP * steam_settings_reference_scale(s)
}

/// Preserve gamepad focus inside the right-hand settings pane across value,
/// scale, theme, and hint updates, falling back to the nearest surviving row
/// if a conditional or theme-option row disappears.
pub(crate) fn resolve_row_focus(
    current: Option<Id>,
    rendered: &[Id],
    fallback_index: Option<usize>,
) -> Option<Id> {
    if let Some(id) = current && rendered.contains(&id) {
        return Some(id);
    }
    if rendered.is_empty() {
        return None;
    }
    let idx = fallback_index.unwrap_or(0).min(rendered.len() - 1);
    Some(rendered[idx])
}

fn layout_wrapped(
    painter: &egui::Painter,
    text: &str,
    font: egui::FontId,
    color: Color32,
    max_width: f32,
    max_rows: usize,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_string(), font, color, max_width.max(1.0));
    job.wrap.max_rows = max_rows;
    job.wrap.overflow_character = Some('…');
    painter.layout_job(job)
}

/// Flip one of the app's on/off settings.
fn flag(get: fn(&mut AppFlags) -> &mut bool) -> Act {
    act(move |_, f, _| {
        let flags = f.app.shared_flags();
        let mut l = flags.lock().unwrap_or_else(|e| e.into_inner());
        let v = get(&mut l);
        *v = !*v;
    })
}

fn sections() -> Vec<(&'static str, &'static str)> {
    let mut list = vec![
        (icons::MONITOR, t!("General")),
        (icons::DOWNLOAD, t!("Downloads")),
        (icons::DRIVES, t!("Storage")),
        (icons::BOOKS, t!("Library")),
        (icons::BELL, t!("Notifications")),
        (icons::CONTROLLER, t!("Controller")),
        (icons::STACK, t!("In-game overlay")),
        (icons::PALETTE, t!("Appearance")),
        (icons::USER_CIRCLE, t!("Account")),
    ];
    #[cfg(target_os = "linux")]
    list.push((icons::WINDOWS, t!("Compatibility")));
    list.push((icons::INFO, t!("System")));
    list.push((icons::MONITOR, t!("Display")));
    list.push((icons::SPEAKER_HIGH, t!("Audio")));
    list.push((icons::LINK, t!("Bluetooth")));
    list.push((icons::GLOBE, t!("Internet")));
    list.push((icons::POWER, t!("Power")));
    list.push((icons::SHIELD, t!("Security")));
    list.push((icons::KEYBOARD, t!("Keyboard")));
    list.push((icons::CAMERA, t!("Game Recording")));
    list.push((icons::USER_CIRCLE, t!("Accessibility")));
    list.push((icons::USERS, t!("Friends & Chat")));
    list.push((icons::HOUSE, t!("Home")));
    list.push((icons::MONITOR, t!("Interface")));
    list.push((icons::CLOUD_CHECK, t!("Cloud")));
    list.push((icons::USERS, t!("Family")));
    list.push((icons::STORE, t!("Store")));
    list
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn system_update_summary_rows(
    mut device: Vec<Row>, legacy_before: usize, policy: Row, manual: [Row; 5], steam_launcher: bool, gap2_system: bool,
) -> Vec<Row> {
    let [repo, branch, archive, pending, system_owner] = manual;
    if steam_launcher {
        // Present existing read-only records instead of implying SteamOS
        // update actions or treating a package source as an update channel.
        let mut grouped = vec![
            Row::SystemGroupHeading { group: SystemGroup::Updates },
            policy,
            system_owner,
        ];
        // Package state belongs with client updates, not below hardware diagnostics.
        // Move the two existing facts; never duplicate them or expose an install button.
        let late_package = if gap2_system {
            grouped.extend([Row::SystemGroupHeading { group: SystemGroup::ClientPackage }, archive, pending]);
            None
        } else {
            Some([archive, pending])
        };
        grouped.push(Row::SystemGroupHeading { group: SystemGroup::Device });
        grouped.append(&mut device);
        grouped.extend([repo, branch]);
        if let Some(package) = late_package { grouped.extend(package); }
        grouped
    } else {
        device.insert(legacy_before.min(device.len()), policy);
        device.extend([repo, branch, archive, pending, system_owner]);
        device
    }
}

fn action_row(key: &str, icon: &'static str, label: &str, action: Act) -> Row {
    Row::Button { key: key.into(), icon, label: label.into(), danger: false, checked: false, act: action }
}

/// A Steam launcher surface may use these metrics on any device or aspect ratio.
/// Keep accessible and in-game layouts separate. No device, DPI, or reference-size gate.
fn launcher_settings_unit(screen: Rect, view: Rect, scale: f32) -> Option<f32> {
    if !screen.is_finite() || !screen.is_positive() || !view.is_finite()
        || !view.is_positive() || !scale.is_finite() || scale <= 0.0 { return None; }
    let available = view.intersect(screen);
    if !available.is_positive() { return None; }
    let unit = (available.width() / 1920.0).min(screen.height() / 1080.0).min(scale);
    (unit.is_finite() && unit > 0.0).then_some(unit)
}

pub(super) fn gap7_view_unit(bp: &mut BigPicture, ctx: &egui::Context, view: Rect, scale: f32) -> Option<f32> {
    if !bp.is_steam_skin() || bp.in_game() { return None; }
    let unit = launcher_settings_unit(ctx.content_rect(), view, scale)?;
    let cfg = bp.settings.ensure_accessibility_loaded();
    (!cfg.high_contrast && cfg.ui_text_scale_pct == 100
        && !ctx.data(|d| d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)))
        .then_some(unit)
}

pub(super) fn gap7_unit(bp: &mut BigPicture, ctx: &egui::Context, f: &Frame) -> Option<f32> {
    gap7_view_unit(bp, ctx, f.view, f.s)
}

fn rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, steam_skin: bool, _gap2_system: bool) -> Vec<Row> {
    let flags = *f.app.shared_flags().lock().unwrap_or_else(|e| e.into_inner());
    match bp.settings.section {
        DOWNLOADS => downloads::downloads_rows(f, flags),
        STORAGE => downloads::storage_rows(bp, f, ctx),
        LIBRARY => account::library_rows(bp, f, flags),
        FRIENDS_CHAT => account::friends_chat_rows(flags),
        SETTINGS_HOME => account::home_rows(bp, f, flags),
        INTERFACE => account::interface_rows(f, flags),
        CLOUD_READOUT => cloud_readout::rows(flags.cloud, f.app.prefs.bp_manage_screenshots_after_game),
        REMOTE_READOUT => gap1a::remote_rows(),
        FAMILY_READOUT => security::family_readout_rows(bp, f, ctx),
        STORE_SETTINGS => account::store_rows(bp, f),
        NOTIFICATIONS => notifications::notification_rows(bp, flags),
        CONTROLLER => controller::controller_rows(bp, f, ctx, steam_skin),
        OVERLAY => notifications::overlay_rows(flags),
        APPEARANCE => notifications::appearance_rows(bp, f, ctx),
        ACCOUNT => account::account_rows(bp, f, flags),
        #[cfg(target_os = "linux")]
        COMPATIBILITY => notifications::compatibility_rows(bp),
        SYSTEM => system::system_rows(bp, f, ctx, steam_skin, _gap2_system),
        ACCESSIBILITY => accessibility_rows(bp, f.app.prefs.bigpicture_instant_menus, steam_skin),
        DISPLAY => display::display_rows(bp, f, ctx, steam_skin),
        AUDIO => system::audio_rows(bp, f, ctx),
        BLUETOOTH => system::bluetooth_rows(bp, f, ctx),
        INTERNET => system::internet_rows(bp, f, ctx),
        POWER => power::power_rows(bp, f, ctx),
        SECURITY => family_pin_rows(bp, "sec-pin"),
        KEYBOARD => notifications::keyboard_rows(bp, ctx),
        GAME_RECORDING => system::game_recording_rows(),
        _ => account::general_rows(bp, f, flags),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsColumnMove { Stay, ReturnToRail, EnterRows }

fn settings_column_move(
    dir: Option<Dir>, source: Option<Id>, source_is_nav: bool, rows: &[Id],
    step_left: bool, root: bool,
) -> SettingsColumnMove {
    if !root { return SettingsColumnMove::Stay; }
    match (dir, source) {
        (Some(Dir::Left), Some(id)) if !step_left
            && (rows.contains(&id) || (!source_is_nav && !super::is_bar_id(id))) =>
                SettingsColumnMove::ReturnToRail,
        (Some(Dir::Right), Some(_)) if source_is_nav => SettingsColumnMove::EnterRows,
        _ => SettingsColumnMove::Stay,
    }
}

fn nav_id(i: usize) -> Id {
    Id::unique(("bp-set-nav", i))
}

/// Keep an assigned row visible through resizes and asynchronous row changes.
/// A wheel, stick or pointer can deliberately scroll away from that row.
fn follow_row(
    paused: &mut Option<Id>,
    row: Option<(Id, f32, f32)>,
    manual: bool,
    navigating: bool,
) -> Option<(f32, f32)> {
    let Some((id, top, bottom)) = row else {
        *paused = None;
        return None;
    };
    if navigating || *paused != Some(id) {
        *paused = None;
    }
    if manual {
        *paused = Some(id);
    }
    paused.is_none().then_some((top, bottom))
}

/// When focus returns to the first actionable row, extend the reveal span to
/// `0.0` so leading non-focusable `Row::Info` cards above it are never clipped
/// at the top edge—provided `0.0..=bottom` fits within the viewport.
fn adjust_first_row_reveal(
    reveal: Option<(f32, f32)>,
    focused: Option<Id>,
    first_row: Option<(Id, f32, f32)>,
    view: f32,
) -> Option<(f32, f32)> {
    let (a, b) = reveal?;
    if let Some((first_id, _, _)) = first_row
        && focused == Some(first_id)
        && a > 0.0
        && b.is_finite()
        && view.is_finite()
        && b <= view
    {
        return Some((0.0, b));
    }
    Some((a, b))
}

/// Compute adaptive height for a wrapped SteamOS `Row::Info` card (stacked
/// label + multi-line value) while preserving the minimum row/touch height.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn steam_system_group_rect(origin: egui::Pos2, width: f32, scale: f32) -> Rect {
    let s = primitives::sanitize_scale(scale);
    Rect::from_min_size(origin + vec2(0.0, 24.0 * s), vec2(width, 24.0 * s))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct SteamSystemStatus {
    label: std::sync::Arc<egui::Galley>,
    value: Option<std::sync::Arc<egui::Galley>>,
    pad: f32,
    label_width: f32,
    value_width: f32,
    stacked: bool,
    gap: f32,
    height: f32,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn layout_steam_system_status(
    p: &Painter, label: &str, value: &str, width: f32, scale: f32,
) -> SteamSystemStatus {
    let s = primitives::sanitize_scale(scale);
    let pad = steam_skin_settings::settings_field_inset(width, s);
    let inner = (width - 2.0 * pad).max(1.0);
    let stacked = !value.is_empty() && inner < 320.0 * s;
    let gap = if stacked { 4.0 * s } else { 16.0 * s };
    let (label_width, value_width) = if value.is_empty() {
        (inner, 0.0)
    } else if stacked {
        (inner, inner)
    } else {
        let value_width = inner * 0.50;
        ((inner - value_width - gap).max(1.0), value_width)
    };
    let layout = |text: &str, col, max_width, max_rows, break_anywhere| {
        let mut job = egui::text::LayoutJob::simple(text.into(), w::font(16.0 * s), col, max_width);
        job.wrap.max_rows = max_rows;
        job.wrap.break_anywhere = break_anywhere;
        job.wrap.overflow_character = Some('…');
        p.layout_job(job)
    };
    let label = layout(label, steam_skin_settings::COLOR_SETTING_LABEL, label_width, 2, true);
    let value = (!value.is_empty()).then(|| {
        layout(value, steam_skin_settings::COLOR_SETTING_SECONDARY, value_width, if stacked { 4 } else { 3 }, false)
    });
    let label_h = label.size().y;
    let value_h = value.as_ref().map_or(0.0, |g| g.size().y);
    let content_h = if stacked { label_h + gap + value_h } else { label_h.max(value_h) };
    let height = (content_h + 22.0 * s).max(47.0 * s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
    SteamSystemStatus { label, value, pad, label_width, value_width, stacked, gap, height }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn paint_steam_system_status(p: &Painter, row: Rect, status: SteamSystemStatus) {
    let label_h = status.label.size().y;
    let left = row.left() + status.pad;
    let right = row.right() - status.pad;
    let value_h = status.value.as_ref().map_or(0.0, |g| g.size().y);
    let label_top = if status.stacked {
        row.center().y - (label_h + status.gap + value_h) * 0.5
    } else {
        row.center().y - label_h * 0.5
    };
    let label_right = if status.stacked { right } else { (left + status.label_width).min(right) };
    let label_clip = Rect::from_min_max(pos2(left, row.top()), pos2(label_right, row.bottom()));
    p.with_clip_rect(label_clip).galley(
        pos2(left, label_top), status.label, steam_skin_settings::COLOR_SETTING_LABEL,
    );
    if let Some(value) = status.value {
        let value_top = if status.stacked { label_top + label_h + status.gap } else { row.center().y - value_h * 0.5 };
        let value_left = if status.stacked { left } else { right - status.value_width };
        let text_x = if status.stacked { left } else { (right - value.size().x).max(value_left) };
        let value_clip = Rect::from_min_max(pos2(value_left, row.top()), pos2(right, row.bottom()));
        p.with_clip_rect(value_clip).galley(
            pos2(text_x, value_top), value, steam_skin_settings::COLOR_SETTING_SECONDARY,
        );
    }
}

fn steam_wrapped_info_row_height(label_h: f32, value_h: f32, s: f32) -> f32 {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let min_h = (steam_skin_settings::STANDARD_ROW_HEIGHT * s)
        .max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
    let label_h = if label_h.is_finite() { label_h.max(0.0) } else { 0.0 };
    let value_h = if value_h.is_finite() { value_h.max(0.0) } else { 0.0 };
    (label_h + 6.0 * s + value_h + 24.0 * s).max(min_h)
}

fn settings_rows_for_skin(bp: &BigPicture, mut rows: Vec<Row>, steam_skin: bool) -> Vec<Row> {
    if !steam_skin {
        return rows;
    }
    if controller_calibration_scope(bp) && !controller_calibration_active(bp) && bp.settings.controller_hub.is_none() {
        let mut inventory = steam_controller_inventory_first(rows, Row::Button {
            key: CONTROLLER_CALIBRATION_ENTRY.into(),
            icon: icons::CONTROLLER,
            label: controller_calibration_title().into(),
            danger: false,
            checked: false,
            act: Act::OpenControllerCalibration,
        });
        let at = inventory.iter().position(|r| matches!(r, Row::Button { key, .. }
            if key == CONTROLLER_CALIBRATION_ENTRY)).map_or(0, |i| i + 1);
        inventory.insert(at, hub_button(HUB_ENTRY, hub_title(HubPane::Overview), act(|bp, _, _| open_hub(bp))));
        for (offset, (panel, icon)) in [(ControllerPanel::GUIDE, icons::QUESTION), (ControllerPanel::WIZARD, icons::CONTROLLER)].into_iter().enumerate() {
            inventory.insert(at + 1 + offset, panel_button(panel_entry(panel), icon, panel_title(panel), Act::OpenControllerPanel(panel)));
        }
        return inventory;
    }
    if bp.settings.section == BLUETOOTH {
        rows.insert(0, Row::Button {
            key: bluetooth_overview::ENTRY_KEY.into(),
            icon: icons::INFO,
            label: t!("Bluetooth device overview").into(),
            danger: false,
            checked: false,
            act: Act::EnterBluetoothOverview,
        });
        return rows;
    }
    if bp.settings.section == INTERNET {
        rows.insert(0, Row::Button {
            key: network_details::ENTRY_KEY.into(),
            icon: icons::LINK,
            label: t!("Network details").into(),
            danger: false,
            checked: false,
            act: Act::EnterNetworkDetails,
        });
        return rows;
    }
    steam_theme_nav::project_real_rows(bp, rows)
}

#[derive(Clone)]
struct StorageDetailParent {
    selected: storage_details::ReadOnlyLibrarySelection,
    row_index: Option<usize>,
    pos: f32,
    target: f32,
}

const STORAGE_DETAILS_MAX_AGE: Duration = Duration::from_secs(15);

struct BluetoothOverviewParent {
    row_index: Option<usize>,
    pos: f32,
    target: f32,
}

const CONTROLLER_CALIBRATION_ENTRY: &str = "ctrl-open-calibration-test";
const CONTROLLER_CALIBRATION_BACK: &str = "ctrl-back-calibration-test";

struct ControllerCalibrationParent {
    // The hub and wizard never own input together. A guide can suspend a hub overview.
    return_hub: Option<ControllerHub>,
    panel: ControllerPanel,
    row_index: Option<usize>,
    scroll: f32,
    scroll_target: f32,
}

fn focus_current_section_rail(bp: &mut BigPicture) {
    let rail = nav_id(bp.settings.section);
    bp.focus.redirect_direction(rail);
    bp.settings.last_focus = Some(rail);
    bp.settings.last_row_index = None;
    bp.settings.nav_paused = None;
    bp.settings.rows_paused = None;
    bp.settings.pending_step = None;
}

fn back_from_root_body(bp: &mut BigPicture) -> bool {
    if !matches!(bp.page(), Page::Settings) || !bp.is_steam_skin() || !bp.settings.root_rendered
        || bp.settings.eject_confirm.is_some() || bp.settings.input_test.is_some()
        || settings_dropdown_open(bp) || bp.settings.steam_theme_nav.is_open()
        || bp.settings.network_details.is_open() || bp.settings.storage_detail_parent.is_some()
        || bp.settings.bluetooth_overview_parent.is_some() || bp.settings.controller_hub.is_some()
        || bp.settings.gap18_advanced_parent.is_some() || controller_calibration_active(bp)
    {
        return false;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if bp.settings.wifi_modal.is_some() { return false; }
    // The rail/top bar wins even if the cached body id vanished in the previous frame.
    // B on a choice returns to the rail; only Left adjusts a non-minimum choice.
    let Some(id) = bp.focus.current.or(bp.settings.last_focus) else { return false; };
    if super::is_bar_id(id) || (0..=REMOTE_READOUT).any(|i| id == nav_id(i)) {
        return false;
    }
    focus_current_section_rail(bp);
    true
}

/// One active Settings layer handles Back, before the launcher pops the page.
pub(super) fn consume_active_settings_back(bp: &mut BigPicture) -> bool {
    if matches!(bp.page(), Page::Settings) {
        if system::cancel_pair_back(bp) { return true; }
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        if system::wifi_back(bp) { return true; }
    }
    (listed_dropdown_root(bp) && consume_listed_back(bp)) || consume_skin_dropdown_back(bp)
        || consume_osk_position_back(bp) || consume_osk_theme_back(bp)
        || close_storage_details(bp)
        || close_network_details(bp) || close_bluetooth_overview(bp)
        || navigate_controller_panel(bp, false) || back_hub(bp) || gap18_inventory::back(bp) || consume_themes_back(bp)
        || back_from_root_body(bp)
}

#[derive(Clone, Copy)]
struct SettingsActionField {
    title: Rect,
    button: Rect,
    icon: egui::Pos2,
}

fn settings_action_card_height(label_h: f32, scale: f32) -> f32 {
    let s = primitives::sanitize_scale(scale);
    (label_h + 24.0 * s).max(64.0 * s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX)
}

fn settings_action_field(row: Rect, scale: f32) -> Option<SettingsActionField> {
    let s = primitives::sanitize_scale(scale);
    // Keep the existing single-column layout on narrow screens rather than
    // leave room for neither a localized title nor a usable action label.
    if !row.is_positive() || row.width() < 240.0 * s {
        return None;
    }
    let pad = steam_skin_settings::settings_field_inset(row.width(), s);
    let button_w = (160.0 * s).min(row.width() * 0.40);
    let button_h = (40.0 * s).min(row.height());
    let button = Rect::from_min_size(
        pos2(row.right() - pad - button_w, row.center().y - button_h * 0.5),
        vec2(button_w, button_h),
    );
    let title = Rect::from_min_max(
        pos2(row.left() + pad + 32.0 * s, row.top()),
        pos2(button.left() - 12.0 * s, row.bottom()),
    );
    title.is_positive().then_some(SettingsActionField {
        title,
        button,
        icon: pos2(row.left() + pad + 12.0 * s, row.center().y),
    })
}

fn paint_settings_action_field(
    p: &Painter, field: SettingsActionField, leading_icon: &str, title: &std::sync::Arc<egui::Galley>,
    title_color: Color32, button: &str, focused: bool, s: f32,
) {
    if !title.job.text.is_empty() {
        p.text(field.icon, Align2::CENTER_CENTER, leading_icon, w::font(24.0 * s), title_color);
        p.with_clip_rect(field.title.intersect(p.clip_rect())).galley(
            pos2(field.title.left(), field.title.center().y - title.size().y * 0.5),
            title.clone(), title_color,
        );
    }
    let (fill, ink) = if focused {
        (steam_skin_settings::COLOR_FOCUS_PILL, steam_skin_settings::COLOR_FOCUS_TEXT)
    } else {
        (steam_skin_settings::COLOR_SETTING_SELECTOR, steam_skin_settings::COLOR_SETTING_LABEL)
    };
    let p = p.with_clip_rect(field.button.intersect(p.clip_rect()));
    p.rect_filled(field.button, paint::radius(2.0 * s), fill);
    paint::line(&p, field.button.center(), Align2::CENTER_CENTER, button, w::font(16.0 * s),
        ink, (field.button.width() - 16.0 * s).max(0.0));
}

fn display_color_labels<'a>(key: &str, label: &'a str) -> Option<(&'static str, &'a str)> {
    display_color_action_field(key, label).map(|button| (t!("Display colors"), button))
}

fn display_color_action_field<'a>(key: &str, label: &'a str) -> Option<&'a str> {
    (key == DISPLAY_COLOR_DISCLOSURE).then_some(label)
}

fn steam_step_value_font(steam_skin: bool, scale: f32) -> egui::FontId {
    if steam_skin { w::font(16.0 * scale) } else { w::font_medium(22.0 * scale) }
}

// Gap2: session-only clock zone. Offsets are explicitly fixed, not claims
// about a city's future DST rules. Index zero always delegates to the OS.
const GAP2_CLOCK_ZONES: [(&str, &str, Option<i16>); 6] = [
    ("Follow system", "跟随系统", None),
    ("UTC", "协调世界时 (UTC)", Some(0)),
    ("UTC+06:30 Yangon", "UTC+06:30 仰光", Some(390)),
    ("UTC+07:00 Bangkok", "UTC+07:00 曼谷", Some(420)),
    ("UTC+08:00 Beijing", "UTC+08:00 北京", Some(480)),
    ("UTC+08:00 Singapore", "UTC+08:00 新加坡", Some(480)),
];

fn gap2_clock_at(zone: usize, seconds: u64) -> Option<String> {
    let offset = i64::from(GAP2_CLOCK_ZONES.get(zone)?.2?);
    let minute = (((seconds / 60) % 1440) as i64 + offset).rem_euclid(1440);
    Some(format!("{:02}:{:02}", minute / 60, minute % 60))
}

impl SettingsState {
    pub(super) fn gap2_session_clock(&self) -> Option<String> {
        if self.gap2_clock_zone == 0 { return None; }
        let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        gap2_clock_at(self.gap2_clock_zone, seconds)
    }
}

/// Anchor to the device section's stable identity, not its translated title
/// or ordinal. Earlier update/package groups may grow without moving the clock.
fn gap2_system_clock_slot(rows: &[Row]) -> usize {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    if let Some(i) = rows.iter().position(|row| matches!(row, Row::SystemGroupHeading { group: SystemGroup::Device })) {
        return i;
    }
    1.min(rows.len())
}

fn insert_gap2_clock(rows: &mut Vec<Row>, zone: usize) {
    let i = gap2_system_clock_slot(rows);
    rows.insert(i, gap2_timezone_row(zone));
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    if matches!(rows.get(i + 1), Some(Row::SystemGroupHeading { group: SystemGroup::Device })) {
        rows.insert(i, Row::SystemGroupHeading { group: SystemGroup::Clock });
    }
}

/// Existing W10/ref rasters: update cards occupy 122 px, the time-zone card
/// 183 px at the 1.9 control scale. Wrapped content remains the lower bound.
fn gap2_system_card_height(measured: f32, control_scale: f32, time_zone: bool) -> f32 {
    measured.max((if time_zone { 96.0 } else { 64.0 }) * primitives::sanitize_scale(control_scale))
}

fn gap2_timezone_row(current: usize) -> Row {
    let i = current.min(GAP2_CLOCK_ZONES.len() - 1);
    let labels = GAP2_CLOCK_ZONES.map(|(en, _, _)| i18n::tr(en));
    choice("sys-launcher-clock-zone", t!("Launcher clock time zone"),
        t!("This session only. Does not change system time."),
        labels[i].into(), i == 0, i + 1 == labels.len(), menu_step(labels, Some(i),
            |bp, _, _, change| {
                bp.settings.gap2_clock_zone = change.index(GAP2_CLOCK_ZONES.len(), bp.settings.gap2_clock_zone);
            }))
}

fn gap2_hub_help_row() -> Row {
    Row::Button { key: GAP2_HUB_HELP.into(), icon: icons::QUESTION,
        label: t!("About the current button layout").into(),
        danger: false, checked: false, act: act(|bp, _, _| enter_hub_pane(bp, HubPane::Help)) }
}

fn steam_settings_row_item(
    focus: &mut Focus, ui: &Ui, painter: &Painter, id: Id, rect: Rect, clip: Rect, scale: f32, gap2: bool,
) -> Hit {
    let hit = focus.item(ui, id, rect, clip, Place::Bar);
    if gap2 && hit.focused && rect.intersects(clip) {
        painter.with_clip_rect(painter.clip_rect().intersect(clip))
            .rect_filled(rect, paint::radius(2.0 * scale), Color32::from_rgb(56, 58, 65));
    } else {
        steam_skin_settings::paint_settings_field_card(painter, rect, hit.focused, scale);
    }
    hit
}

fn route_settings_action(
    picked: &mut Option<Act>,
    actions: &mut Vec<Action>,
    activated: bool,
    disabled_note: Option<&str>,
    act: Act,
) {
    if activated {
        if let Some(note) = disabled_note {
            actions.push(Action::Toast(disabled_toggle_toast(note)));
        } else {
            *picked = Some(act);
        }
    }
}

fn settings_reference_accessible(bp: &mut BigPicture, ui: &Ui) -> bool {
    let cfg = bp.settings.ensure_accessibility_loaded();
    !cfg.high_contrast && cfg.ui_text_scale_pct == 100
        && !ui.ctx().data(|d| d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false))
}

/// Shared by the reference-only settings, family shell and collection rail.
fn settings_shell_reference(bp: &mut BigPicture, ui: &Ui, view: Rect, scale: f32, eligible: bool) -> Option<gap1a::Reference> {
    let steam_launcher = eligible && bp.is_steam_skin() && !bp.in_game();
    gap1a::Reference::detect(ui.ctx().content_rect(), view, scale, ui.ctx().pixels_per_point(),
        steam_launcher, || settings_reference_accessible(bp, ui))
}

pub(super) fn gap8_shell_unit(bp: &mut BigPicture, ui: &Ui, view: Rect, scale: f32, eligible: bool) -> Option<f32> {
    settings_shell_reference(bp, ui, view, scale, eligible).map(|r| r.unit)
}

fn gap19_security_order(row: &Row) -> u8 {
    match row {
        Row::Info { .. } => 0,
        Row::Toggle { key, .. } if key == "sec-pin-wake" => 1,
        Row::Toggle { key, .. } if key == "sec-pin-desktop" => 2,
        _ => 3,
    }
}

// Do not fold a new/unknown warning or action under the local disclosure.
fn w201_security_role(row: &Row) -> u8 {
    match gap19_security_order(row) {
        3 if !matches!(gap8_download_key(row), "sec-pin-set" | "sec-pin-lock" | "sec-pin-unlock"
            | "sec-pin-remove" | "sec-pin-login" | "sec-pin-restrict") => 4,
        role => role,
    }
}

mod gap19_presentation {
    /// Keep native row objects (including their values, focus keys and actions).
    /// Only collapse known page shapes, with one readout and one of each primary switch.
    pub(super) fn project<T>(rows: &mut Vec<T>, open: bool, rank: impl Fn(&T) -> u8) -> bool {
        let mut counts = [0usize; 4];
        for row in rows.iter() {
            let Some(n) = counts.get_mut(usize::from(rank(row))) else { return false; };
            *n += 1;
        }
        rows.sort_by_key(&rank);
        if counts[..3] != [1, 1, 1] || counts[3] == 0 { return false; }
        if !open { rows.retain(|row| rank(row) < 3); }
        true
    }

    pub(super) fn summary_height(unit: f32, wrapped_text_height: f32) -> f32 {
        (84.0 * unit).max(wrapped_text_height + 16.0 * unit)
    }

    #[cfg(test)]
    #[test]
    fn w201_projection_preserves_state_order_and_unknown_rows() {
        let source = [(3, "set", false), (2, "desktop", false), (3, "login", true),
            (1, "wake", true), (0, "configured", true)];
        let mut rows = source.to_vec();
        assert!(project(&mut rows, false, |r| r.0));
        assert_eq!(rows, [source[4], source[3], source[1]]);
        let mut rows = source.to_vec();
        assert!(project(&mut rows, true, |r| r.0));
        assert_eq!(rows, [source[4], source[3], source[1], source[0], source[2]]);
        for shape in [vec![0, 0, 1, 2, 3], vec![0, 1, 3], vec![0, 1, 2], vec![0, 1, 2, 4]] {
            let mut rows = shape.clone();
            assert!(!project(&mut rows, false, |r| *r));
            assert_eq!(rows, shape);
        }
    }

    #[cfg(test)]
    #[test]
    fn w201_security_card_uses_real_frame_height_and_grows_when_wrapped() {
        assert_eq!(summary_height(1.0, 30.0), 84.0);
        assert_eq!(summary_height(0.5, 15.0), 42.0);
        assert_eq!(summary_height(1.0, 98.0), 114.0);
    }
}

/// The reference card is y262..345 at 1080p; permit growth for translations and real notices.
fn w201_security_summary(p: &Painter, at: egui::Pos2, width: f32, unit: f32,
    value: &str, open: bool, focused: bool) -> Rect {
    let inset = 23.0 * unit;
    let gap = 16.0 * unit;
    let room = (width - 2.0 * inset - gap).max(2.0);
    let right_room = (room * 0.40).max(1.0);
    let left_room = (room - right_room).max(1.0);
    let ink = if focused { Color32::WHITE } else { steam_skin_settings::COLOR_SETTING_SECONDARY };
    let left = layout_wrapped(p, t!("Choose when to show the lock screen."), w::font(23.0 * unit), ink, left_room, usize::MAX);
    let legend = format!("{} · {}  {}", value, t!("Local PIN settings"),
        if open { "−" } else { "+" });
    let right = layout_wrapped(p, &legend, w::font(23.0 * unit), ink, right_room, usize::MAX);
    let h = gap19_presentation::summary_height(unit, left.size().y.max(right.size().y));
    let r = Rect::from_min_size(at, vec2(width, h));
    let qp = p.with_clip_rect(r.intersect(p.clip_rect()));
    qp.rect_filled(r, paint::radius(3.0 * unit), if focused { Color32::from_rgb(56, 58, 65) }
        else { Color32::from_rgb(35, 38, 46) });
    qp.galley(pos2(r.left() + inset, r.center().y - left.size().y * 0.5), left, ink);
    qp.galley(pos2(r.right() - inset - right.size().x, r.center().y - right.size().y * 0.5), right, ink);
    r
}

fn gap8_download_key(row: &Row) -> &str {
    match row {
        Row::Choice { key, .. } | Row::Button { key, .. } | Row::Toggle { key, .. } => key,
        _ => "",
    }
}

/// The settings page: scrollable sections on the left, scrollable rows on the right.
pub fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame) -> f32 {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if f.app.demo {
        pad_test::fixture(bp, ui.ctx());
        if bp.settings.input_test.is_some() {
            return f.view.height();
        }
    }
    let s = f.s;
    let steam_skin = current_active_skin(ui.ctx(), &mut bp.settings).is_steam_game_mode();
    if bp.settings.initialize_section(steam_skin) {
        bp.focus.current = None;
    }
    if system::show_bt_pair_modal(bp, ui, f) {
        return f.view.height();
    }
    if show_eject_confirm_modal(bp, ui, f, steam_skin) {
        return f.view.height();
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if show_wifi_modal(bp, ui, f, steam_skin) {
        return f.view.height();
    }
    if steam_skin {
        steam_theme_nav::apply_transition_focus(bp);
        apply_network_transition_focus(bp);
        apply_storage_transition_focus(bp);
        apply_bluetooth_transition_focus(bp);
        apply_controller_calibration_transition(bp);
        // The published Bluetooth overview must never enter the Bluetooth
        // root builder, which drains its worker and schedules real probes.
        if show_bluetooth_overview(bp, ui, f.view, f.pad, f.s, Instant::now()) {
            return f.view.height();
        }
        if bp.settings.bluetooth_overview_parent.is_some() {
            bp.settings.bluetooth_overview_parent = None;
        }
        // Storage root owns scanner/probe, default library and eject. The
        // read-only child must never build those rows or drain that probe.
        if storage_details_open(bp) {
            draw_cached_storage_details(bp, ui, f.view, f.pad, f.s, &f.app.local.libraries, Instant::now());
            return f.view.height();
        }
        if bp.settings.storage_detail_parent.is_some() {
            bp.settings.storage_detail_parent = None;
        }
        // Never build the live Internet root while displaying this child:
        // rows(INTERNET) may poll RTC diagnostics and queue a Wi-Fi scan.
        if network_details_open(bp) {
            draw_network_details_page(bp, ui, f);
            return f.view.height();
        }
        if bp.settings.network_details.is_open() {
            bp.settings.network_details.clear();
        }
    } else {
        bp.settings.reset_themes_navigation();
    }
    if bp.settings.section != BLUETOOTH && bp.settings.bt_scan.is_some() {
        bp.settings.bt_scan = None;
    }
    let left = f.view.left() + f.pad;
    let top = f.view.top() + 8.0 * s - 88.0 * s * bp.bar_hide;
    let p = ui.painter().clone();
    let steam_launcher = !bp.in_game();
    let steam_layout = steam_skin.then(|| steam_settings_paint_layout(f.view, s, steam_launcher));
    let body_top = if let Some(layout) = steam_layout {
        paint_steam_settings_columns(&p, layout);
        layout.list.top()
    } else {
        p.text(pos2(left, top), Align2::LEFT_TOP, t!("Settings"), w::font_bold(38.0 * s), f.t.text);
        top + 68.0 * s
    };

    let reference = settings_shell_reference(bp, ui, f.view, s,
        steam_skin && steam_launcher);
    if let Some(reference) = reference && gap3::show(bp, ui, f, reference) {
        return f.view.height();
    }
    if reference.is_none() {
        gap3::restore_legacy_focus(bp);
        gap18_inventory::restore_flat(bp);
    }
    let semantic_rows = gap1a::has_semantic_rows(steam_skin, steam_launcher);
    let mut list = sections();
    if semantic_rows {
        list.push((icons::MONITOR, t!("Remote Play")));
    } else if bp.settings.section == REMOTE_READOUT {
        // The notice was visible, then the launcher/skin scope changed: don't
        // leave a hidden remote slot or a stale detail ID owning input.
        bp.settings.section = if steam_skin { FAMILY_READOUT } else { GENERAL };
        bp.focus.current = Some(nav_id(bp.settings.section));
        bp.settings.last_focus = None;
        bp.settings.last_row_index = None;
        let scroll = bp.scroller("rows");
        scroll.pos = 0.0;
        scroll.target = 0.0;
    }
    bp.settings.section = bp.settings.section.min(list.len().saturating_sub(1));
    if !steam_skin && is_new_local_steam_category(bp.settings.section) {
        bp.settings.section = GENERAL;
        bp.focus.current = Some(nav_id(GENERAL));
        bp.settings.last_focus = None;
    }
    let cur = bp.focus.current;
    // begin() has already taken its geometric step. Use the registered
    // pre-step item, not a tentative top-bar/same-column neighbour.
    let source = bp.focus.direction_source().map(|(id, _)| id);
    let is_nav = |id: Option<Id>| (0..list.len()).any(|i| id == Some(nav_id(i)));
    let is_tab = |id: Option<Id>| super::TABS.iter().any(|tab| id == Some(super::tab_id(*tab)));
    let dir = bp.focus.last_dir;
    let skin_overlay = settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp, ui.ctx());

    let root_owns_input = steam_skin && !skin_overlay
        && !bp.settings.steam_theme_nav.is_open() && bp.settings.controller_hub.is_none()
        && bp.settings.gap18_advanced_parent.is_none() && !controller_calibration_active(bp);
    let was = if root_owns_input { source.or(bp.settings.last_focus) } else { bp.settings.last_focus };
    let from_row = was.is_some() && !is_nav(was) && !is_tab(was)
        && !(root_owns_input && was.is_some_and(super::is_bar_id));
    let column_move = settings_column_move(dir, was, is_nav(was), &bp.settings.root_row_ids,
        was.is_some_and(|id| bp.settings.choice_can_step_left.contains(&id)), root_owns_input);

    // Intercept Left/Right on Choice rows so D-pad adjusts values directly instead of leaving rows.
    bp.settings.pending_step = None;
    let mut handled_choice_dir = false;
    if let (Some(was_id), Some(d @ (Dir::Left | Dir::Right))) = (was, dir)
        && !skin_overlay && from_row
        && bp.settings.choice_ids.contains(&was_id)
    {
        if d == Dir::Right {
            bp.focus.current = Some(was_id);
            bp.settings.pending_step = Some((was_id, 1));
            handled_choice_dir = true;
        } else if d == Dir::Left && bp.settings.choice_can_step_left.contains(&was_id) {
            bp.focus.current = Some(was_id);
            bp.settings.pending_step = Some((was_id, -1));
            handled_choice_dir = true;
        }
    }

    if column_move == SettingsColumnMove::ReturnToRail {
        focus_current_section_rail(bp);
    } else if column_move == SettingsColumnMove::EnterRows {
        // Keep the actual source category selected until the current body has
        // registered a real first row (including rows initially offscreen).
        if let Some(id) = was { bp.focus.redirect_direction(id); }
    } else if !skin_overlay && !handled_choice_dir {
        if bp.focus.moved && is_nav(cur) && from_row {
            bp.focus.current = if dir == Some(Dir::Left) { Some(nav_id(bp.settings.section)) } else { was };
        }
        // The columns aren't the same height: nothing may be right beside you.
        if !bp.focus.moved && dir == Some(Dir::Left) && from_row && cur == was {
            bp.focus.current = Some(nav_id(bp.settings.section));
        }
    }
    let into_rows = column_move == SettingsColumnMove::EnterRows
        || (!root_owns_input && !skin_overlay && !handled_choice_dir && dir == Some(Dir::Right)
            && is_nav(was) && !is_tab(cur) && (bp.focus.moved || cur == was));
    bp.settings.last_focus = bp.focus.current;

    let reduced_motion = f.app.prefs.bigpicture_instant_menus;

    let (x, width, enter_rows) =
        gap1a::rail::draw(bp, ui, f, steam_layout, body_top, &list, semantic_rows, skin_overlay);

    // Read section *after* processing the rail hit, so drawing and input agree on the same frame.
    let gap_group = gap1a::Group::for_section(bp.settings.section).filter(|_| semantic_rows);
    let gap7_screen = reference.is_some() && matches!(bp.settings.section, SETTINGS_HOME | LIBRARY);
    let gap8_downloads = reference.is_some() && bp.settings.section == DOWNLOADS;
    let order_downloads = bp.settings.section == DOWNLOADS
        && super::gap8::order_downloads(steam_skin && steam_launcher, client::STANDALONE_ARM, reference.is_some());
    let download_unit = super::gap8::download_flow_unit(order_downloads, reference.map(|r| r.unit), s,
        || settings_reference_accessible(bp, ui));
    let gap19_security = reference.is_some() && bp.settings.section == SECURITY;
    let gap1b_cards = reference.is_some() && gap1a::gap1b_cards(bp.settings.section);
    let gap_style = reference.filter(|_| gap_group.is_some() || gap7_screen || gap8_downloads || gap19_security || gap1b_cards);
    let (x, width) = gap_style.zip(steam_layout).map_or((x, width),
        |(style, layout)| style.columns(f.view, layout.pane));
    let gap2_system = steam_skin && steam_launcher && bp.settings.section == SYSTEM
        && reference.is_some();
    let scroll_shell_heading = gap2_system || download_unit.is_some();
    let header_scrolls = scroll_shell_heading || (gap_style.is_some() && gap1a::heading_scrolls(bp.settings.section));
    // The rows on the right, scrolling on their own with semantic IDs & clipped focus ring.
    let rows_top = if let Some(layout) = steam_layout {
        let (header_rect, title_scale) = steam_settings_heading_geometry(layout, s, steam_launcher);
        let active_title = match bp.settings.section {
            APPEARANCE if bp.settings.steam_theme_nav.is_open() => t!("Themes"),
            CONTROLLER if bp.settings.controller_hub.is_some() => hub_title(bp.settings.controller_hub.as_ref().unwrap().pane),
            CONTROLLER if controller_calibration_active(bp) => panel_title(current_controller_panel(bp).unwrap()),
            CONTROLLER if bp.settings.gap18_advanced_parent.is_some() => gap18_inventory::title(),
            OVERLAY => t!("In Game"),
            SECURITY if gap19_security => t!("Security|gap19-title"),
            APPEARANCE => t!("Customization"),
            i => list.get(i).map(|(_, l)| *l).unwrap_or(""),
        };
        if let Some(style) = gap_style {
            let pane = Rect::from_min_max(pos2(x, f.view.top()), pos2(x + width, f.view.bottom()));
            let pos = bp.scroller("rows").pos;
            style.heading(&p, pane, active_title, bp.settings.section, pos)
        } else {
            if scroll_shell_heading {
                // Scroll the heading and rows in the same coordinates. Do not paint into the top bar.
                let offset = bp.scroller("rows").pos;
                let clip = Rect::from_min_max(pos2(x, f.view.top()), pos2(x + width, f.view.bottom()));
                steam_skin_settings::paint_settings_page_title(&p.with_clip_rect(p.clip_rect().intersect(clip)),
                    header_rect.translate(vec2(0.0, -offset)), active_title, title_scale);
            } else {
                steam_skin_settings::paint_settings_page_title(&p, header_rect, active_title, title_scale);
            }
            layout.rows_top
        }
    } else {
        body_top
    };
    let display_pane = steam_skin && steam_launcher && bp.settings.section == DISPLAY;
    let area = if display_pane {
        // Registration, clipped paint, and reveal all share this fixed-header pane,
        // including after expanding colors or switching automatic/manual resolution.
        steam_skin_settings::display_rows_viewport(f.view, x, width, rows_top, s)
    } else {
        Rect::from_min_max(
            pos2(x - 12.0 * s, if header_scrolls { f.view.top() } else { rows_top - 8.0 * s }),
            pos2(x + width + 12.0 * s, f.view.bottom() - 6.0 * s),
        )
    };
    let gap2 = steam_skin && steam_launcher && matches!(bp.settings.section, SYSTEM | CONTROLLER)
        && reference.is_some();
    let mut list_rows = rows(bp, f, ui.ctx(), steam_skin, gap2_system);
    if display_pane {
        gap4_display_order(&mut list_rows);
    }
    let security_more_id = Id::unique("bp-w201-security-local-options");
    let security_more_open = gap19_security && ui.ctx().data(|d| d.get_temp::<bool>(security_more_id).unwrap_or(false));
    let security_grouped = gap19_security && gap19_presentation::project(&mut list_rows, security_more_open, w201_security_role);
    if steam_skin && steam_launcher && bp.settings.section == SETTINGS_HOME {
        w198_home_controls(&mut list_rows, f.app.prefs.bp_home_large_art, f.app.prefs.bp_home_updates_only);
    }
    if gap7_screen && bp.settings.section == LIBRARY {
        if let Some(i) = list_rows.iter().position(|r| matches!(r, Row::Button { key, .. } if key == "library-activate")) {
            let product = list_rows.remove(i);
            let more_id = Id::unique("bp-gap7-library-more");
            let expanded = ui.ctx().data(|d| d.get_temp::<bool>(more_id).unwrap_or(false));
            let more = action_row("gap7-library-more", if expanded { icons::CARET_DOWN } else { icons::CARET_RIGHT },
                t!("Other library settings"), act(move |_, _, ctx| {
                    ctx.data_mut(|d| d.insert_temp(more_id, !expanded));
                }));
            let mut primary = vec![
                toggle("gap7-deck-badges", t!("Steam Deck compatibility information"), "",
                    f.app.prefs.bp_library_deck_badges, act(|bp, f, _| {
                        f.app.prefs.bp_library_deck_badges = !f.app.prefs.bp_library_deck_badges;
                        bp.library_cache_rev = bp.library_cache_rev.wrapping_add(1);
                    })),
                toggle("gap7-family-copies", t!("Steam Families copy counts"),
                    t!("Show verified copies for the focused game."), f.app.prefs.bp_library_copy_counts,
                    act(|_, f, _| f.app.prefs.bp_library_copy_counts = !f.app.prefs.bp_library_copy_counts)),
                product, more,
            ];
            if expanded { primary.append(&mut list_rows); }
            list_rows = primary;
        }
    }
    if gap2 {
        if bp.settings.section == SYSTEM {
            insert_gap2_clock(&mut list_rows, bp.settings.gap2_clock_zone);
        } else if bp.settings.controller_hub.as_ref().is_some_and(|h| h.pane == HubPane::Overview) {
            list_rows.push(gap2_hub_help_row());
        }
    }
    if reference.is_some() && bp.settings.section == CONTROLLER
        && bp.settings.controller_hub.as_ref().is_some_and(|h| h.pane == HubPane::Overview) {
        // Tab -> Help -> layout follows the observed focus order, using W194's real Help page.
        if let (Some(help), Some(layout)) = (list_rows.iter().position(|r| matches!(r, Row::Button { key, .. } if key == GAP2_HUB_HELP)),
            list_rows.iter().position(|r| matches!(r, Row::Button { key, .. } if key == HUB_LAYOUT)))
            && help > layout {
            let help = list_rows.remove(help);
            list_rows.insert(layout, help);
        }
    }
    if bp.in_game() {
        for row in &mut list_rows {
            let label = match row {
                Row::Button { key, label, .. }
                    if matches!(key.as_str(), "ctrl-advanced" | "gen-desktop" | "storage-desktop" | "acct-signout") => label,
                Row::Toggle { key, label, .. } if key == "gen-fullscreen" => label,
                _ => continue,
            };
            *row = Row::Info { label: std::mem::take(label), value: t!("Available in the launcher").into() };
        }
    }
    let mut list_rows = settings_rows_for_skin(bp, list_rows, steam_skin);
    if order_downloads {
        list_rows.sort_by_key(|r| super::gap8::download_rank(gap8_download_key(r)));
    }
    let list_rows = if let Some(group) = gap_group {
        group.project(list_rows, group.is_closed(bp.settings.gap1a_fold_toggled[group as usize]))
    } else { list_rows };
    let controller_inventory = steam_skin && controller_calibration_scope(bp) && !controller_calibration_active(bp)
        && bp.settings.controller_hub.is_none();
    let gap18_inventory = reference.is_some() && controller_inventory && bp.settings.input_test.is_none();
    let gap18_advanced = gap18_inventory && bp.settings.gap18_advanced_parent.is_some();
    let list_rows = if gap18_inventory { gap18_inventory::project(list_rows, gap18_advanced) } else { list_rows };
    let visible_controller_cards = if controller_inventory {
        // Count the actual rows the renderer has, not the detected total,
        // which may include devices that cannot receive a test button.
        list_rows.iter()
            .filter(|row| matches!(row, Row::Button { act: Act::TestController(_), .. }))
            .take(2)
            .count()
    } else {
        0
    };
    check_storage_return_row(bp, &list_rows);
    let section = bp.settings.section;
    let pos = bp.scroller("rows").pos;
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
    let row_clip = area.intersect(ui.clip_rect());
    child.set_clip_rect(row_clip);
    let q = child.painter().clone();
    let mut y = rows_top - pos;
    let mut picked: Option<Act> = None;
    let mut picked_step: Option<(StepAct, ChoiceChange)> = None;
    let mut first_row = None;
    let mut reveal = None;
    let mut rendered_rows: Vec<(Id, f32, f32)> = Vec::new();
    // When Family's heading scrolls, it contributes to the same extent and
    // focus reveal coordinates as the real rows. No synthetic page offsets.
    let row_top = if header_scrolls { area.top() - pos } else { y };
    // The same-device official capture uses separated cards. Keep legacy
    // spacing for AuroraDefault and use actual card bounds for focus/reveal.
    let row_gap = if gap2 { 6.0 * s } else { gap_style.map_or_else(|| if steam_skin { steam_settings_card_gap(s) } else { 10.0 * s },
        |style| 11.0 * style.unit) };
    let control_scale = steam_settings_control_scale(s, steam_skin && !bp.in_game());
    let field_label_font = gap_style.map_or_else(|| if steam_skin { w::font(16.0 * s) } else { w::font_semibold(22.0 * s) },
        |style| w::font(30.0 * style.unit));
    let field_note_font = w::font(gap_style.map_or(if steam_skin { 12.0 * s } else { 17.5 * s }, |style| (if gap1b_cards { 23.0 } else { 25.0 }) * style.unit));
    let field_height = |label_h, note_h, has_note| {
        if gap2 {
            // Measured groups use 88px for a short action and 121-122px for
            // a described field at reference scale. Never truncate wrapped text.
            steam_field_height(label_h, note_h, has_note, s).max(if has_note { 68.0 } else { 49.0 } * s)
        } else if let Some(style) = gap_style {
            let min = if has_note { 122.0 } else { 87.0 } * style.unit;
            steam_field_height(label_h, note_h, has_note, s).max(min)
        } else if steam_skin { steam_field_height(label_h, note_h, has_note, s) }
        else { compute_row_height(label_h, note_h, has_note, s) }
    };

    bp.settings.choice_ids.clear();
    bp.settings.choice_can_step_left.clear();

    let surface_col = f.t.surface;
    let surface_hover_col = f.t.surface_hover;
    let register_row = |bp: &mut BigPicture,
                        child: &Ui,
                        rendered_rows: &mut Vec<(Id, f32, f32)>,
                        first_row: &mut Option<(Id, f32, f32)>,
                        reveal: &mut Option<(Id, f32, f32)>,
                        key: &str,
                        r: Rect| -> (Id, super::focus::Hit, Rect) {
        let id = Id::unique(("bp-set-row", section, key));
        let bounds = (id, r.top() - row_top, r.bottom() - row_top);
        let row_idx = rendered_rows.len();
        rendered_rows.push(bounds);
        first_row.get_or_insert(bounds);
        let hit = if gap_group.is_some_and(|group| group.key() == key) {
            bp.focus.item(child, id, r, row_clip, Place::Bar)
        } else if steam_skin {
            steam_settings_row_item(&mut bp.focus, child, &q, id, r, row_clip, s, gap2 || gap7_screen || gap1b_cards || download_unit.is_some())
        } else {
            bp.focus.item(child, id, r, row_clip, Place::Bar)
        };
        if hit.focused {
            bp.settings.last_row_index = Some(row_idx);
            *reveal = Some(bounds);
        }
        if steam_skin {
            (id, hit, r)
        } else {
            let shown = if reduced_motion { r } else { paint::grow(r, 1.0 + 0.01 * hit.glow) };
            q.rect_filled(
                shown,
                paint::radius(14.0 * s),
                w::mix(surface_col.gamma_multiply(0.85), surface_hover_col, hit.glow),
            );
            if hit.focused {
                bp.focus.ring_around_clipped(shown, 14.0 * s, row_clip);
            }
            (id, hit, shown)
        }
    };

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    let mut update_card = false;
    for (index, row) in list_rows.into_iter().enumerate() {
        // A group title is neither a second tab stop nor an action. Height is part of the real scroll extent.
        if gap19_security && index == 0 && let Some(style) = gap_style {
            let h = 68.0 * style.unit;
            paint::line(&q, pos2(x, y + 0.45 * h), Align2::LEFT_CENTER,
                t!("Lock screen"), w::font(30.0 * style.unit),
                steam_skin_settings::COLOR_SETTING_LABEL, width);
            y += h;
        }
        if gap7_screen && let Some(style) = gap_style {
            let group = match &row {
                Row::Toggle { key, .. } if section == SETTINGS_HOME && key == "gap7-news-updates" =>
                    Some(t!("What's New")),
                Row::Button { key, .. } if section == LIBRARY && key == "library-activate" =>
                    Some(t!("Add a game")),
                _ => None,
            };
            if let Some(title) = group {
                let h = 103.0 * style.unit;
                paint::line(&q, pos2(x, y + h * 0.62), Align2::LEFT_CENTER, title,
                    w::font_bold(33.0 * style.unit), Color32::WHITE, width);
                y += h;
            }
        }
        // The Steam Play heading belongs to the first real Proton control. It
        // contributes to the same scroll/reveal extent without another focus stop.
        #[cfg(target_os = "linux")]
        if section == COMPATIBILITY && matches!(&row, Row::Button { key, .. } if key == "compat-auto")
            && let Some(style) = gap_style.filter(|_| gap1b_cards)
        {
            let h = 76.0 * style.unit;
            paint::line(&q, pos2(x, y + h * 0.48), Align2::LEFT_CENTER, "Steam Play",
                w::font(30.0 * style.unit), steam_skin_settings::COLOR_SETTING_LABEL, width);
            y += h;
        }
        if let Some(u) = download_unit
            && let Some(group) = super::gap8::DownloadHeading::before(gap8_download_key(&row))
        {
            use super::gap8::DownloadHeading;
            let (title, font) = match group {
                DownloadHeading::Updates => (t!("Game updates"), w::font(30.0 * u)),
                DownloadHeading::Shaders => (t!("Shader pre-caching"), w::font_bold(31.0 * u)),
            };
            let (height, center) = group.band(u);
            paint::line(&q, pos2(x, y + center), Align2::LEFT_CENTER, title, font,
                steam_skin_settings::COLOR_SETTING_LABEL, width);
            y += height;
        }
        match row {
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            Row::SystemGroupHeading { group } => {
                #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
                { update_card = gap2_system && matches!(group, SystemGroup::Updates | SystemGroup::ClientPackage); }
                let title = group.title();
                let r = steam_system_group_rect(pos2(x, y), width, control_scale);
                paint::line(&q.with_clip_rect(r), pos2(r.left(), r.center().y), Align2::LEFT_CENTER,
                    title, w::font(16.0 * control_scale), steam_skin_settings::COLOR_SETTING_LABEL, r.width());
                y = r.bottom() + row_gap;
            }
            Row::Info { label, value } => {
                if section == REMOTE_READOUT && index == 0 && let Some(style) = gap_style {
                    // A read-only OFF switch must not steal the first controller focus.
                    let status = style.remote_status(&q, pos2(x, y), width, &value);
                    y = status.bottom() + row_gap;
                    continue;
                }
                if let Some(style) = gap_style.filter(|_| !gap1b_cards || gap8_downloads) {
                    // Retain existing semantic IDs for Cloud/Store/Compatibility readouts.
                    // Read-only focus for controller traversal, never an account or streaming action.
                    let id = Id::unique(("bp-gap1a-readout", section, index, label.as_str()));
                    let local_disclosure = security_grouped && index == 0;
                    let r = if local_disclosure {
                        w201_security_summary(&q, pos2(x, y), width, style.unit, &value,
                            security_more_open, bp.focus.current == Some(id))
                    } else {
                        style.readout(&q, pos2(x, y), width, &label, &value,
                            section == FAMILY_READOUT && family_readout::is_role_row(&label, &value),
                            section == GAME_RECORDING, bp.focus.current == Some(id))
                    };
                    let bounds = (id, r.top() - row_top, r.bottom() - row_top);
                    rendered_rows.push(bounds);
                    first_row.get_or_insert(bounds);
                    let hit = bp.focus.item(&child, id, r, row_clip, Place::Bar);
                    if local_disclosure && hit.activated {
                        ui.ctx().data_mut(|d| d.insert_temp(security_more_id, !security_more_open));
                    }
                    if hit.focused {
                        bp.settings.last_row_index = Some(rendered_rows.len() - 1);
                        reveal = Some(bounds);
                    }
                    y = r.bottom() + row_gap;
                    continue;
                }
                if controller_inventory && index == 0 {
                    let title = steam_controller_heading_rect(pos2(x, y), width, control_scale, false);
                    paint_steam_controller_heading(&q, title, &label,
                        Some((&value, field_note_font.clone())), control_scale);
                    y = title.bottom() + row_gap;
                    continue;
                }
                #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
                // Read-only status rows must be reachable with a controller too.
                if section == SYSTEM
                    || (cfg!(all(target_os = "linux", target_arch = "aarch64")) && matches!(section, LIBRARY | STORAGE))
                {
                    let storage_info = section == STORAGE;
                    let pad = if steam_skin {
                        steam_skin_settings::settings_field_inset(width, s)
                    } else {
                        16.0 * s
                    };
                    let full = if steam_skin && !storage_info {
                        (width - 2.0 * pad).max(1.0)
                    } else {
                        (width - 32.0 * s).max(40.0)
                    };
                    let id = Id::unique(("bp-status", section, label.as_str()));
                    let (text_col, dim_col) = if steam_skin {
                        (steam_skin_settings::COLOR_SETTING_LABEL, steam_skin_settings::COLOR_SETTING_SECONDARY)
                    } else {
                        (f.t.text, f.t.text_dim)
                    };
                    let system_status = (section == SYSTEM && steam_skin && !bp.in_game())
                        .then(|| layout_steam_system_status(&q, &label, &value, width, control_scale));
                    let (h, status_galley) = if let Some(status) = system_status.as_ref() {
                        (if update_card { gap2_system_card_height(status.height, control_scale, false) } else { status.height }, None)
                    } else if storage_info {
                        (98.0 * s, None)
                    } else {
                        let font = if steam_skin { field_label_font.clone() } else { w::font(17.5 * s) };
                        let g = layout_wrapped(&q, &format!("{label} · {value}"), font, text_col, full, 3);
                        let h = if steam_skin {
                            steam_field_height(g.size().y, 0.0, false, s)
                        } else {
                            (g.size().y + 20.0 * s).max(76.0 * s)
                        };
                        (h, Some(g))
                    };
                    let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                    y += h + row_gap;
                    let bounds = (id, r.top() - row_top, r.bottom() - row_top);
                    let row_idx = rendered_rows.len();
                    rendered_rows.push(bounds);
                    first_row.get_or_insert(bounds);
                    let hit = if steam_skin {
                        steam_settings_row_item(&mut bp.focus, &child, &q, id, r, row_clip, s, gap2)
                    } else {
                        let hit = bp.focus.item(&child, id, r, row_clip, Place::Bar);
                        q.rect_filled(r, paint::radius(14.0 * s), f.t.surface.gamma_multiply(0.55));
                        hit
                    };
                    if hit.focused {
                        bp.settings.last_row_index = Some(row_idx);
                        if !steam_skin {
                            bp.focus.ring_around_clipped(r, 14.0 * s, row_clip);
                        }
                        reveal = Some(bounds);
                    }
                    if storage_info {
                        // The right-hand column clipped both free-space values
                        // at 1080p in Chinese. Keep the amount on its own line.
                        let left_x = r.left() + 16.0 * s;
                        paint::line(&q, pos2(left_x, r.top() + 26.0 * s), Align2::LEFT_CENTER,
                            &label, w::font_medium(18.0 * s), dim_col, full);
                        paint::line(&q, pos2(left_x, r.top() + 66.0 * s), Align2::LEFT_CENTER,
                            &value, w::font_semibold(20.0 * s), text_col, full);
                    } else if let Some(status) = system_status {
                        // The same existing bp-status ID, row hit rectangle and
                        // reveal path remain in use, with no new action.
                        paint_steam_system_status(&q, r, status);
                    } else if let Some(g) = status_galley {
                        let at = pos2(r.left() + pad, r.center().y - g.size().y * 0.5);
                        if steam_skin {
                            let ink = r.shrink2(vec2(pad, 0.0)).intersect(q.clip_rect());
                            q.with_clip_rect(ink).galley(at, g, text_col);
                        } else {
                            q.galley(at, g, text_col);
                        }
                    }
                    continue;
                }
                if steam_skin {
                    let pad_x = steam_skin_settings::settings_field_inset(width, s);
                    let inner_w = (width - 2.0 * pad_x).max(40.0);
                    let val_font = w::font_semibold(15.0 * s);
                    let needs_wrap = !value.is_empty()
                        && (value.contains('\n')
                            || paint::text_width(&q, &value, val_font.clone()) > inner_w * 0.45);
                    if needs_wrap {
                        let label_g = layout_wrapped(
                            &q,
                            &label,
                            w::font_semibold(16.0 * s),
                            steam_skin_settings::COLOR_INFO_LABEL,
                            inner_w,
                            2,
                        );
                        let val_g = layout_wrapped(
                            &q,
                            &value,
                            val_font,
                            steam_skin_settings::COLOR_INFO_VALUE,
                            inner_w,
                            3,
                        );
                        let label_h = label_g.size().y;
                        let val_h = val_g.size().y;
                        let h = steam_wrapped_info_row_height(label_h, val_h, s);
                        let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                        y += h + row_gap;
                        steam_skin_settings::paint_settings_field_card(&q, r, false, s);
                        let gap = 6.0 * s;
                        let top_y = r.center().y - (label_h + gap + val_h) * 0.5;
                        q.galley(
                            pos2(r.left() + pad_x, top_y),
                            label_g,
                            steam_skin_settings::COLOR_INFO_LABEL,
                        );
                        q.galley(
                            pos2(r.left() + pad_x, top_y + label_h + gap),
                            val_g,
                            steam_skin_settings::COLOR_INFO_VALUE,
                        );
                    } else {
                        let h = (steam_skin_settings::STANDARD_ROW_HEIGHT * s)
                            .max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
                        let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                        y += h + row_gap;
                        steam_skin_settings::paint_settings_value_row(&q, r, &label, None, &value, false);
                    }
                    continue;
                }
                let (info_label_col, info_val_col, info_bg, info_rad) =
                    (f.t.text_dim, f.t.text, f.t.surface.gamma_multiply(0.55), paint::radius(14.0 * s));
                let label_g = layout_wrapped(&q, &label, w::font_semibold(21.0 * s), info_label_col, (width * 0.54 - 24.0 * s).max(60.0), 2);
                let val_g = layout_wrapped(&q, &value, w::font_medium(21.0 * s), info_val_col, (width * 0.42 - 24.0 * s).max(60.0), 3);
                let h = (label_g.size().y.max(val_g.size().y) + 32.0 * s).max(76.0 * s);
                let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                y += h + row_gap;
                q.rect_filled(r, info_rad, info_bg);
                q.galley(pos2(r.left() + 24.0 * s, r.center().y - label_g.size().y * 0.5), label_g, info_label_col);
                let vr = Align2::RIGHT_CENTER.anchor_size(pos2(r.right() - 24.0 * s, r.center().y), val_g.size());
                q.galley(vr.min, val_g, info_val_col);
            }
            Row::StorageBar { label, detail, segments } => {
                let h = (110.0 * s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
                let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                y += h + row_gap;
                let (lbl_col, dim_col) = if steam_skin {
                    steam_skin_settings::paint_settings_field_card(&q, r, false, s);
                    (steam_skin_settings::COLOR_SETTING_LABEL, steam_skin_settings::COLOR_SETTING_SECONDARY)
                } else {
                    q.rect_filled(r, paint::radius(14.0 * s), f.t.surface.gamma_multiply(0.65));
                    (f.t.text, f.t.text_dim)
                };
                let pad_x = 18.0 * s;
                let inner_w = (r.width() - 2.0 * pad_x).max(40.0);
                paint::line(
                    &q,
                    pos2(r.left() + pad_x, r.top() + 22.0 * s),
                    Align2::LEFT_CENTER,
                    &label,
                    w::font_semibold(18.0 * s),
                    lbl_col,
                    inner_w,
                );
                let bar_rect = Rect::from_min_size(
                    pos2(r.left() + pad_x, r.top() + 44.0 * s),
                    vec2(inner_w, (16.0 * s).max(10.0)),
                );
                steam_skin_settings::paint_storage_breakdown_bar(&q, bar_rect, &segments);
                paint::line(
                    &q,
                    pos2(r.left() + pad_x, r.bottom() - 20.0 * s),
                    Align2::LEFT_CENTER,
                    &detail,
                    w::font(14.5 * s),
                    dim_col,
                    inner_w,
                );
            }
            Row::ColorPreview { params, hdr_bypass } => {
                let h = (76.0 * s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
                let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                y += h + row_gap;
                if steam_skin {
                    steam_skin_settings::paint_settings_field_card(&q, r, false, s);
                } else {
                    q.rect_filled(r, paint::radius(14.0 * s), f.t.surface.gamma_multiply(0.65));
                }
                let swatch_rect = Rect::from_min_size(
                    pos2(r.left() + 18.0 * s, r.top() + 14.0 * s),
                    vec2((r.width() - 36.0 * s).max(40.0), (r.height() - 28.0 * s).max(20.0)),
                );
                super::color_pass::paint_color_preview_swatches(&mut child, swatch_rect, &params, hdr_bypass);
            }
            Row::Toggle { key, label, note, on, enabled, act } => {
                let (label_col, note_col) = if steam_skin {
                    let secondary = steam_skin_settings::COLOR_SETTING_SECONDARY;
                    (if enabled { steam_skin_settings::COLOR_SETTING_LABEL } else { secondary }, secondary)
                } else {
                    (if enabled { f.t.text } else { f.t.text_faint }, f.t.text_dim)
                };
                // Keep each original note on focus, in expanded view or for a disabled control.
                let brief = security_grouped && !security_more_open && enabled
                    && matches!(key.as_str(), "sec-pin-wake" | "sec-pin-desktop")
                    && bp.focus.current != Some(Id::unique(("bp-set-row", section, key.as_str())));
                let note_geometry = !brief && !note.is_empty();
                let room = if steam_skin {
                    let bounds = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 44.0));
                    steam_skin_settings::settings_toggle_geometry(bounds, control_scale, note_geometry).label.width().max(1.0)
                } else {
                    (width - 48.0 * s - 68.0 * s - 18.0 * s).max(80.0)
                };
                let label_g = layout_wrapped(&q, &label, field_label_font.clone(), label_col, room, 2);
                let show_note = note_geometry && !(gap7_screen && matches!(key.as_str(), "gap7-family-copies" | "lib-whats-new"));
                let note_g = show_note.then(|| layout_wrapped(&q, &note, field_note_font.clone(), note_col, room, 3));
                let h = field_height(label_g.size().y, note_g.as_ref().map_or(0.0, |g| g.size().y), note_g.is_some());
                let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                y += h + row_gap;
                let (id, hit, shown) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, r);
                if steam_skin {
                    let geom = steam_skin_settings::settings_toggle_geometry(shown, control_scale, note_geometry);
                    if enabled {
                        let switch_secs = if reduced_motion { 0.0 } else { SpMotion::TOGGLE_SECS };
                        let anim_t = child.ctx().animate_bool_with_time(id.with("sp-switch"), on, switch_secs);
                        primitives::sp_toggle(&q, geom.track, on, hit.focused, anim_t, control_scale);
                    } else {
                        steam_skin_settings::paint_locked_settings_toggle(&q, geom.track, on);
                    }
                    steam_skin_settings::paint_settings_toggle_text(
                        &q, geom.label, label_g, note_g, (label_col, note_col), s,
                    );
                } else {
                    let text_x = shown.left() + 24.0 * s;
                    let right = shown.right() - 24.0 * s;
                    let track = Rect::from_center_size(
                        pos2(right - 34.0 * s, shown.center().y), vec2(68.0 * s, 36.0 * s),
                    );
                    let switch_secs = if reduced_motion { 0.0 } else { 0.14 };
                    let k = child.ctx().animate_bool_with_time(id.with("switch"), on, switch_secs);
                    let fill = if enabled {
                        w::mix(f.t.raised, f.t.accent, k)
                    } else {
                        f.t.raised.gamma_multiply(0.5)
                    };
                    q.rect_filled(track, paint::radius(18.0 * s), fill);
                    q.circle_filled(
                        pos2(track.left() + 18.0 * s + k * 32.0 * s, track.center().y),
                        13.0 * s,
                        if enabled { Color32::WHITE } else { f.t.text_faint },
                    );
                    let total_h = label_g.size().y + note_g.as_ref().map_or(0.0, |g| 6.0 * s + g.size().y);
                    let label_y = shown.center().y - total_h * 0.5;
                    q.galley(pos2(text_x, label_y), label_g, label_col);
                    if let Some(ng) = note_g {
                        q.galley(pos2(text_x, label_y + total_h - ng.size().y), ng, note_col);
                    }
                }
                route_settings_action(
                    &mut picked, f.actions, hit.activated, (!enabled).then_some(note.as_str()), act,
                );
            }
            Row::Choice { key, label, note, value, at_start, at_end, slider_fraction, wide_slider, step } => {
                let appearance = dropdowns::ChoicePresentation {
                    reference, gap_style, gap2_system, skin_overlay, steam_skin, steam_launcher,
                    section, x, width, control_scale, row_gap, row_clip, s, dir,
                    field_label_font: &field_label_font, field_note_font: &field_note_font,
                };
                let entry = dropdowns::ChoiceEntry {
                    key, label, note, value, at_start, at_end, slider_fraction, wide_slider, step,
                };
                let (next_y, next_step) = dropdowns::draw_choice(bp, f, &child, y, appearance, entry,
                    field_height, |bp, key, rect| register_row(bp, &child, &mut rendered_rows,
                        &mut first_row, &mut reveal, key, rect));
                y = next_y;
                if next_step.is_some() { picked_step = next_step; }
            }
            Row::Button { key, icon, label, danger, checked, act } => {
                if gap7_screen && let Some(style) = gap_style
                    && matches!(key.as_str(), "manage-hidden-games" | "library-activate") {
                    let u = style.unit;
                    let h = (122.0 * u).max(paint::MIN_HIT_TARGET_PX);
                    let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                    let (_, hit, _) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, r);
                    let (pad, cw, ch) = gap7::action(width, h, u);
                    let button = Rect::from_center_size(pos2(r.right()-pad-cw/2.0, r.center().y), vec2(cw,ch));
                    let hidden = key == "manage-hidden-games";
                    let cta = if hidden { t!("Manage") } else { t!("Add a game") };
                    let title = if hidden {
                        let owner = f.app.state.steam_id;
                        let n = super::screens::with_library(f.app, f.actions, |lib, cx|
                            lib.managed_hidden(owner, cx.state.steam_id).map(|set| set.len())).flatten();
                        n.map(|n| format!("{} · {n}", t!("Hidden Games"))).unwrap_or_else(|| label.clone())
                    } else { label };
                    paint::line(&q, pos2(r.left()+26.0*u,r.center().y), Align2::LEFT_CENTER, &title,
                        w::font_medium(30.0*u), Color32::WHITE, (button.left()-r.left()-52.0*u).max(1.0));
                    q.rect_filled(button, paint::radius(4.0*u),
                        if hit.focused { Color32::WHITE } else { Color32::from_rgb(68,70,77) });
                    paint::line(&q, button.center(), Align2::CENTER_CENTER, cta, w::font_medium(28.0*u),
                        if hit.focused { Color32::from_rgb(14,20,27) } else { Color32::WHITE }, button.width()-12.0*u);
                    route_settings_action(&mut picked, f.actions, hit.activated, None, act);
                    y = r.bottom()+row_gap;
                    continue;
                }
                if let Some((style, group)) = gap_style.zip(gap_group).filter(|(_, group)| group.key() == key) {
                    let closed = group.is_closed(bp.settings.gap1a_fold_toggled[group as usize]);
                    if group == gap1a::Group::Remote {
                        let (row, button) = style.remote_help_bounds(pos2(x, y), width);
                        let (_, hit, _) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, row);
                        style.paint_remote_help(&q, row, button, closed, hit.focused);
                        route_settings_action(&mut picked, f.actions, hit.activated, None, act);
                        y = row.bottom() + row_gap;
                        continue;
                    }
                    let h = (82.0 * style.unit).max(paint::MIN_HIT_TARGET_PX);
                    let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                    let (_, hit, _) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, r);
                    style.paint_group(&q, r, &label, closed, hit.focused);
                    route_settings_action(&mut picked, f.actions, hit.activated, None, act);
                    y = r.bottom() + row_gap;
                    continue;
                }
                let c = if steam_skin {
                    if danger { steam_skin_settings::COLOR_SETTING_DANGER } else { steam_skin_settings::COLOR_SETTING_LABEL }
                } else if danger {
                    f.t.danger
                } else {
                    f.t.text
                };
                if (gap18_inventory && !gap18_advanced && key == gap18_inventory::ADVANCED)
                    || (!gap18_inventory && steam_controller_advanced_heading(controller_inventory, &key)) {
                    // Advance the normal scroll cursor before registering the
                    // original action, never adding a focus stop or a second button.
                    let heading = if gap18_inventory {
                        steam_controller_heading_rect(pos2(x, y), width, control_scale, true)
                    } else {
                        steam_controller_advanced_heading_rect(pos2(x, y), width, control_scale, visible_controller_cards)
                    };
                    paint_steam_controller_heading(&q, heading, t!("Advanced Settings"),
                        None, control_scale);
                    y = heading.bottom();
                }
                let affordance: Option<(&str, &str)> = if controller_inventory && reference.is_some() && key == HUB_ENTRY {
                    // The real global route previews templates; do not promise a desktop editor.
                    Some((t!("Button layout"), t!("View")))
                } else if controller_inventory {
                    gap18_inventory::action(&key, &label).or_else(|| controller_action_field(&key, &label, &act))
                } else if steam_skin && section == DISPLAY {
                    display_color_labels(&key, &label)
                } else {
                    None
                };
                let gap18_unit = reference.filter(|_| controller_inventory).map(|style| style.unit);
                let action_field = |rect: Rect| {
                    let mut field = gap18_inventory_field(rect, control_scale, gap18_unit)?;
                    if gap18_inventory && icon.is_empty() {
                        field.title.min.x = rect.left() + steam_skin_settings::settings_field_inset(rect.width(), control_scale);
                    }
                    Some(field)
                };
                if let Some((title, button)) = affordance
                    && let Some(field) = action_field(Rect::from_min_size(
                        pos2(x, y), vec2(width, settings_action_card_height(0.0, control_scale)),
                    ))
                {
                    let label_g = layout_wrapped(&q, title, field_label_font.clone(), c, field.title.width(), 2);
                    let h = settings_action_card_height(label_g.size().y, control_scale);
                    let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                    y += h + row_gap;
                    let (_, hit, shown) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, r);
                    if let Some(field) = action_field(shown) {
                        paint_settings_action_field(&q, field, icon, &label_g, c, button, hit.focused, control_scale);
                    }
                    // The right button is paint only; the existing row owns
                    // the one semantic focus, click and activation path.
                    route_settings_action(&mut picked, f.actions, hit.activated, None, act);
                    continue;
                }
                let room = (width - 48.0 * s - 48.0 * s - if checked { 42.0 * s } else { 12.0 * s }).max(80.0);
                let label_g = layout_wrapped(&q, &label, field_label_font.clone(), c, room, 2);
                let h = field_height(label_g.size().y, 0.0, false);
                let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                y += h + row_gap;
                let (_, hit, shown) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, r);
                let pad = if steam_skin {
                    steam_skin_settings::settings_field_inset(shown.width(), s)
                } else {
                    24.0 * s
                };
                let text_x = shown.left() + pad;
                let right = shown.right() - pad;
                q.text(pos2(text_x + 14.0 * s, shown.center().y), Align2::CENTER_CENTER, icon, w::font(25.0 * s), c);
                q.galley(pos2(text_x + 48.0 * s, shown.center().y - label_g.size().y * 0.5), label_g, c);
                if checked {
                    let check_col = if steam_skin {
                        if hit.focused {
                            steam_skin_settings::COLOR_SETTING_LABEL
                        } else {
                            steam_skin_settings::COLOR_SETTING_VALUE
                        }
                    } else {
                        f.t.accent
                    };
                    q.text(pos2(right - 14.0 * s, shown.center().y), Align2::CENTER_CENTER, icons::CHECK, w::font(25.0 * s), check_col);
                }
                route_settings_action(&mut picked, f.actions, hit.activated, None, act);
            }
        }
    }
    // Keep the existing Settings scroll endpoints and do not replay background
    // input on the picker open/dismiss frame.
    if skin_overlay || settings_dropdown_open(bp) {
        return f.view.height();
    }
    bp.settings.root_row_ids.clear();
    if root_owns_input {
        bp.settings.root_rendered = true;
        bp.settings.root_row_ids.extend(rendered_rows.iter().map(|(id, _, _)| *id));
    }
    let height = y - row_top + if steam_skin { 60.0 * s } else { 0.0 };
    let view = if display_pane { area.height() } else { area.height() - 8.0 * s };
    let wheel = if ui.rect_contains_pointer(area) {
        ui.input(|i| i.smooth_scroll_delta.y)
    } else {
        0.0
    };
    // Keep gamepad focus inside the right pane if a conditional or theme-option row vanished.
    if column_move == SettingsColumnMove::Stay && from_row
        && !is_nav(bp.focus.current)
        && !is_tab(bp.focus.current)
        && !(root_owns_input && bp.focus.current.is_some_and(super::is_bar_id))
        && reveal.is_none()
        && !rendered_rows.is_empty()
    {
        let ids: Vec<Id> = rendered_rows.iter().map(|(id, _, _)| *id).collect();
        if let Some(fallback_id) = resolve_row_focus(bp.focus.current, &ids, bp.settings.last_row_index)
            && let Some(idx) = rendered_rows.iter().position(|(id, _, _)| *id == fallback_id)
        {
            bp.focus.current = Some(fallback_id);
            bp.settings.last_focus = Some(fallback_id);
            bp.settings.last_row_index = Some(idx);
            reveal = Some(rendered_rows[idx]);
        }
    }
    // Leading info rows can fill the entire viewport. Reveal the first
    // actionable row before stepping the scroller, including on A / Right.
    let entry = first_row.filter(|_| enter_rows || into_rows);
    if let Some((id, _, _)) = entry {
        bp.focus.current = Some(id);
        bp.settings.last_focus = Some(id);
        bp.settings.last_row_index = Some(0);
    }
    let activated_row = picked.is_some() || picked_step.is_some();
    let manual = wheel != 0.0 || f.stick_scroll != 0.0 || f.lt || f.rt || bp.focus.by_pointer;
    let reveal = follow_row(
        &mut bp.settings.rows_paused,
        entry.or(reveal),
        entry.is_none() && !activated_row && manual,
        entry.is_some() || dir.is_some() || activated_row,
    );
    let reveal = adjust_first_row_reveal(reveal, bp.focus.current, first_row, view);
    let sc = bp.scroller("rows");
    sc.target -= wheel;
    if f.stick_scroll != 0.0 {
        sc.target += f.stick_scroll;
    }
    if f.lt {
        sc.target -= view * 0.75;
    }
    if f.rt {
        sc.target += view * 0.75;
    }
    if entry.is_some() {
        sc.target = 0.0;
    }
    if let Some((a, b)) = reveal {
        sc.reveal(a, b, view, 20.0 * s);
    }
    sc.clamp(height, view);
    if reduced_motion {
        sc.pos = sc.target;
    }
    sc.step(ui);
    let ctx = ui.ctx().clone();
    match (picked, picked_step) {
        (Some(Act::Themes(intent)), _) => {
            intent.apply(bp);
            ctx.request_repaint();
        }
        (Some(Act::EnterNetworkDetails), _) => {
            if enter_network_details(bp) {
                ctx.request_repaint();
            }
        }
        (Some(Act::EnterBluetoothOverview), _) => {
            if enter_bluetooth_overview(bp) {
                ctx.request_repaint();
            }
        }
        (Some(Act::OpenControllerCalibration), _) => {
            if open_controller_calibration(bp) {
                ctx.request_repaint();
            }
        }
        (Some(Act::OpenControllerPanel(panel)), _) => {
            if open_controller_panel(bp, panel) { ctx.request_repaint(); }
        }
        (Some(Act::ControllerPanelNext), _) => {
            if navigate_controller_panel(bp, true) { ctx.request_repaint(); }
        }
        (Some(Act::BackControllerCalibration), _) => {
            if navigate_controller_panel(bp, false) {
                ctx.request_repaint();
            }
        }
        (Some(Act::TestController(request)), _) => {
            pad_test::activate(bp, request, &ctx, f.app.prefs.bigpicture_swap_ab, f.app._rt.handle());
        }
        (Some(Act::ManageStorageApp(id)), _) => {
            open_storage_top_app(bp, id, f.now);
        }
        (Some(Act::EnterStorageDetails(selected)), _) => {
            if enter_storage_details(bp, &f.app.local.libraries, Instant::now(), selected) {
                ctx.request_repaint();
            }
        }
        (_, Some((s_act, change))) => (s_act.run)(bp, f, &ctx, change),
        (Some(Act::Effect(effect)), None) => effect(bp, f, &ctx),
        (None, None) => {}
    }
    f.view.height()
}

#[cfg(test)]
mod wave6_column_tests {
    use super::*;
    #[test]
    fn settings_every_root_category_uses_real_source_and_respects_steppers_and_overlays() {
        // Include the appended read-only Remote Play category, not only the
        // 14 categories in the device acceptance matrix.
        assert!(sections().len() >= 14);
        for section in 0..=REMOTE_READOUT {
            let rail = nav_id(section);
            let row = Id::unique(("bp-set-row", section, "fixture-control"));
            let top = super::super::top_search_id();
            let rows = [row];
            for (dir, source, step, open, expected) in [
                (Dir::Left, row, false, false, SettingsColumnMove::ReturnToRail),
                (Dir::Right, rail, false, false, SettingsColumnMove::EnterRows),
                (Dir::Left, row, true, false, SettingsColumnMove::Stay),
                (Dir::Right, row, true, false, SettingsColumnMove::Stay),
                (Dir::Left, top, false, false, SettingsColumnMove::Stay),
                (Dir::Down, rail, false, false, SettingsColumnMove::Stay),
                (Dir::Up, row, false, false, SettingsColumnMove::Stay),
                (Dir::Left, row, false, true, SettingsColumnMove::Stay),
                (Dir::Right, rail, false, true, SettingsColumnMove::Stay),
            ] {
                assert_eq!(settings_column_move(Some(dir), Some(source), source == rail, &rows,
                    step, !open), expected, "section {section}, {dir:?}");
            }
        }
    }
}

// The desktop fixture must not start the Odin host's resume monitor. Exercise the
// actual System registration/paint path above in an isolated offline mock client.
#[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
mod wave7_root_tests {
    use super::*;
    use crate::app::SteamApp;

    fn draw(ctx: &egui::Context, app: &mut SteamApp, bp: &mut BigPicture, dir: Option<Dir>, now: &mut f64) {
        *now += 1.0 / 60.0;
        let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
        let mut actions = Vec::new();
        let mut dir = dir; // egui may request a second layout pass for the same input
        // Feed a fresh fixed snapshot each frame: rendering must not spawn hardware probes.
        bp.settings.hw_probe = Some((Instant::now(), HardwareProbeSnapshot::default()));
        let raw = egui::RawInput { screen_rect: Some(view), time: Some(*now), focused: true, ..Default::default() };
        let _ = ctx.run_ui(raw, |ui| {
            bp.preferred = None;
            bp.focus.begin(ui, dir.take(), false);
            let mut frame = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(), s: 1.0,
                view, pad: 24.0, now: *now, x: false, y: false, lt: false, rt: false,
                lb: false, rb: false, start: false, stick_scroll: 0.0 };
            page(bp, ui, &mut frame);
            let preferred = bp.preferred.expect("the real Settings rail supplies its selection");
            bp.focus.end(&[preferred], super::super::top_search_id());
        });
        assert!(actions.is_empty(), "controller navigation may not activate a System action");
    }

    fn check_readouts(ctx: &egui::Context) {
        use hardware_info::{BatteryHealthTelemetry, DisplayLocale, OdinSystemSummary, ReadOnlyNpuSummary};
        i18n::set_language(i18n::Lang::SimplifiedChinese);
        let mut snapshot = OdinSystemSummary::default();
        for original in ["", "Automatic", "GE-Proton9-20"] {
            snapshot.proton_default = original.into();
            let rows = snapshot.format_rows(DisplayLocale::ZhCn);
            let (_, value) = rows.iter().find(|(key, _)| *key == "默认 Proton").unwrap();
            if original == "GE-Proton9-20" { assert_eq!(value, original); }
            else { assert_eq!(value, t!("Automatic")); assert_ne!(value, "Automatic"); }
        }
        let battery = BatteryHealthTelemetry { temperature_deci_c: Some(370), ..Default::default() };
        let mut npu = ReadOnlyNpuSummary::default();
        npu.hvx_temp_c = Some(37.0);
        let token = "37.0\u{00a0}°C";
        assert!(battery.format_summary(DisplayLocale::ZhCn).contains(token));
        assert!(npu.format_summary(DisplayLocale::ZhCn).contains(token));
        let _ = ctx.run_ui(Default::default(), |ui| {
            // Sweep across wrap points in both stacked and side-by-side value columns.
            let text = format!("HMX 31.5\u{00a0}°C / HVX {token}");
            for width in [150.0, 156.0, 162.0, 168.0, 174.0, 180.0, 360.0, 376.0] {
                let status = layout_steam_system_status(ui.painter(), "NPU", &text, width, 1.0);
                let g = status.value.unwrap();
                assert!(!g.job.wrap.break_anywhere);
                assert!(g.rows.iter().any(|r| r.glyphs.iter().map(|c| c.chr).collect::<String>().contains(token)),
                    "temperature was split or lost at field width {width}");
            }
        });
        // The same cached Automatic snapshot follows a live language change.
        snapshot.proton_default = "Automatic".into();
        i18n::set_language(i18n::Lang::English);
        assert!(snapshot.format_rows(DisplayLocale::En).iter().any(|(k, v)| *k == "Default Proton" && v == "Automatic"));
    }

    #[test]
    fn root_controller_multiframe() {
        const CHILD: &str = "AURORA_WAVE7_SETTINGS_FIXTURE";
        const DONE: &str = "wave7-settings-root-fixture-finished";
        if std::env::var_os(CHILD).is_none() {
            // Mock-client CLI flags and global locale must never leak to another libtest.
            // libtest consumes each --skip value; the application sees the literal flags.
            let (_, module) = module_path!().split_once("::").unwrap();
            let test = format!("{module}::root_controller_multiframe");
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &test, "--nocapture", "--skip", "--demo",
                    "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").output().expect("launch offline Settings fixture");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains(DONE), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("private preview profile");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = SteamApp::new(&cc, None);
        assert!(app.demo);
        app.prefs.bigpicture_instant_menus = true;
        check_readouts(&ctx);
        let mut bp = BigPicture::default();
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        let mut now = 1.0;
        bp.open_settings_at(SYSTEM, now);
        draw(&ctx, &mut app, &mut bp, None, &mut now);
        let rail = nav_id(SYSTEM);
        assert_eq!(bp.focus.current, Some(rail));
        draw(&ctx, &mut app, &mut bp, Some(Dir::Right), &mut now);
        assert_eq!(bp.focus.current, bp.settings.root_row_ids.first().copied());
        let npu = Id::unique(("bp-status", SYSTEM, t!("NPU power status (read-only)")));
        assert!(bp.settings.root_row_ids.contains(&npu), "real read-only System row must be registered");
        let mut down = 0;
        for _ in 0..bp.settings.root_row_ids.len() + 2 {
            if bp.focus.current == Some(npu) { break; }
            draw(&ctx, &mut app, &mut bp, Some(Dir::Down), &mut now);
            down += 1;
        }
        assert!(down > 0 && bp.focus.current == Some(npu), "D-pad must reach the rendered bottom NPU row");
        bp.settings.root_row_ids.clear(); // a stale row cache must not trap the live focus
        draw(&ctx, &mut app, &mut bp, Some(Dir::Left), &mut now);
        assert_eq!(bp.focus.current, Some(rail));
        assert_eq!(bp.settings.last_row_index, None);
        draw(&ctx, &mut app, &mut bp, Some(Dir::Down), &mut now);
        assert_ne!(bp.settings.section, SYSTEM);
        assert_eq!(bp.focus.current, Some(nav_id(bp.settings.section)), "Down must stay in the rail");
        draw(&ctx, &mut app, &mut bp, Some(Dir::Up), &mut now);
        assert_eq!(bp.focus.current, Some(rail));

        // A source can vanish between frames. The actual last non-steppable row,
        // not begin()'s provisional geometric destination, still owns Left.
        draw(&ctx, &mut app, &mut bp, Some(Dir::Right), &mut now);
        for _ in 0..bp.settings.root_row_ids.len() {
            if !bp.focus.current.is_some_and(|id| bp.settings.choice_can_step_left.contains(&id)) { break; }
            draw(&ctx, &mut app, &mut bp, Some(Dir::Down), &mut now);
        }
        let previous = bp.focus.current.unwrap();
        assert!(bp.settings.root_row_ids.contains(&previous) && !bp.settings.choice_can_step_left.contains(&previous));
        assert_eq!(bp.settings.last_focus, Some(previous));
        bp.settings.root_row_ids.clear();
        bp.focus.current = Some(Id::unique("wave7-row-removed-during-refresh"));
        draw(&ctx, &mut app, &mut bp, Some(Dir::Left), &mut now);
        assert_eq!(bp.focus.current, Some(rail));

        draw(&ctx, &mut app, &mut bp, Some(Dir::Right), &mut now);
        assert_ne!(bp.focus.current, Some(rail));
        bp.back(now);
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.focus.current, Some(rail));
        draw(&ctx, &mut app, &mut bp, None, &mut now);
        assert_eq!(bp.focus.current, Some(rail));
        bp.back(now);
        assert_ne!(bp.page(), Page::Settings, "second B on the rail must leave Settings");

        bp.open(Page::Settings, now);
        for replace in [false, true] {
            draw(&ctx, &mut app, &mut bp, None, &mut now);
            draw(&ctx, &mut app, &mut bp, Some(Dir::Right), &mut now);
            assert_ne!(bp.focus.current, Some(rail));
            if replace { bp.replace_top(Page::Settings, now); }
            else { bp.open(Page::Settings, now); }
            assert!(bp.settings.last_focus.is_none() && bp.settings.last_row_index.is_none());
            assert!(bp.settings.root_row_ids.is_empty() && bp.settings.nav_paused.is_none() && bp.settings.rows_paused.is_none());
            for _ in 0..2 {
                draw(&ctx, &mut app, &mut bp, None, &mut now);
                assert_eq!(bp.focus.current, Some(rail), "a reopened Settings body must not recover stale row focus");
            }
        }
        println!("{DONE}");
    }
}

#[cfg(test)]
mod tests;
