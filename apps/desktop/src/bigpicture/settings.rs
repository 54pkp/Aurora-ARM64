//! Big Picture & Steam Deck settings: couch- and handheld-friendly sections on
//! the left, scrollable settings rows on the right. Left/Right step choices
//! (returning to the section rail from the leftmost value or non-choice rows),
//! A toggles/advances, and slow filesystem/hardware queries are TTL-cached.

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) mod game_input;
mod system;
mod display;
mod power;
mod controller;
mod downloads;
mod security;
use system::recording_slider_input_delta;
use system::recording_mode_label;
use system::recording_quality_label;
use system::start_hardware_probe;
use system::format_clock_diag_status;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use system::show_wifi_modal;
use system::network_details_open;
use system::enter_network_details;
use system::close_network_details;
use system::apply_network_transition_focus;
use system::enter_bluetooth_overview;
use system::close_bluetooth_overview;
use system::apply_bluetooth_transition_focus;
use system::bluetooth_overview_cache;
use system::show_bluetooth_overview;
use system::internet_account_row;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use system::internet_wifi_notice;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use system::aurora_default_wifi_rows;
use system::draw_cached_network_details;
use system::draw_network_details_page;
use display::load_display_color_from_path;
use display::save_display_color_to_path;
use display::load_accessibility_from_disk;
use display::ensure_display_color_loaded;
use display::dock_scaling_label;
use display::accessibility_rows;
use downloads::summarize_libraries;
use downloads::format_storage_detail;
use downloads::show_eject_confirm_modal;
use downloads::usable_storage_cache;
use downloads::storage_top_app_rows;
use downloads::open_storage_top_app_with;
use downloads::open_storage_top_app;
use downloads::storage_details_entry_row;
use downloads::storage_details_open;
use downloads::enter_storage_details;
use downloads::close_storage_details;
use downloads::apply_storage_transition_focus;
use downloads::check_storage_return_row;
use downloads::storage_details_view;
use downloads::draw_cached_storage_details;
use controller::controller_cloud_row;
use controller::steam_controller_inventory_first;
use controller::controller_calibration_row_id;
use controller::controller_calibration_title;
use controller::controller_calibration_scope;
use controller::controller_calibration_active;
use controller::panel_text;
use controller::panel_title;
#[cfg(test)]
use controller::{controller_calibration_rows, controller_panel_rows};
use controller::panel_entry;
use controller::panel_button;
use controller::current_controller_panel;
use controller::navigate_controller_panel;
use controller::open_controller_calibration;
use controller::open_controller_panel;
use controller::open_hub_guide;
use controller::apply_controller_calibration_transition;
use controller::hub_title;
use controller::hub_button;
use controller::hub_bookmark;
use controller::hub_focus;
use controller::open_hub;
use controller::enter_hub_pane;
use controller::back_hub;
use controller::hub_family_toggle;
use controller::hub_rows;
use controller::controller_refresh_row;
use security::family_pin_rows;
use display::display_resolution_rows;
#[cfg(test)]
use display::steam_display_rows;
use display::DISPLAY_COLOR_DISCLOSURE;
use display::display_color_group_member;
#[cfg(test)]
use display::steam_display_with_color_disclosure;
use controller::controller_toggle;
use controller::deadzone;
#[cfg(test)]
use power::step_power_sleep_preset;
#[cfg(test)]
use power::format_power_sleep_mins;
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

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Debug)]
enum WifiModalState {
    Connect {
        ssid: String,
        security: net_diag::WifiSecurity,
        hidden: bool,
        psk: String,
        /// `0` = SSID field (for hidden networks), `1` = Password field.
        active_field: u8,
        show_psk: bool,
        error: Option<String>,
    },
    ForgetConfirm {
        name: String,
        uuid: String,
        /// Default `false` (Cancel-default safety).
        focus_confirm: bool,
    },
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
const NOTIF_RULES_FILENAME: &str = "notif_rules.json";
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









fn load_notif_policy_from_disk() -> notif_rules::NotificationPolicy {
    let path = client::store::config_dir().join(NOTIF_RULES_FILENAME);
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<notif_rules::NotificationPolicy>(&raw).ok())
        .unwrap_or_default()
}

fn save_notif_policy_to_disk(policy: &notif_rules::NotificationPolicy) {
    let path = client::store::config_dir().join(NOTIF_RULES_FILENAME);
    if let Ok(json) = serde_json::to_string_pretty(policy) {
        let _ = save_json_atomic(&path, &json);
    }
}





pub(super) fn persist_display_color_parts(
    color_settings: color_pass::DisplayColorSettings,
    night_mode: display_ergonomics::NightModeConfig,
) {
    let path = client::store::config_dir().join(DISPLAY_COLOR_FILENAME);
    let data = DisplayColorPersist {
        color_settings,
        night_mode,
    };
    let _ = save_display_color_to_path(&path, &data);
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
    /// Stage 2: Cold-boot clock sync guard (`clock_anchor.json`) & async diagnostic probe.
    clock_guard: Option<clock_recovery::ClockGuard>,
    clock_guard_loaded: bool,
    clock_probe: Option<(Instant, ClockDiagSnapshot)>,
    clock_rx: Option<std::sync::mpsc::Receiver<ClockDiagSnapshot>>,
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
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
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

    pub(super) fn stop_input_test(&mut self) {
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
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.wifi_modal = None;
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

    /// Single UI inspection cache for the original Controller settings and
    /// the Steam per-game overview. The launcher count only invalidates the
    /// sample; it is never proof of observed hardware on the overview.
    pub(super) fn observe_controllers(
        &mut self, count: usize, ctx: &egui::Context,
    ) -> (&client::DetectionSnapshot, bool) {
        self.observe_controllers_with(count, ctx, Instant::now(), client::poll_controllers)
    }

    fn observe_controllers_with(
        &mut self, count: usize, ctx: &egui::Context, now: Instant,
        read: impl FnOnce() -> client::DetectionSnapshot,
    ) -> (&client::DetectionSnapshot, bool) {
        let due = self.controller_follow_up.is_some_and(|when| now >= when);
        let cold = self.controller_cache.is_none() || self.controller_count != Some(count);
        self.controller_count = Some(count);
        let stale = self.controller_cache.as_ref().is_some_and(|(at, _)|
            now.saturating_duration_since(*at) > Duration::from_secs(3));
        if cold || due || stale {
            self.controller_cache = Some((now, read()));
            self.controller_follow_up = cold.then_some(now + Duration::from_millis(160));
        }
        if let Some(at) = self.controller_follow_up {
            ctx.request_repaint_after(at.saturating_duration_since(now));
        }
        (&self.controller_cache.as_ref().expect("inspection cache populated").1,
            self.controller_follow_up.is_none())
    }

    #[cfg(test)]
    pub(super) fn opened_section_for_test(&self) -> usize {
        self.section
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

const ACTIVE_SKIN_CTX_KEY: &str = "aurora_active_skin";
const OSK_PREFS_CTX_KEY: &str = "aurora_osk_prefs";
const OSK_SCALE_STEPS_PCT: [u8; 11] = [75, 80, 85, 90, 95, 100, 105, 110, 115, 120, 125];
const OSK_OPACITY_STEPS_PCT: [u8; 9] = [60, 65, 70, 75, 80, 85, 90, 95, 100];
const OSK_TRACKPAD_SENS_STEPS_PCT: [u8; 7] = [50, 75, 100, 125, 150, 175, 200];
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

/// Minimum pointer/touch hit target width for Choice row step arrows (`>= 46.0 * s`).
pub(crate) const CHOICE_ARROW_HIT_WIDTH: f32 = 48.0;

/// Locale helper for new Stage 2 / Stage 3 labels without touching shared i18n TOML files.
pub(super) fn bi(en: &'static str, zh: &'static str) -> &'static str {
    if i18n::language() == i18n::Lang::SimplifiedChinese { zh } else { en }
}

fn is_zh_cn() -> bool {
    i18n::language() == i18n::Lang::SimplifiedChinese
}

fn skin_preference_path() -> Option<PathBuf> {
    SkinPreferenceStore::default_path()
}

/// Resolve the active skin from live egui context temp data (falling back to
/// the lazily loaded [`SkinPreferenceStore`]). Defaults to [`ActiveSkin::AuroraDefault`].
pub(crate) fn current_active_skin(ctx: &egui::Context, settings: &mut SettingsState) -> ActiveSkin {
    if let Some(live) = ctx.data(|d| d.get_temp::<ActiveSkin>(Id::unique(ACTIVE_SKIN_CTX_KEY))) {
        settings.skin_store.set_active_skin(live);
        settings.skin_loaded = true;
        return live;
    }
    if !settings.skin_loaded {
        settings.skin_loaded = true;
        if let Some(path) = skin_preference_path()
            && let Ok(loaded) = SkinPreferenceStore::load_from_path(&path)
        {
            settings.skin_store = loaded;
        }
    }
    settings.skin_store.active_skin()
}

/// Persist the chosen skin via [`SkinPreferenceStore`] and immediately push it into
/// `ctx.data_mut` so the entire Big Picture UI switches on the very next frame.
pub(crate) fn apply_live_skin(
    ctx: &egui::Context,
    settings: &mut SettingsState,
    next_skin: ActiveSkin,
) {
    let path = skin_preference_path();
    apply_live_skin_with_path(ctx, settings, next_skin, path.as_deref());
}

pub(crate) fn apply_live_skin_with_path(
    ctx: &egui::Context,
    settings: &mut SettingsState,
    next_skin: ActiveSkin,
    path: Option<&std::path::Path>,
) {
    settings.skin_store.set_active_skin(next_skin);
    settings.skin_loaded = true;
    if let Some(path) = path {
        let _ = settings.skin_store.save_to_path(path);
    }
    ctx.data_mut(|d| d.insert_temp(Id::unique(ACTIVE_SKIN_CTX_KEY), next_skin));
    ctx.request_repaint();
}

/// Compute symmetric `(left_arrow_x, value_right_x, right_arrow_x)` and
/// non-overlapping `(left_hit, right_hit)` rects (`width >= 46.0 * s`) for a Choice row.
pub(crate) fn choice_arrow_geometry(
    right: f32,
    center_y: f32,
    row_h: f32,
    val_w: f32,
    s: f32,
) -> (f32, f32, f32, Rect, Rect) {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let arrow_gap = 18.0 * s;
    let right_arrow_x = right - 10.0 * s;
    let val_right_x = right_arrow_x - arrow_gap;
    let val_left_x = val_right_x - val_w.max(0.0);
    let left_arrow_x = val_left_x - arrow_gap;
    let hit_w = CHOICE_ARROW_HIT_WIDTH * s;
    let left_hit = Rect::from_center_size(pos2(left_arrow_x, center_y), vec2(hit_w, row_h));
    let right_hit = Rect::from_center_size(pos2(right_arrow_x, center_y), vec2(hit_w, row_h));
    if left_hit.right() > right_hit.left() {
        let mid = (left_arrow_x + right_arrow_x) * 0.5;
        let trimmed_left = Rect::from_min_max(pos2(mid - hit_w, left_hit.top()), pos2(mid, left_hit.bottom()));
        let trimmed_right = Rect::from_min_max(pos2(mid, right_hit.top()), pos2(mid + hit_w, right_hit.bottom()));
        return (left_arrow_x, val_right_x, right_arrow_x, trimmed_left, trimmed_right);
    }
    (left_arrow_x, val_right_x, right_arrow_x, left_hit, right_hit)
}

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

const SIZES: [f32; 5] = [0.85, 1.0, 1.15, 1.3, 1.5];
const SCROLL_SPEEDS: [f32; 7] = [0.75, 1.0, 1.5, 2.0, 2.5, 3.0, 4.0];
const DEFAULT_BP_SCALE: f32 = 1.0;
const DEFAULT_SCROLL_SPEED: f32 = 2.0;
const SPEEDS_KBPS: [u32; 7] = [1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000];
const CONNECTIONS: [u32; 6] = [4, 8, 16, 24, 32, 48];
const STATUSES: [PersonaState; 5] = [
    PersonaState::Online,
    PersonaState::Away,
    PersonaState::Busy,
    PersonaState::Invisible,
    PersonaState::Offline,
];
const CORNERS: [FpsCorner; 5] = [
    FpsCorner::Off,
    FpsCorner::TopLeft,
    FpsCorner::TopRight,
    FpsCorner::BottomLeft,
    FpsCorner::BottomRight,
];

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
type ChoiceEffect = Box<dyn FnOnce(&mut BigPicture, &mut Frame, &egui::Context, ChoiceChange)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChoiceChange {
    Step(i32),
    Pick(usize),
}

impl ChoiceChange {
    fn index(self, len: usize, current: usize) -> usize {
        match self {
            Self::Step(delta) => step_index(len, current, delta, delta > 1),
            Self::Pick(i) if i < len => i,
            Self::Pick(_) => current,
        }
    }

    fn item<T: Copy + PartialEq>(self, options: &[T], current: T) -> T {
        let index = options.iter().position(|value| *value == current).unwrap_or(0);
        options.get(self.index(options.len(), index)).copied().unwrap_or(current)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChoiceOptions {
    // Stable values separate from visible text (e.g. two audio devices
    // with the same display name still have different identities).
    entries: Vec<(String, String)>,
    selected: Option<usize>,
}

struct StepAct {
    menu: Option<ChoiceOptions>,
    run: ChoiceEffect,
}

fn act(f: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context) + 'static) -> Act {
    Act::Effect(Box::new(f))
}

fn step_act(f: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context, i32) + 'static) -> StepAct {
    StepAct {
        menu: None,
        run: Box::new(move |bp, frame, ctx, change| {
            if let ChoiceChange::Step(delta) = change {
                f(bp, frame, ctx, delta);
            }
        }),
    }
}

fn menu_step<S: Into<String>>(
    labels: impl IntoIterator<Item = S>, selected: Option<usize>,
    run: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context, ChoiceChange) + 'static,
) -> StepAct {
    keyed_menu_step(labels.into_iter().enumerate().map(|(i, label)| (i.to_string(), label.into())), selected, run)
}

fn keyed_menu_step(
    entries: impl IntoIterator<Item = (String, String)>, selected: Option<usize>,
    run: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context, ChoiceChange) + 'static,
) -> StepAct {
    let entries: Vec<_> = entries.into_iter().collect();
    let menu = (!entries.is_empty()).then(|| ChoiceOptions {
        selected: selected.filter(|i| *i < entries.len()),
        entries,
    });
    StepAct { menu, run: Box::new(run) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WideSliderKind {
    Brightness,
    TextScale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WideSlider {
    kind: WideSliderKind,
    steps: usize,
    enabled: bool,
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

fn choice(
    key: impl Into<String>,
    label: &str,
    note: &str,
    value: String,
    at_start: bool,
    at_end: bool,
    step: StepAct,
) -> Row {
    Row::Choice {
        key: key.into(),
        label: label.into(),
        note: note.into(),
        value,
        at_start,
        at_end,
        slider_fraction: None,
        wide_slider: None,
        step,
    }
}

#[allow(clippy::too_many_arguments)]
fn slider_choice(
    key: impl Into<String>,
    label: &str,
    note: &str,
    value: String,
    at_start: bool,
    at_end: bool,
    fraction: f32,
    step: StepAct,
) -> Row {
    let clamped = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
    Row::Choice {
        key: key.into(),
        label: label.into(),
        note: note.into(),
        value,
        at_start,
        at_end,
        slider_fraction: Some(clamped),
        wide_slider: None,
        step,
    }
}

fn use_wide_slider(mut row: Row, slider: WideSlider, fraction: f32) -> Row {
    if let Row::Choice { wide_slider, slider_fraction, .. } = &mut row {
        *wide_slider = Some(slider);
        *slider_fraction = Some(if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 });
    }
    row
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

pub(crate) fn step_osk_theme(current: OskThemePreset, delta: i32) -> OskThemePreset {
    step_in(&OskThemePreset::ALL, current, delta)
}

pub(crate) fn step_osk_position(current: OskPositionMode, delta: i32) -> OskPositionMode {
    step_in(&OskPositionMode::ALL, current, delta)
}

fn set_osk_position(
    settings: &mut SettingsState, ctx: &egui::Context, target: OskPositionMode,
    save: impl FnOnce(&OskPreferences),
) {
    // Exactly the existing choice transaction. The offscreen fixture
    // substitutes an in-memory callback for its real persistence only.
    settings.osk_prefs.position = target;
    settings.osk_prefs.sanitize();
    save(&settings.osk_prefs);
    ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), settings.osk_prefs.clone()));
}

fn persist_osk_prefs(prefs: &OskPreferences) {
    let _ = prefs.save_to_disk();
}

fn set_osk_theme(
    settings: &mut SettingsState, ctx: &egui::Context, target: OskThemePreset,
    save: impl FnOnce(&OskPreferences),
) {
    // Preserve the old Theme choice transaction; tests replace only the save callback.
    settings.osk_prefs.theme = target;
    settings.osk_prefs.sanitize();
    save(&settings.osk_prefs);
    ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), settings.osk_prefs.clone()));
}

fn osk_theme_row(prefs: &OskPreferences, lang: i18n::Lang) -> Row {
    let theme_idx = OskThemePreset::ALL.iter().position(|&p| p == prefs.theme).unwrap_or(0);
    choice(
        osk_position_dropdown::THEME_ROW_KEY,
        t!("Keyboard theme"),
        t!("Visual style for the Big Picture on-screen keyboard."),
        prefs.theme.display_name(lang).to_string(),
        theme_idx == 0,
        theme_idx + 1 >= OskThemePreset::ALL.len(),
        step_act(|bp, _, ctx, delta| {
            let target = step_osk_theme(bp.settings.osk_prefs.theme, delta);
            set_osk_theme(&mut bp.settings, ctx, target, persist_osk_prefs);
        }),
    )
}

fn osk_position_row(prefs: &OskPreferences, lang: i18n::Lang) -> Row {
    let pos_idx = OskPositionMode::ALL.iter().position(|&mode| mode == prefs.position).unwrap_or(0);
    choice(
        osk_position_dropdown::ROW_KEY,
        t!("Keyboard position"),
        t!("Dock at bottom, top, or automatically avoid the active text field."),
        prefs.position.display_name(lang).to_string(),
        pos_idx == 0,
        pos_idx + 1 >= OskPositionMode::ALL.len(),
        step_act(|bp, _, ctx, delta| {
            let target = step_osk_position(bp.settings.osk_prefs.position, delta);
            set_osk_position(&mut bp.settings, ctx, target, persist_osk_prefs);
        }),
    )
}

fn step_nearest_u8(steps: &[u8], current: u8, delta: i32) -> u8 {
    let idx = steps
        .iter()
        .enumerate()
        .min_by_key(|&(_, &v)| v.abs_diff(current))
        .map(|(i, _)| i)
        .unwrap_or(0);
    steps[step_index(steps.len(), idx, delta, delta > 1)]
}

fn step_nearest_u16(steps: &[u16], current: u16, delta: i32) -> u16 {
    let idx = steps
        .iter()
        .enumerate()
        .min_by_key(|&(_, &v)| v.abs_diff(current))
        .map(|(i, _)| i)
        .unwrap_or(0);
    steps[step_index(steps.len(), idx, delta, delta > 1)]
}

pub(crate) fn step_osk_scale_pct(current: u8, delta: i32) -> u8 {
    step_nearest_u8(
        &OSK_SCALE_STEPS_PCT,
        current.clamp(osk_prefs::SCALE_PCT_MIN, osk_prefs::SCALE_PCT_MAX),
        delta,
    )
}

pub(crate) fn step_osk_opacity_pct(current: u8, delta: i32) -> u8 {
    step_nearest_u8(
        &OSK_OPACITY_STEPS_PCT,
        current.clamp(osk_prefs::OPACITY_PCT_MIN, osk_prefs::OPACITY_PCT_MAX),
        delta,
    )
}

pub(crate) fn step_osk_trackpad_sensitivity_pct(current: u8, delta: i32) -> u8 {
    step_nearest_u8(
        &OSK_TRACKPAD_SENS_STEPS_PCT,
        current.clamp(
            osk_prefs::TRACKPAD_SENSITIVITY_MIN,
            osk_prefs::TRACKPAD_SENSITIVITY_MAX,
        ),
        delta,
    )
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




/// Step through a list by `delta`: `-1` clamps at 0, `+1` wraps on A (or steps forward).
pub(crate) fn step_index(len: usize, current: usize, delta: i32, wrap_forward: bool) -> usize {
    if len == 0 {
        return 0;
    }
    if delta < 0 {
        current.saturating_sub(1)
    } else if current + 1 < len {
        current + 1
    } else if wrap_forward {
        0
    } else {
        len - 1
    }
}

fn step_in<T: PartialEq + Copy>(list: &[T], now: T, delta: i32) -> T {
    let idx = list.iter().position(|x| *x == now).unwrap_or(0);
    list[step_index(list.len(), idx, delta, delta > 1)]
}

/// Clamp Big Picture interface scale cleanly to its supported bounds.
/// Non-finite or non-positive values fall back to 100% without touching desktop zoom.
pub(crate) fn clamp_bp_scale(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.clamp(SIZES[0], SIZES[SIZES.len() - 1])
    } else {
        DEFAULT_BP_SCALE
    }
}

/// Clamp scroll speed multiplier cleanly to its supported Big Picture bounds.
pub(crate) fn clamp_scroll_speed(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.clamp(SCROLL_SPEEDS[0], SCROLL_SPEEDS[SCROLL_SPEEDS.len() - 1])
    } else {
        DEFAULT_SCROLL_SPEED
    }
}

fn nearest_f32_index(list: &[f32], value: f32) -> usize {
    if list.is_empty() {
        return 0;
    }
    let clamped = if value.is_finite() {
        value.clamp(list[0], list[list.len() - 1])
    } else {
        list[0]
    };
    list.iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (*a - clamped).abs().total_cmp(&(*b - clamped).abs()))
        .map(|(i, _)| i)
        .unwrap_or(0)
}

fn step_f32(list: &[f32], now: f32, delta: i32) -> f32 {
    if list.is_empty() {
        return now;
    }
    let idx = nearest_f32_index(list, now);
    list[step_index(list.len(), idx, delta, delta > 1)]
}

pub(crate) fn step_bp_scale(current: f32, delta: i32) -> f32 {
    step_f32(&SIZES, clamp_bp_scale(current), delta)
}

pub(crate) fn step_scroll_speed(current: f32, delta: i32) -> f32 {
    step_f32(&SCROLL_SPEEDS, clamp_scroll_speed(current), delta)
}

pub(crate) fn step_button_hints(current: ButtonHintMode, delta: i32) -> ButtonHintMode {
    let modes = ButtonHintMode::ALL;
    let idx = modes.iter().position(|mode| *mode == current).unwrap_or(0);
    modes[step_index(modes.len(), idx, delta, delta > 1)]
}

/// Responsive section rail width: keeps Chinese and English section names
/// readable while preserving right-column space at 150% UI scale.
pub(crate) fn nav_column_width(total_w: f32, s: f32) -> f32 {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let total_w = if total_w.is_finite() && total_w > 0.0 { total_w } else { 0.0 };
    let max_w = (total_w * 0.32).min(380.0 * s);
    let min_w = (240.0 * s).min(max_w);
    (total_w * 0.26).clamp(min_w, max_w)
}

/// Maximum width reserved for a Choice row's value text so labels and notes
/// retain room without truncation at 150% UI scale.
pub(crate) fn choice_value_max_width(row_width: f32, s: f32) -> f32 {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let row_width = if row_width.is_finite() && row_width > 0.0 { row_width } else { 0.0 };
    (row_width * 0.36)
        .min((row_width - 200.0 * s).max(row_width * 0.28))
        .max(96.0 * s)
        .min(row_width * 0.45)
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

fn level_name(level: u8) -> &'static str {
    match level {
        0 => t!("Low"),
        2 => t!("High"),
        _ => t!("Normal"),
    }
}

fn speed_name(level: u8) -> &'static str {
    match level {
        0 => t!("Slow"),
        2 => t!("Fast"),
        _ => t!("Normal"),
    }
}

fn hour(h: u8) -> String {
    format!("{h:02}:00")
}

/// What the library opens on: 0 installed, 1 runs here, 2 everything.
fn library_name(v: u8) -> &'static str {
    match v {
        1 => t!("Runs on this computer"),
        2 => t!("All games"),
        _ => t!("Installed"),
    }
}



















const SETTINGS_LIGHT_MIN: u8 = 5;
const SETTINGS_LIGHT_MAX: u8 = 100;
const SETTINGS_LIGHT_POINTS: usize = (SETTINGS_LIGHT_MAX - SETTINGS_LIGHT_MIN) as usize + 1;

fn settings_light_request(current: Option<u8>, change: ChoiceChange) -> Option<(u8, bool)> {
    let current = current?.clamp(SETTINGS_LIGHT_MIN, SETTINGS_LIGHT_MAX);
    let target = match change {
        ChoiceChange::Step(direction) if direction != 0 => {
            (i32::from(current) + 5 * direction.signum())
                .clamp(i32::from(SETTINGS_LIGHT_MIN), i32::from(SETTINGS_LIGHT_MAX)) as u8
        }
        ChoiceChange::Pick(i) if i < SETTINGS_LIGHT_POINTS => SETTINGS_LIGHT_MIN + i as u8,
        _ => return None,
    };
    (target != current).then_some((target, matches!(change, ChoiceChange::Pick(_))))
}

fn settings_wide_slider_index(x: f32, fraction: f32, track: Rect, steps: usize) -> Option<usize> {
    if steps < 2 || !x.is_finite() || !fraction.is_finite()
        || !track.left().is_finite() || !track.width().is_finite() || track.width() <= 0.0
    {
        return None;
    }
    let last = (steps - 1) as f32;
    let current = (fraction.clamp(0.0, 1.0) * last).round() as usize;
    let desired = (((x - track.left()) / track.width()).clamp(0.0, 1.0) * last).round() as usize;
    (desired != current).then_some(desired)
}

const TEXT_SCALE_STEPS: [u8; 6] = [100, 110, 120, 130, 140, 150];

fn settings_wide_slider_height(kind: WideSliderKind, scale: f32) -> f32 {
    let logical = match kind {
        WideSliderKind::Brightness => 74.0,
        WideSliderKind::TextScale => 92.0,
    };
    logical * primitives::sanitize_scale(scale)
}

fn settings_wide_slider_row_height(kind: WideSliderKind, scale: f32, steam_launcher: bool) -> f32 {
    let base = settings_wide_slider_height(kind, scale);
    if steam_launcher && kind == WideSliderKind::TextScale {
        base + 0.9 * primitives::sanitize_scale(scale)
    } else {
        base
    }
}

/// Draw the reference marker at Aurora's actual default step. Unlike Steam's
/// pictured value, Aurora's default is the left endpoint; the painter is
/// not a reset button and never changes the selectable range.
fn settings_text_scale_default_marker(card: Rect, field: Rect, scale: f32) -> Option<[egui::Pos2; 3]> {
    let s = primitives::sanitize_scale(scale);
    let default = TEXT_SCALE_STEPS.iter()
        .position(|&pct| pct == accessibility::DEFAULT_UI_TEXT_SCALE_PCT)?;
    let guide = primitives::compute_sp_slider_geometry(field, default as f32 / (TEXT_SCALE_STEPS.len() - 1) as f32, s);
    if !guide.track.is_positive() {
        return None;
    }
    let tip = guide.handle_center - vec2(0.0, guide.handle_radius + 0.5 * s);
    let points = [tip + vec2(-6.1 * s, -6.3 * s), tip + vec2(6.1 * s, -6.3 * s), tip];
    points.iter().all(|&point| card.contains(point)).then_some(points)
}

fn settings_wide_slider_track(rect: Rect, kind: WideSliderKind, scale: f32) -> (Rect, bool) {
    let s = primitives::sanitize_scale(scale);
    let pad = steam_skin_settings::settings_field_inset(rect.width(), s);
    let interior = (rect.width() - 2.0 * pad).max(0.0);
    // Compact windows should still get a real track, even when the icon cannot fit.
    let show_icon = kind == WideSliderKind::Brightness && interior >= 80.0 * s;
    // The shared slider geometry already insets the track by one thumb
    // radius (12px). Settings wants that inset once, not twice.
    let x0 = rect.left() + if show_icon { 32.0 * s } else { 0.0 };
    let x1 = rect.right();
    let y = rect.top() + if kind == WideSliderKind::Brightness { 50.0 * s } else { 54.0 * s };
    (
        Rect::from_min_max(pos2(x0, y - 14.0 * s), pos2(x1.max(x0), y + 14.0 * s)).intersect(rect),
        show_icon,
    )
}

fn paint_settings_sun(p: &Painter, center: egui::Pos2, s: f32, color: Color32) {
    p.circle_filled(center, 4.0 * s, color);
    let diagonal = std::f32::consts::FRAC_1_SQRT_2;
    for (x, y) in [
        (-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0),
        (-diagonal, -diagonal), (diagonal, -diagonal),
        (-diagonal, diagonal), (diagonal, diagonal),
    ] {
        let d = vec2(x, y) * s;
        p.line_segment([center + d * 6.2, center + d * 9.5], egui::Stroke::new(2.0 * s, color));
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_settings_wide_slider(
    p: &Painter, rect: Rect, slider: WideSlider, fraction: f32,
    label: &str, value: &str, note: &str, focused: bool, scale: f32, steam_launcher: bool,
) -> Rect {
    let s = primitives::sanitize_scale(scale);
    let (track, show_icon) = settings_wide_slider_track(rect, slider.kind, s);
    let pad = steam_skin_settings::settings_field_inset(rect.width(), s);
    let left = rect.left() + pad;
    let right = rect.right() - pad;
    let inner = (right - left).max(0.0);
    let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    let pos_y = rect.top() + 12.0 * s;
    let label_color = if slider.enabled {
        steam_skin_settings::COLOR_SETTING_LABEL
    } else {
        steam_skin_settings::COLOR_TEXT_SECONDARY
    };
    let status = if !note.is_empty() { note } else if focused { value } else { "" };
    let status_width = if status.is_empty() { 0.0 } else { inner * 0.40 };
    paint::line(
        &p, pos2(left, pos_y), Align2::LEFT_TOP, label, w::font(16.0 * s),
        label_color, (inner - status_width - if status_width > 0.0 { 8.0 * s } else { 0.0 }).max(0.0),
    );
    if status_width > 0.0 {
        paint::line(
            &p, pos2(right, pos_y), Align2::RIGHT_TOP, status, w::font(12.0 * s),
            steam_skin_settings::COLOR_TEXT_PRIMARY, status_width,
        );
    }
    if show_icon {
        paint_settings_sun(&p, pos2(left + 9.5 * s, track.center().y), s, label_color);
    }
    if track.is_positive() {
        let mut track_p = p.with_clip_rect(rect);
        if !slider.enabled {
            track_p.set_opacity(0.45);
        }
        primitives::paint_sp_slider_track(
            &track_p, track, fraction, None, focused && slider.enabled, false, s,
        );
    }
    if slider.kind == WideSliderKind::TextScale {
        if steam_launcher && slider.enabled
            && let Some(points) = settings_text_scale_default_marker(rect, track, s)
        {
            p.add(egui::Shape::convex_polygon(points.into(),
                steam_skin_settings::COLOR_TEXT_SECONDARY, egui::Stroke::NONE));
        }
        let (bottom_pad, font) = if steam_launcher {
            (11.6, w::font_semibold(10.75 * s))
        } else {
            (9.0, w::font(11.0 * s))
        };
        let y = rect.bottom() - bottom_pad * s;
        for (align, x, label) in [
            (Align2::LEFT_BOTTOM, left, t!("Smaller text")),
            (Align2::RIGHT_BOTTOM, right, t!("Larger text")),
        ] {
            paint::line(&p, pos2(x, y), align, label, font.clone(),
                steam_skin_settings::COLOR_TEXT_PRIMARY, inner * 0.48);
        }
    }
    track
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


fn interface_language_row(steam_system: bool) -> Row {
    let lang = if steam_system {
        client::ipc::preferred_steam_ui_language().and_then(i18n::Lang::from_code).unwrap_or_else(i18n::language)
    } else {
        i18n::language()
    };
    let langs = i18n::Lang::ALL;
    let lang_idx = langs.iter().position(|l| *l == lang).unwrap_or(0);
    let (label, note) = if steam_system {
        (t!("Preferred language"),
            t!("Sets the Aurora interface and Steam runtime language; individual game preferences take priority."))
    } else {
        (t!("Language"), "")
    };
    choice("gen-lang", label, note, lang.native_name().to_string(),
        lang_idx == 0, lang_idx + 1 >= langs.len(),
        menu_step(langs.map(i18n::Lang::native_name), Some(lang_idx), move |_, f, _, change| {
            let next = langs[change.index(langs.len(), lang_idx)];
            if steam_system {
                f.app.prefs.steam_ui_language = Some(next.steam_name().to_owned());
                client::ipc::set_preferred_steam_ui_language(Some(next.steam_name()));
            }
            f.actions.push(Action::SetLanguage(next.code().into()));
        }))
}


fn action_row(key: &str, icon: &'static str, label: &str, action: Act) -> Row {
    Row::Button { key: key.into(), icon, label: label.into(), danger: false, checked: false, act: action }
}

// Settings controls belong to the launcher model, not to a particular screenshot geometry.
// W12's fallback painter must expose the same semantic rows and focus order.
fn w198_home_controls(list_rows: &mut Vec<Row>, large_art: bool, updates_only: bool) {
    // Preserve the real store/news/manager closures and the account guard on Hidden Games.
    list_rows.insert(0, toggle("gap7-home-art", t!("Large artwork mode"),
        t!("Show a large game artwork backdrop on Home."),
        large_art, act(|_, f, _| f.app.prefs.bp_home_large_art = !f.app.prefs.bp_home_large_art)));
    if let Some(Row::Toggle { note, .. }) = list_rows.iter_mut()
        .find(|r| matches!(r, Row::Toggle { key, .. } if key == "home-store-recs")) { note.clear(); }
    if let Some(i) = list_rows.iter().position(|r| matches!(r, Row::Toggle { key, .. } if key == "lib-whats-new")) {
        // Update filtering and visibility are distinct. Keep the existing visibility switch reachable.
        let visibility = list_rows.remove(i);
        list_rows.insert(i, toggle("gap7-news-updates", t!("Only show product updates in What's New"), "", updates_only,
            act(|_, f, _| f.app.prefs.bp_home_updates_only = !f.app.prefs.bp_home_updates_only)));
        list_rows.push(visibility);
    }
}

fn local_home_news_row(on: bool, action: Act, home_scope: bool) -> Row {
    let note = if home_scope {
        t!("Show recent news from the games you play on Aurora Home.")
    } else {
        t!("Show recent news from the games you play on the library home.")
    };
    toggle("lib-whats-new", t!("Show What's new"), note, on, action)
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

fn library_product_row() -> Row {
    Row::Button {
        key: "library-activate".into(), icon: icons::KEY, label: t!("Activate a product…").into(),
        danger: false, checked: false,
        act: act(|bp, f, ctx| {
            let open_keyboard = gap7_unit(bp, ctx, f).is_some();
            bp.open_activate_product(f.app.state.steam_id, ctx.cumulative_frame_nr());
            if open_keyboard { bp.activate_product.defer_gap7_osk(); }
        }),
    }
}


fn hidden_manager_row(owner: model::SteamId, available: bool) -> Row {
    if !available || owner == 0 {
        return Row::Info { label: t!("Hidden Games").into(), value: t!("Unavailable").into() };
    }
    Row::Button {
        key: "manage-hidden-games".into(), icon: icons::EYE, label: t!("Hidden Games").into(),
        danger: false, checked: false,
        act: act(move |bp, f, _| {
            if !bp.in_game() && !f.app.demo && f.app.state.steam_id == owner {
                bp.open(Page::HiddenGames(owner), f.now);
            }
        }),
    }
}

fn ensure_library_product_row(rows: &mut Vec<Row>) {
    // An installation with the settings bridge may already expose this same modal.
    if !rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key == "library-activate")) {
        rows.push(library_product_row());
    }
}

/// A local display/notification projection, not Steam social account settings.
fn local_chat_notification_rows(popups: bool, hide_previews: bool, popup: Act, preview: Act) -> [Row; 2] {
    [
        toggle("notif-chat", t!("New chat messages"),
            t!("Show a pop-up when a friend messages you."), popups, popup),
        toggle("notif-hide-chat", t!("Hide chat previews"),
            t!("Hide names and messages in pop-ups. Notification history stays visible."),
            hide_previews, preview),
    ]
}

/// Shared host rows: no new preference names, backend or duplicated mutation.
fn local_interface_rows(f: &Frame, saved_scroll_speed: f32, smooth_scroll: bool) -> [Row; 6] {
    let bp_scale = clamp_bp_scale(f.app.prefs.bigpicture_scale);
    let size_idx = nearest_f32_index(&SIZES, bp_scale);
    let scroll_speed = clamp_scroll_speed(saved_scroll_speed);
    let scroll_idx = nearest_f32_index(&SCROLL_SPEEDS, scroll_speed);
    [
        choice(
            "gen-scale",
            t!("Interface size"),
            t!("Scales Big Picture text and tiles for your TV or handheld screen."),
            format!("{}%", (bp_scale * 100.0).round() as u32),
            size_idx == 0,
            size_idx + 1 >= SIZES.len(),
            menu_step(SIZES.map(|size| format!("{}%", (size * 100.0).round() as u32)), SIZES.iter().position(|size| *size == bp_scale), |_, f, _, change| {
                f.app.prefs.bigpicture_scale = match change {
                    ChoiceChange::Step(delta) => step_bp_scale(f.app.prefs.bigpicture_scale, delta),
                    ChoiceChange::Pick(i) => SIZES[i],
                };
            }),
        ),
        toggle(
            "gen-instant-menus",
            t!("Instant menus"),
            t!("Skip slide animations for the main and quick access menus, including in games."),
            f.app.prefs.bigpicture_instant_menus,
            act(|_, f, _| f.app.prefs.bigpicture_instant_menus = !f.app.prefs.bigpicture_instant_menus),
        ),
        toggle(
            "gen-nav-sounds",
            t!("UI navigation sounds"),
            t!("Play subtle audio cues when moving focus, confirming, going back, or switching tabs."),
            f.app.prefs.ui_nav_sounds,
            act(|_, f, _| f.app.prefs.ui_nav_sounds = !f.app.prefs.ui_nav_sounds),
        ),
        interface_language_row(false),
        choice(
            "gen-scroll",
            t!("Scroll speed"),
            t!("How far the mouse wheel and touchpad scroll."),
            format!("{:.2}×", scroll_speed),
            scroll_idx == 0,
            scroll_idx + 1 >= SCROLL_SPEEDS.len(),
            menu_step(SCROLL_SPEEDS.map(|speed| format!("{speed:.2}×")), SCROLL_SPEEDS.iter().position(|speed| *speed == scroll_speed), |_, f, _, change| {
                let next = {
                    let flags = f.app.shared_flags();
                    let mut l = flags.lock().unwrap_or_else(|e| e.into_inner());
                    l.scroll_speed = match change {
                        ChoiceChange::Step(delta) => step_scroll_speed(l.scroll_speed, delta),
                        ChoiceChange::Pick(i) => SCROLL_SPEEDS[i],
                    };
                    l.scroll_speed
                };
                f.app.prefs.scroll_speed = next;
            }),
        ),
        toggle(
            "gen-smooth-scroll",
            t!("Smooth scrolling"),
            t!("Glide each mouse wheel step over a few frames. Off: the page jumps the whole step at once."),
            smooth_scroll,
            act(|_, f, _| {
                let next = {
                    let flags = f.app.shared_flags();
                    let mut l = flags.lock().unwrap_or_else(|e| e.into_inner());
                    l.smooth_scroll = !l.smooth_scroll;
                    l.smooth_scroll
                };
                f.app.prefs.smooth_scroll = next;
            }),
        ),
    ]
}

fn rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, steam_skin: bool, _gap2_system: bool) -> Vec<Row> {
    let flags = *f.app.shared_flags().lock().unwrap_or_else(|e| e.into_inner());
    match bp.settings.section {
        DOWNLOADS => downloads::downloads_rows(f, flags),
        STORAGE => downloads::storage_rows(bp, f, ctx),
        LIBRARY => {
            let v = f.app.prefs.bigpicture_library.min(2) as usize;
            let mut out = vec![
                choice(
                    "lib-opens-on",
                    t!("Library opens on"),
                    "",
                    library_name(v as u8).to_string(),
                    v == 0,
                    v == 2,
                    menu_step((0u8..3).map(library_name), Some(v), |bp, f, _, change| {
                        let cur = f.app.prefs.bigpicture_library.min(2) as usize;
                        let next = change.index(3, cur) as u8;
                        f.app.prefs.bigpicture_library = next;
                        bp.installed_only = None;
                    }),
                ),
                toggle(
                    "lib-cloud",
                    t!("Steam Cloud"),
                    t!("Enable Steam Cloud for games that support it. Each game can also be turned off in its Properties."),
                    flags.cloud,
                    flag(|x| &mut x.cloud),
                ),
                local_home_news_row(flags.show_whats_new, flag(|x| &mut x.show_whats_new), false),
                Row::Info {
                    label: super::remote_play::SETTINGS_TITLE.into(),
                    value: super::remote_play::SETTINGS_SHORT_STATUS.into(),
                },
            ];
            out.push(library_product_row());
            let rows = crate::offline_ui::pending_save_rows(&f.app.state, &f.app.local);
            if !rows.is_empty() {
                out.push(Row::Info { label: t!("Pending cloud saves").into(), value: rows.len().to_string() });
            }
            for row in rows {
                let id = row.app;
                if let Some(note) = row.note.or_else(|| bp.in_game().then(|| t!("Available in the launcher"))) {
                    out.push(Row::Info { label: row.label, value: note.into() });
                } else {
                    out.push(Row::Button {
                        key: format!("pending-save-{id}"),
                        icon: icons::CLOUD_CHECK,
                        label: format!("{} · {}", t!("Manage"), row.label),
                        danger: false,
                        checked: false,
                        act: act(move |bp, f, _| bp.open(Page::GameManage(id), f.now)),
                    });
                }
            }
            out.push(hidden_manager_row(f.app.state.steam_id, !bp.in_game() && !f.app.demo));
            ensure_library_product_row(&mut out);
            out
        }
        FRIENDS_CHAT => local_chat_notification_rows(
            flags.toast_messages, flags.hide_chat_previews,
            flag(|x| &mut x.toast_messages), flag(|x| &mut x.hide_chat_previews),
        ).into(),
        SETTINGS_HOME => vec![
            toggle("home-store-recs", t!("Personalized store content on Home"),
                t!("Show store recommendations in Big Picture Home; owned Play Next games are unchanged."),
                f.app.prefs.bp_home_store_recommendations,
                act(|_, f, _| f.app.prefs.bp_home_store_recommendations = !f.app.prefs.bp_home_store_recommendations)),
            local_home_news_row(flags.show_whats_new, flag(|x| &mut x.show_whats_new), true),
            hidden_manager_row(f.app.state.steam_id, !bp.in_game() && !f.app.demo),
        ],
        INTERFACE => local_interface_rows(f, flags.scroll_speed, flags.smooth_scroll).into(),
        CLOUD_READOUT => cloud_readout::rows(flags.cloud, f.app.prefs.bp_manage_screenshots_after_game),
        REMOTE_READOUT => gap1a::remote_rows(),
        FAMILY_READOUT => security::family_readout_rows(bp, f, ctx),
        STORE_SETTINGS => {
            let restricted = family_pin::RestrictedSurface::Store;
            if bp.is_surface_pin_restricted(restricted) {
                return vec![action_row("store-settings-unlock", icons::SHIELD, t!("Restricted by Family View PIN"),
                    act(|bp, _, _| { bp.gate_pin_surface(family_pin::RestrictedSurface::Store); }))];
            }
            let entries = super::screens::with_store(f.app, f.actions, |store, _| store.bp_descriptor_rows());
            match entries {
                Some(entries) => entries.into_iter().map(|(id, label, on)| toggle(
                    format!("store-content-{id}"), &i18n::tr_dyn(label),
                    t!("Allow this kind of content in the Aurora store."), on,
                    act(move |bp, f, _| {
                        if !bp.gate_pin_surface(family_pin::RestrictedSurface::Store) {
                            super::screens::with_store(f.app, f.actions, |store, _| store.bp_toggle_descriptor(id));
                        }
                    }))).collect(),
                None => vec![Row::Info { label: t!("Store preferences").into(),
                    value: t!("Store extension unavailable").into() }],
            }
        }
        NOTIFICATIONS => {
            let [chat_popup, chat_preview] = local_chat_notification_rows(
                flags.toast_messages, flags.hide_chat_previews,
                flag(|x| &mut x.toast_messages), flag(|x| &mut x.hide_chat_previews),
            );
            if !bp.settings.notif_policy_loaded {
                bp.settings.notif_policy_loaded = true;
                bp.settings.notif_policy = load_notif_policy_from_disk();
            }
            const TOAST_CORNERS: [notif_rules::ToastCorner; 3] = [
                notif_rules::ToastCorner::BottomRight,
                notif_rules::ToastCorner::TopRight,
                notif_rules::ToastCorner::BottomLeft,
            ];
            let corner = bp.settings.notif_policy.corner;
            let corner_idx = TOAST_CORNERS.iter().position(|c| *c == corner).unwrap_or(0);
            let corner_label = match corner {
                notif_rules::ToastCorner::BottomRight => t!("Bottom right"),
                notif_rules::ToastCorner::TopRight => t!("Top right"),
                notif_rules::ToastCorner::BottomLeft => t!("Bottom left"),
            };
            let ach_rule = bp
                .settings
                .notif_policy
                .rule_for(notif_rules::NotificationCategory::AchievementUnlocked);
            let dl_rule = bp
                .settings
                .notif_policy
                .rule_for(notif_rules::NotificationCategory::DownloadComplete);
            vec![
                toggle(
                    "notif-quiet",
                    t!("Do Not Disturb"),
                    t!("Pause chat, Steam and achievement pop-ups without changing the settings below."),
                    flags.do_not_disturb,
                    flag(|x| &mut x.do_not_disturb),
                ),
                toggle(
                    "notif-auto-dnd-ingame",
                    t!("Auto Do Not Disturb in games"),
                    t!("Suppress non-critical pop-ups during gameplay (critical low-battery alerts still show)."),
                    bp.settings.notif_policy.auto_dnd_in_game,
                    act(|bp, _, _| {
                        bp.settings.notif_policy.auto_dnd_in_game =
                            !bp.settings.notif_policy.auto_dnd_in_game;
                        save_notif_policy_to_disk(&bp.settings.notif_policy);
                    }),
                ),
                choice(
                    "notif-toast-corner",
                    t!("Notification corner"),
                    t!("Choose which screen corner displays Game Mode notification toasts."),
                    corner_label.to_string(),
                    corner_idx == 0,
                    corner_idx + 1 >= TOAST_CORNERS.len(),
                    menu_step([t!("Bottom right"), t!("Top right"), t!("Bottom left")], Some(corner_idx), |bp, _, _, change| {
                        let cur = bp.settings.notif_policy.corner;
                        let idx = TOAST_CORNERS.iter().position(|c| *c == cur).unwrap_or(0);
                        let next = TOAST_CORNERS[change.index(TOAST_CORNERS.len(), idx)];
                        bp.settings.notif_policy.corner = next;
                        save_notif_policy_to_disk(&bp.settings.notif_policy);
                    }),
                ),
                chat_popup,
                chat_preview,
                toggle(
                    "notif-steam",
                    t!("Steam notifications"),
                    t!("Show a pop-up for gifts, items, friend requests, sales and more."),
                    flags.toast_notifications,
                    flag(|x| &mut x.toast_notifications),
                ),
                toggle(
                    "notif-achievements",
                    t!("Achievement unlocked pop-ups"),
                    t!("Display a toast notification when an achievement unlocks."),
                    ach_rule.show_toast,
                    act(|bp, _, _| {
                        let mut rule = bp
                            .settings
                            .notif_policy
                            .rule_for(notif_rules::NotificationCategory::AchievementUnlocked);
                        rule.show_toast = !rule.show_toast;
                        bp.settings
                            .notif_policy
                            .rules
                            .insert(notif_rules::NotificationCategory::AchievementUnlocked, rule);
                        save_notif_policy_to_disk(&bp.settings.notif_policy);
                    }),
                ),
                toggle(
                    "notif-downloads",
                    t!("Download complete pop-ups"),
                    t!("Display a toast notification when a game download finishes."),
                    dl_rule.show_toast,
                    act(|bp, _, _| {
                        let mut rule = bp
                            .settings
                            .notif_policy
                            .rule_for(notif_rules::NotificationCategory::DownloadComplete);
                        rule.show_toast = !rule.show_toast;
                        bp.settings
                            .notif_policy
                            .rules
                            .insert(notif_rules::NotificationCategory::DownloadComplete, rule);
                        save_notif_policy_to_disk(&bp.settings.notif_policy);
                    }),
                ),
                Row::Button {
                    key: "notif-open-inbox".into(),
                    icon: icons::BELL,
                    label: t!("Open notifications").into(),
                    danger: false,
                    checked: false,
                    act: act(|bp, f, _| bp.open(Page::Notifications, f.now)),
                },
            ]
        }
        CONTROLLER => controller::controller_rows(bp, f, ctx, steam_skin),
        OVERLAY => {
            let corner_idx = CORNERS.iter().position(|c| *c == flags.fps_counter).unwrap_or(0);
            let corner = match flags.fps_counter {
                FpsCorner::Off => t!("Off"),
                FpsCorner::TopLeft => t!("Top left"),
                FpsCorner::TopRight => t!("Top right"),
                FpsCorner::BottomLeft => t!("Bottom left"),
                FpsCorner::BottomRight => t!("Bottom right"),
            };
            let mut out = vec![
                toggle(
                    "ov-enabled",
                    t!("Show the overlay in games"),
                    t!("Open in supported games with Shift+Tab or Guide. Applies on the next game launch."),
                    flags.overlay_enabled,
                    flag(|x| &mut x.overlay_enabled),
                ),
                choice(
                    "ov-fps",
                    t!("FPS counter"),
                    t!("Shows how many frames per second the game draws, in a corner of the screen."),
                    corner.to_string(),
                    corner_idx == 0,
                    corner_idx + 1 >= CORNERS.len(),
                    menu_step([t!("Off"), t!("Top left"), t!("Top right"), t!("Bottom left"), t!("Bottom right")], Some(corner_idx), |_, f, _, change| {
                        let flags = f.app.shared_flags();
                        let mut l = flags.lock().unwrap_or_else(|e| e.into_inner());
                        l.fps_counter = change.item(&CORNERS, l.fps_counter);
                    }),
                ),
            ];
            if flags.fps_counter != FpsCorner::Off {
                out.push(toggle(
                    "ov-fps-hc",
                    t!("High contrast color"),
                    t!("Draw the FPS counter in bright high-contrast green for visibility."),
                    flags.fps_high_contrast,
                    flag(|x| &mut x.fps_high_contrast),
                ));
            }
            out.push(Row::Button {
                key: "ov-preview".into(),
                icon: icons::EYE,
                label: t!("Preview overlay").into(),
                danger: false,
                checked: false,
                act: act(|_, f, _| f.actions.push(Action::ToggleOverlay)),
            });
            out
        }
        APPEARANCE => {
            let active_skin = current_active_skin(ctx, &mut bp.settings);
            let themes_list = bp
                .settings
                .themes
                .get_or_insert_with(|| {
                    let state = f.app.themes.lock().unwrap_or_else(|e| e.into_inner());
                    std::iter::once((None, t!("Default").into()))
                        .chain(state.manager.installed.iter().map(|theme| {
                            let meta = &theme.manifest.meta;
                            (Some(meta.id.clone()), meta.name.clone())
                        }))
                        .collect()
                })
                .clone();

            let mut out = appearance_identity_and_theme_rows(active_skin, &themes_list, f.app.prefs.active_theme_id.as_deref());

            // Active theme options (Bool, Select, Slider) right inside Big Picture!
            let active_options = {
                let st = f.app.themes.lock().unwrap_or_else(|e| e.into_inner());
                st.manager.active_manifest().and_then(|m| {
                    if m.options.is_empty() {
                        None
                    } else {
                        let id = m.meta.id.clone();
                        let values = st.manager.load_option_values(&id);
                        let opts: Vec<(String, themes::ThemeOption)> =
                            m.options.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                        Some((id, values, opts))
                    }
                })
            };
            let tr_theme = |raw: &str| {
                if matches!(raw, "Standard" | "System") {
                    i18n::tr_dyn(&format!("{raw}|theme"))
                } else {
                    i18n::tr_dyn(raw)
                }
            };
            if let Some((theme_id, values, options)) = active_options {
                for (opt_key, opt) in options {
                    let current = values.get(&opt_key).unwrap_or(&opt.default);
                    let row_key = format!("theme-opt-{theme_id}-{opt_key}");
                    match opt.kind {
                        themes::OptionKind::Bool => {
                            let cur = current.as_bool().unwrap_or(false);
                            let tid = theme_id.clone();
                            let k = opt_key.clone();
                            out.push(toggle(
                                row_key,
                                &tr_theme(&opt.label),
                                &tr_theme(&opt.description),
                                cur,
                                act(move |_, f, _| {
                                    f.actions.push(Action::SetThemeOption {
                                        theme_id: tid,
                                        key: k,
                                        value: (!cur).to_string(),
                                    });
                                }),
                            ));
                        }
                        themes::OptionKind::Select if !opt.choices.is_empty() => {
                            let cur_val = current.as_str().unwrap_or("");
                            let idx = opt.choices.iter().position(|c| c.value == cur_val).unwrap_or(0);
                            let label_shown = tr_theme(&opt.choices[idx].label);
                            let choices: Vec<String> = opt.choices.iter().map(|c| c.value.clone()).collect();
                            let tid = theme_id.clone();
                            let k = opt_key.clone();
                            out.push(choice(
                                row_key,
                                &tr_theme(&opt.label),
                                &tr_theme(&opt.description),
                                label_shown,
                                idx == 0,
                                idx + 1 >= choices.len(),
                                keyed_menu_step(opt.choices.iter().map(|c| (c.value.clone(), tr_theme(&c.label))), opt.choices.iter().position(|c| c.value == cur_val), move |_, f, _, change| {
                                    let next = change.index(choices.len(), idx);
                                    f.actions.push(Action::SetThemeOption {
                                        theme_id: tid,
                                        key: k,
                                        value: choices[next].clone(),
                                    });
                                }),
                            ));
                        }
                        themes::OptionKind::Slider => {
                            let min = opt.min.filter(|v| v.is_finite()).unwrap_or(0.0);
                            let max = opt.max.filter(|v| v.is_finite()).unwrap_or(100.0).max(min);
                            let step_v = opt.step.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(((max - min) / 10.0).max(1.0));
                            let cur = current.as_f32().filter(|v| v.is_finite()).unwrap_or(min).clamp(min, max);
                            let tid = theme_id.clone();
                            let k = opt_key.clone();
                            out.push(choice(
                                row_key,
                                &tr_theme(&opt.label),
                                &tr_theme(&opt.description),
                                format!("{cur:.1}"),
                                cur <= min + step_v * 0.01,
                                cur >= max - step_v * 0.01,
                                step_act(move |_, f, _, delta| {
                                    let next = if delta < 0 {
                                        (cur - step_v).max(min)
                                    } else if cur + step_v <= max + 0.001 {
                                        (cur + step_v).min(max)
                                    } else if delta > 1 {
                                        min
                                    } else {
                                        max
                                    };
                                    f.actions.push(Action::SetThemeOption {
                                        theme_id: tid,
                                        key: k,
                                        value: themes::OptionValue::Number(f64::from(next)).to_string_value(),
                                    });
                                }),
                            ));
                        }
                        _ => {}
                    }
                }
            }

            out.push(appearance_reload_theme_row());
            out
        }
        ACCOUNT => {
            let me = f.app.state.me().map(|m| m.state).unwrap_or(PersonaState::Online);
            let status_idx = STATUSES.iter().position(|s| *s == me).unwrap_or(0);
            let signout_ctx = ConfirmContext {
                account: f.app.state.steam_id,
                active_download: active_download_id(&f.app.state),
                playing: f.app.state.playing,
                power_availability: None,
            };
            let signout_row_id = Id::unique(("bp-set-row", ACCOUNT, "acct-signout"));
            let armed = if f.now < bp.settings.confirm_until && bp.focus.current == Some(signout_row_id) {
                bp.settings.signout_guard.as_mut().is_some_and(|guard| {
                    let _ = guard.review(signout_ctx);
                    !guard.is_invalidated()
                })
            } else {
                false
            };
            if !armed {
                bp.settings.confirm_until = 0.0;
                bp.settings.signout_guard = None;
            }
            let balance = f
                .app
                .state
                .wallet
                .map(|(b, c)| model::format_money(b, c))
                .unwrap_or_else(|| "—".into());
            let friend_code = (f.app.state.steam_id & 0xFFFF_FFFF).to_string();
            let online = f.app.state.online();
            let mut out = vec![
                Row::Info { label: t!("Profile name").to_string(), value: f.app.state.persona_name.clone() },
                Row::Info { label: t!("Wallet balance").to_string(), value: balance },
                Row::Info { label: t!("Your friend code").to_string(), value: friend_code },
                choice(
                    "acct-status",
                    t!("Status"),
                    "",
                    i18n::tr_dyn(me.label()),
                    status_idx == 0,
                    status_idx + 1 >= STATUSES.len(),
                    menu_step(STATUSES.iter().map(|state| i18n::tr_dyn(state.label())), STATUSES.iter().position(|state| *state == me), move |_, f, _, change| {
                        f.app.client.send(Command::SetPersonaState(change.item(&STATUSES, me)));
                    }),
                ),
            ];
            if !f.app.demo && f.app.state.steam_id != 0 {
                out.push(Row::Button {
                    key: "acct-support".into(),
                    icon: icons::SHIELD,
                    label: t!("Privacy and security").into(),
                    danger: false,
                    checked: false,
                    act: act(|bp, f, _| {
                        bp.settings.confirm_until = 0.0;
                        bp.settings.signout_guard = None;
                        bp.open(Page::Support(f.app.state.steam_id, None), f.now);
                    }),
                });
            }
            out.push(Row::Button {
                key: "acct-activate".into(),
                icon: icons::KEY,
                label: t!("Activate a product…").into(),
                danger: false,
                checked: false,
                act: act(|bp, f, ctx| {
                    bp.settings.confirm_until = 0.0;
                    bp.settings.signout_guard = None;
                    bp.open_activate_product(f.app.state.steam_id, ctx.cumulative_frame_nr());
                }),
            });
            if !f.app.demo {
                out.push(toggle(
                    "acct-offline",
                    t!("Offline mode"),
                    t!("Disconnect from Steam and play installed games offline."),
                    !online,
                    act(move |_, f, _| {
                        if !f.app.login.offline_once.protected() {
                            f.app.prefs.wants_offline = online;
                        }
                        f.app.client.send(if online { Command::GoOffline } else { Command::GoOnline });
                    }),
                ));
            }
            out.extend([
                toggle(
                    "acct-ask",
                    t!("Ask which account to use"),
                    t!("Show the account picker at startup instead of signing in automatically."),
                    flags.ask_account,
                    flag(|x| &mut x.ask_account),
                ),
                toggle(
                    "acct-tray",
                    t!("Close to tray"),
                    t!("Keep Aurora running in the system tray when you close the window."),
                    flags.close_to_tray,
                    flag(|x| &mut x.close_to_tray),
                ),
            ]);
            // Stage 2: Family View / Lock Screen PIN settings (family_pin.rs + Contract E).
            out.extend(family_pin_rows(bp, "acct-pin"));
            out.push(Row::Button {
                key: "acct-signout".into(),
                icon: icons::SIGN_OUT,
                label: if armed {
                    t!("Select again to sign out").to_string()
                } else {
                    t!("Sign out of account").to_string()
                },
                danger: true,
                checked: false,
                act: act(move |bp, f, ctx| {
                    let live_ctx = ConfirmContext {
                        account: f.app.state.steam_id,
                        active_download: active_download_id(&f.app.state),
                        playing: f.app.state.playing,
                        power_availability: None,
                    };
                    if armed {
                        let confirmed = bp.settings.signout_guard.as_mut().is_some_and(|guard| {
                            guard.set_focus(ConfirmFocus::Confirm);
                            guard.try_confirm(live_ctx) == Some(DestructiveAction::SignOut)
                        });
                        bp.settings.confirm_until = 0.0;
                        bp.settings.signout_guard = None;
                        if confirmed {
                            bp.leave(ctx);
                            if !f.app.demo {
                                f.app.client.send(Command::LogOut);
                            }
                        }
                    } else {
                        let mut guard = ConfirmModal::open(DestructiveAction::SignOut);
                        let _ = guard.review(live_ctx);
                        bp.settings.signout_guard = Some(guard);
                        bp.settings.confirm_until = f.now + 4.0;
                    }
                }),
            });
            out
        }
        #[cfg(target_os = "linux")]
        COMPATIBILITY => {
            let need_refresh = bp
                .settings
                .proton_cache
                .as_ref()
                .is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(10));
            if need_refresh {
                bp.settings.proton_cache = Some((Instant::now(), client::proton_builds()));
            }
            let current = client::proton_override();
            let builds = bp.settings.proton_cache.as_ref().unwrap().1.clone();
            let mut out = vec![Row::Button {
                key: "compat-auto".into(),
                icon: icons::WINDOWS,
                label: t!("Automatic").into(),
                danger: false,
                checked: current.is_none(),
                act: act(|_, _, _| client::set_proton_override(None)),
            }];
            if builds.is_empty() {
                out.push(Row::Info {
                    label: t!("No installed Proton versions found.").into(),
                    value: String::new(),
                });
            } else if let Some(saved) = current
                .as_deref()
                .filter(|saved| !builds.iter().any(|(name, _)| saved.eq_ignore_ascii_case(name)))
            {
                out.push(Row::Info {
                    label: t!("Saved Proton is unavailable").into(),
                    value: saved.to_string(),
                });
            }
            out.extend(builds.into_iter().map(|(name, label)| {
                let checked = current.as_deref().is_some_and(|saved| saved.eq_ignore_ascii_case(&name));
                Row::Button {
                    key: format!("compat-tool-{name}"),
                    icon: icons::WINDOWS,
                    label,
                    danger: false,
                    checked,
                    act: act(move |_, _, _| client::set_proton_override(Some(name))),
                }
            }));
            out.push(Row::Button {
                key: "compat-refresh".into(),
                icon: icons::REFRESH,
                label: t!("Refresh Proton list").into(),
                danger: false,
                checked: false,
                act: act(|bp, _, _| bp.settings.proton_cache = None),
            });
            out
        }
        SYSTEM => system::system_rows(bp, f, ctx, steam_skin, _gap2_system),
        ACCESSIBILITY => accessibility_rows(bp, f.app.prefs.bigpicture_instant_menus, steam_skin),
        DISPLAY => display::display_rows(bp, f, ctx, steam_skin),
        AUDIO => system::audio_rows(bp, f, ctx),
        BLUETOOTH => system::bluetooth_rows(bp, f, ctx),
        INTERNET => system::internet_rows(bp, f, ctx),
        POWER => power::power_rows(bp, f, ctx),
        SECURITY => family_pin_rows(bp, "sec-pin"),
        KEYBOARD => {
            if !bp.settings.osk_prefs_loaded {
                bp.settings.osk_prefs_loaded = true;
                bp.settings.osk_prefs = OskPreferences::load_or_default();
                let loaded = bp.settings.osk_prefs.clone();
                ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), loaded));
            }
            let lang = i18n::language();
            let prefs = bp.settings.osk_prefs.clone().sanitized();
            let scale_frac = f32::from(prefs.scale_pct.saturating_sub(osk_prefs::SCALE_PCT_MIN))
                / f32::from(osk_prefs::SCALE_PCT_MAX - osk_prefs::SCALE_PCT_MIN);
            let opacity_frac =
                f32::from(prefs.opacity_pct.saturating_sub(osk_prefs::OPACITY_PCT_MIN))
                    / f32::from(osk_prefs::OPACITY_PCT_MAX - osk_prefs::OPACITY_PCT_MIN);
            let sens_frac = f32::from(
                prefs
                    .trackpad_sensitivity_pct
                    .saturating_sub(osk_prefs::TRACKPAD_SENSITIVITY_MIN),
            ) / f32::from(
                osk_prefs::TRACKPAD_SENSITIVITY_MAX - osk_prefs::TRACKPAD_SENSITIVITY_MIN,
            );
            let active_langs_summary: String = prefs
                .enabled_languages
                .iter()
                .map(|l| l.short_label())
                .collect::<Vec<_>>()
                .join(" · ");

            let mut out = vec![
                osk_theme_row(&prefs, lang),
                osk_position_row(&prefs, lang),
                slider_choice(
                    "osk-scale",
                    t!("Keyboard scale"),
                    t!("Resize the on-screen keyboard (75%–125%)."),
                    format!("{}%", prefs.scale_pct),
                    prefs.scale_pct <= osk_prefs::SCALE_PCT_MIN,
                    prefs.scale_pct >= osk_prefs::SCALE_PCT_MAX,
                    scale_frac,
                    step_act(|bp, _, ctx, delta| {
                        let next = step_osk_scale_pct(bp.settings.osk_prefs.scale_pct, delta);
                        bp.settings.osk_prefs.set_scale_pct(next);
                        let _ = bp.settings.osk_prefs.save_to_disk();
                        let updated = bp.settings.osk_prefs.clone();
                        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), updated));
                    }),
                ),
                slider_choice(
                    "osk-opacity",
                    t!("Keyboard opacity"),
                    t!("Adjust on-screen keyboard translucency (60%–100%)."),
                    format!("{}%", prefs.opacity_pct),
                    prefs.opacity_pct <= osk_prefs::OPACITY_PCT_MIN,
                    prefs.opacity_pct >= osk_prefs::OPACITY_PCT_MAX,
                    opacity_frac,
                    step_act(|bp, _, ctx, delta| {
                        let next = step_osk_opacity_pct(bp.settings.osk_prefs.opacity_pct, delta);
                        bp.settings.osk_prefs.set_opacity_pct(next);
                        let _ = bp.settings.osk_prefs.save_to_disk();
                        let updated = bp.settings.osk_prefs.clone();
                        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), updated));
                    }),
                ),
                slider_choice(
                    "osk-trackpad-sens",
                    t!("Dual-trackpad sensitivity"),
                    t!("Pointer speed when typing with dual trackpads or thumbsticks (50%–200%)."),
                    format!("{}%", prefs.trackpad_sensitivity_pct),
                    prefs.trackpad_sensitivity_pct <= osk_prefs::TRACKPAD_SENSITIVITY_MIN,
                    prefs.trackpad_sensitivity_pct >= osk_prefs::TRACKPAD_SENSITIVITY_MAX,
                    sens_frac,
                    step_act(|bp, _, ctx, delta| {
                        let next = step_osk_trackpad_sensitivity_pct(
                            bp.settings.osk_prefs.trackpad_sensitivity_pct,
                            delta,
                        );
                        bp.settings.osk_prefs.set_trackpad_sensitivity_pct(next);
                        let _ = bp.settings.osk_prefs.save_to_disk();
                        let updated = bp.settings.osk_prefs.clone();
                        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), updated));
                    }),
                ),
                toggle(
                    "osk-hover-haptics",
                    t!("Key hover haptics"),
                    t!("Play a subtle rumble pulse when moving focus across virtual keys."),
                    prefs.key_hover_haptics,
                    act(|bp, _, ctx| {
                        bp.settings.osk_prefs.key_hover_haptics =
                            !bp.settings.osk_prefs.key_hover_haptics;
                        let _ = bp.settings.osk_prefs.save_to_disk();
                        let updated = bp.settings.osk_prefs.clone();
                        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), updated));
                    }),
                ),
                Row::Info {
                    label: t!("Active input languages").into(),
                    value: active_langs_summary,
                },
            ];

            for input_lang in [
                OskInputLanguage::EnUsQwerty,
                OskInputLanguage::RuRu,
                OskInputLanguage::ZhCnPinyin,
            ] {
                let enabled_now = prefs.enabled_languages.contains(&input_lang);
                let is_last_enabled = enabled_now && prefs.enabled_languages.len() <= 1;
                let note = if is_last_enabled {
                    t!("At least one input language must remain active.")
                } else if input_lang == OskInputLanguage::ZhCnPinyin {
                    t!("Local-only Chinese Pinyin IME (zero cloud keystroke telemetry).")
                } else {
                    ""
                };
                out.push(toggle_enabled(
                    format!("osk-lang-{}", input_lang.bcp47()),
                    input_lang.display_name(lang),
                    note,
                    enabled_now,
                    !is_last_enabled,
                    act(move |bp, _, ctx| {
                        if bp.settings.osk_prefs.toggle_language(input_lang) {
                            let _ = bp.settings.osk_prefs.save_to_disk();
                            let updated = bp.settings.osk_prefs.clone();
                            ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), updated));
                        }
                    }),
                ));
            }
            out
        }
        GAME_RECORDING => system::game_recording_rows(),
        _ => {
            let [scale, animations, navigation_sounds, language, scroll_speed, smooth_scrolling] =
                local_interface_rows(f, flags.scroll_speed, flags.smooth_scroll);
            vec![
                scale,
                animations,
                navigation_sounds,
                toggle(
                    "gen-fullscreen",
                    t!("Fullscreen"),
                    t!("Press F11 to switch at any time in Big Picture."),
                    !bp.is_windowed(),
                    act(|bp, _, ctx| bp.toggle_fullscreen(ctx)),
                ),
                toggle(
                    "gen-start-bp",
                    t!("Start Aurora in Big Picture"),
                    if client::STANDALONE_ARM { t!("The handheld launcher always starts in Big Picture.") } else { "" },
                    // The handheld launcher always opens Big Picture, so the
                    // switch must not read "off" next to that statement.
                    client::STANDALONE_ARM || f.app.prefs.bigpicture_start || (bp.system.is_steam_deck() && !f.app.prefs.bigpicture_start_explicit),
                    act(|bp, f, _| {
                        let prefs = &mut f.app.prefs;
                        let current = prefs.bigpicture_start || (bp.system.is_steam_deck() && !prefs.bigpicture_start_explicit);
                        prefs.bigpicture_start = !current;
                        prefs.bigpicture_start_explicit = true;
                    }),
                ),
                language,
                scroll_speed,
                smooth_scrolling,
                toggle(
                    "gen-auto-offline",
                    t!("Start offline when Steam is unreachable"),
                    t!("Automatically fall back to cached offline mode if no network is available."),
                    f.app.prefs.auto_offline,
                    act(|_, f, _| f.app.prefs.auto_offline = !f.app.prefs.auto_offline),
                ),
                Row::Button {
                    key: "gen-desktop".into(),
                    icon: icons::GEAR,
                    label: t!("All settings (leaves Big Picture)").to_string(),
                    danger: false,
                    checked: false,
                    act: act(|bp, f, ctx| {
                        bp.leave(ctx);
                        f.actions.push(Action::Navigate { page: "settings".into(), arg: None });
                    }),
                },
            ]
        }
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
        let value_width = inner * 0.46;
        ((inner - value_width - gap).max(1.0), value_width)
    };
    let layout = |text: &str, col, max_width, max_rows| {
        let mut job = egui::text::LayoutJob::simple(text.into(), w::font(16.0 * s), col, max_width);
        job.wrap.max_rows = max_rows;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        p.layout_job(job)
    };
    let label = layout(label, steam_skin_settings::COLOR_SETTING_LABEL, label_width, 2);
    let value = (!value.is_empty()).then(|| {
        layout(value, steam_skin_settings::COLOR_SETTING_SECONDARY, value_width, if stacked { 4 } else { 3 })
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



// The official inventory and its advanced settings are different pages (gap18).
// Project real rows: never synthesize a controller, change its transport, or
// relabel an input test as device details. Other skins keep the flat list.
mod gap18_inventory {
    use super::*;
    pub(super) const ADVANCED: &str = "ctrl-gap18-advanced";
    const BACK: &str = "ctrl-gap18-back";
    const ADD: &str = "ctrl-gap18-add";

    pub(super) fn title() -> &'static str { t!("Advanced settings") }

    fn inventory_root(bp: &BigPicture) -> bool {
        controller_calibration_scope(bp) && bp.settings.controller_hub.is_none()
            && !controller_calibration_active(bp) && bp.settings.input_test.is_none()
    }

    fn enter(bp: &mut BigPicture) {
        if !inventory_root(bp) || bp.settings.gap18_advanced_parent.is_some() { return; }
        let parent = hub_bookmark(bp);
        bp.settings.gap18_advanced_parent = Some(parent);
        hub_focus(bp, BACK, None);
    }

    pub(super) fn back(bp: &mut BigPicture) -> bool {
        if !inventory_root(bp) { return false; }
        let Some(parent) = bp.settings.gap18_advanced_parent.take() else { return false };
        hub_focus(bp, ADVANCED, Some(parent));
        true
    }

    // A density/accessibility change must not strand focus on a reference-only ID.
    pub(super) fn restore_flat(bp: &mut BigPicture) {
        if inventory_root(bp) && let Some(parent) = bp.settings.gap18_advanced_parent.take() {
            hub_focus(bp, "ctrl-refresh", Some(parent));
        }
    }

    // No implicit scan, pairing or radio change. Take the user to the real
    // Bluetooth page; that page owns its scan controls and hardware checks.
    fn open_add(bp: &mut BigPicture) {
        if !inventory_root(bp) { return; }
        bp.settings.open_at(BLUETOOTH);
        bp.focus.current = Some(nav_id(BLUETOOTH));
        bp.focus.by_pointer = false;
        let scroll = bp.scroller("rows");
        scroll.pos = 0.;
        scroll.target = 0.;
    }

    pub(super) fn project(rows: Vec<Row>, advanced: bool) -> Vec<Row> {
        // The existing projection puts all detected devices (including Info
        // rows for unavailable inputs) before refresh. Do not relocate those
        // notices to advanced settings or invent a card for an unseen pad.
        let Some(end_inventory) = rows.iter().position(|r| matches!(r, Row::Button { key, .. } if key == "ctrl-refresh"))
        else { return rows };
        if !matches!(rows.first(), Some(Row::Info { .. })) { return rows; }
        let mut visible = Vec::new();
        let mut root_tools = Vec::new();
        if advanced {
            visible.push(action_row(BACK, icons::CARET_LEFT, t!("Back to Controller"),
                act(|bp, _, _| { back(bp); })));
        }
        for (index, row) in rows.into_iter().enumerate() {
            let device = index < end_inventory;
            let tool = matches!(&row, Row::Button { key, .. } if key == "ctrl-refresh" || key == HUB_ENTRY);
            if tool {
                if !advanced { root_tools.push(row); }
            } else if device != advanced {
                visible.push(row);
            }
        }
        if !advanced {
            visible.push(action_row(ADD, "", t!("Add a controller"), act(|bp, _, _| open_add(bp))));
            visible.push(action_row(ADVANCED, "", title(), act(|bp, _, _| enter(bp))));
            // Keep real rescan and the existing explicit W198 layout-hub entry.
            visible.extend(root_tools);
        }
        visible
    }

    pub(super) fn action<'a>(key: &str, label: &'a str) -> Option<(&'a str, &'static str)> {
        match key {
            ADD => Some((label, t!("Bluetooth settings"))),
            ADVANCED => Some((label, t!("Show advanced settings"))),
            _ => None,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        fn root() -> BigPicture {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(CONTROLLER, 0.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            bp
        }
        fn keys(rows: &[Row]) -> Vec<&str> {
            rows.iter().map(|r| match r {
                Row::Info { .. } => "#info",
                Row::Button { key, .. } => key.as_str(),
                _ => "#other",
            }).collect()
        }
        #[test]
        fn w201_gap18_inventory_groups_keep_real_routes_and_empty_device_count() {
            let rows = || vec![
                Row::Info { label: "Connected".into(), value: "0".into() }, controller_refresh_row(),
                action_row(HUB_ENTRY, "", "Layout", act(|_,_,_| {})),
                action_row(CONTROLLER_CALIBRATION_ENTRY, "", "Calibration", act(|_,_,_| {})),
            ];
            let inventory = project(rows(), false);
            assert_eq!(keys(&inventory), ["#info", ADD, ADVANCED, "ctrl-refresh", HUB_ENTRY]);
            assert!(matches!(&inventory[0], Row::Info { value, .. } if value == "0"));
            assert_eq!(keys(&project(rows(), true)), [BACK, CONTROLLER_CALIBRATION_ENTRY]);
            let mut limited = rows();
            limited.insert(1, Row::Info { label: "Detected pad".into(), value: "Input unavailable".into() });
            assert_eq!(keys(&project(limited, false)), ["#info", "#info", ADD, ADVANCED, "ctrl-refresh", HUB_ENTRY]);
        }
        #[test]
        fn w201_gap18_back_restores_inventory_focus_and_scroll_before_page_pop() {
            let mut bp = root();
            bp.settings.last_row_index = Some(2);
            bp.scroller("rows").pos = 32.;
            bp.scroller("rows").target = 44.;
            enter(&mut bp);
            apply_controller_calibration_transition(&mut bp);
            assert_eq!(bp.focus.current, Some(controller_calibration_row_id(BACK)));
            assert!(consume_active_settings_back(&mut bp));
            apply_controller_calibration_transition(&mut bp);
            assert_eq!(bp.focus.current, Some(controller_calibration_row_id(ADVANCED)));
            assert_eq!(bp.settings.last_row_index, Some(2));
            assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (32.,44.));
            assert!(!back(&mut bp));
        }
        #[test]
        fn w201_gap18_add_only_navigates_and_flat_fallback_drops_transient_layer() {
            let mut bp = root();
            enter(&mut bp);
            restore_flat(&mut bp);
            apply_controller_calibration_transition(&mut bp);
            assert_eq!(bp.focus.current, Some(controller_calibration_row_id("ctrl-refresh")));
            open_add(&mut bp);
            assert_eq!(bp.settings.section, BLUETOOTH);
            assert_eq!(bp.focus.current, Some(nav_id(BLUETOOTH)));
            assert!(bp.settings.bt_scan.is_none());
        }
    }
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



















#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum HubProfile { #[default] SteamOs, Xbox }
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum HubPane { #[default] Overview, Layout, Quick, Help }

// A hub focus bookmark has no wizard page; only the wizard parent owns a panel.
struct HubBookmark {
    row_index: Option<usize>,
    scroll: f32,
    scroll_target: f32,
}

struct ControllerHub {
    profile: HubProfile,
    pane: HubPane,
    template: client::pads::templates::ControllerTemplateId,
    root: HubBookmark,
    overview: Option<HubBookmark>,
}

const HUB_ENTRY: &str = "ctrl-layout-hub";
const HUB_BACK: &str = "ctrl-layout-hub-back";
const HUB_LAYOUT: &str = "ctrl-hub-layout";
const HUB_QUICK: &str = "ctrl-hub-quick";
const GAP2_HUB_HELP: &str = "ctrl-hub-layout-help";










#[cfg(test)]
mod w183_controller_hub_tests {
    use super::*;
    use client::pads::templates::ControllerTemplateId as Template;

    #[test]
    fn w200_gap2_system_preserves_update_group_before_session_clock() {
        let fact = |name: &str| Row::Info { label: name.into(), value: String::new() };
        let mut rows = vec![fact("language"), Row::SystemGroupHeading { group: SystemGroup::Updates },
            fact("policy"), fact("owner"), Row::SystemGroupHeading { group: SystemGroup::Device }, fact("battery")];
        let slot = gap2_system_clock_slot(&rows);
        assert_eq!(slot, 4);
        rows.insert(slot, gap2_timezone_row(0));
        assert!(matches!(&rows[3], Row::Info { label, .. } if label == "owner"));
        assert!(matches!(&rows[4], Row::Choice { key, .. } if key == "sys-launcher-clock-zone"));
        assert!(matches!(&rows[5], Row::SystemGroupHeading { group: SystemGroup::Device }));
        assert_eq!(gap2_system_clock_slot(&[fact("language"), fact("other")]), 1);
        assert_eq!(gap2_system_clock_slot(&[]), 0);
    }

    #[test]
    fn w201_gap2_reference_navigation_reaches_clock_after_update_facts() {
        let fact = |name: &str| Row::Info { label: name.to_owned(), value: format!("value:{name}") };
        let mut rows = system_update_summary_rows(vec![fact("battery"), fact("wifi")], 1,
            fact("policy"), [fact("repo"), fact("branch"), fact("archive"), fact("pending"), fact("owner")],
            true, true);
        rows.insert(0, fact("language"));
        insert_gap2_clock(&mut rows, 4);

        // Follow Settings -> System -> content down from language: decorative
        // section headings are not focus stops. All real facts still appear once.
        let stops: Vec<&str> = rows.iter().filter_map(|r| match r {
            Row::Info { label, value } => { assert_eq!(*value, format!("value:{label}")); Some(label.as_str()) },
            Row::Choice { key, step, .. } => {
                assert_eq!(step.menu.as_ref().unwrap().selected, Some(4));
                Some(key.as_str())
            }
            Row::SystemGroupHeading { .. } => None,
            _ => panic!("unexpected action in system update/clock projection"),
        }).collect();
        assert_eq!(stops, ["language","policy","owner","archive","pending","sys-launcher-clock-zone",
            "battery","wifi","repo","branch"]);
        let groups: Vec<_> = rows.iter().filter_map(|r| match r {
            Row::SystemGroupHeading { group } => Some(*group), _ => None,
        }).collect();
        assert_eq!(groups, [SystemGroup::Updates, SystemGroup::ClientPackage, SystemGroup::Clock, SystemGroup::Device]);
        // Ungrouped profiles preserve W200: clock follows language with no new heading.
        let mut plain = vec![fact("language"), fact("device")];
        insert_gap2_clock(&mut plain, 0);
        assert!(matches!(&plain[..], [Row::Info { .. }, Row::Choice { .. }, Row::Info { .. }]));
    }

    #[test]
    fn w201_gap2_measured_cards_grow_without_clipping_wrapped_content() {
        assert!((gap2_system_card_height(89.0, 1.9, false) - 121.6).abs() < 0.01);
        assert!((gap2_system_card_height(122.0, 1.9, true) - 182.4).abs() < 0.01);
        assert_eq!(gap2_system_card_height(220.0, 1.9, true), 220.0);
    }

    #[test]
    fn w194_gap2_clock_respects_system_half_hours_and_midnight() {
        assert_eq!(gap2_clock_at(0, 86_399), None);
        assert_eq!(gap2_clock_at(usize::MAX, 0), None);
        assert_eq!(gap2_clock_at(1, 0).as_deref(), Some("00:00"));
        assert_eq!(gap2_clock_at(2, 0).as_deref(), Some("06:30"));
        assert_eq!(gap2_clock_at(4, 20 * 3600 + 59 * 60).as_deref(), Some("04:59"));
        assert_eq!(gap2_clock_at(4, u64::MAX), gap2_clock_at(5, u64::MAX));
    }

    #[test]
    fn w194_gap2_timezone_exposes_selected_value_and_help_restores_focus() {
        let Row::Choice { key, value, step, .. } = gap2_timezone_row(4) else { panic!("clock choice") };
        let menu = step.menu.expect("real local choice menu");
        assert_eq!(key, "sys-launcher-clock-zone");
        assert_eq!(menu.selected, Some(4));
        assert_eq!(menu.entries[4].1, value);
        let ctx = egui::Context::default(); let mut bp = BigPicture::default();
        bp.open_settings_at(CONTROLLER, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        open_hub(&mut bp);
        bp.scroller("rows").pos = 73.0;
        bp.scroller("rows").target = 86.0;
        enter_hub_pane(&mut bp, HubPane::Help);
        assert_eq!(bp.settings.controller_hub.as_ref().unwrap().pane, HubPane::Help);
        assert!(hub_rows(HubProfile::SteamOs, HubPane::Help, Template::default(), &Default::default())
            .iter().skip(1).all(|r| matches!(r, Row::Info{..})));
        assert!(consume_active_settings_back(&mut bp));
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(GAP2_HUB_HELP)));
        assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (73.0, 86.0));
    }

    #[test]
    fn w183_controller_overview_contains_profile_layout_and_quick_routes() {
        let rows = hub_rows(HubProfile::Xbox, HubPane::Overview, Template::default(), &Default::default());
        assert!(matches!(&rows[0], Row::Button{key,..} if key == HUB_BACK));
        assert!(matches!(&rows[1], Row::Choice{value,step,..} if value == "Xbox" && step.menu.as_ref().unwrap().entries.len()==2));
        assert!(matches!(&rows[2], Row::Button{key,..} if key==HUB_LAYOUT));
        assert!(matches!(&rows[3], Row::Button{key,..} if key==HUB_QUICK));
    }

    #[test]
    fn w183_quick_settings_use_real_state_and_do_not_show_xbox_switch_on_steamos() {
        let mut cfg = client::ControllerSettings::default();
        cfg.families.xbox = false;
        cfg.calibration.gyro_enabled = true;
        let xbox = hub_rows(HubProfile::Xbox, HubPane::Quick, Template::default(), &cfg);
        let deck = hub_rows(HubProfile::SteamOs, HubPane::Quick, Template::default(), &cfg);
        assert!(xbox.iter().any(|r| matches!(r,Row::Toggle{key,on:false,..} if key=="ctrl-hub-xbox")));
        assert!(!deck.iter().any(|r| matches!(r,Row::Toggle{key,..} if key=="ctrl-hub-xbox")));
        assert!(deck.iter().any(|r| matches!(r,Row::Toggle{key,on:true,..} if key=="ctrl-hub-gyro")));
    }

    #[test]
    fn w183_controller_hub_back_restores_the_correct_focus_and_scroll_at_both_levels() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(CONTROLLER, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        bp.settings.last_row_index = Some(3);
        bp.scroller("rows").pos = 64.0;
        let root_rows = settings_rows_for_skin(&bp, Vec::new(), true);
        assert!(root_rows.iter().any(|r| matches!(r, Row::Button {key,..} if key==HUB_ENTRY)));
        open_hub(&mut bp);
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(HUB_BACK)));
        bp.scroller("rows").pos = 32.0;
        enter_hub_pane(&mut bp, HubPane::Quick);
        assert!(consume_active_settings_back(&mut bp));
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(HUB_QUICK)));
        assert_eq!(bp.scroller("rows").pos, 32.0);
        assert!(consume_active_settings_back(&mut bp));
        apply_controller_calibration_transition(&mut bp);
        assert!(bp.settings.controller_hub.is_none());
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(HUB_ENTRY)));
        assert_eq!(bp.scroller("rows").pos, 64.0);
    }

    #[test]
    fn w186_controller_inventory_has_all_routes_and_child_pages_are_exclusive() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(CONTROLLER, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        let root = settings_rows_for_skin(&bp, Vec::new(), true);
        let keys: Vec<_> = root.iter().filter_map(|r| match r {
            Row::Button { key, .. } => Some(key.as_str()), _ => None,
        }).collect();
        assert_eq!(keys, [CONTROLLER_CALIBRATION_ENTRY, HUB_ENTRY,
                          panel_entry(ControllerPanel::GUIDE), panel_entry(ControllerPanel::WIZARD)]);
        open_hub(&mut bp);
        assert!(!open_controller_panel(&mut bp, ControllerPanel::GUIDE));
        assert!(consume_active_settings_back(&mut bp));
        assert!(open_controller_panel(&mut bp, ControllerPanel::GUIDE));
        open_hub(&mut bp);
        assert!(bp.settings.controller_hub.is_none());
        assert!(navigate_controller_panel(&mut bp, true));
        assert!(consume_active_settings_back(&mut bp));
        assert_eq!(current_controller_panel(&bp), Some(ControllerPanel::GUIDE));
        assert!(consume_active_settings_back(&mut bp));
        assert_eq!(current_controller_panel(&bp), None);
    }

    #[test]
    fn w183_layout_previews_all_builtin_bindings_without_an_app_id() {
        for t in Template::ALL {
            let rows = hub_rows(HubProfile::SteamOs, HubPane::Layout, t, &Default::default());
            assert_eq!(rows.len(), 4 + t.template().bindings.len());
            assert!(matches!(&rows[1],Row::Choice {step,..} if step.menu.as_ref().unwrap().entries.len()==Template::ALL.len()));
        }
    }
}



/// One active Settings layer handles Back, before the launcher pops the page.
pub(super) fn consume_active_settings_back(bp: &mut BigPicture) -> bool {
    (listed_dropdown_root(bp) && consume_listed_back(bp)) || consume_skin_dropdown_back(bp)
        || consume_osk_position_back(bp) || consume_osk_theme_back(bp)
        || close_storage_details(bp)
        || close_network_details(bp) || close_bluetooth_overview(bp)
        || navigate_controller_panel(bp, false) || back_hub(bp) || gap18_inventory::back(bp) || consume_themes_back(bp)
}







fn skin_dropdown_root(bp: &BigPicture) -> bool {
    let root = bp.is_steam_skin()
        && matches!(bp.page(), Page::Settings)
        && bp.settings.section == APPEARANCE
        && !bp.settings.steam_theme_nav.is_open()
        && !bp.osk_open()
        && bp.settings.eject_confirm.is_none()
        && bp.settings.signout_guard.is_none();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let root = root && bp.settings.wifi_modal.is_none();
    root
}

pub(super) fn skin_dropdown_open(bp: &BigPicture) -> bool {
    skin_dropdown_root(bp) && bp.settings.skin_dropdown.is_open()
}

fn restore_skin_row_focus(bp: &mut BigPicture) {
    if matches!(bp.page(), Page::Settings)
        && bp.settings.section == APPEARANCE
        && !bp.settings.steam_theme_nav.is_open()
    {
        let id = skin_dropdown::root_focus_id();
        bp.focus.current = Some(id);
        bp.settings.last_focus = Some(id);
        bp.settings.pending_step = None;
    }
}

fn try_open_skin_row(
    bp: &mut BigPicture, ctx: &egui::Context, key: &str, visible: bool, activated: bool,
) -> bool {
    if key != skin_dropdown::ROW_KEY || !visible || !activated || !skin_dropdown_root(bp)
        || settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp, ctx)
    {
        return false;
    }
    let live = current_active_skin(ctx, &mut bp.settings);
    let open = bp.settings.skin_dropdown.open(ctx, live);
    if open {
        restore_skin_row_focus(bp);
    }
    open
}

pub(super) fn consume_skin_dropdown_back(bp: &mut BigPicture) -> bool {
    if !skin_dropdown_open(bp) || !bp.settings.skin_dropdown.cancel_from_host() {
        return false;
    }
    restore_skin_row_focus(bp);
    true
}

fn osk_position_dropdown_root(bp: &BigPicture) -> bool {
    let root = bp.is_steam_skin()
        && matches!(bp.page(), Page::Settings)
        && bp.settings.section == KEYBOARD
        && !bp.settings.skin_dropdown.is_open()
        && !bp.osk_open()
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && !bp.launch_dialog
        && !bp.pin_modal_open()
        && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open()
        && bp.settings.eject_confirm.is_none()
        && bp.settings.signout_guard.is_none();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let root = root && bp.settings.wifi_modal.is_none();
    root
}

fn restore_osk_position_row_focus(bp: &mut BigPicture) {
    if matches!(bp.page(), Page::Settings) && bp.settings.section == KEYBOARD {
        let id = osk_position_dropdown::root_focus_id();
        bp.focus.current = Some(id);
        bp.settings.last_focus = Some(id);
        bp.settings.pending_step = None;
    }
}

fn try_open_osk_position_row(
    bp: &mut BigPicture, ctx: &egui::Context, key: &str, visible: bool, activated: bool,
) -> bool {
    if key != osk_position_dropdown::ROW_KEY || !visible || !activated
        || settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp, ctx)
    {
        return false;
    }
    let eligible = osk_position_dropdown_root(bp) && super::handoff::focused(ctx);
    let live = bp.settings.osk_prefs.position;
    if !bp.settings.osk_position_dropdown.open(ctx, eligible, live) {
        return false;
    }
    restore_osk_position_row_focus(bp);
    true
}

fn consume_osk_position_back(bp: &mut BigPicture) -> bool {
    if !osk_position_dropdown_root(bp) || !bp.settings.osk_position_dropdown.cancel_from_host() {
        return false;
    }
    restore_osk_position_row_focus(bp);
    true
}

fn restore_osk_theme_row_focus(bp: &mut BigPicture) {
    if matches!(bp.page(), Page::Settings) && bp.settings.section == KEYBOARD {
        let id = osk_position_dropdown::theme_root_focus_id();
        bp.focus.current = Some(id);
        bp.settings.last_focus = Some(id);
        bp.settings.pending_step = None;
    }
}

fn try_open_osk_theme_row(
    bp: &mut BigPicture, ctx: &egui::Context, key: &str, visible: bool, activated: bool,
) -> bool {
    if key != osk_position_dropdown::THEME_ROW_KEY || !visible || !activated
        || settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp, ctx)
    {
        return false;
    }
    let eligible = osk_position_dropdown_root(bp) && super::handoff::focused(ctx);
    let live = bp.settings.osk_prefs.theme;
    if !bp.settings.osk_theme_dropdown.open(ctx, eligible, live) {
        return false;
    }
    restore_osk_theme_row_focus(bp);
    true
}

fn consume_osk_theme_back(bp: &mut BigPicture) -> bool {
    if !osk_position_dropdown_root(bp) || !bp.settings.osk_theme_dropdown.cancel_from_host() {
        return false;
    }
    restore_osk_theme_row_focus(bp);
    true
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ListedChoiceOrigin {
    section: usize,
    row: Id,
    title: String,
    value: String,
    options: ChoiceOptions,
}

/// Identify genuine host settings by section and stable ID, never localized titles.
fn gap4_menu(section: usize, id: Id) -> Option<super::steam_ui::gap5_geometry::Menu> {
    use super::steam_ui::gap5_geometry::Menu;
    [(SYSTEM, "gen-lang", Menu::Language), (DISPLAY, "disp-resolution", Menu::Resolution),
        (DISPLAY, "disp-max-game-resolution", Menu::Resolution)].into_iter()
        .find(|(s, key, _)| section == *s && id == Id::unique(("bp-set-row", *s, *key)))
        .map(|(_, _, menu)| menu)
}

/// The reference's color launcher precedes the resolution group; move the actual
/// action, not a synthetic lookalike. Expanded color controls travel together.
fn gap4_display_order(rows: &mut Vec<Row>) {
    if !rows.iter().any(|r| matches!(r, Row::Toggle { key, .. } if key == "disp-auto-resolution"))
        || !rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key == DISPLAY_COLOR_DISCLOSURE)) {
        return;
    }
    let (colors, mut rest): (Vec<_>, _) = std::mem::take(rows).into_iter().partition(|r|
        matches!(r, Row::Button { key, .. } if key == DISPLAY_COLOR_DISCLOSURE) || display_color_group_member(r));
    let at = rest.iter().position(|r| matches!(r, Row::Toggle { key, .. } if key == "disp-auto-resolution")).unwrap();
    rest.splice(at..at, colors);
    *rows = rest;
}

#[cfg(test)]
mod w195_gap4_settings {
    use super::*;
    use super::super::steam_ui::gap5_geometry::Menu;
    #[test]
    fn w195_gap4_sheet_is_scoped_to_live_ids() {
        let id = |s, key| Id::unique(("bp-set-row", s, key));
        assert_eq!(gap4_menu(SYSTEM,id(SYSTEM,"gen-lang")),Some(Menu::Language));
        assert_eq!(gap4_menu(DISPLAY,id(DISPLAY,"disp-resolution")),Some(Menu::Resolution));
        assert_eq!(gap4_menu(DISPLAY,id(DISPLAY,"disp-max-game-resolution")),Some(Menu::Resolution));
        assert_eq!(gap4_menu(GENERAL,id(GENERAL,"gen-lang")),None);
        assert_eq!(gap4_menu(DISPLAY,id(SYSTEM,"gen-lang")),None);
        assert_eq!(gap4_menu(DISPLAY,id(DISPLAY,"disp-refresh-rate")),None);
    }

    #[test]
    fn w195_gap4_color_moves_as_a_group_without_unlocking_manual_resolution() {
        let mut rows: Vec<_> = display_resolution_rows(crate::app::DisplayResolutionPrefs {
            automatic:true,..Default::default()
        }).into_iter().collect();
        rows.push(hub_button(DISPLAY_COLOR_DISCLOSURE,"Color",act(|_,_,_| {})));
        rows.push(hub_button("disp-color-reset","Reset",act(|_,_,_| {})));
        gap4_display_order(&mut rows);
        assert_eq!(rows.len(),5);
        assert!(matches!(&rows[0],Row::Button{key,..} if key==DISPLAY_COLOR_DISCLOSURE));
        assert!(matches!(&rows[1],Row::Button{key,..} if key=="disp-color-reset"));
        assert!(matches!(&rows[2],Row::Toggle{key,..} if key=="disp-auto-resolution"));
        assert!(matches!(&rows[3],Row::Info{..}));
        assert!(matches!(&rows[4],Row::Choice{key,..} if key=="disp-max-game-resolution"));
    }

    #[test]
    fn w195_gap4_sheet_exact_pick_cancel_and_changed_source() {
        let ctx=egui::Context::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(1920.0,1080.0));
        let mut sheet=ListedDropdown::default();
        let row=Id::unique(("bp-set-row", DISPLAY, "disp-max-game-resolution"));
        let mut drive=|open:bool, target:Option<usize>, revision:u8| {
            let mut result=None;
            let _=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),..Default::default()},|ui| {
                let step=keyed_menu_step(["a","b","c"].into_iter().map(|s|(format!("{revision}:{s}"),s.into())),
                    Some(0),|_,_,_,_|panic!("fixture must not change settings"));
                let origin=ListedChoiceOrigin{section:DISPLAY,row,title:"Fixture".into(),value:"a".into(),
                    options:step.menu.clone().unwrap()};
                sheet.route_row(&ctx,origin,step,open);
                if let Some(i)=target && let Some((_,at))=&sheet.opened {
                    sheet.focus.current=Some(row.with(("gap4-options",*at)).with(i));
                }
                let input=SkinDropdownFrame{confirm:target.is_some(),..Default::default()};
                result=sheet.draw(ui,screen,1.8,&input,Some(1.0)).map(|(s,id,pick)|{
                    assert_eq!((s,id),(DISPLAY,row)); pick.map(|(_,index)|index)
                });
            });
            result
        };
        assert_eq!(drive(true,None,0),None);
        assert_eq!(drive(false,None,0),None);
        assert_eq!(drive(false,Some(2),0),Some(Some(2)));
        assert_eq!(drive(true,None,0),None);
        assert_eq!(drive(false,None,0),None);
        assert_eq!(drive(false,Some(3),0),Some(None)); // explicit Cancel
        assert_eq!(drive(true,None,0),None);
        assert_eq!(drive(false,Some(1),1),Some(None)); // changed option identities
    }
}

#[derive(Default)]
struct ListedDropdown {
    opened: Option<(ListedChoiceOrigin, u64)>,
    fresh: Option<(u64, StepAct)>,
    context: Option<egui::Context>,
    closed_frame: Option<u64>,
    focus: super::focus::Focus,
}

impl ListedDropdown {
    fn is_open(&self) -> bool { self.opened.is_some() }

    fn closed_this_frame(&self, ctx: &egui::Context) -> bool {
        self.closed_frame == Some(ctx.cumulative_frame_nr())
    }

    fn route_row(&mut self, ctx: &egui::Context, origin: ListedChoiceOrigin, step: StepAct, open: bool) {
        let frame = ctx.cumulative_frame_nr();
        if let Some((opened, _)) = &self.opened {
            if opened == &origin {
                self.fresh = Some((frame, step));
            } else if (opened.section, opened.row) == (origin.section, origin.row) {
                self.fresh = None; // the same row no longer offers the reviewed options
            }
            return;
        }
        if !open || self.closed_this_frame(ctx) {
            return;
        }
        self.focus = super::focus::Focus::default();
        self.context = Some(ctx.clone());
        self.opened = Some((origin, frame));
        self.fresh = Some((frame, step));
        ctx.request_repaint();
    }

    fn close(&mut self, ctx: &egui::Context) -> Option<(usize, Id)> {
        let (origin, _) = self.opened.take()?;
        self.context = None;
        self.fresh = None;
        self.focus = super::focus::Focus::default();
        self.closed_frame = Some(ctx.cumulative_frame_nr());
        ctx.request_repaint();
        Some((origin.section, origin.row))
    }

    fn draw(
        &mut self, ui: &Ui, screen: Rect, scale: f32, input: &SkinDropdownFrame, gap4_unit: Option<f32>,
    ) -> Option<(usize, Id, Option<(StepAct, usize)>)> {
        let (origin, opened_frame) = self.opened.as_ref()?;
        let ctx = ui.ctx();
        let frame = ctx.cumulative_frame_nr();
        let screen = screen.intersect(ui.clip_rect());
        let s = primitives::sanitize_scale(scale);
        let fresh = self.fresh.as_ref().is_some_and(|(at, _)| *at == frame);
        if !fresh || !super::handoff::focused(ctx) || !ui.is_enabled()
            || !primitives::rect_is_finite(screen) || screen.width() < 120.0 * s || screen.height() < 135.0 * s
            || ui.input(|i| i.key_pressed(egui::Key::Escape))
        {
            return self.close(ctx).map(|(section, row)| (section, row, None));
        }
        if *opened_frame == frame {
            ctx.request_repaint();
            return None; // the opening A or pointer click is never a selection
        }
        let pointer = ui.input(|i| i.pointer.primary_pressed() || i.pointer.primary_down() || i.pointer.primary_released());
        let dir = input.dir.filter(|_| !pointer);
        self.focus.begin_drawer(ui, dir, input.confirm && !pointer && dir.is_none(), |_| false, false);
        let names: Vec<_> = origin.options.entries.iter().map(|(_, label)| label.as_str()).collect();
        let selected = origin.options.selected.unwrap_or(names.len());
        if origin.options.selected.is_none() && self.focus.current.is_none() {
            self.focus.current = Some(Id::unique(("sp-dropdown-opt", origin.title.as_str(), 0usize)));
        }
        let outcome = if let Some((menu, unit)) = gap4_menu(origin.section, origin.row).zip(gap4_unit) {
            // Only explicit picks from the fresh authoritative option snapshot may reach the backend.
            // The final row is a dismissal, never an out-of-range display or language preference.
            let cancel = t!("Cancel");
            let mut visible = names.clone();
            visible.push(&cancel);
            let sheet_id = origin.row.with(("gap4-options", *opened_frame));
            match super::steam_ui::gap5_picker::show(ui, &mut self.focus, screen, sheet_id, menu,
                &visible, origin.options.selected, unit, s) {
                primitives::SpDropdownOutcome::Selected(index) if index == names.len() =>
                    primitives::SpDropdownOutcome::Cancelled,
                outcome => outcome,
            }
        } else {
            primitives::sp_dropdown_overlay(ui, &mut self.focus, screen, &origin.title, &names, selected, s)
        };
        match outcome {
            primitives::SpDropdownOutcome::Open => None,
            primitives::SpDropdownOutcome::Cancelled => self.close(ctx).map(|(section, row)| (section, row, None)),
            primitives::SpDropdownOutcome::Selected(index) => {
                let valid = index < names.len() && Some(index) != origin.options.selected;
                let pick = self.fresh.take().filter(|_| valid).map(|(_, step)| (step, index));
                self.close(ctx).map(|(section, row)| (section, row, pick))
            }
        }
    }
}

fn listed_dropdown_root(bp: &BigPicture) -> bool {
    let root = bp.is_steam_skin() && matches!(bp.page(), Page::Settings)
        && !bp.osk_open() && bp.menu.is_none() && bp.quick_access.is_none()
        && !bp.launch_dialog && !bp.pin_modal_open() && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open() && bp.settings.eject_confirm.is_none()
        && bp.settings.signout_guard.is_none() && !network_details_open(bp)
        && !storage_details_open(bp) && bp.settings.bluetooth_overview_parent.is_none()
        && !controller_calibration_active(bp);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let root = root && bp.settings.wifi_modal.is_none();
    root
}

fn restore_listed_choice(bp: &mut BigPicture, section: usize, row: Id) {
    if matches!(bp.page(), Page::Settings) && bp.settings.section == section {
        bp.focus.current = Some(row);
        bp.focus.by_pointer = false;
        bp.settings.last_focus = Some(row);
        bp.settings.pending_step = None;
    }
}

fn consume_listed_back(bp: &mut BigPicture) -> bool {
    let Some(ctx) = bp.settings.listed_dropdown.context.clone() else { return false };
    if let Some((section, row)) = bp.settings.listed_dropdown.close(&ctx) {
        restore_listed_choice(bp, section, row);
        true
    } else {
        false
    }
}

#[allow(clippy::too_many_arguments)]
fn route_listed_setting_row(
    bp: &mut BigPicture, ctx: &egui::Context, id: Id, title: &str, value: &str,
    visible: bool, activated: bool, step: StepAct,
) {
    if !visible || !listed_dropdown_root(bp) {
        return;
    }
    let open = activated && !settings_dropdown_open(bp)
        && !settings_dropdown_closed_this_frame(bp, ctx) && super::handoff::focused(ctx);
    if !open && !bp.settings.listed_dropdown.is_open() {
        return;
    }
    let Some(options) = step.menu.clone() else { return };
    let section = bp.settings.section;
    let origin = ListedChoiceOrigin {
        section, row: id, title: title.to_owned(), value: value.to_owned(), options,
    };
    bp.settings.listed_dropdown.route_row(ctx, origin, step, open);
    if open {
        restore_listed_choice(bp, section, id);
    }
}

/// Positions relative to the row's left edge. Measurement and painting must share these:
/// a fixed 100px text floor used to paint labels over the selector in narrow content panes.
#[derive(Clone, Copy, Debug)]
struct SettingsDropdownColumns {
    label_left: f32,
    label_right: f32,
    selector_left: f32,
    selector_right: f32,
}

/// The full Steam selector matches real equivalent choices (e.g. language,
/// keyboard positioning and the color filter). Aurora-specific choices use the
/// compact action column, not a full-width Steam system-control lookalike.
fn settings_dropdown_uses_compact_column(key: &str) -> bool {
    matches!(key,
        "disp-refresh-rate" | "disp-color-preset"
        | "ctrl-global-virtual-target" | "ctrl-global-face-layout" | "ctrl-hints"
        | "appearance-interface-skin"
    )
}

fn settings_dropdown_preferred_width(key: &str, value_width: f32, scale: f32) -> f32 {
    const COMPACT_MIN: f32 = 160.0;
    const COMPACT_MAX: f32 = 205.0;
    if !settings_dropdown_uses_compact_column(key) {
        return steam_skin_settings::SETTINGS_SELECTOR_WIDTH;
    }
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let ink = if value_width.is_finite() { value_width.max(0.0) / scale } else { 0.0 };
    // Same padding/caret as the standard box; long text still ellipsizes.
    (ink + 52.0).clamp(COMPACT_MIN, COMPACT_MAX)
}

fn settings_dropdown_columns(width: f32, s: f32, preferred_width: f32) -> SettingsDropdownColumns {
    let width = if width.is_finite() { width.max(0.0) } else { 0.0 };
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let inset = steam_skin_settings::settings_field_inset(width, s);
    let selector_right = width - inset;
    let selector_left = selector_right - (preferred_width * s).min(width * 0.55);
    SettingsDropdownColumns {
        label_left: inset,
        label_right: (selector_left - 12.0 * s).max(inset),
        selector_left,
        selector_right,
    }
}

fn settings_dropdown_box(rect: Rect, s: f32, cols: SettingsDropdownColumns) -> Rect {
    let h = (steam_skin_settings::SETTINGS_SELECTOR_HEIGHT * s).min(rect.height());
    Rect::from_min_max(
        pos2(rect.left() + cols.selector_left, rect.center().y - h * 0.5),
        pos2(rect.left() + cols.selector_right, rect.center().y + h * 0.5),
    )
}

fn steam_customization_intro_visible(
    steam_launcher: bool, section: usize, themes_open: bool, key: &str,
) -> bool {
    steam_launcher && section == APPEARANCE && !themes_open && key == skin_dropdown::ROW_KEY
}

/// Use the reference launcher subsection spacing without presenting the
/// reference's startup movies as an Aurora feature.
fn paint_steam_customization_intro(
    p: &Painter, origin: egui::Pos2, width: f32, scale: f32, title: &str, description: &str,
) -> f32 {
    let s = primitives::sanitize_scale(scale);
    let label = steam_skin_settings::COLOR_SETTING_LABEL;
    let muted = steam_skin_settings::COLOR_SETTING_SECONDARY;
    let heading = layout_wrapped(p, title, w::font(16.0 * s), label, width, 2);
    let note = layout_wrapped(p, description, w::font(12.0 * s), muted, width, 5);
    let heading_y = origin.y + 7.0 * s;
    let note_y = heading_y + heading.size().y + 11.0 * s;
    let next_y = (note_y + note.size().y + 3.0 * s).max(origin.y + 58.0 * s);
    let clip = Rect::from_min_max(origin, pos2(origin.x + width, next_y)).intersect(p.clip_rect());
    if clip.is_positive() {
        let p = p.with_clip_rect(clip);
        p.galley(pos2(origin.x, heading_y), heading, label);
        p.galley(pos2(origin.x, note_y), note, muted);
    }
    next_y
}

fn settings_compact_display_refresh(launcher_display: bool, listed_row: bool, key: &str) -> bool {
    launcher_display && listed_row && key == "disp-refresh-rate"
}

/// The launcher reserves a compact first Display field after Brightness.
/// Keep Aurora's real refresh selector and detail text in that footprint when
/// they fit; wrapping still expands the card and its original hit target.
fn settings_dropdown_note_gap(compact_refresh: bool, scale: f32) -> f32 {
    let s = primitives::sanitize_scale(scale);
    (if compact_refresh { 3.0 } else { 6.0 }) * s
}

fn settings_display_refresh_row_height(label_h: f32, note_h: Option<f32>, scale: f32) -> f32 {
    let s = primitives::sanitize_scale(scale);
    let content = label_h + note_h.map_or(0.0, |h| h + settings_dropdown_note_gap(true, s));
    (content.max(32.0 * s) + 10.0 * s).max(49.0 * s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX)
}

fn settings_display_refresh_selector_box(row: Rect, s: f32, columns: SettingsDropdownColumns) -> Rect {
    let outer = settings_dropdown_box(row, s, columns);
    let height = (32.0 * primitives::sanitize_scale(s)).min(outer.height());
    Rect::from_min_max(
        pos2(outer.left(), outer.center().y - height * 0.5),
        pos2(outer.right(), outer.center().y + height * 0.5),
    )
}

#[derive(Clone, Copy)]
struct SettingsDropdownLayout {
    columns: SettingsDropdownColumns,
    paint_scale: f32,
    theme_swatch_left: Option<f32>,
}

fn settings_dropdown_layout(width: f32, s: f32, preferred_width: f32) -> SettingsDropdownLayout {
    // Full selectors have a measured equivalent in the reference. Do not
    // widen Aurora-specific compact options against unrelated Steam rows.
    let paint_scale = if preferred_width >= steam_skin_settings::SETTINGS_SELECTOR_WIDTH {
        steam_settings_reference_scale(s)
    } else {
        primitives::sanitize_scale(s)
    };
    SettingsDropdownLayout {
        columns: settings_dropdown_columns(width, paint_scale, preferred_width),
        paint_scale,
        theme_swatch_left: None,
    }
}

/// The official Keyboard theme row reserves a square and separate small
/// gutter. Keep that space only when the longest real local theme label fits.
fn settings_keyboard_theme_layout(
    mut layout: SettingsDropdownLayout, longest_label: f32, launcher_theme_row: bool,
) -> SettingsDropdownLayout {
    if !launcher_theme_row || !longest_label.is_finite() {
        return layout;
    }
    let s = layout.paint_scale;
    let side = steam_skin_settings::SETTINGS_SELECTOR_HEIGHT * s;
    let gap = 10.0 * s;
    let cols = &mut layout.columns;
    let old_width = cols.selector_right - cols.selector_left;
    // The same selector painter reserves 2×16px side padding, a 12px
    // chevron, and 8px between ink and chevron.
    let value_room = old_width - side - gap - 52.0 * s;
    if value_room >= longest_label.max(86.0 * s) {
        layout.theme_swatch_left = Some(cols.selector_right - side);
        cols.selector_right -= side + gap;
    }
    layout
}

fn settings_keyboard_theme_swatch_rect(row: Rect, layout: SettingsDropdownLayout) -> Option<Rect> {
    let left = layout.theme_swatch_left?;
    let side = steam_skin_settings::SETTINGS_SELECTOR_HEIGHT * layout.paint_scale;
    let height = side.min(row.height());
    Some(Rect::from_min_size(
        pos2(row.left() + left, row.center().y - height * 0.5), vec2(side, height),
    ))
}

/// A paint-only sample of the current keyboard colors. It is part of the
/// theme row, not another focus target, preview action, or external purchase.
fn paint_settings_keyboard_theme_swatch(
    p: &Painter, rect: Rect, colors: super::steam_skin_osk::OskSkinColors, scale: f32,
) {
    if !rect.is_positive() {
        return;
    }
    let p = p.with_clip_rect(rect);
    let s = primitives::sanitize_scale(scale);
    p.rect_filled(rect, paint::radius(2.0 * s), steam_skin_settings::COLOR_SETTING_SELECTOR);
    let board = rect.shrink2(vec2(rect.width() * 0.08, rect.height() * 0.18));
    p.rect_filled(board, paint::radius(2.0 * s), colors.shell_bg);
    let key = |x0, y0, x1, y1, color| {
        let xy = |x, y| board.min + board.size() * vec2(x, y);
        let key = Rect::from_min_max(xy(x0, y0), xy(x1, y1));
        let r = paint::radius(0.65 * s);
        p.rect_filled(key, r, color);
        p.rect_stroke(key, r, egui::Stroke::new((0.5 * s).min(key.height() * 0.18), colors.border_subtle),
            egui::StrokeKind::Inside);
    };
    for y in [0.16, 0.41] {
        for i in 0..5 {
            let x = 0.085 + 0.17 * i as f32;
            key(x, y, x + 0.13, y + 0.18, colors.key_idle);
        }
    }
    key(0.085, 0.67, 0.215, 0.85, colors.key_modifier);
    key(0.255, 0.67, 0.725, 0.85, colors.key_idle);
    key(0.765, 0.67, 0.895, 0.85, colors.key_accent);
}

fn paint_settings_dropdown_box(p: &egui::Painter, rect: Rect, value: &str, focused: bool, s: f32) {
    if !rect.is_positive() {
        return;
    }
    let (fill, ink) = if focused {
        (steam_skin_settings::COLOR_FOCUS_PILL, steam_skin_settings::COLOR_FOCUS_TEXT)
    } else {
        (steam_skin_settings::COLOR_SETTING_SELECTOR, steam_skin_settings::COLOR_SETTING_LABEL)
    };
    let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    p.rect_filled(rect, paint::radius(2.0 * s), fill);
    let inset = (16.0 * s).min(rect.width() * 0.20);
    let half = (6.0 * s).min(rect.width() * 0.10).min(rect.height() * 0.25);
    let center = pos2(rect.right() - inset - half, rect.center().y);
    let glyph = [
        pos2(center.x - half, center.y - half * 0.5),
        pos2(center.x + half, center.y - half * 0.5),
        pos2(center.x, center.y + half * 0.5),
    ];
    let right = center.x - half - (8.0 * s).min(rect.width() * 0.1);
    let left = rect.left() + inset;
    if right > left {
        let bounds = Rect::from_min_max(pos2(left, rect.top()), pos2(right, rect.bottom()));
        paint::line(
            &p.with_clip_rect(bounds), pos2(left, rect.center().y), Align2::LEFT_CENTER,
            value, w::font(16.0 * s), ink, bounds.width(),
        );
    }
    if half > 0.0 {
        p.add(egui::Shape::convex_polygon(glyph.to_vec(), ink, egui::Stroke::NONE));
    }
}

fn settings_dropdown_open(bp: &BigPicture) -> bool {
    bp.settings.skin_dropdown.is_open() || bp.settings.osk_position_dropdown.is_open()
        || bp.settings.osk_theme_dropdown.is_open() || bp.settings.listed_dropdown.is_open()
}

enum VisibleSettingsDropdown {
    Skin,
    KeyboardPosition,
    KeyboardTheme,
}

fn visible_settings_dropdown(bp: &BigPicture) -> Option<VisibleSettingsDropdown> {
    if skin_dropdown_open(bp) {
        return Some(VisibleSettingsDropdown::Skin);
    }
    if !osk_position_dropdown_root(bp) {
        return None;
    }
    if bp.settings.osk_position_dropdown.is_open() {
        Some(VisibleSettingsDropdown::KeyboardPosition)
    } else if bp.settings.osk_theme_dropdown.is_open() {
        Some(VisibleSettingsDropdown::KeyboardTheme)
    } else {
        None
    }
}

pub(super) fn settings_dropdown_visible(bp: &BigPicture) -> bool {
    visible_settings_dropdown(bp).is_some()
        || (listed_dropdown_root(bp) && bp.settings.listed_dropdown.is_open())
}

fn settings_dropdown_closed_this_frame(bp: &BigPicture, ctx: &egui::Context) -> bool {
    bp.settings.skin_dropdown.closed_this_frame(ctx)
        || bp.settings.osk_position_dropdown.closed_this_frame(ctx)
        || bp.settings.osk_theme_dropdown.closed_this_frame(ctx)
        || bp.settings.listed_dropdown.closed_this_frame(ctx)
}

#[derive(Default)]
pub(super) struct SkinDropdownFrame {
    pub(super) blocks_background: bool,
    dir: Option<Dir>,
    confirm: bool,
}

pub(super) fn capture_skin_dropdown(
    bp: &mut BigPicture,
    ctx: &egui::Context,
    presses: &mut Vec<(super::Press, bool)>,
    foreground: bool,
    focused: bool,
) -> SkinDropdownFrame {
    use super::Press;
    if !settings_dropdown_open(bp) {
        // Direct Back can close before the polled batch is routed this frame.
        if foreground && matches!(bp.page(), Page::Settings)
            && settings_dropdown_closed_this_frame(bp, ctx)
        {
            presses.clear();
            return SkinDropdownFrame { blocks_background: true, ..SkinDropdownFrame::default() };
        }
        return SkinDropdownFrame::default();
    }
    if !foreground {
        // A higher-priority existing modal keeps its entire input batch.
        bp.settings.skin_dropdown.clear();
        bp.settings.osk_position_dropdown.clear();
        bp.settings.osk_theme_dropdown.clear();
        bp.settings.listed_dropdown = ListedDropdown::default();
        return SkinDropdownFrame::default();
    }
    let mut frame = SkinDropdownFrame { blocks_background: true, ..SkinDropdownFrame::default() };
    let is_theme = bp.settings.osk_theme_dropdown.is_open();
    let is_position = bp.settings.osk_position_dropdown.is_open();
    let is_listed = bp.settings.listed_dropdown.is_open();
    let scope_valid = if is_listed {
        listed_dropdown_root(bp) && bp.settings.listed_dropdown.opened.as_ref()
            .is_some_and(|(origin, _)| origin.section == bp.settings.section)
    } else if is_theme || is_position { osk_position_dropdown_root(bp) } else { skin_dropdown_root(bp) };
    if !scope_valid || !focused {
        if is_listed {
            consume_listed_back(bp);
        } else if is_theme {
            bp.settings.osk_theme_dropdown.cancel(ctx);
            restore_osk_theme_row_focus(bp);
        } else if is_position {
            bp.settings.osk_position_dropdown.cancel(ctx);
            restore_osk_position_row_focus(bp);
        } else {
            bp.settings.skin_dropdown.cancel(ctx);
            restore_skin_row_focus(bp);
        }
    } else if ctx.input(|input| input.key_pressed(egui::Key::Escape))
        || presses.iter().any(|&(press, _)| press == Press::B)
    {
        if is_listed {
            consume_listed_back(bp);
        } else if is_theme {
            consume_osk_theme_back(bp);
        } else if is_position {
            consume_osk_position_back(bp);
        } else {
            consume_skin_dropdown_back(bp);
        }
    } else {
        for &(press, _) in presses.iter() {
            match press {
                Press::Move(dir @ (Dir::Up | Dir::Down)) => frame.dir = Some(dir),
                Press::A => frame.confirm = true,
                _ => {}
            }
        }
    }
    presses.clear();
    frame
}

fn resolve_skin_dropdown(
    bp: &mut BigPicture,
    ui: &Ui,
    screen: Rect,
    scale: f32,
    input: &SkinDropdownFrame,
    apply: impl FnOnce(&mut BigPicture, &egui::Context, i32),
) {
    if !skin_dropdown_open(bp) {
        return;
    }
    let ctx = ui.ctx();
    let live = current_active_skin(ctx, &mut bp.settings);
    match bp.settings.skin_dropdown.draw(ui, screen, scale, live, input.dir, input.confirm) {
        skin_dropdown::Outcome::Selected(selection) => {
            restore_skin_row_focus(bp);
            let current = current_active_skin(ctx, &mut bp.settings);
            if skin_dropdown_root(bp) && let Some(delta) = selection.delta_for(current) {
                apply(bp, ctx, delta);
            }
        }
        skin_dropdown::Outcome::Cancelled => restore_skin_row_focus(bp),
        _ => {}
    }
}

fn resolve_osk_position_dropdown(
    bp: &mut BigPicture, ui: &Ui, screen: Rect, scale: f32, input: &SkinDropdownFrame,
    save: impl FnOnce(&OskPreferences),
) {
    if !osk_position_dropdown_root(bp) || !bp.settings.osk_position_dropdown.is_open() {
        return;
    }
    let live = bp.settings.osk_prefs.position;
    match bp.settings.osk_position_dropdown.draw(ui, screen, scale, live, i18n::language(), input.dir, input.confirm) {
        osk_position_dropdown::Outcome::Selected(choice) => {
            restore_osk_position_row_focus(bp);
            let current = bp.settings.osk_prefs.position;
            if osk_position_dropdown_root(bp) && let Some(target) = choice.target_for(current) {
                set_osk_position(&mut bp.settings, ui.ctx(), target, save);
            }
        }
        osk_position_dropdown::Outcome::Cancelled => restore_osk_position_row_focus(bp),
        _ => {}
    }
}

fn resolve_osk_theme_dropdown(
    bp: &mut BigPicture, ui: &Ui, screen: Rect, scale: f32, input: &SkinDropdownFrame,
    save: impl FnOnce(&OskPreferences),
) {
    if !osk_position_dropdown_root(bp) || !bp.settings.osk_theme_dropdown.is_open() {
        return;
    }
    let live = bp.settings.osk_prefs.theme;
    match bp.settings.osk_theme_dropdown.draw(ui, screen, scale, live, i18n::language(), input.dir, input.confirm) {
        osk_position_dropdown::ThemeOutcome::Selected(choice) => {
            restore_osk_theme_row_focus(bp);
            if osk_position_dropdown_root(bp) && let Some(target) = choice.target_for(bp.settings.osk_prefs.theme) {
                set_osk_theme(&mut bp.settings, ui.ctx(), target, save);
            }
        }
        osk_position_dropdown::ThemeOutcome::Cancelled => restore_osk_theme_row_focus(bp),
        _ => {}
    }
}

pub(super) fn draw_settings_dropdown(
    bp: &mut BigPicture, ui: &Ui, f: &mut Frame, screen: Rect, input: &SkinDropdownFrame,
    draw_cancel_footer: impl FnOnce(&mut BigPicture),
) -> bool {
    if listed_dropdown_root(bp) && bp.settings.listed_dropdown.is_open() {
        draw_cancel_footer(bp);
        let reference = if bp.settings.listed_dropdown.opened.as_ref()
            .is_some_and(|(origin, _)| gap4_menu(origin.section, origin.row).is_some()) {
            gap7_view_unit(bp, ui.ctx(), f.view, f.s)
        } else { None };
        if let Some((section, row, pick)) = bp.settings.listed_dropdown.draw(ui, screen, f.s, input, reference) {
            restore_listed_choice(bp, section, row);
            if let Some((step, index)) = pick {
                (step.run)(bp, f, ui.ctx(), ChoiceChange::Pick(index));
            }
        }
        return true;
    }
    draw_settings_dropdown_host(
        bp, ui, screen, f.s, input, draw_cancel_footer,
        |bp, ctx, delta| apply_interface_skin_step(bp, f, ctx, delta),
        persist_osk_prefs,
    )
}

/// Share the actual full-screen presentation gate with the isolated test
/// host. Only side effects and footer ownership are supplied by the caller.
#[allow(clippy::too_many_arguments)]
fn draw_settings_dropdown_host(
    bp: &mut BigPicture, ui: &Ui, screen: Rect, scale: f32, input: &SkinDropdownFrame,
    draw_cancel_footer: impl FnOnce(&mut BigPicture),
    apply_skin: impl FnOnce(&mut BigPicture, &egui::Context, i32),
    save_osk: impl FnOnce(&OskPreferences),
) -> bool {
    let Some(picker) = visible_settings_dropdown(bp) else { return false };
    draw_cancel_footer(bp);
    match picker {
        VisibleSettingsDropdown::Skin => resolve_skin_dropdown(bp, ui, screen, scale, input, apply_skin),
        VisibleSettingsDropdown::KeyboardPosition => resolve_osk_position_dropdown(bp, ui, screen, scale, input, save_osk),
        VisibleSettingsDropdown::KeyboardTheme => resolve_osk_theme_dropdown(bp, ui, screen, scale, input, save_osk),
    }
    true
}

/// Only the visible active Themes layer consumes Back. The existing
/// Settings modal owners retain their handling and priority.
pub(super) fn consume_themes_back(bp: &mut BigPicture) -> bool {
    if !bp.is_steam_skin() || !matches!(bp.page(), Page::Settings) || bp.osk_open()
        || bp.settings.eject_confirm.is_some() || bp.settings.signout_guard.is_some()
    {
        return false;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if bp.settings.wifi_modal.is_some() {
        return false;
    }
    steam_theme_nav::close_themes(bp)
}

// Both the old Choice row and the Steam dropdown invoke this live step. The
// callback gives offline tests the same transaction without persisting preferences.
fn step_interface_skin(
    ctx: &egui::Context,
    settings: &mut SettingsState,
    delta: i32,
    apply: impl FnOnce(&egui::Context, &mut SettingsState, ActiveSkin),
) -> ActiveSkin {
    let cur = current_active_skin(ctx, settings);
    let index = ActiveSkin::ALL.iter().position(|s| *s == cur).unwrap_or(0);
    let next = ActiveSkin::ALL[step_index(ActiveSkin::ALL.len(), index, delta, delta > 1)];
    apply(ctx, settings, next);
    next
}

fn apply_interface_skin_step(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, delta: i32) {
    let next = step_interface_skin(ctx, &mut bp.settings, delta, apply_live_skin);
    let label = match next {
        ActiveSkin::AuroraDefault => t!("Aurora Default"),
        ActiveSkin::SteamGameMode => t!("Steam Game Mode"),
    };
    f.actions.push(Action::Toast(format!("{}: {}", t!("Interface Skin"), label)));
}

fn appearance_identity_and_theme_rows(active_skin: ActiveSkin, themes_list: &[(Option<String>, String)], active_theme_id: Option<&str>) -> Vec<Row> {
    let skin_idx = ActiveSkin::ALL
        .iter()
        .position(|skin| *skin == active_skin)
        .unwrap_or(0);
    let skin_label = match active_skin {
        ActiveSkin::AuroraDefault => t!("Aurora Default"),
        ActiveSkin::SteamGameMode => t!("Steam Game Mode"),
    };
    let mut out: Vec<Row> = vec![choice(
        "appearance-interface-skin",
        t!("Interface Skin"),
        active_skin.description_for_lang(i18n::language()),
        skin_label.to_string(),
        skin_idx == 0,
        skin_idx + 1 >= ActiveSkin::ALL.len(),
        step_act(apply_interface_skin_step),
    )];
    out.extend(themes_list.iter().map(|(id, name)| {
        let selected = id.clone();
        Row::Button {
            key: format!("theme-{}", id.as_deref().unwrap_or("default")),
            icon: icons::PAINT,
            label: name.clone(),
            danger: false,
            checked: id.as_deref() == active_theme_id,
            act: act(move |_, f, _| f.actions.push(Action::ActivateTheme(selected))),
        }
    }));

    out
}

fn appearance_reload_theme_row() -> Row {
    Row::Button {
        key: "theme-reload".into(),
        icon: icons::REFRESH,
        label: t!("Reload themes").into(),
        danger: false,
        checked: false,
        act: act(|bp, f, _| {
            bp.settings.themes = None;
            f.actions.push(Action::ReloadThemes);
        }),
    }
}

#[derive(Clone, Copy)]
struct SettingsActionField {
    title: Rect,
    button: Rect,
    icon: egui::Pos2,
}

// W196 gap18. Design coordinates only; no reference bitmaps or device samples.
fn gap18_stick_geometry(width: f32, unit: f32, right: bool, configured: f32)
    -> Option<(f32, f32, f32)> {
    if !width.is_finite() || !unit.is_finite() || unit <= 0.0 || width < 760.0 * unit
        || !configured.is_finite() { return None; }
    let radius = 174.0 * unit;
    let nominal = if right { 542.0 } else { 427.0 };
    Some(((nominal * unit).clamp(radius, width - radius), radius,
        configured.clamp(0.0, 0.50) * radius))
}

fn gap18_action_bounds(width: f32, height: f32, unit: Option<f32>) -> Option<[f32; 4]> {
    let u = unit?;
    if !u.is_finite() || u<=0. || !width.is_finite() || !height.is_finite()
        || width<760.*u || height<76.*u { return None; }
    Some([width-327.*u, (height-76.*u)*0.5, 304.*u, 76.*u])
}

fn gap18_inventory_field(row: Rect, s: f32, unit: Option<f32>) -> Option<SettingsActionField> {
    let mut field = settings_action_field(row, s)?;
    if let Some([dx,dy,w,h]) = gap18_action_bounds(row.width(), row.height(), unit) {
        // Layout relative to the scrolling row; do not move the original hit target.
        field.button = Rect::from_min_size(row.min + vec2(dx,dy), vec2(w,h));
        field.title.max.x = field.button.left() - w*(12.0/304.0);
    }
    Some(field)
}

#[cfg(test)]
mod w196_gap18_tests {
    use super::*;
    #[test]
    fn w196_gap18_wells_scale_preserve_scroll_and_follow_independent_values() {
        assert_eq!(gap18_stick_geometry(1357., 1., false, 0.), Some((427.,174.,0.)));
        assert_eq!(gap18_stick_geometry(1357., 1., true, 0.5), Some((542.,174.,87.)));
        assert_eq!(gap18_stick_geometry(678.5, 0.5, true, 0.5), Some((271.,87.,43.5)));
        assert!(gap18_stick_geometry(200., 1., true, 0.1).is_none());
        assert!(gap18_stick_geometry(1357., 1., false, f32::NAN).is_none());
    }
    #[test]
    fn w196_gap18_button_size_and_gate_match_real_reference_density() {
        assert_eq!(gap18_action_bounds(1357.,166.,Some(1.)),Some([1030.,45.,304.,76.]));
        assert_eq!(gap18_action_bounds(678.5,83.,Some(0.5)),Some([515.,22.5,152.,38.]));
        assert!(gap18_action_bounds(1357.,166.,None).is_none());
        assert!(gap18_action_bounds(1357.,63.,Some(1.)).is_none());
        assert!(gap18_action_bounds(1357.,166.,Some(f32::NAN)).is_none());
    }
    #[test]
    fn w196_gap18_inventory_measures_one_cta_without_a_new_input_target() {
        let row = Rect::from_min_size(pos2(510., 240.), vec2(1357., 166.));
        let field = gap18_inventory_field(row, 1.8, Some(1.)).unwrap();
        assert_eq!(field.button, Rect::from_min_size(pos2(1540.,285.), vec2(304.,76.)));
        assert!(field.title.right() < field.button.left());
        let moved = row.translate(vec2(0., -90.));
        assert_eq!(gap18_inventory_field(moved, 1.8, Some(1.)).unwrap().button,
            field.button.translate(vec2(0.,-90.)));
        assert_eq!(gap18_inventory_field(row, 1.8, None).unwrap().button,
            settings_action_field(row, 1.8).unwrap().button);
    }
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

// The launcher inventory has one heading above the detected devices, and a
// second above the real calibration/configuration actions. These are paint
// only: the list, count, and action/scroll identity come from the existing rows.
fn steam_controller_heading_rect(origin: egui::Pos2, width: f32, scale: f32, advanced: bool) -> Rect {
    let s = primitives::sanitize_scale(scale);
    let (before, height) = if advanced { (25.0, 29.0) } else { (0.0, 30.0) };
    Rect::from_min_size(origin + vec2(0.0, before * s), vec2(width, height * s))
}

fn steam_controller_advanced_heading_rect(
    origin: egui::Pos2, width: f32, scale: f32, visible_device_cards: usize,
) -> Rect {
    if visible_device_cards < 2 {
        // No placeholder for unavailable devices: the preceding card gap
        // already separates a short inventory from the heading.
        Rect::from_min_size(origin, vec2(width, 23.0 * primitives::sanitize_scale(scale)))
    } else {
        steam_controller_heading_rect(origin, width, scale, true)
    }
}

fn steam_controller_advanced_heading(controller_inventory: bool, key: &str) -> bool {
    controller_inventory && key == CONTROLLER_CALIBRATION_ENTRY
}

fn paint_steam_controller_heading(
    p: &Painter, rect: Rect, title: &str, count: Option<(&str, egui::FontId)>, scale: f32,
) {
    let clip = rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let p = p.with_clip_rect(clip);
    let title_width = rect.width() * if count.is_some() { 0.8 } else { 1.0 };
    // The connected-list heading ink was 4px too high in the 1080p capture.
    // Keep the matching card and scroll bounds fixed.
    let ink_y = rect.center().y + if count.is_some() { 2.0 * scale } else { 0.0 };
    paint::line(&p, pos2(rect.left(), ink_y), Align2::LEFT_CENTER, title,
        w::font(16.0 * scale), steam_skin_settings::COLOR_SETTING_LABEL, title_width);
    if let Some((value, font)) = count {
        paint::line(&p, pos2(rect.right(), ink_y), Align2::RIGHT_CENTER, value,
            font, steam_skin_settings::COLOR_SETTING_SECONDARY, rect.width() * 0.15);
    }
}

fn controller_action_field<'a>(key: &str, label: &'a str, action: &'a Act) -> Option<(&'a str, &'static str)> {
    if let Act::TestController(request) = action {
        return Some((request.display_name(), t!("Test input")));
    }
    match key {
        "ctrl-refresh" => Some((label, t!("Refresh"))),
        CONTROLLER_CALIBRATION_ENTRY => Some((label, t!("Open"))),
        _ => None,
    }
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
    if !eligible || !bp.is_steam_skin() || bp.in_game() { return None; }
    let unit = launcher_settings_unit(ui.ctx().content_rect(), view, scale)?;
    settings_reference_accessible(bp, ui).then_some(gap1a::Reference { unit })
}

pub(super) fn gap8_shell_unit(bp: &mut BigPicture, ui: &Ui, view: Rect, scale: f32, eligible: bool) -> Option<f32> {
    settings_shell_reference(bp, ui, view, scale, eligible).map(|r| r.unit)
}

pub(super) fn gap19_security_page(bp: &BigPicture) -> bool {
    matches!(bp.page(), Page::Settings) && bp.settings.section == SECURITY
}

fn gap19_security_order(row: &Row) -> u8 {
    match row {
        Row::Info { .. } => 0,
        Row::Toggle { key, .. } if key == "sec-pin-wake" => 1,
        Row::Toggle { key, .. } if key == "sec-pin-desktop" => 2,
        _ => 3,
    }
}

#[cfg(test)]
#[test]
fn w196_gap19_security_orders_genuine_rows_without_dropping_others() {
    let no_op = || act(|_, _, _| {});
    let mut rows = vec![
        toggle("sec-pin-login", "", "", false, no_op()),
        toggle("sec-pin-desktop", "", "", false, no_op()),
        Row::Info { label: "status".into(), value: String::new() },
        toggle("sec-pin-wake", "", "", false, no_op()),
    ];
    rows.sort_by_key(gap19_security_order);
    assert_eq!(rows.iter().map(gap8_download_key).collect::<Vec<_>>(),
               ["", "sec-pin-wake", "sec-pin-desktop", "sec-pin-login"]);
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

#[cfg(test)]
#[test]
fn w201_security_groups_only_known_rows_without_rewriting_policy() {
    let make = || vec![
        toggle("sec-pin-login", "startup", "startup note", true, act(|_, _, _| {})),
        toggle("sec-pin-desktop", "desktop", "desktop note", false, act(|_, _, _| {})),
        Row::Info { label: "PIN".into(), value: "real status".into() },
        toggle("sec-pin-wake", "wake", "wake note", true, act(|_, _, _| {})),
        toggle("sec-pin-restrict", "restrictions", "", false, act(|_, _, _| {})),
    ];
    let mut rows = make();
    assert!(gap19_presentation::project(&mut rows, false, w201_security_role));
    assert!(matches!(&rows[..], [Row::Info { value, .. }, Row::Toggle { key: w, on: true, note, .. },
        Row::Toggle { key: d, on: false, .. }] if value == "real status" && w == "sec-pin-wake"
            && d == "sec-pin-desktop" && note == "wake note"));
    let mut rows = make();
    assert!(gap19_presentation::project(&mut rows, true, w201_security_role));
    assert_eq!(rows.iter().map(gap8_download_key).collect::<Vec<_>>(),
        ["", "sec-pin-wake", "sec-pin-desktop", "sec-pin-login", "sec-pin-restrict"]);
    let mut other = make();
    other.retain(|row| gap8_download_key(row) != "sec-pin-wake");
    assert!(!gap19_presentation::project(&mut other, false, w201_security_role));
    assert_eq!(other.len(), 4);
    let mut future = make();
    future.push(toggle("security-new-mandatory-notice", "new notice", "", false, act(|_, _, _| {})));
    assert!(!gap19_presentation::project(&mut future, false, w201_security_role));
    assert_eq!(future.len(), 6);
}

fn gap8_download_key(row: &Row) -> &str {
    match row {
        Row::Choice { key, .. } | Row::Button { key, .. } | Row::Toggle { key, .. } => key,
        _ => "",
    }
}

/// Reference CSS strokes in Steam Settings, not a change to app zoom.
/// The same-device R8 ratio is consistent between the 430 / 456 rail and
/// 449x72 / 475x76 standard selectors. Body glyphs and platform actions
/// keep their own scale and input paths.
fn steam_settings_reference_scale(scale: f32) -> f32 {
    primitives::sanitize_scale(scale) * 1.06
}

#[derive(Clone, Copy)]
struct SteamSettingsLayout {
    rail: Rect,
    pane: Rect,
    list: Rect,
    content_x: f32,
    content_w: f32,
    header_top: f32,
    rows_top: f32,
    rail_scale: f32,
}

fn steam_settings_layout(view: Rect, scale: f32) -> SteamSettingsLayout {
    let s = primitives::sanitize_scale(scale);
    let rail_scale = steam_settings_reference_scale(s);
    let divider = view.left() + steam_rail_width(view.width(), rail_scale);
    let right_edge = view.right().max(divider);
    let rail = Rect::from_min_max(view.min, pos2(divider, view.bottom()));
    let pane = Rect::from_min_max(pos2(divider, view.top()), pos2(right_edge, view.bottom()));
    // Official o-76 / o-78: the first category starts below the global
    // chrome, with no duplicated title row inside the rail.
    let list = rail;
    let gutter = (view.width() * if view.width() / s >= 1500.0 { 0.04 } else { 0.028 })
        .min(pane.width() * 0.15).max(0.0);
    // First card is about 3px too far down on the R8 1080p capture.
    let header_top = view.top() + 22.0 * s;
    SteamSettingsLayout {
        rail,
        pane,
        list,
        content_x: pane.left() + gutter,
        content_w: (pane.width() - 2.0 * gutter).max(0.0).min(steam_skin_settings::MAX_CONTENT_WIDTH * s),
        header_top,
        rows_top: header_top + 46.0 * s,
        rail_scale,
    }
}

/// The launcher reference leaves a small additional inset inside the legacy
/// chrome bounds. Reserve it in the rail only: right cards are already aligned.
fn steam_settings_paint_layout(view: Rect, scale: f32, launcher: bool) -> SteamSettingsLayout {
    let mut layout = steam_settings_layout(view, scale);
    if launcher && layout.list.is_positive() {
        let s = primitives::sanitize_scale(scale);
        let cap = layout.list.height() * 0.12;
        let top = (2.5 * s).min(cap);
        let bottom = (2.8 * s).min(cap);
        layout.list = Rect::from_min_max(
            layout.list.min + vec2(0.0, top), layout.list.max - vec2(0.0, bottom),
        );
    }
    layout
}

fn steam_settings_heading_geometry(layout: SteamSettingsLayout, scale: f32, launcher: bool) -> (Rect, f32) {
    let s = primitives::sanitize_scale(scale);
    // In the R11 paired captures, heading ink is 7–9% narrower than
    // the Steam reference. Keep the existing font family and column clip.
    let rise = if launcher { 0.55 * s } else { 0.0 };
    let ink_scale = if launcher { primitives::sanitize_scale(1.08 * s) } else { s };
    let rect = Rect::from_min_size(
        pos2(layout.content_x, layout.header_top - rise), vec2(layout.content_w, 38.0 * s),
    );
    (rect, ink_scale)
}

fn paint_steam_settings_columns(p: &egui::Painter, layout: SteamSettingsLayout) {
    p.rect_filled(layout.rail, CornerRadius::ZERO, steam_skin_settings::COLOR_RAIL_BG);
    // The two official surfaces meet directly; the horizontal group rules
    // still belong to the rail. Do not paint a third seam color.
    p.rect_filled(layout.pane, CornerRadius::ZERO, steam_skin_settings::COLOR_CONTENT_BG);
}

fn paint_unavailable_settings_category(
    p: &egui::Painter, rect: Rect, title: &str, s: f32, viewport_w: f32,
) {
    if !rect.is_positive() || !rect.intersects(p.clip_rect()) {
        return;
    }
    let (_, x, _) = steam_skin_settings::rail_label_metrics(rect, viewport_w, s, false);
    let width = (rect.right() - x - 12.0 * s).max(1.0);
    paint::line(
        p, pos2(x, rect.center().y - 7.0 * s), Align2::LEFT_CENTER,
        title,
        w::font_medium(16.0 * s), steam_skin_settings::COLOR_TEXT_SECONDARY, width,
    );
    paint::line(
        p, pos2(x, rect.center().y + 11.0 * s), Align2::LEFT_CENTER,
        t!("Not available in Aurora"),
        w::font(11.0 * s), steam_skin_settings::COLOR_TEXT_SECONDARY, width,
    );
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
    let semantic_rows = gap1a::has_semantic_rows(reference.is_some(), steam_skin && steam_launcher, client::STANDALONE_ARM);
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
    let was = bp.settings.last_focus;
    let is_nav = |id: Option<Id>| (0..list.len()).any(|i| id == Some(nav_id(i)));
    let is_tab = |id: Option<Id>| super::TABS.iter().any(|tab| id == Some(super::tab_id(*tab)));
    let from_row = was.is_some() && !is_nav(was) && !is_tab(was);
    let dir = bp.focus.last_dir;
    let skin_overlay = settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp, ui.ctx());

    // Intercept Left/Right on Choice rows so D-pad adjusts values directly instead of leaving rows.
    bp.settings.pending_step = None;
    let mut handled_choice_dir = false;
    if let (Some(was_id), Some(d @ (Dir::Left | Dir::Right))) = (was, dir)
        && from_row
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

    if !handled_choice_dir {
        if bp.focus.moved && is_nav(cur) && from_row {
            bp.focus.current = if dir == Some(Dir::Left) { Some(nav_id(bp.settings.section)) } else { was };
        }
        // The columns aren't the same height: nothing may be right beside you.
        if !bp.focus.moved && dir == Some(Dir::Left) && from_row && cur == was {
            bp.focus.current = Some(nav_id(bp.settings.section));
        }
    }
    let into_rows = !handled_choice_dir && dir == Some(Dir::Right) && is_nav(was) && !is_tab(cur) && (bp.focus.moved || cur == was);
    bp.settings.last_focus = bp.focus.current;

    let reduced_motion = f.app.prefs.bigpicture_instant_menus;

    // A single rail rect owns Steam paint, row hits and the split with the right pane.
    let total_w = f.view.width() - 2.0 * f.pad;
    let nav_w = steam_layout.map_or_else(|| nav_column_width(total_w, s), |layout| layout.rail.width());
    let nav_left = steam_layout.map_or(left, |layout| layout.rail.left());
    let nav_scale = steam_layout.map_or(s, |layout| layout.rail_scale);
    let nav_h = if steam_skin {
        steam_skin_settings::scaled_rail_row_height(nav_scale)
    } else {
        (64.0 * s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX)
    };
    let nav_gap = if steam_skin { 0.0 } else { 6.0 * s };
    let nav_area = steam_layout.map_or_else(|| Rect::from_min_max(
        pos2(left - 8.0 * s, body_top - 6.0 * s),
        pos2(left + nav_w + 8.0 * s, f.view.bottom() - 6.0 * s),
    ), |layout| layout.list);
    let x = steam_layout.map_or(left + nav_w + 30.0 * s, |layout| layout.content_x);
    let width = steam_layout.map_or_else(
        || (f.view.right() - f.pad - x).max(160.0).min(1120.0 * s),
        |layout| layout.content_w,
    );

    // A shortcut opens with no current ID. Focus::end assigns the preferred
    // section after painting, so position the rail before its first hit test.
    let opening = bp.focus.current.is_none();
    let order: Vec<_> = if steam_skin {
        steam_theme_nav::rail_entries().map(|entry| gap1a::reference_slot(entry, semantic_rows)).collect()
    } else {
        (0..list.len()).filter(|&section| section != ACCESSIBILITY && !is_new_local_steam_category(section))
            .map(steam_theme_nav::RailEntry::Live).collect()
    };
    let (nav_slots, nav_extent) = steam_theme_nav::layout_rail_rows(
        order, nav_h, nav_gap, if steam_skin { 16.0 * nav_scale } else { 0.0 },
    );
    let followed_section = if opening {
        Some(bp.settings.section)
    } else {
        (0..list.len()).find(|&i| bp.focus.current == Some(nav_id(i)))
    };
    let followed = followed_section.and_then(|section| {
        nav_slots.iter().find(|slot| slot.entry.section() == Some(section))
            .map(|slot| (nav_id(section), slot.top, slot.top + slot.height))
    });
    let nav_wheel = if !skin_overlay && ui.rect_contains_pointer(nav_area) {
        ui.input(|i| i.smooth_scroll_delta.y)
    } else {
        0.0
    };
    let nav_reveal = follow_row(
        &mut bp.settings.nav_paused,
        followed,
        !opening && (nav_wheel != 0.0 || bp.focus.by_pointer),
        opening || dir.is_some(),
    );
    let nav_view = nav_area.height() - 8.0 * nav_scale;
    let nsc = bp.scroller("nav");
    if !skin_overlay {
        nsc.target -= nav_wheel;
        if let Some((a, b)) = nav_reveal {
            nsc.reveal(a, b, nav_view, 16.0 * s);
        }
        let tail_pad = if steam_skin { 40.0 * s } else { 0.0 };
        nsc.clamp(nav_extent + tail_pad, nav_view);
        if opening || reduced_motion {
            nsc.pos = nsc.target;
        }
        nsc.step(ui);
    }
    let nav_pos = nsc.pos;
    let mut nav_child = ui.new_child(egui::UiBuilder::new().max_rect(nav_area));
    let nav_clip = nav_area.intersect(ui.clip_rect());
    nav_child.set_clip_rect(nav_clip);
    let np = nav_child.painter().clone();
    let mut enter_rows = false;
    let reference_rail_icons = steam_skin && !bp.in_game();
    for slot in nav_slots {
        let r = Rect::from_min_size(
            pos2(nav_left, body_top + slot.top - nav_pos), vec2(nav_w, slot.height),
        );
        let Some(i) = slot.entry.section() else {
            if slot.entry == steam_theme_nav::RailEntry::Divider {
                steam_skin_settings::paint_settings_rail_divider(&np, r, nav_scale);
            } else if let Some(names) = slot.entry.unavailable_label() {
                paint_unavailable_settings_category(&np, r, names, nav_scale, f.view.width());
            }
            continue; // paint-only; no navigation ID, hit target or action
        };
        let (icon, label) = &list[i];
        let hit = bp.focus.item(&nav_child, nav_id(i), r, nav_clip, Place::Bar);
        if hit.focused && bp.settings.section != i {
            bp.settings.section = i;
            bp.settings.reset_themes_navigation();
            bp.settings.confirm_until = 0.0;
            bp.settings.signout_guard = None;
            bp.settings.eject_confirm = None;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                bp.settings.wifi_modal = None;
            }
            bp.settings.last_row_index = None;
            let sc = bp.scroller("rows");
            sc.pos = 0.0;
            sc.target = 0.0;
        }
        let on = bp.settings.section == i;
        if steam_skin {
            let cat = section_to_steam_category(i);
            steam_skin_settings::paint_settings_rail_row(
                &np,
                r,
                cat,
                i18n::language(),
                steam_skin_settings::SettingsRailRowState {
                    selected: on,
                    focused: hit.focused,
                    launcher_reference_icons: reference_rail_icons,
                },
                nav_scale,
                f.view.width(),
            );
        } else {
            let fill = if on {
                f.t.accent.gamma_multiply(0.32 + 0.2 * hit.glow)
            } else {
                w::mix(Color32::TRANSPARENT, Color32::from_white_alpha(22), hit.glow)
            };
            np.rect_filled(r, paint::radius(12.0 * s), fill);
            let c = if on { f.t.text } else { f.t.text_dim };
            np.text(pos2(r.left() + 34.0 * s, r.center().y), Align2::CENTER_CENTER, *icon, w::font(25.0 * s), c);
            paint::line(
                &np,
                pos2(r.left() + 64.0 * s, r.center().y),
                Align2::LEFT_CENTER,
                label,
                w::font_semibold(21.0 * s),
                c,
                (r.width() - 74.0 * s).max(40.0),
            );
            if hit.focused {
                bp.focus.ring_around_clipped(r, 12.0 * s, nav_clip);
            }
        }
        enter_rows |= hit.activated;
    }
    bp.preferred = Some(nav_id(bp.settings.section));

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

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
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
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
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
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                // Read-only status rows must be reachable with a controller too.
                if matches!(section, SYSTEM | LIBRARY | STORAGE) {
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
                // Only the actual wizard current step owns a graph. Do not invent a
                // centered live sample: actual stick telemetry stays in Test Device Inputs.
                if let Some(style) = reference
                    && let Some(ControllerPanel::Calibration(which)) = current_controller_panel(bp)
                    && matches!((which,key.as_str()),
                        (controller_wizard::Step::LeftStick,"ctrl-ldz") |
                        (controller_wizard::Step::RightStick,"ctrl-rdz")) {
                    let right = which == controller_wizard::Step::RightStick;
                    let config = client::controller_settings().calibration;
                    let stored = if right {config.right_deadzone} else {config.left_deadzone};
                    if let Some((cx,radius,dead)) = gap18_stick_geometry(width,style.unit,right,stored) {
                        let u = style.unit;
                        let center = pos2(x+cx,y+radius+8.0*u);
                        q.circle_filled(center,radius,Color32::from_rgb(95,103,114));
                        q.circle_filled(center,radius-6.0*u,Color32::from_rgb(56,63,75));
                        if dead > 0.0 { q.circle_filled(center,dead,Color32::from_rgb(98,107,118)); }
                        // No focus ID or pointer interaction: the existing choice below
                        // remains the sole editor, including focus reveal and keyboard input.
                        y += 2.0*radius+16.0*u;
                    }
                }
                if let Some(style) = reference && section == CONTROLLER && key == "ctrl-hub-profile"
                    && let Some(menu) = step.menu.as_ref() && menu.entries.len() == 2 {
                    // A single genuine profile selector: left/right change the preview,
                    // Enter cycles it, and touch selects the exact segment. No hardware writes.
                    let u = style.unit;
                    let band = Rect::from_min_size(pos2(x, y), vec2(width, 74.0*u));
                    let (id, hit, _) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, band);
                    let selected = menu.selected.unwrap_or(0).min(1);
                    let mut pick = None;
                    let chip_w = (band.width()*0.42).min(334.0*u);
                    for (i, (_, label)) in menu.entries.iter().enumerate() {
                        let start = band.center().x + (i as f32-1.0)*(chip_w+10.0*u) + 5.0*u;
                        let chip = Rect::from_min_size(pos2(start, band.top()+6.0*u), vec2(chip_w, band.height()-12.0*u));
                        let chosen = i == selected;
                        let fill = if chosen && hit.focused { Color32::WHITE } else if chosen { Color32::from_rgb(61,68,80) }
                            else { Color32::from_rgb(27,31,39) };
                        let ink = if chosen && hit.focused { Color32::from_rgb(14,20,27) } else { Color32::WHITE };
                        q.rect_filled(chip, paint::radius(chip.height()*0.5), fill);
                        paint::line(&q.with_clip_rect(chip.intersect(row_clip)), chip.center(), Align2::CENTER_CENTER,
                            label, w::font_semibold(27.0*u), ink, (chip.width()-20.0*u).max(1.0));
                        if let Some(pos) = child.input(|input| input.pointer.primary_released()
                            .then(|| input.pointer.interact_pos()).flatten())
                            && chip.intersect(row_clip).contains(pos) && hit.activated { pick = Some(i); }
                    }
                    if !skin_overlay {
                        bp.settings.choice_ids.insert(id);
                        if selected > 0 { bp.settings.choice_can_step_left.insert(id); }
                        if let Some((target, delta)) = bp.settings.pending_step && target == id {
                            pick = Some(if delta > 0 { 1 } else { 0 });
                        } else if hit.activated && pick.is_none() && !child.input(|i| i.pointer.primary_released()) {
                            pick = Some(1-selected);
                        }
                        if let Some(i) = pick && i != selected { picked_step = Some((step, ChoiceChange::Pick(i))); }
                    }
                    y = band.bottom() + row_gap;
                    continue;
                }
                if steam_skin && let Some(slider) = wide_slider {
                    let fraction = slider_fraction.unwrap_or(0.0);
                    let height = settings_wide_slider_row_height(slider.kind, control_scale, steam_launcher);
                    let r = Rect::from_min_size(pos2(x, y), vec2(width, height));
                    y += height + row_gap;
                    let (id, hit, shown) = register_row(
                        bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, r,
                    );
                    let track = paint_settings_wide_slider(
                        &q, shown, slider, fraction, &label, &value, &note, hit.focused, control_scale,
                        steam_launcher,
                    );
                    if slider.enabled && !skin_overlay {
                        bp.settings.choice_ids.insert(id);
                        if !at_start {
                            bp.settings.choice_can_step_left.insert(id);
                        }
                        let touch = track.expand2(vec2(0.0, 10.0 * control_scale)).intersect(shown).intersect(row_clip);
                        let pick = if touch.is_positive() {
                            let reply = child.interact(touch, id.with("settings-wide-range"), egui::Sense::click_and_drag());
                            if reply.clicked() || reply.drag_stopped() {
                                reply.interact_pointer_pos().and_then(|pos| {
                                    let line = primitives::compute_sp_slider_geometry(track, fraction, control_scale).track;
                                    settings_wide_slider_index(pos.x, fraction, line, slider.steps)
                                })
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        // Apply once, on a directed click/release or a D-pad step.
                        // A/Enter alone only gives row focus, never changes hardware.
                        if let Some(index) = pick {
                            picked_step = Some((step, ChoiceChange::Pick(index)));
                        } else if let Some((target, delta)) = bp.settings.pending_step
                            && target == id && (delta < 0 || !at_end)
                        {
                            picked_step = Some((step, ChoiceChange::Step(delta)));
                        }
                    }
                    continue;
                }
                let predicted_focus =
                    steam_skin && bp.focus.current == Some(Id::unique(("bp-set-row", section, key.as_str())));
                let choice_colors = |focused: bool| -> (Color32, Color32, Color32, Color32) {
                    if steam_skin {
                        let primary = steam_skin_settings::COLOR_SETTING_LABEL;
                        (
                            primary,
                            steam_skin_settings::COLOR_SETTING_SECONDARY,
                            if focused { primary } else { steam_skin_settings::COLOR_SETTING_VALUE },
                            steam_skin_settings::COLOR_TEXT_SECONDARY,
                        )
                    } else {
                        (f.t.text, f.t.text_dim, f.t.accent, f.t.text_faint)
                    }
                };
                let (mut label_col, mut note_col, mut val_col, mut faint_col) = choice_colors(predicted_focus);
                let val_max = choice_value_max_width(width, s);
                let val_font = steam_step_value_font(steam_skin, s);
                let value_ink = |active| if steam_skin {
                    if at_start && at_end { steam_skin_settings::COLOR_SETTING_SECONDARY }
                    else { steam_skin_settings::COLOR_SETTING_LABEL }
                } else { active };
                let mut val_g = layout_wrapped(&q, &value, val_font.clone(), value_ink(val_col), val_max, 1);
                let val_w = val_g.size().x.min(val_max);
                let slider_w = if steam_skin && slider_fraction.is_some() {
                    (120.0 * s).min((width * 0.22).max(64.0 * s))
                } else {
                    0.0
                };
                let slider_reserve = if slider_w > 0.0 { slider_w + 18.0 * s } else { 0.0 };
                if steam_customization_intro_visible(steam_skin && steam_launcher, section,
                    bp.settings.steam_theme_nav.is_open(), &key)
                {
                    // The original skin row remains the only item registered at
                    // this position. The shared cursor includes the intro when scrolling.
                    y = paint_steam_customization_intro(&q, pos2(x, y), width, control_scale,
                        t!("Interface Appearance"),
                        t!("Change Aurora's interface skin or choose a local theme."));
                }
                let skin_row = steam_skin && key == skin_dropdown::ROW_KEY && skin_dropdown_root(bp);
                let position_row = steam_skin && key == osk_position_dropdown::ROW_KEY && osk_position_dropdown_root(bp);
                let theme_row = steam_skin && key == osk_position_dropdown::THEME_ROW_KEY && osk_position_dropdown_root(bp);
                let listed_row = steam_skin && step.menu.is_some() && listed_dropdown_root(bp);
                // Move the real local-storage note (not another copy of it) to
                // its full-width information panel after the recording choices.
                let mut note = note;
                let radio_note = (gap_style.is_some() && listed_row && section == GAME_RECORDING
                    && key == "rec-mode" && !note.is_empty()).then(|| std::mem::take(&mut note));
                let dropdown = skin_row || position_row || theme_row || listed_row;
                let launcher_theme_row = theme_row && steam_launcher;
                let compact_refresh = settings_compact_display_refresh(
                    steam_launcher && section == DISPLAY, listed_row, &key,
                );
                let label = if launcher_theme_row {
                    t!("Current Keyboard Theme").to_owned()
                } else {
                    label
                };
                let dropdown_layout = dropdown.then(|| {
                    let ink = if settings_dropdown_uses_compact_column(&key) {
                        let measure = |v: &str| paint::text_width(&q, v, w::font(16.0 * s));
                        let visible = measure(&value);
                        // Fit to the available options, not just to the current
                        // choice, so selecting another option doesn't reflow it.
                        if skin_row {
                            visible.max(measure(&t!("Aurora Default"))).max(measure(&t!("Steam Game Mode")))
                        } else if let Some(options) = &step.menu {
                            options
                                .entries
                                .iter()
                                .map(|(_, label)| measure(label))
                                .fold(visible, f32::max)
                        } else {
                            visible
                        }
                    } else {
                        0.0
                    };
                    let layout = settings_dropdown_layout(width, s, settings_dropdown_preferred_width(&key, ink, s));
                    if !launcher_theme_row {
                        return layout;
                    }
                    let font = w::font(16.0 * layout.paint_scale);
                    let lang = i18n::language();
                    let longest = OskThemePreset::ALL.iter().map(|preset| {
                        paint::text_width(&q, preset.display_name(lang), font.clone())
                    }).fold(0.0, f32::max);
                    settings_keyboard_theme_layout(layout, longest, launcher_theme_row)
                });
                let room = if let Some(layout) = dropdown_layout {
                    layout.columns.label_right - layout.columns.label_left
                } else {
                    let controls_w = 10.0 * s + 18.0 * s + val_w + 18.0 * s + 18.0 * s + slider_reserve;
                    (width - 48.0 * s - controls_w).max(100.0 * s)
                };
                let mut label_g = layout_wrapped(&q, &label, field_label_font.clone(), label_col, room, 2);
                let mut note_g = (!note.is_empty()).then(|| layout_wrapped(&q, &note, field_note_font.clone(), note_col, room, 3));
                let note_height = note_g.as_ref().map(|g| g.size().y);
                let mut h = field_height(label_g.size().y, note_height.unwrap_or(0.0), note_height.is_some());
                if gap2_system && key == "sys-launcher-clock-zone" {
                    h = gap2_system_card_height(h, control_scale, true);
                }
                if compact_refresh {
                    h = settings_display_refresh_row_height(label_g.size().y, note_height, s);
                } else if let Some(layout) = dropdown_layout {
                    // Reserved padding/height must use the same ruler as the
                    // drawn selector; wrapping may need more than this floor.
                    h = h.max((steam_skin_settings::SETTINGS_SELECTOR_HEIGHT
                        + 2.0 * steam_skin_settings::SETTINGS_FIELD_PAD) * layout.paint_scale);
                }
                let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                y += h + row_gap;
                let (id, hit, shown) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, r);
                if steam_skin && hit.focused != predicted_focus {
                    let (lc, nc, vc, fc) = choice_colors(hit.focused);
                    label_col = lc;
                    note_col = nc;
                    val_col = vc;
                    faint_col = fc;
                    val_g = layout_wrapped(&q, &value, val_font, value_ink(val_col), val_max, 1);
                    label_g = layout_wrapped(&q, &label, field_label_font.clone(), label_col, room, 2);
                    note_g = (!note.is_empty()).then(|| layout_wrapped(&q, &note, field_note_font.clone(), note_col, room, 3));
                }
                let pad = if steam_skin {
                    steam_skin_settings::settings_field_inset(shown.width(), s)
                } else {
                    24.0 * s
                };
                let text_x = shown.left() + pad;
                let right = shown.right() - pad;

                if let Some(layout) = dropdown_layout {
                    let cols = layout.columns;
                    let selector = if compact_refresh {
                        settings_display_refresh_selector_box(shown, layout.paint_scale, cols)
                    } else {
                        settings_dropdown_box(shown, layout.paint_scale, cols)
                    };
                    paint_settings_dropdown_box(&q, selector, &value, hit.focused, layout.paint_scale);
                    if let Some(preview) = settings_keyboard_theme_swatch_rect(shown, layout) {
                        let colors = super::steam_skin_osk::OskSkinColors::for_preset(bp.settings.osk_prefs.theme);
                        paint_settings_keyboard_theme_swatch(&q, preview, colors, layout.paint_scale);
                    }
                    let x = shown.left() + cols.label_left;
                    let label_rect = Rect::from_min_max(
                        pos2(x, shown.top()),
                        pos2(shown.left() + cols.label_right, shown.bottom()),
                    );
                    if label_rect.is_positive() {
                        // Even a single ellipsis/glyph may exceed an extremely narrow wrap budget.
                        let lp = q.with_clip_rect(label_rect.intersect(q.clip_rect()));
                        let note_gap = settings_dropdown_note_gap(compact_refresh, s);
                        let total_h = label_g.size().y + note_g.as_ref().map_or(0.0, |g| note_gap + g.size().y);
                        let label_y = shown.center().y - total_h * 0.5;
                        let label_h = label_g.size().y;
                        lp.galley(pos2(x, label_y), label_g, label_col);
                        if let Some(note) = note_g {
                            lp.galley(pos2(x, label_y + label_h + note_gap), note, note_col);
                        }
                    }
                    let visible = r.intersect(row_clip).is_positive();
                    // Keep the original picker, including its keyboard/controller activation
                    // and stable ID. Inline radio rows share that same authoritative menu
                    // and Choose/Pick effect, not a second settings writer.
                    let mut radio_pick = None;
                    if let (Some(style), Some(options)) = (gap_style, step.menu.as_ref())
                        && listed_row && section == GAME_RECORDING && key == "rec-mode"
                    {
                        for (i, (token, caption)) in options.entries.iter().enumerate() {
                            let h = (105.0 * style.unit).max(paint::MIN_HIT_TARGET_PX);
                            let rr = Rect::from_min_size(pos2(x, y), vec2(width, h));
                            let choice_key = format!("rec-mode-option-{token}");
                            let (_, radio, _) = register_row(bp, &child, &mut rendered_rows, &mut first_row,
                                &mut reveal, &choice_key, rr);
                            style.paint_radio(&q, rr, caption, options.selected == Some(i), radio.focused);
                            if radio.activated && !skin_overlay && rr.intersect(row_clip).is_positive()
                                && options.selected != Some(i) { radio_pick = Some(i); }
                            y = rr.bottom() + row_gap;
                        }
                        if let Some(note) = radio_note.as_deref() {
                            let info = style.readout(&q, pos2(x, y), width, t!("Local recordings"),
                                note, false, true, false);
                            y = info.bottom() + row_gap;
                        }
                    }
                    if let Some(index) = radio_pick {
                        picked_step = Some((step, ChoiceChange::Pick(index)));
                    } else if listed_row {
                        route_listed_setting_row(bp, ui.ctx(), id, &label, &value, visible, hit.activated, step);
                    } else if theme_row {
                        try_open_osk_theme_row(bp, ui.ctx(), &key, visible, hit.activated);
                    } else if position_row {
                        try_open_osk_position_row(bp, ui.ctx(), &key, visible, hit.activated);
                    } else {
                        try_open_skin_row(bp, ui.ctx(), &key, visible, hit.activated);
                    }
                    continue;
                }
                bp.settings.choice_ids.insert(id);
                if !at_start {
                    bp.settings.choice_can_step_left.insert(id);
                }
                let (left_arrow_x, val_right_x, right_arrow_x, left_hit, right_hit) =
                    choice_arrow_geometry(right, shown.center().y, shown.height(), val_g.size().x, s);
                let right_arrow = pos2(right_arrow_x, shown.center().y);
                let right_col = if at_end { faint_col } else { val_col };
                q.text(right_arrow, Align2::CENTER_CENTER, icons::CARET_RIGHT, w::font(20.0 * s), right_col);
                let vr = Align2::RIGHT_CENTER.anchor_size(pos2(val_right_x, shown.center().y), val_g.size());
                q.galley(vr.min, val_g, value_ink(val_col));
                let left_arrow = pos2(left_arrow_x, shown.center().y);
                let left_col = if at_start { faint_col } else { val_col };
                q.text(left_arrow, Align2::CENTER_CENTER, icons::CARET_LEFT, w::font(20.0 * s), left_col);

                if steam_skin && let Some(frac) = slider_fraction && slider_w >= 36.0 * s {
                    let slider_right = left_hit.left() - 10.0 * s;
                    let slider_left = slider_right - slider_w;
                    if slider_left > text_x + 40.0 * s {
                        let slider_rect = Rect::from_center_size(
                            pos2((slider_left + slider_right) * 0.5, shown.center().y),
                            vec2(slider_w, 28.0 * s),
                        );
                        primitives::paint_sp_slider_track(&q, slider_rect, frac, None, hit.focused, false, s);
                    }
                }

                // Pointer/touch clicks on the symmetric >= 46*s arrow targets step backward/forward directly.
                let left_arrow_response = child
                    .interact(left_hit.intersect(row_clip), id.with("dec"), egui::Sense::click());
                let right_arrow_response = child
                    .interact(right_hit.intersect(row_clip), id.with("inc"), egui::Sense::click());

                let total_h = label_g.size().y + note_g.as_ref().map_or(0.0, |g| 6.0 * s + g.size().y);
                let label_y = shown.center().y - total_h * 0.5;
                q.galley(pos2(text_x, label_y), label_g, label_col);
                if let Some(ng) = note_g {
                    q.galley(pos2(text_x, label_y + total_h - ng.size().y), ng, note_col);
                }

                let pending = bp.settings.pending_step
                    .filter(|(target, _)| *target == id)
                    .map(|(_, delta)| delta);
                let delta = if section == GAME_RECORDING
                    && matches!(key.as_str(), "rec-buffer-min" | "rec-max-storage")
                {
                    // Unlike clicked(), clicked_by() requires a real pointer/touch
                    // click; keyboard activation of the row or either arrow is inert.
                    recording_slider_input_delta(
                        dir, pending,
                        (left_arrow_response.clicked_by(egui::PointerButton::Primary),
                         right_arrow_response.clicked_by(egui::PointerButton::Primary)),
                        (at_start, at_end),
                    )
                } else if left_arrow_response.clicked() {
                    Some(-1)
                } else if right_arrow_response.clicked() {
                    Some(1)
                } else {
                    // Other inline choices retain their single-button cycling.
                    pending.or_else(|| hit.activated.then_some(2))
                };
                if let Some(delta) = delta {
                    picked_step = Some((step, ChoiceChange::Step(delta)));
                }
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
                    display_color_action_field(&key, &label).map(|button| ("", button))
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
    let height = y - row_top + if steam_skin { 60.0 * s } else { 0.0 };
    let view = if display_pane { area.height() } else { area.height() - 8.0 * s };
    let wheel = if ui.rect_contains_pointer(area) {
        ui.input(|i| i.smooth_scroll_delta.y)
    } else {
        0.0
    };
    // Keep gamepad focus inside the right pane if a conditional or theme-option row vanished.
    if from_row
        && !is_nav(bp.focus.current)
        && !is_tab(bp.focus.current)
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
mod tests {
    use super::*;

    #[test]
    fn w181_display_resolution_rows_gate_manual_choice_but_keep_game_cap() {
        use crate::app::{DisplayResolutionPrefs, ResolutionPreset};
        let automatic = DisplayResolutionPrefs::default();
        let rows = display_resolution_rows(automatic);
        assert!(matches!(&rows[0], Row::Toggle { key, on: true, .. } if key == "disp-auto-resolution"));
        assert!(matches!(&rows[1], Row::Info { value, .. } if value == t!("Automatic")));
        assert!(matches!(&rows[2], Row::Choice { key, step, .. }
            if key == "disp-max-game-resolution" && step.menu.as_ref().unwrap().selected == Some(0)));
        let manual = DisplayResolutionPrefs { automatic: false, manual: ResolutionPreset::FullHd, ..automatic };
        let rows = display_resolution_rows(manual);
        assert!(matches!(&rows[1], Row::Choice { key, value, step, .. }
            if key == "disp-resolution" && value == "1920 × 1080"
            && step.menu.as_ref().unwrap().selected == Some(3)));
    }

    #[test]
    fn w181_display_resolution_survives_prefs_round_trip_and_old_saves() {
        use crate::app::{DisplayResolutionPrefs, Prefs, ResolutionPreset};
        let mut prefs: Prefs = serde_json::from_str("{}").unwrap();
        assert_eq!(prefs.display_resolution, DisplayResolutionPrefs::default());
        prefs.display_resolution = DisplayResolutionPrefs {
            automatic: true, manual: ResolutionPreset::FullHd, game_max: ResolutionPreset::Wxga,
        };
        let saved = serde_json::to_value(&prefs).unwrap();
        assert_eq!(saved["display_resolution"]["manual"], "1920x1080");
        assert_eq!(saved["display_resolution"]["game_max"], "1280x800");
        let loaded: Prefs = serde_json::from_value(saved).unwrap();
        assert_eq!(loaded.display_resolution, prefs.display_resolution);
    }



    #[test]
    // Historical CI selector refers to the old fixed split. Keep running it;
    // the measured contract is 20vw (256 at 1280), not a frozen 280px.
    fn steam_settings_title_is_rail_local_and_actual_split_is_280() {
        let view = Rect::from_min_size(pos2(30.0, 40.0), vec2(1280.0, 640.0));
        let layout = steam_settings_layout(view, 1.0);
        assert_eq!(layout.rail.width(), 256.0);
        assert_eq!(layout.rail.right(), layout.pane.left());
        assert_eq!(layout.list, layout.rail);
        assert_eq!(layout.header_top, view.top() + 22.0);
        assert!(layout.content_x > layout.rail.right());
        let narrow = steam_settings_layout(Rect::from_min_size(view.min, vec2(600.0, 500.0)), 1.5);
        assert!(narrow.rail.width() <= 600.0 * 0.34 && narrow.content_w > 0.0);

        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(view), ..Default::default() },
            |ui| {
                paint_steam_settings_columns(ui.painter(), layout);
                let row = Rect::from_min_size(layout.list.min, vec2(layout.rail.width(), 52.0));
                paint_unavailable_settings_category(ui.painter(), row, t!("Cloud"), 1.0, view.width());
            },
        );
        out.textures_delta.clear();
        assert!(!out.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.job.text.as_str() == t!("Settings")
        )), "Steam rail has no separate Settings caption");
        let marker = t!("Not available in Aurora");
        assert!(out.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.job.text == marker && layout.list.contains(text.pos)
        )));
    }

    #[test]
    fn w11_initial_steam_section_respects_deep_links_and_aurora_keeps_its_display_route() {
        let mut fresh = SettingsState::default();
        assert!(!fresh.initialize_section(true));
        assert_eq!(fresh.section, SYSTEM);

        let mut skipped = SettingsState::default();
        skipped.open_at(KEYBOARD);
        assert!(!skipped.initialize_section(true));
        assert_eq!(skipped.section, KEYBOARD);

        let mut legacy = SettingsState::default();
        assert!(!legacy.initialize_section(false));
        assert_eq!(legacy.section, GENERAL);
        legacy.open_at(ACCESSIBILITY);
        assert!(legacy.initialize_section(false));
        assert_eq!(legacy.section, DISPLAY);
    }

    #[test]
    fn w11_accessibility_moves_only_existing_real_effects() {
        let mut bp = BigPicture::default();
        bp.settings.accessibility_loaded = true; // isolated; never read home-state in this test.
        let rows = accessibility_rows(&mut bp, false, true);
        assert!(matches!(rows.as_slice(), [
            Row::Choice { key: a, wide_slider: Some(WideSlider { kind: WideSliderKind::TextScale, .. }), .. }, Row::Toggle { key: b, act: Act::Effect(_), .. },
            Row::Toggle { key: c, act: Act::Effect(_), .. }, Row::Choice { key: d, .. },
        ] if a == "disp-acc-text-scale" && b == "disp-acc-high-contrast"
            && c == "disp-acc-reduced-motion" && d == "disp-acc-colorblind"));
    }

    #[test]
    fn w14_settings_light_intent_never_guesses_or_clears_brightness() {
        assert_eq!(settings_light_request(None, ChoiceChange::Step(1)), None);
        assert_eq!(settings_light_request(Some(50), ChoiceChange::Step(1)), Some((55, false)));
        assert_eq!(settings_light_request(Some(50), ChoiceChange::Step(-1)), Some((45, false)));
        assert_eq!(settings_light_request(Some(5), ChoiceChange::Step(-1)), None);
        assert_eq!(settings_light_request(Some(98), ChoiceChange::Step(1)), Some((100, false)));
        assert_eq!(settings_light_request(Some(50), ChoiceChange::Pick(0)), Some((5, true)));
        assert_eq!(settings_light_request(Some(50), ChoiceChange::Pick(95)), Some((100, true)));
        assert_eq!(settings_light_request(Some(50), ChoiceChange::Pick(96)), None);
        assert_eq!(settings_light_request(Some(50), ChoiceChange::Pick(45)), None);
    }

    #[test]
    fn w14_wide_slider_maps_input_to_the_rendered_track_without_replaying_current_step() {
        let rect = Rect::from_min_size(pos2(100.0, 200.0), vec2(1200.0, 176.0));
        let (slider, icon) = settings_wide_slider_track(rect, WideSliderKind::TextScale, 1.9);
        assert!(!icon && slider.width() > 1100.0 && rect.contains(slider.max));
        let track = primitives::compute_sp_slider_geometry(slider, 0.4, 1.9).track;
        assert_eq!(settings_wide_slider_index(track.left(), 0.4, track, 6), Some(0));
        assert_eq!(settings_wide_slider_index(track.right(), 0.4, track, 6), Some(5));
        assert_eq!(settings_wide_slider_index(track.left() + track.width() * 0.4, 0.4, track, 6), None);
        assert_eq!(settings_wide_slider_index(f32::NAN, 0.4, track, 6), None);
        assert_eq!(settings_wide_slider_index(track.center().x, 0.4, track, 0), None);
        let tiny = Rect::from_min_size(pos2(0.0, 0.0), vec2(65.0, 120.0));
        let (small, icon) = settings_wide_slider_track(tiny, WideSliderKind::Brightness, 1.5);
        assert!(!icon && small.is_positive() && tiny.contains(small.max));
        assert!(settings_wide_slider_height(WideSliderKind::TextScale, 1.9) > 170.0);
    }

    #[test]
    fn w14_display_projection_keeps_real_color_preview_and_legacy_choices() {
        let rows = vec![
            Row::ColorPreview { params: super::super::color_pass::DisplayColorParams::default(), hdr_bypass: true },
            choice("disp-refresh-rate", "Refresh", "", "120 Hz".into(), false, true, step_act(|_, _, _, _| {})),
            choice("disp-vibrancy", "Color", "", "1×".into(), false, false, step_act(|_, _, _, _| {})),
            toggle("disp-night-mode", "Night", "", false, act(|_, _, _| {})),
        ];
        let projected = steam_display_rows(rows, Row::Info { label: "Brightness".into(), value: "47%".into() });
        assert!(matches!(projected.as_slice(), [
            Row::Info { label, .. }, Row::Choice { key: refresh, .. }, Row::Choice { key: color, .. },
            Row::ColorPreview { hdr_bypass: true, .. }, Row::Toggle { key: night, .. },
        ] if label == "Brightness" && refresh == "disp-refresh-rate" && color == "disp-vibrancy" && night == "disp-night-mode"));
        assert!(matches!(interface_language_row(true), Row::Choice { key, step, .. }
            if key == "gen-lang" && step.menu.is_some()));
    }

    #[test]
    fn w16_settings_slider_geometry_uses_one_thumb_inset_and_does_not_move_the_endpoints() {
        let bright = Rect::from_min_size(pos2(510.0, 194.0), vec2(1357.0, 140.0));
        let access = Rect::from_min_size(pos2(510.0, 194.0), vec2(1357.0, 176.0));
        for (r, kind, x, y) in [
            (bright, WideSliderKind::Brightness, 593.6, 289.0),
            (access, WideSliderKind::TextScale, 532.8, 296.6),
        ] {
            let (field, has_icon) = settings_wide_slider_track(r, kind, 1.9);
            assert_eq!(has_icon, kind == WideSliderKind::Brightness);
            let geometry = primitives::compute_sp_slider_geometry(field, 0.4, 1.9);
            assert!((geometry.track.left() - x).abs() < 0.01);
            assert!((geometry.track.right() - 1844.2).abs() < 0.01);
            assert!((geometry.track.center().y - y).abs() < 0.01);
            assert_eq!(settings_wide_slider_index(geometry.track.left(), 0.4, geometry.track, 6), Some(0));
            assert_eq!(settings_wide_slider_index(geometry.track.right(), 0.4, geometry.track, 6), Some(5));
        }
    }

    #[test]
    fn w16_brightness_paints_a_sun_without_borrowing_a_font_glyph() {
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(pos2(510.0, 194.0), vec2(1357.0, 140.0));
        let center = pos2(550.85, 289.0);
        let mut result = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0))), ..Default::default() }, |ui| {
            let slider = WideSlider { kind: WideSliderKind::Brightness, steps: 96, enabled: true };
            paint_settings_wide_slider(ui.painter(), rect, slider, 0.47, "Brightness", "47%", "", false, 1.9, true);
        });
        result.textures_delta.clear();
        let rays = result.shapes.iter().filter(|s| matches!(&s.shape,
            egui::Shape::LineSegment { points, .. } if (points[0] - center).length() < 13.0));
        assert_eq!(rays.count(), 8);
        assert!(result.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Circle(c)
            if (c.center - center).length() < 0.1 && (c.radius - 7.6).abs() < 0.01)));
    }

    #[test]
    fn w16_controller_actions_are_compact_and_paint_once_without_covering_device_names() {
        let ctx = egui::Context::default();
        let row = Rect::from_min_size(pos2(510.0, 262.0), vec2(1357.0, 122.0));
        let f = settings_action_field(row, 1.9).unwrap();
        assert!((f.button.left() - 1540.2).abs() < 0.01);
        assert!((f.button.top() - 285.0).abs() < 0.01);
        assert!((f.button.width() - 304.0).abs() < 0.01);
        assert!(f.title.right() < f.button.left());
        assert!(settings_action_field(Rect::from_min_size(row.min, vec2(220.0, 60.0)), 1.0).is_none());
        let mut result = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0))), ..Default::default() }, |ui| {
            let p = ui.painter();
            let title = p.layout_no_wrap("Test controller".into(), w::font(16.0 * 1.9), Color32::WHITE);
            paint_settings_action_field(p, f, "G", &title, Color32::WHITE, "Test input", false, 1.9);
        });
        result.textures_delta.clear();
        assert_eq!(result.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.rect == f.button && r.fill == Color32::from_rgb(68,70,77))).count(), 1);
        assert!(result.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.job.text == "Test controller" && s.clip_rect.right() < f.button.left())));
        assert!((steam_step_value_font(true, 1.9).size - 30.4).abs() < 0.01);
        assert!((steam_step_value_font(false, 1.9).size - 41.8).abs() < 0.01);
    }

    #[test]
    fn w16_inventory_precedes_calibration_with_exact_existing_row_identity_and_no_synthetic_pad() {
        let refresh = || Row::Button {
            key: "ctrl-refresh".into(), icon: "", label: "Refresh".into(),
            danger: false, checked: false, act: Act::OpenControllerCalibration,
        };
        let calibration = || Row::Button {
            key: CONTROLLER_CALIBRATION_ENTRY.into(), icon: "", label: "Calibrate".into(),
            danger: false, checked: false, act: Act::OpenControllerCalibration,
        };
        let test = Row::Button {
            key: "ctrl-test-fixture".into(), icon: "", label: "Existing read-only input".into(),
            danger: false, checked: false, act: Act::OpenControllerCalibration,
        };
        let choice = || choice("ctrl-hints", "Hints", "", "Auto".into(), false, false, step_act(|_,_,_,_|{}));
        let h = |n:&str| Row::Info { label: "Connected".into(), value: n.into() };
        let a = steam_controller_inventory_first(vec![h("1"), refresh(), test, choice()], calibration());
        assert!(matches!(a.as_slice(), [Row::Info { value, .. }, Row::Button { key: device, .. },
            Row::Button { key: refresh, .. }, Row::Button { key: calibration, act: Act::OpenControllerCalibration, .. },
            Row::Choice { key: hints, .. }] if value == "1" && device == "ctrl-test-fixture"
            && refresh == "ctrl-refresh" && calibration == CONTROLLER_CALIBRATION_ENTRY && hints == "ctrl-hints"));
        let a = steam_controller_inventory_first(vec![h("0"), refresh(), choice()], calibration());
        assert_eq!(a.len(), 4);
        assert!(matches!(a.first(), Some(Row::Info { value, .. }) if value == "0"));
        assert!(matches!(a.get(2), Some(Row::Button { key, .. }) if key == CONTROLLER_CALIBRATION_ENTRY));
    }

    #[test]
    fn w17_display_collapsed_root_shows_real_brightness_refresh_night_and_dock() {
        let rows = w17_sample_display_rows();
        let view = steam_display_with_color_disclosure(rows, false);
        assert_eq!(w17_read_display_order(&view), [
            "Brightness", "disp-refresh-rate", DISPLAY_COLOR_DISCLOSURE, "disp-night-mode", "disp-dock-scaling", "HDR",
        ]);
        assert!(matches!(&view[2], Row::Button {label, act:Act::Effect(_), danger:false, ..}
            if label == t!("Adjust Display Colors")));
        assert!(!view.iter().any(display_color_group_member));
    }

    #[test]
    fn w17_expanded_display_has_every_real_original_color_control_no_placeholders() {
        let view = steam_display_with_color_disclosure(w17_sample_display_rows(), true);
        assert_eq!(w17_read_display_order(&view), [
            "Brightness", "disp-refresh-rate", DISPLAY_COLOR_DISCLOSURE, "disp-color-preset", "disp-vibrancy",
            "disp-color-temp", "preview", "disp-color-reset", "disp-night-mode", "disp-dock-scaling", "HDR",
        ]);
        assert!(matches!(&view[2], Row::Button {label,..}
            if label == t!("Hide Display Color Controls")));
        assert!(matches!(&view[6], Row::ColorPreview { hdr_bypass:true,.. }));
        let empty = steam_display_with_color_disclosure(vec![Row::Info {
            label:"Unavailable".into(), value:"".into()
        }], false);
        assert_eq!(w17_read_display_order(&empty), ["Unavailable"]);
    }

    fn w17_sample_display_rows() -> Vec<Row> {
        let var = |key| choice(key, "sample", "", "x".into(), false, false, step_act(|_,_,_,_|{}));
        steam_display_rows(vec![
            Row::ColorPreview { params: super::super::color_pass::DisplayColorParams::default(), hdr_bypass: true },
            var("disp-refresh-rate"), var("disp-color-preset"), var("disp-vibrancy"), var("disp-color-temp"),
            toggle("disp-night-mode", "Night", "", false, act(|_,_,_|{})),
            var("disp-dock-scaling"),
            Row::Info { label:"HDR".into(), value:"active".into() },
            Row::Button { key:"disp-color-reset".into(), icon:"", label:"Reset".into(),
                checked:false, danger:false, act:act(|_,_,_|{}) },
        ], Row::Info { label:"Brightness".into(), value:"47%".into() })
    }

    fn w17_read_display_order(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|row| match row {
            Row::Button {key,..} | Row::Choice {key,..} | Row::Toggle {key,..} => key.as_str(),
            Row::Info{label,..} => label.as_str(),
            Row::ColorPreview{..} => "preview",
            _ => "other",
        }).collect()
    }

    #[test]
    fn w17_display_adjustment_has_only_the_compact_real_action_ink() {
        let ctx = egui::Context::default();
        let row = Rect::from_min_size(pos2(510.0, 445.0), vec2(1357.0, 121.0));
        let f = settings_action_field(row, 1.9).unwrap();
        let caption = "Adjust Display Colors";
        assert_eq!(display_color_action_field(DISPLAY_COLOR_DISCLOSURE, caption), Some(caption));
        assert_eq!(display_color_action_field("disp-color-reset", "Reset"), None);
        let mut result = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0))), ..Default::default() }, |ui| {
            let p = ui.painter();
            let empty = p.layout_no_wrap(String::new(), w::font(16.0 * 1.9), Color32::WHITE);
            paint_settings_action_field(p, f, "G", &empty, Color32::WHITE, caption, false, 1.9);
        });
        result.textures_delta.clear();
        let texts:Vec<_> = result.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Text(t) if !t.galley.job.text.is_empty() => Some(t.galley.job.text.as_str()),
            _ => None,
        }).collect();
        assert_eq!(texts, [caption]);
        assert!(result.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(shape)
            if shape.rect == f.button && shape.fill == Color32::from_rgb(68,70,77))));
    }

    #[test]
    fn w06_steam_field_density_preserves_wrapped_notes_and_aurora_default_size() {
        assert_eq!(steam_field_height(20.0, 0.0, false, 1.0), 48.0);
        assert!((steam_field_height(40.0, 48.0, true, 1.0) - 119.44).abs() < 0.01);
        assert!((steam_field_height(30.0, 36.0, true, 1.5) - 113.16).abs() < 0.01);
        assert!(steam_field_height(12.0, 0.0, false, 0.65) >= 44.0);
        assert_eq!(compute_row_height(20.0, 0.0, false, 1.0), 76.0);
        assert_eq!(compute_row_height(20.0, 12.0, true, 1.0), 98.0);
    }

    #[test]
    fn w06_settings_split_gutter_and_selector_follow_logical_viewport_not_double_scale() {
        for (logical, scale, expected_rail, gutter) in [
            (1000.0, 1.0, 254.4, 28.0), (1280.0, 1.0, 256.0, 35.84),
            (1280.0, 1.5, 256.0, 35.84), (1600.0, 1.0, 320.0, 64.0),
        ] {
            let view = Rect::from_min_size(pos2(13.0, 40.0), vec2(logical * scale, 720.0 * scale));
            let layout = steam_settings_layout(view, scale);
            assert!((layout.rail.width() / scale - expected_rail).abs() < 0.001);
            assert_eq!(layout.rail.right(), layout.pane.left());
            assert!(((layout.content_x - layout.pane.left()) / scale - gutter).abs() < 0.001);
            assert!(layout.content_w <= 1100.0 * scale);
            let row = Rect::from_min_size(pos2(layout.content_x, layout.list.top()),
                vec2(layout.content_w, 52.0 * scale));
            let cols = settings_dropdown_columns(row.width(), scale, 250.0);
            let selector = settings_dropdown_box(row, scale, cols);
            assert!((selector.width() / scale - 250.0).abs() < 0.001);
            assert!((selector.height() / scale - 40.0).abs() < 0.001);
            assert!(row.contains(selector.min) && row.contains(selector.max));
        }
        assert_eq!(steam_rail_width(f32::NAN, 1.0), 0.0);
        assert_eq!(steam_rail_width(1280.0, f32::NAN), 256.0);
    }

    #[test]
    fn w18_steam_settings_two_surfaces_anchor_to_the_reference_capture_without_resizing_controls() {
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let s = 430.0 / 240.0; // inferred from the old minimum, not global zoom
        let layout = steam_settings_layout(view, s);
        assert!((layout.rail.width() - 456.0).abs() < 1.0);
        assert!((layout.content_x - 510.0).abs() < 1.0);
        assert!((layout.content_x + layout.content_w - 1866.24).abs() < 0.01);
        assert!((layout.rows_top - 194.0).abs() < 1.0);
        assert_eq!(layout.list.top(), view.top());
        let row = Rect::from_min_size(pos2(layout.content_x, layout.rows_top), vec2(layout.content_w, 64.0 * s));
        let selector = settings_dropdown_box(row, s, settings_dropdown_columns(row.width(), s, 250.0));
        assert!((selector.height() - 40.0 * s).abs() < 0.01, "column calibration must not zoom control ink");
    }

    #[test]
    fn w18_steam_rail_uses_one_reference_scale_for_pixels_and_navigation_slots() {
        let s = 430.0 / 240.0;
        let rail_scale = steam_settings_reference_scale(s);
        let nav_h = steam_skin_settings::scaled_rail_row_height(rail_scale);
        let divider = 16.0 * rail_scale;
        let (slots, full_height) = steam_theme_nav::layout_rail_rows(
            steam_theme_nav::rail_entries(), nav_h, 0.0, divider,
        );
        assert!((nav_h - 80.0).abs() < 0.6);
        assert!((slots[5].top - 350.4).abs() < 2.0);
        assert_eq!(slots[4].entry.section(), None);
        assert_eq!(slots[5].entry.section(), Some(DISPLAY));
        let last = slots.last().unwrap();
        assert!((full_height - last.top - last.height).abs() < 0.001);
        for (w, h, zoom) in [(220.0, 140.0, 2.0), (640.0, 360.0, 1.5), (1280.0, 720.0, 1.0)] {
            let small = Rect::from_min_size(egui::Pos2::ZERO, vec2(w, h));
            let layout = steam_settings_layout(small, zoom);
            assert!(layout.rail.width() <= w * 0.34 + 0.01);
            assert!(layout.content_w > 0.0);
            assert_eq!(layout.pane.left(), layout.rail.right());
            assert!(steam_skin_settings::scaled_rail_row_height(layout.rail_scale) >= 44.0);
        }
    }

    #[test]
    fn w18_steam_settings_rail_and_pane_meet_without_a_painted_vertical_seam() {
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let layout = steam_settings_layout(view, 430.0 / 240.0);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            paint_steam_settings_columns(ui.painter(), layout);
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.rect == layout.rail && r.fill == steam_skin_settings::COLOR_RAIL_BG)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.rect == layout.pane && r.fill == steam_skin_settings::COLOR_CONTENT_BG)));
        assert!(!out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::LineSegment{points,..} if points[0].x == points[1].x
                && (points[0].x - layout.pane.left()).abs() < 0.01)));
    }

    #[test]
    fn w08_dropdown_label_never_crosses_selector_at_narrow_width_or_zoom() {
        for scale in [0.65, 1.0, 1.5, 2.0] {
            for logical_width in [0.0, 16.0, 120.0, 200.0, 240.0, 320.0, 720.0] {
                let width = logical_width * scale;
                let c = settings_dropdown_columns(width, scale, 250.0);
                assert!(0.0 <= c.label_left && c.label_left <= c.label_right);
                assert!(c.label_right <= c.selector_left && c.selector_left <= c.selector_right);
                assert!(c.selector_right <= width);
                if logical_width >= 120.0 {
                    assert!(c.selector_left - c.label_right >= 12.0 * scale - 0.001);
                }
                let target = (250.0 * scale).min(width * 0.55);
                assert!((c.selector_right - c.selector_left - target).abs() < 0.001);
            }
        }
        // At 240px the 55% cap leaves an explicit label column and gap.
        let c = settings_dropdown_columns(240.0, 1.0, 250.0);
        assert_eq!((c.label_left, c.label_right, c.selector_left), (12.0, 84.0, 96.0));
        assert_eq!(settings_dropdown_columns(f32::NAN, 1.0, 250.0).selector_right, 0.0);
    }

    #[test]
    fn w12_closed_selector_matches_the_measured_steam_control_and_clips_text() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
        let row = Rect::from_min_size(pos2(40.0, 75.0), vec2(600.0, 64.0));
        let box_rect = settings_dropdown_box(row, 1.0, settings_dropdown_columns(row.width(), 1.0, 250.0));
        assert_eq!(box_rect.size(), vec2(250.0, 40.0));
        assert_eq!(row.right() - box_rect.right(), 12.0);
        let other = box_rect.translate(vec2(0.0, 74.0));
        let text = "A long dropdown label definitely won't paint under the caret";
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_settings_dropdown_box(ui.painter(), box_rect, text, false, 1.0);
            paint_settings_dropdown_box(ui.painter(), other, "Focused", true, 1.0);
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.rect == box_rect && r.fill == Color32::from_rgb(68, 70, 77))));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.rect == other && r.fill == Color32::WHITE)));
        let caret = out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Path(path) if s.clip_rect == box_rect => Some(path),
            _ => None,
        }).expect("closed box draws a filled triangle");
        assert_eq!(caret.points.len(), 3);
        assert!(caret.closed);
        let text = out.shapes.iter().find(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.job.text == text)).expect("value present");
        assert!(text.clip_rect.right() < caret.points[0].x);
    }

    #[test]
    fn w15_aurora_extensions_use_a_compact_column_not_a_full_system_selector() {
        for key in [
            "disp-refresh-rate", "disp-color-preset", "appearance-interface-skin",
            "ctrl-global-virtual-target", "ctrl-global-face-layout",
        ] {
            for s in [0.65, 1.0, 1.8, 1.9, 2.0] {
                assert_eq!(settings_dropdown_preferred_width(key, 90.0 * s, s), 160.0);
                assert!((settings_dropdown_preferred_width(key, 131.0 * s, s) - 183.0).abs() < 0.001);
                assert_eq!(settings_dropdown_preferred_width(key, 240.0 * s, s), 205.0);
            }
        }
        for key in ["gen-lang", "disp-acc-colorblind", "osk-position", "osk-theme", "future-dropdown"] {
            assert_eq!(settings_dropdown_preferred_width(key, 50.0, 1.0), 250.0);
        }
        let r = Rect::from_min_size(pos2(510.0, 648.0), vec2(1357.0, 121.0));
        let std = settings_dropdown_columns(r.width(), 1.9, 250.0);
        let compact = settings_dropdown_columns(r.width(), 1.9, 160.0);
        let wide_box = settings_dropdown_box(r, 1.9, std);
        let small_box = settings_dropdown_box(r, 1.9, compact);
        assert!((wide_box.left() - 1369.2).abs() < 0.01);
        assert!((small_box.left() - 1540.2).abs() < 0.01);
        assert!((small_box.height() - 76.0).abs() < 0.01);
        assert_eq!(small_box.right(), wide_box.right());
        assert!(compact.label_right > std.label_right);
    }

    #[test]
    fn w15_compact_selector_uses_the_same_clip_and_anchor_on_narrow_and_large_viewports() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1600.0, 900.0));
        let value = "An exceptionally long localized virtual controller target label";
        for (logical_w, scale, focused) in [(120.0, 1.0, false), (720.0, 1.8, true)] {
            let row = Rect::from_min_size(pos2(40.0, 75.0), vec2(logical_w * scale, 64.0 * scale));
            let desired = settings_dropdown_preferred_width("ctrl-global-virtual-target", 500.0, scale);
            assert_eq!(desired, 205.0);
            let cols = settings_dropdown_columns(row.width(), scale, desired);
            let box_rect = settings_dropdown_box(row, scale, cols);
            assert!(row.contains(box_rect.min) && row.contains(box_rect.max));
            assert!(row.left() + cols.label_right < box_rect.left() && box_rect.width() <= row.width() * 0.55 + 0.001);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_settings_dropdown_box(ui.painter(), box_rect, value, focused, scale);
            });
            out.textures_delta.clear();
            let fill = if focused { Color32::WHITE } else { Color32::from_rgb(68, 70, 77) };
            assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                if r.rect == box_rect && r.fill == fill)));
            let caret = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Path(p) if s.clip_rect == box_rect && p.closed && p.points.len() == 3 => Some(p),
                _ => None,
            }).expect("compact picker retains its actual disclosure glyph");
            for shape in &out.shapes {
                if matches!(&shape.shape, egui::Shape::Text(_)) {
                    assert!(shape.clip_rect.right() < caret.points[0].x);
                }
            }
        }
    }

    #[test]
    fn w15_explanation_card_meets_reference_height_and_retains_wrapped_copy_and_touch_floor() {
        assert!((steam_field_height(19.0, 14.0, true, 1.0) - 67.84).abs() < 0.01);
        assert!((steam_field_height(19.0, 56.0, true, 1.0) - 106.44).abs() < 0.01);
        assert_eq!(steam_field_height(19.0, 0.0, false, 1.0), 48.0);
        assert_eq!(steam_field_height(14.0, 0.0, false, 0.65), 44.0);
    }

    #[test]
    fn w19_standard_selector_calibrates_to_observed_size_without_growing_compact_extensions() {
        let s = 430.0 / 240.0;
        let row = Rect::from_min_size(pos2(510.0, 194.0), vec2(1357.0, 121.0));
        let wide = settings_dropdown_layout(row.width(), s, settings_dropdown_preferred_width("gen-lang", 0.0, s));
        let wide_rect = settings_dropdown_box(row, wide.paint_scale, wide.columns);
        assert!((wide_rect.left() - 1369.0).abs() < 1.0);
        assert!((wide_rect.right() - 1844.0).abs() < 1.0);
        assert!((wide_rect.width() - 475.0).abs() < 1.0);
        assert!((wide_rect.height() - 76.0).abs() < 0.5);
        let compact = settings_dropdown_layout(row.width(), s, settings_dropdown_preferred_width("disp-refresh-rate", 0.0, s));
        let rect = settings_dropdown_box(row, compact.paint_scale, compact.columns);
        assert_eq!(compact.paint_scale, s);
        assert!((rect.width() - 160.0 * s).abs() < 0.01);
        assert!((rect.height() - 40.0 * s).abs() < 0.01);
    }

    #[test]
    fn w19_described_row_pitch_aligns_to_the_keyboard_reference_without_squeezing_copy() {
        let s = 430.0 / 240.0;
        let label = 36.0;
        let note = 29.25;
        let row = steam_field_height(label, note, true, s);
        assert!((row - 121.5).abs() < 0.6);
        assert!((row + steam_settings_card_gap(s) - 133.0).abs() < 0.7);
        assert!(steam_field_height(label, note * 2.0, true, s) > row + 28.0);
        assert_eq!(steam_field_height(14.0, 0.0, false, 0.65), 44.0);
    }

    #[test]
    fn w19_wide_selector_calibrates_but_keeps_narrow_value_and_caret_separate() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 360.0));
        let row = Rect::from_min_size(pos2(10.0, 30.0), vec2(240.0, 96.0));
        let layout = settings_dropdown_layout(row.width(), 1.5, 250.0);
        let cols = layout.columns;
        assert!((layout.paint_scale - 1.59).abs() < 0.01);
        let r = settings_dropdown_box(row, layout.paint_scale, cols);
        assert!((r.width() - 132.0).abs() < 0.01);
        assert!(row.contains(r.min) && row.contains(r.max));
        assert!(row.left() + cols.label_right < r.left());
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_settings_dropdown_box(ui.painter(), r, "A long localized label", false, layout.paint_scale);
        });
        out.textures_delta.clear();
        let (_, caret) = out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Path(caret) if s.clip_rect == r && caret.closed && caret.points.len() == 3 => Some((s,caret)),
            _ => None,
        }).expect("arrow visible");
        let text = out.shapes.iter().find(|shape| matches!(&shape.shape, egui::Shape::Text(_))).expect("value visible");
        assert!(text.clip_rect.right() < caret.points[0].x);
    }

    #[test]
    fn steam_listed_settings_real_picker_selects_exact_option_and_discards_stale_sources() {
        use super::super::Press;

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
        let row = Rect::from_min_size(pos2(370.0, 125.0), vec2(610.0, 56.0));
        let source = Id::unique(("bp-set-row", GENERAL, "test-listed-option"));
        let title = "Test Options";
        let labels = ["First", "Second", "Third", "Fourth"];
        let mut bp = virtual_skin_host(&ctx);
        bp.open_settings_at(GENERAL, 0.5);
        let mut clock = 1.0;
        let mut frame = |bp: &mut BigPicture, key: Option<egui::Key>, revision: u8| {
            clock += 0.1;
            let events = key.into_iter().flat_map(|key| [true, false].map(|pressed| egui::Event::Key {
                key, physical_key: Some(key), pressed, repeat: false, modifiers: egui::Modifiers::NONE,
            })).collect();
            let mut picked = None;
            let mut consumed = false;
            let mut out = ctx.run_ui(
                egui::RawInput { focused: true, screen_rect: Some(screen), time: Some(clock), events, ..Default::default() },
                |ui| {
                    let mut presses = bp.drain_pad_and_keys(&ctx, false);
                    let had_input = !presses.is_empty();
                    let route = capture_skin_dropdown(bp, &ctx, &mut presses, true, super::super::handoff::focused(&ctx));
                    consumed = had_input && route.blocks_background && presses.is_empty();
                    let mut activated = false;
                    if !route.blocks_background {
                        bp.focus.current = Some(source);
                        bp.focus.begin(ui, None, presses.iter().any(|&(press, _)| press == Press::A));
                        activated = bp.focus.item(ui, source, row, screen, Place::Bar).activated;
                    }
                    paint_settings_dropdown_box(ui.painter(), settings_dropdown_box(row, 1.0, settings_dropdown_columns(row.width(), 1.0, 250.0)), labels[0], true, 1.0);
                    let action = keyed_menu_step(
                        labels.into_iter().enumerate().map(|(i, label)| (format!("{revision}:{i}"), label.to_owned())),
                        Some(0), |_, _, _, _| panic!("no real preference sink in the offscreen fixture"),
                    );
                    route_listed_setting_row(bp, &ctx, source, title, labels[0], true, activated, action);
                    if let Some((section, id, result)) = bp.settings.listed_dropdown.draw(ui, screen, 1.0, &route, None) {
                        restore_listed_choice(bp, section, id);
                        picked = result.map(|(_, index)| index);
                    }
                },
            );
            out.textures_delta.clear();
            let painted: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.job.text.clone()),
                _ => None,
            }).collect();
            (picked, consumed, painted)
        };

        assert_eq!(settings_dropdown_box(row, 1.0, settings_dropdown_columns(row.width(), 1.0, 250.0)).width(), 250.0);
        let (pick, _, painted) = frame(&mut bp, Some(egui::Key::Enter), 0);
        assert!(pick.is_none() && settings_dropdown_visible(&bp));
        assert!(painted.iter().any(|text| text == labels[0]));
        assert!(!painted.iter().any(|text| text == title), "opening Enter cannot activate an option");
        let (_, _, painted) = frame(&mut bp, None, 0);
        for label in labels {
            assert!(painted.iter().any(|text| text == label), "missing visible option {label}");
        }
        assert!(frame(&mut bp, Some(egui::Key::ArrowDown), 0).1);
        assert!(frame(&mut bp, Some(egui::Key::ArrowDown), 0).1);
        let (picked, consumed, _) = frame(&mut bp, Some(egui::Key::Enter), 0);
        assert_eq!(picked, Some(2)); // typed choice, not a single forward step
        assert!(consumed && !settings_dropdown_open(&bp));
        assert_eq!(bp.focus.current, Some(source));

        frame(&mut bp, Some(egui::Key::Enter), 0);
        assert!(settings_dropdown_visible(&bp));
        let (pick, consumed, _) = frame(&mut bp, Some(egui::Key::Escape), 0);
        assert!(pick.is_none() && consumed && !settings_dropdown_open(&bp));
        assert_eq!(bp.focus.current, Some(source));

        frame(&mut bp, Some(egui::Key::Enter), 0);
        assert!(settings_dropdown_visible(&bp));
        let (pick, consumed, _) = frame(&mut bp, Some(egui::Key::Enter), 1);
        assert!(pick.is_none() && consumed && !settings_dropdown_open(&bp), "same names but updated identities cannot commit");
        assert_eq!(bp.focus.current, Some(source));
    }

    const THEME_NAV_ENTRY: &str = "appearance-open-themes";
    const THEME_NAV_CRUMB: &str = "subpage-breadcrumb";
    const THEME_DEFAULT: &str = "theme-default";
    const THEME_REFRESH: &str = "theme-reload";
    const INTERFACE_SKIN: &str = "appearance-interface-skin";

    fn virtual_storage_entry(path: &str, unique: u32, bytes: u64, shader: u64) -> StorageEntry {
        let path = PathBuf::from(path);
        let copies = vec![
            storage_details::CachedCopy { app_id: 42, name: "Same game title".into(), base_bytes: bytes,
                install_dir: path.join("steamapps/common/shared") },
            storage_details::CachedCopy { app_id: unique, name: format!("Only {unique}"), base_bytes: 7,
                install_dir: path.join("steamapps/common").join(unique.to_string()) },
        ];
        StorageEntry {
            path: path.clone(), free_bytes: Some(80), summary: local::ContentSummary {
                games: 2, game_bytes: bytes + 7, ..Default::default()
            },
            breakdown: Default::default(),
            per_game: std::collections::BTreeMap::from([(
                42, local::storage_breakdown::PerGameStorageBreakdown {
                    app_id: 42, shader_cache_bytes: shader, ..Default::default()
                },
            )]),
            cached_copies: copies, orphaned: Default::default(),
            mount_summary: hardware_info::StorageMountSummary {
                label: "Steam Library".into(), mount_point: path.display().to_string(),
                ..Default::default()
            },
            verified_removable_mount: None,
        }
    }

    fn virtual_storage_root(ctx: &egui::Context, receipt: Instant) -> (BigPicture, Vec<PathBuf>) {
        let mut bp = BigPicture::default();
        bp.open_settings_at(STORAGE, 0.0);
        apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(ctx);
        let entries = vec![
            virtual_storage_entry("/synthetic/internal/Steam", 100, 10, 2),
            virtual_storage_entry("/synthetic/sd/Steam", 200, 30, 5),
        ];
        let roots = entries.iter().map(|e| e.path.clone()).collect();
        bp.settings.storage_cache = Some((receipt, entries, 0));
        let scroll = bp.scroller("rows");
        scroll.pos = 32.0;
        scroll.target = 50.0;
        (bp, roots)
    }

    #[test]
    fn m5_storage_top_apps_host_both_skins_keep_one_app_global_manage_and_return() {
        for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
            let ctx = egui::Context::default();
            let now = Instant::now();
            let (mut bp, mut roots) = virtual_storage_root(&ctx, now);
            apply_live_skin_with_path(&ctx, &mut bp.settings, skin, None);
            bp.sync_skin_with_ctx(&ctx);
            // Settings-row scroll is separate from the app-global Manage page's own scroll.
            bp.scroller("rows").pos = 27.0;
            bp.scroller("rows").target = 66.0;
            let cached = &mut bp.settings.storage_cache.as_mut().unwrap().1;
            let duplicate = cached[0].cached_copies[0].clone();
            cached[0].cached_copies.push(duplicate);
            roots.reverse(); // presentation order is not a library or game selector
            let (_, entries) = usable_storage_cache(&bp.settings, &roots, now).unwrap();
            let models = storage_top_apps::project(entries);
            let app = models.iter().find(|app| app.app_id == 42).unwrap();
            assert_eq!(app.copy_count, 2);
            assert_eq!(app.base_bytes, 40);
            assert_eq!(app.shader_cache_bytes, 7);
            assert_eq!(app.measured_bytes(), 47); // old 17+37 gives 54, before exact duplicate
            let rows = settings_rows_for_skin(&bp, storage_top_app_rows(entries), skin.is_steam_game_mode());
            let mut matches = rows.into_iter().filter(|row| matches!(row,
                Row::Button { key, .. } if key == "storage-game-42"));
            let Some(Row::Button { key, label, act: Act::ManageStorageApp(target), .. }) = matches.next() else {
                panic!("missing actual, app-global Manage row");
            };
            assert!(matches.next().is_none(), "duplicate AppID must not share a Focus/Manage ID");
            assert_eq!(target, 42);
            assert!(label.contains(&ui::bytes(47)) && label.contains(t!("Manage")));
            assert!(!label.contains("/synthetic"), "rankings never pass a guessed disk to Manage");
            let id = Id::unique(("bp-set-row", STORAGE, key.as_str()));
            // Only the old Slot state is substituted in this Windows fixture.
            // The production row, event, Page stack and post-open boundary are shared.
            let previous_slot = std::cell::Cell::new(Some("previous SD copy"));
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 640.0));
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.current = Some(id);
                bp.focus.begin(ui, None, true);
                let row = Rect::from_min_size(pos2(220.0, 100.0), vec2(430.0, 64.0));
                assert!(bp.focus.item(ui, id, row, screen, Place::Bar).activated);
                assert!(open_storage_top_app_with(&mut bp, target, 1.0, |opened| {
                    assert_eq!(opened.page(), Page::GameManage(42));
                    assert_eq!(previous_slot.take(), Some("previous SD copy"));
                }));
            });
            output.textures_delta.clear();
            assert!(previous_slot.get().is_none());
            assert_eq!(bp.page(), Page::GameManage(42));
            assert!(bp.settings.storage_detail_parent.is_none());
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            assert!(!bp.slot.active(42), "don't enter with a preselected installation");
            bp.back(2.0);
            assert_eq!(bp.page(), Page::Settings);
            assert_eq!(bp.focus.current, Some(id));
            assert_eq!(bp.scroller("rows").pos, 27.0);
            assert_eq!(bp.scroller("rows").target, 66.0);

            if skin.is_steam_game_mode() {
                // The unrelated explicit per-library path is still its own
                // typed route. A lost/mismatched receipt must not redirect it.
                roots.reverse(); // Restore the example's visible drive order for this independent route.
                virtual_storage_pick_second(&ctx, &mut bp, &roots, now);
                assert!(storage_details_open(&bp));
                let picked = bp.settings.storage_detail_parent.as_ref().unwrap().selected.clone();
                assert!(storage_details_view(&bp.settings, &roots, now, &picked).is_some());
                assert!(storage_details_view(&bp.settings, &roots, now + Duration::from_secs(16), &picked).is_none());
                assert!(!open_storage_top_app(&mut bp, 42, 2.5), "a stale background row cannot replace library details");
                // No hidden app-global fallback on a stale library-details B.
                bp.back(3.0);
                assert_eq!(bp.page(), Page::Settings);
            }
        }
    }

    fn virtual_storage_rows(bp: &BigPicture, roots: &[PathBuf], now: Instant) -> Vec<Row> {
        usable_storage_cache(&bp.settings, roots, now).map(|(receipt, entries)| entries.iter()
            .map(|entry| storage_details_entry_row(receipt, entry, "Steam Library")).collect()).unwrap_or_default()
    }

    fn virtual_storage_pick_second(ctx: &egui::Context, bp: &mut BigPicture, roots: &[PathBuf], now: Instant) {
        let mut rows = virtual_storage_rows(bp, roots, now);
        assert_eq!(rows.len(), 2);
        let second = rows.pop().unwrap();
        let Row::Button { key, act: Act::EnterStorageDetails(token), .. } = second else {
            panic!("no actual per-library typed row");
        };
        assert_eq!(token.root(), roots[1].as_path());
        let root_id = Id::unique(("bp-set-row", STORAGE, key.as_str()));
        assert_eq!(root_id, storage_details::entry_id(&roots[1]));
        assert_ne!(root_id, storage_details::entry_id(&roots[0]));
        let view = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 640.0));
        let mut token = Some(token);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            bp.focus.current = Some(root_id);
            bp.focus.begin(ui, None, true);
            let first = Rect::from_min_size(pos2(180.0, 100.0), egui::vec2(400.0, 50.0));
            let second = first.translate(egui::vec2(0.0, 85.0));
            assert!(!bp.focus.item(ui, storage_details::entry_id(&roots[0]), first, view, Place::Bar).activated);
            assert!(bp.focus.item(ui, root_id, second, view, Place::Bar).activated);
            bp.settings.last_row_index = Some(5);
            assert!(enter_storage_details(bp, roots, now, token.take().unwrap()));
        });
        out.textures_delta.clear();
    }

    #[test]
    fn m5_storage_details_host_selects_actual_second_row_and_restores_b_focus_scroll() {
        let ctx = egui::Context::default();
        let now = Instant::now();
        let (mut bp, roots) = virtual_storage_root(&ctx, now);
        virtual_storage_pick_second(&ctx, &mut bp, &roots, now);
        let picked = bp.settings.storage_detail_parent.as_ref().unwrap().selected.clone();
        for reorder in [false, true] {
            let presented = if reorder { vec![roots[1].clone(), roots[0].clone()] } else { roots.clone() };
            if reorder { bp.settings.storage_cache.as_mut().unwrap().1.reverse(); }
            let (_, view) = storage_details_view(&bp.settings, &presented, now, &picked).unwrap();
            assert_eq!(view.library, roots[1].display().to_string());
            assert_eq!(view.games.iter().map(|g| (g.app_id, g.bytes)).collect::<Vec<_>>(), [(42, 35), (200, 7)]);
        }
        apply_storage_transition_focus(&mut bp);
        assert_eq!(bp.focus.current, Some(storage_details::back_id()));
        assert!(consume_active_settings_back(&mut bp));
        apply_storage_transition_focus(&mut bp);
        let real_rows = virtual_storage_rows(&bp, &roots, now);
        check_storage_return_row(&mut bp, &real_rows);
        assert_eq!(bp.focus.current, Some(storage_details::entry_id(&roots[1])));
        assert_eq!(bp.settings.last_row_index, Some(5));
        assert_eq!(bp.scroller("rows").pos, 32.0);
        assert_eq!(bp.scroller("rows").target, 50.0);
        assert_eq!(bp.page(), Page::Settings);
        bp.back(1.0);
        assert_ne!(bp.page(), Page::Settings);
    }

    #[test]
    fn m5_storage_details_host_replacement_removal_ambiguity_and_pending_do_not_retarget() {
        let ctx = egui::Context::default();
        let now = Instant::now();
        let (mut bp, roots) = virtual_storage_root(&ctx, now);
        virtual_storage_pick_second(&ctx, &mut bp, &roots, now);
        let selected = bp.settings.storage_detail_parent.as_ref().unwrap().selected.clone();
        assert!(storage_details_view(&bp.settings, &roots[..1], now, &selected).is_none());
        let duplicate = vec![roots[1].clone(), roots[1].clone()];
        assert!(storage_details_view(&bp.settings, &duplicate, now, &selected).is_none());
        assert!(storage_details_view(&bp.settings, &roots, now + Duration::from_secs(16), &selected).is_none());

        let (_tx, rx) = std::sync::mpsc::channel();
        bp.settings.storage_rx = Some(rx);
        assert!(storage_details_view(&bp.settings, &roots, now, &selected).is_none());
        bp.settings.storage_rx = None;
        let changed = now + Duration::from_secs(1);
        bp.settings.storage_cache.as_mut().unwrap().0 = changed;
        assert!(storage_details_view(&bp.settings, &roots, changed, &selected).is_none());

        // Paint the actual unavailable body with synthetic paths, not the
        // old/first game's data, and retain its real Back button.
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 640.0));
        apply_storage_transition_focus(&mut bp);
        let mut output = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                bp.focus.begin(ui, None, false);
                draw_cached_storage_details(&mut bp, ui, screen, 20.0, 1.0, &roots, changed);
            },
        );
        fn contains(shape: &egui::Shape, value: &str) -> bool {
            match shape {
                egui::Shape::Text(text) => text.galley.job.text.contains(value),
                egui::Shape::Vec(shapes) => shapes.iter().any(|shape| contains(shape, value)),
                _ => false,
            }
        }
        assert!(output.shapes.iter().any(|shape| contains(&shape.shape, t!("Unavailable"))));
        assert!(!output.shapes.iter().any(|shape| contains(&shape.shape, "Same game title")));
        output.textures_delta.clear();
        bp.back(2.0);
        apply_storage_transition_focus(&mut bp);
        check_storage_return_row(&mut bp, &[]);
        assert_eq!(bp.focus.current, Some(nav_id(STORAGE)));
        assert_eq!(bp.page(), Page::Settings);
    }

    #[test]
    fn m5_storage_details_host_real_breadcrumb_pointer_does_not_write_or_leave_storage() {
        let ctx = egui::Context::default();
        let now = Instant::now();
        let (mut bp, roots) = virtual_storage_root(&ctx, now);
        virtual_storage_pick_second(&ctx, &mut bp, &roots, now);
        apply_storage_transition_focus(&mut bp);
        let view = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 640.0));
        let mut draw = |events| {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(view), events, ..Default::default() },
                |ui| {
                    bp.focus.begin(ui, None, false);
                    draw_cached_storage_details(&mut bp, ui, view, 20.0, 1.0, &roots, now);
                },
            );
            out.textures_delta.clear();
        };
        draw(vec![]);
        let pos = ctx.read_response(storage_details::back_id()).expect("actual breadcrumb rect").rect.center();
        let event = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE };
        draw(vec![egui::Event::PointerMoved(pos), event(true)]);
        draw(vec![event(false)]);
        assert!(!storage_details_open(&bp));
        assert_eq!(bp.page(), Page::Settings);
        assert!(bp.settings.storage_rx.is_none() && bp.settings.eject_confirm.is_none());
        assert!(!bp.settings.storage_prefs_loaded);
        assert!(bp.settings.storage_prefs.default_library_path.is_none());
        apply_storage_transition_focus(&mut bp);
        assert_eq!(bp.focus.current, Some(storage_details::entry_id(&roots[1])));
    }


    fn virtual_bluetooth_overview_root(ctx: &egui::Context) -> BigPicture {
        let mut bp = BigPicture::default();
        bp.open_settings_at(BLUETOOTH, 0.0);
        apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(ctx);
        bp.settings.last_row_index = Some(0);
        let rows = bp.scroller("rows");
        rows.pos = 25.0;
        rows.target = 57.0;
        bp
    }

    fn virtual_bluetooth_overview_enter(ctx: &egui::Context, bp: &mut BigPicture) {
        let rows = settings_rows_for_skin(bp, vec![Row::Button {
            key: "bt-scan".into(), icon: icons::SEARCH, label: "Synthetic legacy scan".into(),
            danger: false, checked: false, act: act(|_, _, _| panic!("root Bluetooth action invoked")),
        }], true);
        let [Row::Button { key, act: Act::EnterBluetoothOverview, .. },
             Row::Button { key: old, act: Act::Effect(_), .. }] = rows.as_slice() else {
            panic!("missing real overview row or original root action");
        };
        assert_eq!(old, "bt-scan");
        let entry = Id::unique(("bp-set-row", BLUETOOTH, key.as_str()));
        assert_eq!(entry, bluetooth_overview::entry_id());
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(820.0, 680.0));
        let mut output = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                bp.focus.current = Some(entry);
                bp.focus.begin(ui, None, true);
                let row = Rect::from_min_size(pos2(220.0, 90.0), vec2(420.0, 64.0));
                assert!(bp.focus.item(ui, entry, row, screen, Place::Bar).activated);
                assert!(enter_bluetooth_overview(bp));
            },
        );
        output.textures_delta.clear();
        assert!(bp.settings.bluetooth_overview_parent.is_some());
        assert_eq!(bp.page(), Page::Settings);
    }

    #[test]
    fn m5_bluetooth_overview_host_a_enters_and_one_b_restores_exact_root_state() {
        let ctx = egui::Context::default();
        let mut bp = virtual_bluetooth_overview_root(&ctx);
        virtual_bluetooth_overview_enter(&ctx, &mut bp);
        assert!(!enter_bluetooth_overview(&mut bp));
        apply_bluetooth_transition_focus(&mut bp);
        assert_eq!(bp.focus.current, Some(bluetooth_overview::back_id()));
        assert!(consume_active_settings_back(&mut bp));
        assert_eq!(bp.page(), Page::Settings);
        apply_bluetooth_transition_focus(&mut bp);
        assert_eq!(bp.focus.current, Some(bluetooth_overview::entry_id()));
        assert_eq!(bp.settings.last_row_index, Some(0));
        assert_eq!(bp.settings.rows_paused, Some(bluetooth_overview::entry_id()));
        assert_eq!(bp.scroller("rows").pos, 25.0);
        assert_eq!(bp.scroller("rows").target, 57.0);
        assert!(!consume_active_settings_back(&mut bp));
        bp.back(1.0);
        assert_ne!(bp.page(), Page::Settings);

        let mut bp = virtual_bluetooth_overview_root(&ctx);
        virtual_bluetooth_overview_enter(&ctx, &mut bp);
        bp.back(2.0); // direct/footer Back routes through the same layer
        assert_eq!(bp.page(), Page::Settings);
        assert!(bp.settings.bluetooth_overview_parent.is_none());
        apply_bluetooth_transition_focus(&mut bp);
        assert_eq!(bp.focus.current, Some(bluetooth_overview::entry_id()));

        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::AuroraDefault, None);
        bp.sync_skin_with_ctx(&ctx);
        assert!(settings_rows_for_skin(&bp, Vec::new(), false).is_empty());
        assert!(!enter_bluetooth_overview(&mut bp));
    }

    #[test]
    fn m5_bluetooth_overview_host_painter_does_not_consume_worker_or_invent_observations() {
        let ctx = egui::Context::default();
        let mut bp = virtual_bluetooth_overview_root(&ctx);
        virtual_bluetooth_overview_enter(&ctx, &mut bp);
        apply_bluetooth_transition_focus(&mut bp);

        let now = Instant::now();
        let sample = BluetoothProbeSnapshot {
            adapter: bluez_manager::BluetoothAdapterState { powered: true, ..Default::default() },
            available: true,
            devices: vec![bluez_manager::BluetoothDeviceInfo {
                mac: "02:00:00:00:00:11".into(), name: "Synthetic hidden Bluetooth identity".into(),
                paired: true, connected: true, rssi: Some(-47), battery_pct: Some(99),
            }],
            ..Default::default()
        };
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(BluetoothProbeSnapshot::default()).unwrap();
        bp.settings.bt_cache = Some((now, sample));
        assert_eq!(bluetooth_overview::project(bluetooth_overview_cache(&bp.settings, now), now).paired, Some(1));
        let aged = now + Duration::from_secs(7);
        assert_eq!(bluetooth_overview::project(bluetooth_overview_cache(&bp.settings, aged), aged).paired, None);
        // This session has no worker; only the inert scan-window flag is set.
        bp.settings.bt_scan = Some(bluez_manager::BluetoothScanSession::new_default());
        assert!(bluetooth_overview_cache(&bp.settings, now).is_none());
        bp.settings.bt_scan = None;
        bp.settings.bt_rx = Some(rx);
        assert!(bluetooth_overview_cache(&bp.settings, now).is_none());

        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(820.0, 680.0));
        let mut output = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                bp.focus.begin(ui, None, false);
                assert!(show_bluetooth_overview(&mut bp, ui, screen, 20.0, 1.0, now));
            },
        );
        fn has_text(shape: &egui::Shape, value: &str) -> bool {
            match shape {
                egui::Shape::Text(text) => text.galley.job.text.contains(value),
                egui::Shape::Vec(shapes) => shapes.iter().any(|shape| has_text(shape, value)),
                _ => false,
            }
        }
        assert!(output.shapes.iter().any(|shape| has_text(&shape.shape, t!("Bluetooth devices"))));
        assert!(output.shapes.iter().any(|shape| has_text(&shape.shape, t!("Unknown"))));
        assert!(!output.shapes.iter().any(|shape| has_text(&shape.shape, "02:00:00:00:00:11")
            || has_text(&shape.shape, "Synthetic hidden Bluetooth identity")));
        output.textures_delta.clear();
        assert_eq!(bp.settings.bt_cache.as_ref().unwrap().0, now);
        assert!(bp.settings.bt_scan.is_none());
        assert!(!bp.settings.bt_rx.as_ref().unwrap().try_recv().unwrap().available);

        let back_pos = ctx.read_response(bluetooth_overview::back_id()).expect("real Back rect").rect.center();
        for pressed in [true, false] {
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen),
                events: vec![egui::Event::PointerMoved(back_pos), egui::Event::PointerButton {
                    pos: back_pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, None, false);
                assert!(show_bluetooth_overview(&mut bp, ui, screen, 20.0, 1.0, now));
            });
            output.textures_delta.clear();
        }
        assert!(bp.settings.bluetooth_overview_parent.is_none());
        apply_bluetooth_transition_focus(&mut bp);
        assert_eq!(bp.focus.current, Some(bluetooth_overview::entry_id()));
        assert_eq!(bp.page(), Page::Settings);
    }

    fn legacy_default_details_value_for_test(detail: &net_diag::WifiConnectionDetail) -> String {

                    let mut parts = Vec::new();
                    if !detail.ssid.is_empty() {
                        parts.push(detail.ssid.clone());
                    }
                    if !detail.ip4_address.is_empty() {
                        parts.push(format!("IP {}", detail.ip4_address));
                    }
                    if !detail.gateway.is_empty() {
                        parts.push(format!("GW {}", detail.gateway));
                    }
                    if !detail.dns.is_empty() {
                        parts.push(format!("DNS {}", detail.dns.join(", ")));
                    }

        parts.join(" · ")
    }



    fn virtual_default_legacy_wifi() -> net_diag::WifiConnectionDetail {
        net_diag::parse_nmcli_device_detail(concat!(
            "GENERAL.DEVICE:wlan-fixture\n", "GENERAL.TYPE:wifi\n",
            "GENERAL.STATE:100 (connected)\n", "GENERAL.CONNECTION:Old Saved Profile\n",
            "IP4.ADDRESS[1]:192.0.2.17/24\n", "IP4.GATEWAY:192.0.2.1\n",
            "IP4.DNS[1]:192.0.2.53\n",
        )).expect("real legacy NetworkManager device-show parser")
    }

    fn network_info_pair(rows: [Row; 2]) -> (String, String) {
        let [Row::Info { label: wifi, value: status }, Row::Info { label: details, value }] = rows else {
            panic!("the real Default root emits two distinctly scoped information rows");
        };
        assert_eq!(wifi, t!("Wi-Fi"));
        assert_eq!(details, t!("Network details"));
        (status, value)
    }

    #[test]
    fn aurora_default_network_host_legacy_false_profile_and_routes_do_not_enter_default_root() {
        use default_network_details::{CachedRoutes, Wifi};
        let report = virtual_default_legacy_wifi();
        let erroneous = legacy_default_details_value_for_test(&report);
        assert!(erroneous.contains("Old Saved Profile") && erroneous.contains("192.0.2.17/24"));
        assert!(erroneous.contains("GW 192.0.2.1") && erroneous.contains("DNS 192.0.2.53"));

        // Actual healthy published AP evidence has a different broadcast name.
        let (status, details) = network_info_pair(aurora_default_wifi_rows(
            Wifi::Connected, Some("Broadcast Fixture"), Some(81), false, None,
            Some(CachedRoutes { association: None, detail: &report }),
        ));
        let unknown = t!("Unknown");
        assert_eq!(status, format!("{} · Broadcast Fixture (81%)", t!("Connected")));
        assert_eq!(details, format!("Broadcast Fixture · IP {unknown} · GW {unknown} · DNS {unknown}"));
        assert!(!details.contains("Old Saved Profile") && !details.contains("192.0.2."));
        // These are the exact None/None operands used in today's root, without any raw worker details.
        assert_eq!((status, details), network_info_pair(aurora_default_wifi_rows(
            Wifi::Connected, Some("Broadcast Fixture"), Some(81), false, None, None,
        )));

        let (status, details) = network_info_pair(aurora_default_wifi_rows(
            Wifi::Connected, None, Some(81), false, None,
            Some(CachedRoutes { association: None, detail: &report }),
        ));
        assert_eq!(status, t!("Connected"));
        assert!(details.starts_with(&format!("SSID {unknown} · ")));
    }

    #[test]
    fn aurora_default_network_host_four_receipt_cases_fail_closed_at_the_actual_information_rows() {
        use default_network_details::{Association, CachedRoutes, Wifi};
        let report = virtual_default_legacy_wifi();
        let active = Association { device: "wlan-fixture", generation: 12 };
        let expected_unknown = t!("Unknown");
        let observed = Some("Same Broadcast");
        for provenance in [
            None,
            Some(Association { generation: 11, ..active }),
            Some(Association { device: "different-adapter", ..active }),
        ] {
            let (status, detail) = network_info_pair(aurora_default_wifi_rows(
                Wifi::Connected, observed, Some(91), false, Some(active),
                Some(CachedRoutes { association: provenance, detail: &report }),
            ));
            assert!(status.contains("Same Broadcast"));
            assert!(!detail.contains("192.0.2."));
            assert_eq!(detail, format!("Same Broadcast · IP {expected_unknown} · GW {expected_unknown} · DNS {expected_unknown}"));
        }
        let from_other_device = Association { device: "different-adapter", ..active };
        let (_, detail) = network_info_pair(aurora_default_wifi_rows(
            Wifi::Connected, observed, Some(91), false, Some(from_other_device),
            Some(CachedRoutes { association: Some(from_other_device), detail: &report }),
        ));
        assert!(!detail.contains("192.0.2."), "same receipt typed to wrong worker device still rejects");

        let (_, detail) = network_info_pair(aurora_default_wifi_rows(
            Wifi::Connected, observed, Some(91), false, Some(active),
            Some(CachedRoutes { association: Some(active), detail: &report }),
        ));
        assert_eq!(detail, "Same Broadcast · IP 192.0.2.17/24 · GW 192.0.2.1 · DNS 192.0.2.53");

        for (link, unsettled, expected_status) in [
            (Wifi::Disconnected, false, t!("Disconnected")),
            (Wifi::Connected, true, t!("Unknown")),
            (Wifi::Connecting, false, t!("Connecting…")),
            (Wifi::Unavailable, false, t!("Adapter unavailable")),
            (Wifi::Blocked, false, t!("Off")),
            (Wifi::Unknown, false, t!("Unknown")),
        ] {
            let (status, details) = network_info_pair(aurora_default_wifi_rows(
                link, observed, Some(91), unsettled, Some(active),
                Some(CachedRoutes { association: Some(active), detail: &report }),
            ));
            assert_eq!(status, expected_status);
            assert_eq!(details, expected_unknown);
            assert!(!status.contains("Same Broadcast") && !status.contains("91%"));
        }
    }

    #[test]
    fn aurora_default_network_host_steam_status_and_incidents_are_independent() {
        use default_network_details::Wifi;
        for link in [Wifi::Disconnected, Wifi::Unavailable, Wifi::Unknown] {
            let (_, details) = network_info_pair(aurora_default_wifi_rows(link, None, None, false, None, None));
            assert_eq!(details, t!("Unknown"));
            let Row::Info { label, value } = internet_account_row(true) else { panic!("missing live Steam status row") };
            assert_eq!(label, t!("Internet"));
            assert_ne!(value, t!("Offline mode"), "wireless absence is not Steam offline");
        }
        let Row::Info { label, value } = internet_account_row(false) else { panic!("missing offline row") };
        assert_eq!(label, t!("Internet"));
        assert_eq!(value, t!("Offline mode"));

        let Some(Row::Info { label, value }) = internet_wifi_notice(true, Some("Fixture error containing colon: 42")) else {
            panic!("existing SSH guard has priority");
        };
        assert_eq!(label, t!("SSH safety guard"));
        assert_eq!(value, t!("Wi-Fi changes blocked while SSH is active"));
        let Some(Row::Info { label, value }) = internet_wifi_notice(false, Some("Fixture error containing colon: 42")) else {
            panic!("the worker diagnostic must not be changed by display trust");
        };
        assert_eq!(label, t!("Wi-Fi status"));
        assert_eq!(value, "Fixture error containing colon: 42");
        assert!(internet_wifi_notice(false, None).is_none());
    }

    fn virtual_network_root(ctx: &egui::Context) -> BigPicture {
        let mut bp = BigPicture::default();
        bp.open_settings_at(INTERNET, 0.0);
        apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(ctx);
        let rows = bp.scroller("rows");
        rows.pos = 31.0;
        rows.target = 48.0;
        bp.settings.last_row_index = Some(0);
        bp
    }

    fn virtual_network_enter(ctx: &egui::Context, bp: &mut BigPicture) {
        let projected = settings_rows_for_skin(bp, Vec::new(), true);
        let Some(Row::Button { key, act: Act::EnterNetworkDetails, .. }) = projected.first() else {
            panic!("missing actual Internet root action");
        };
        assert_eq!(key, network_details::ENTRY_KEY);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 640.0));
        let mut output = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                bp.focus.current = Some(network_details::entry_id());
                bp.focus.begin(ui, None, true);
                let row = Rect::from_min_size(pos2(220.0, 100.0), egui::vec2(380.0, 64.0));
                let action = bp.focus.item(ui, network_details::entry_id(), row, screen, Place::Bar);
                assert!(action.activated);
                assert!(enter_network_details(bp));
            },
        );
        output.textures_delta.clear();
        assert!(network_details_open(bp));
        assert_eq!(bp.page(), Page::Settings);
    }

    #[test]
    fn m5_network_details_host_back_consumes_one_active_layer_and_restores_original_targets() {
        let ctx = egui::Context::default();
        let mut bp = virtual_network_root(&ctx);
        virtual_network_enter(&ctx, &mut bp);
        apply_network_transition_focus(&mut bp);
        assert_eq!(bp.focus.current, Some(network_details::back_id()));
        assert!(consume_active_settings_back(&mut bp));
        apply_network_transition_focus(&mut bp);
        assert_eq!(bp.focus.current, Some(network_details::entry_id()));
        assert_eq!(bp.settings.last_row_index, Some(0));
        assert_eq!(bp.scroller("rows").pos, 31.0);
        assert_eq!(bp.scroller("rows").target, 48.0);
        assert_eq!(bp.page(), Page::Settings);
        assert!(!network_details_open(&bp));
        bp.back(1.0);
        assert_ne!(bp.page(), Page::Settings);

        // Independent direct footer/programmatic Back goes to the same owner.
        let mut bp = virtual_network_root(&ctx);
        virtual_network_enter(&ctx, &mut bp);
        bp.back(2.0);
        assert_eq!(bp.page(), Page::Settings);
        assert!(!network_details_open(&bp));
    }

    #[test]
    fn m5_network_details_host_draws_breadcrumb_routes_only_back_and_never_builds_old_rows() {
        let ctx = egui::Context::default();
        let mut bp = virtual_network_root(&ctx);
        virtual_network_enter(&ctx, &mut bp);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 640.0));
        let fake_dns = vec!["192.0.2.53".to_string()];
        let snapshot = network_details::CachedNetwork {
            link: network_details::Link::Disconnected,
            status_label: None,
            observed_ssid: Some("Synthetic stale Wi-Fi"),
            cache_active_ssid: Some("Synthetic stale Wi-Fi"),
            cache_unsettled: false,
            address_receipt_current: false,
            addresses: Some(network_details::CachedAddresses {
                ipv4: "192.0.2.8", gateway: "192.0.2.1", dns: &fake_dns,
            }),
            clock_status: None,
        };
        apply_network_transition_focus(&mut bp);
        let mut output = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                bp.focus.begin(ui, None, true);
                draw_cached_network_details(&mut bp, ui, screen, 20.0, 1.0, &snapshot);
            },
        );
        fn contains(shape: &egui::Shape, value: &str) -> bool {
            match shape {
                egui::Shape::Text(text) => text.galley.job.text.contains(value),
                egui::Shape::Vec(shapes) => shapes.iter().any(|shape| contains(shape, value)),
                _ => false,
            }
        }
        assert!(!output.shapes.iter().any(|shape| contains(&shape.shape, "192.0.2.")));
        output.textures_delta.clear();
        assert!(!network_details_open(&bp));
        assert_eq!(bp.page(), Page::Settings);
        apply_network_transition_focus(&mut bp);
        assert_eq!(bp.focus.current, Some(network_details::entry_id()));
        assert_eq!(bp.scroller("rows").target, 48.0);
        assert!(bp.settings.clock_rx.is_none() && bp.settings.clock_probe.is_none());
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        assert!(!bp.settings.wifi_scanned_once);

        // Default keeps every original root row, without the Steam-only entry.
        assert!(settings_rows_for_skin(&bp, Vec::new(), false).is_empty());
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::AuroraDefault, None);
        bp.sync_skin_with_ctx(&ctx);
        assert!(!enter_network_details(&mut bp));
    }


    fn virtual_position_host(ctx: &egui::Context, mode: OskPositionMode) -> BigPicture {
        let mut bp = BigPicture::default();
        bp.open_settings_at(KEYBOARD, 0.0);
        apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(ctx);
        bp.settings.osk_prefs_loaded = true; // Never read the user's actual preference file.
        set_osk_position(&mut bp.settings, ctx, mode, |_| {});
        let scroll = bp.scroller("rows");
        scroll.pos = 27.0;
        scroll.target = 53.0;
        bp
    }

    fn virtual_position_open(ctx: &egui::Context, bp: &mut BigPicture) {
        let Row::Choice { key, .. } = osk_position_row(&bp.settings.osk_prefs, i18n::language()) else {
            panic!("real Keyboard position row missing");
        };
        let rect = Rect::from_min_size(pos2(260.0, 130.0), vec2(450.0, 56.0));
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 740.0));
        let id = Id::unique(("bp-set-row", KEYBOARD, key.as_str()));
        assert_eq!(id, osk_position_dropdown::root_focus_id());
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.current = Some(id);
            bp.focus.begin(ui, None, true);
            let hit = bp.focus.item(ui, id, rect, screen, Place::Bar);
            assert!(try_open_osk_position_row(bp, ctx, &key, rect.intersect(screen).is_positive(), hit.activated));
        });
        out.textures_delta.clear();
        assert!(bp.settings.osk_position_dropdown.is_open());
    }

    fn virtual_position_frame(
        ctx: &egui::Context, bp: &mut BigPicture, mut presses: Vec<(super::super::Press, bool)>,
        events: Vec<egui::Event>, writes: &mut Vec<OskPositionMode>,
    ) {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 740.0));
        let mut out = ctx.run_ui(egui::RawInput { events, screen_rect: Some(screen), ..Default::default() }, |ui| {
            let frame = capture_skin_dropdown(bp, ctx, &mut presses, true, true);
            assert!(presses.is_empty());
            resolve_osk_position_dropdown(bp, ui, screen, 1.0, &frame, |prefs| writes.push(prefs.position));
        });
        out.textures_delta.clear();
    }

    fn virtual_position_select(
        ctx: &egui::Context, bp: &mut BigPicture, target: OskPositionMode,
        writes: &mut Vec<OskPositionMode>,
    ) {
        use super::super::Press;
        virtual_position_open(ctx, bp);
        virtual_position_frame(ctx, bp, vec![], vec![], writes);
        let index = OskPositionMode::ALL.iter().position(|&mode| mode == target).unwrap();
        let pos = ctx.read_response(Id::unique(("sp-dropdown-opt", t!("Keyboard position"), index)))
            .expect("real option response").rect.center();
        let pointer = |pressed| vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                pressed, modifiers: egui::Modifiers::NONE },
        ];
        let before = writes.len();
        virtual_position_frame(ctx, bp, vec![(Press::A, false)], pointer(true), writes);
        assert_eq!(writes.len(), before, "pointer press is not confirmation");
        virtual_position_frame(ctx, bp, vec![(Press::A, false), (Press::A, false)], pointer(false), writes);
        assert_eq!(writes.len(), before + 1, "one pointer release plus A writes only once");
        assert_eq!(writes.last(), Some(&target));
        assert_eq!(bp.settings.osk_prefs.position, target);
        assert!(!bp.settings.osk_position_dropdown.is_open());
        assert_eq!(bp.focus.current, Some(osk_position_dropdown::root_focus_id()));
        assert_eq!(bp.scroller("rows").pos, 27.0);
        assert_eq!(bp.scroller("rows").target, 53.0);
    }

    fn virtual_next_osk_caps(ctx: &egui::Context, field_y: Option<f32>, override_y: Option<f32>) -> (Rect, Rect) {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0));
        let field = |y| Rect::from_min_size(pos2(160.0, y), vec2(320.0, 32.0));
        let mut osk = super::super::osk::OskState::default();
        osk.instant_menus = true;
        osk.hover_haptics = false;
        osk.nav_sounds = false;
        osk.field_rect = field_y.map(field);
        osk.avoid_rect = override_y.map(field);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let actions = super::super::osk::draw_overlay(
                &mut osk, ui, &ui::Theme::default(), 0.85, screen, 2.0,
                "Search", super::super::osk::OskInput::default(),
            );
            assert!(actions.is_empty(), "no input is delivered to the virtual field");
        });
        out.textures_delta.clear();
        let caps = osk.rendered_key_bounds().expect("real OSK registered keycaps");
        assert!(caps.is_positive() && screen.contains_rect(caps));
        (caps, screen)
    }

    #[test]
    fn m5_osk_position_host_direct_choice_sets_next_real_osk_top_bottom_and_auto_avoid() {
        let ctx = egui::Context::default();
        let mut bp = virtual_position_host(&ctx, OskPositionMode::AutoAvoidFocus);
        let mut writes = Vec::new();
        virtual_position_select(&ctx, &mut bp, OskPositionMode::DockTop, &mut writes);
        // Auto to Top is two indices, unlike the one-step legacy Choice.
        let (top, screen) = virtual_next_osk_caps(&ctx, Some(88.0), None);
        assert!(top.bottom() < screen.center().y, "actual top keycaps: {top:?}");
        // Explicit floating keyboard avoidance still overrides a dock preference.
        let (forced_bottom, _) = virtual_next_osk_caps(&ctx, Some(650.0), Some(88.0));
        assert!(forced_bottom.top() > screen.center().y);

        virtual_position_select(&ctx, &mut bp, OskPositionMode::DockBottom, &mut writes);
        let (bottom, _) = virtual_next_osk_caps(&ctx, Some(650.0), None);
        assert!(bottom.top() > screen.center().y, "actual bottom keycaps: {bottom:?}");

        virtual_position_select(&ctx, &mut bp, OskPositionMode::AutoAvoidFocus, &mut writes);
        let (away_from_bottom, _) = virtual_next_osk_caps(&ctx, Some(650.0), None);
        let (away_from_top, _) = virtual_next_osk_caps(&ctx, Some(88.0), None);
        assert!(away_from_bottom.bottom() < screen.center().y);
        assert!(away_from_top.top() > screen.center().y);
        assert_eq!(writes, [OskPositionMode::DockTop, OskPositionMode::DockBottom, OskPositionMode::AutoAvoidFocus]);
    }

    #[test]
    fn m5_osk_position_host_back_escape_stale_and_default_never_commit_from_dropdown() {
        use super::super::Press;
        let ctx = egui::Context::default();
        let mut bp = virtual_position_host(&ctx, OskPositionMode::DockBottom);
        let mut writes = Vec::new();

        virtual_position_open(&ctx, &mut bp);
        virtual_position_frame(&ctx, &mut bp, vec![(Press::A, false), (Press::B, false), (Press::B, false)], vec![], &mut writes);
        assert_eq!(bp.page(), Page::Settings);
        assert!(!settings_dropdown_open(&bp));
        assert_eq!(bp.focus.current, Some(osk_position_dropdown::root_focus_id()));

        virtual_position_open(&ctx, &mut bp);
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            bp.back(1.0);
            assert!(!try_open_osk_position_row(&mut bp, &ctx, osk_position_dropdown::ROW_KEY, true, true));
            let mut old_input = vec![(Press::A, false), (Press::B, false)];
            assert!(capture_skin_dropdown(&mut bp, &ctx, &mut old_input, true, true).blocks_background);
            assert!(old_input.is_empty());
        });
        out.textures_delta.clear();
        assert_eq!(bp.page(), Page::Settings);
        assert!(!settings_dropdown_open(&bp));

        virtual_position_open(&ctx, &mut bp);
        let escape = egui::Event::Key {
            key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        virtual_position_frame(&ctx, &mut bp, vec![(Press::A, false)], vec![escape], &mut writes);
        assert!(!settings_dropdown_open(&bp));
        assert_eq!(bp.settings.osk_prefs.position, OskPositionMode::DockBottom);

        virtual_position_open(&ctx, &mut bp);
        set_osk_position(&mut bp.settings, &ctx, OskPositionMode::DockTop, |_| {});
        virtual_position_frame(&ctx, &mut bp, vec![(Press::A, false)], vec![], &mut writes);
        assert_eq!(bp.settings.osk_prefs.position, OskPositionMode::DockTop);
        assert!(!settings_dropdown_open(&bp));
        assert!(writes.is_empty(), "cancel and stale previews never reach persistence");
        assert_eq!(bp.scroller("rows").target, 53.0);

        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::AuroraDefault, None);
        bp.sync_skin_with_ctx(&ctx);
        assert!(!try_open_osk_position_row(&mut bp, &ctx, osk_position_dropdown::ROW_KEY, true, true));
        assert!(matches!(osk_position_row(&bp.settings.osk_prefs, i18n::language()), Row::Choice { at_end: true, .. }));
        assert_eq!(step_osk_position(OskPositionMode::AutoAvoidFocus, 2), OskPositionMode::DockBottom);
        assert_eq!(step_osk_position(OskPositionMode::DockTop, -1), OskPositionMode::DockBottom);
    }

    fn virtual_osk_theme_open(ctx: &egui::Context, bp: &mut BigPicture) {
        let Row::Choice { key, .. } = osk_theme_row(&bp.settings.osk_prefs, i18n::language()) else {
            panic!("real Keyboard theme row missing");
        };
        let rect = Rect::from_min_size(pos2(260.0, 130.0), vec2(450.0, 56.0));
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 740.0));
        let id = osk_position_dropdown::theme_root_focus_id();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.current = Some(id);
            bp.focus.begin(ui, None, true);
            let hit = bp.focus.item(ui, id, rect, screen, Place::Bar);
            assert!(try_open_osk_theme_row(bp, ctx, &key, rect.intersect(screen).is_positive(), hit.activated));
            assert!(!try_open_osk_position_row(bp, ctx, osk_position_dropdown::ROW_KEY, true, true));
        });
        out.textures_delta.clear();
        assert!(bp.settings.osk_theme_dropdown.is_open());
    }

    fn virtual_osk_theme_frame(
        ctx: &egui::Context, bp: &mut BigPicture, mut presses: Vec<(super::super::Press, bool)>,
        events: Vec<egui::Event>, focused: bool, writes: &mut Vec<OskThemePreset>,
    ) {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 740.0));
        let mut out = ctx.run_ui(egui::RawInput { events, focused, screen_rect: Some(screen), ..Default::default() }, |ui| {
            let frame = capture_skin_dropdown(bp, ctx, &mut presses, true, focused);
            assert!(frame.blocks_background && presses.is_empty());
            resolve_osk_theme_dropdown(bp, ui, screen, 1.0, &frame, |prefs| writes.push(prefs.theme));
        });
        out.textures_delta.clear();
    }

    #[test]
    fn m5_osk_theme_host_selects_once_and_paints_next_real_keycap() {
        use super::super::{Press, steam_skin_osk::OskSkinColors};
        use osk_position_dropdown::tests::{next_painted_q, warm_keyboard_area_once};
        let ctx = egui::Context::default();
        let mut bp = virtual_position_host(&ctx, OskPositionMode::DockTop);
        let from = OskThemePreset::SteamDeckDefault;
        let theme = OskThemePreset::HighContrast;
        set_osk_theme(&mut bp.settings, &ctx, from, |_| {});
        assert_ne!(step_osk_theme(from, 2), theme, "old arrow is still one step");
        warm_keyboard_area_once(&ctx, from);
        assert_eq!(next_painted_q(&ctx, from), OskSkinColors::for_preset(from).key_idle);
        virtual_osk_theme_open(&ctx, &mut bp);
        let mut writes = Vec::new();
        virtual_osk_theme_frame(&ctx, &mut bp, vec![], vec![], true, &mut writes);
        let index = OskThemePreset::ALL.iter().position(|&p| p == theme).unwrap();
        let pos = ctx.read_response(Id::unique(("sp-dropdown-opt", t!("Keyboard theme"), index)))
            .expect("real theme option response").rect.center();
        let pointer = |pressed| vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                pressed, modifiers: egui::Modifiers::NONE },
        ];
        virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::A, false)], pointer(true), true, &mut writes);
        assert!(writes.is_empty(), "opening pointer press never writes");
        virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::A, false), (Press::A, false)], pointer(false), true, &mut writes);
        assert_eq!(writes, [theme]);
        assert_eq!(bp.settings.osk_prefs.position, OskPositionMode::DockTop);
        assert_eq!(bp.focus.current, Some(osk_position_dropdown::theme_root_focus_id()));
        assert!(!settings_dropdown_open(&bp));
        assert_eq!(bp.scroller("rows").pos, 27.0);
        assert_eq!(bp.scroller("rows").target, 53.0);
        // The setter's own published context, not a test-supplied theme, drives OSK.
        assert_eq!(next_painted_q(&ctx, theme), OskSkinColors::for_preset(theme).key_idle);
    }

    #[test]
    fn m5_osk_theme_aurora_default_search_caps_follow_preset_and_restore_original() {
        use super::super::steam_skin_osk::OskSkinColors;
        use osk_position_dropdown::tests::{next_painted_q, warm_keyboard_area_once};
        let ctx = egui::Context::default();
        let mut bp = virtual_position_host(&ctx, OskPositionMode::DockBottom);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::AuroraDefault, None);
        bp.sync_skin_with_ctx(&ctx);
        assert_eq!(current_active_skin(&ctx, &mut bp.settings), ActiveSkin::AuroraDefault);

        let from = OskThemePreset::SteamDeckDefault;
        let mut writes = Vec::new();
        set_osk_theme(&mut bp.settings, &ctx, from, |_| {});
        warm_keyboard_area_once(&ctx, from);
        let original_fill = next_painted_q(&ctx, from);
        let original_theme = ui::Theme::default();
        assert_eq!(
            original_fill,
            ui::widgets::mix(original_theme.raised, egui::Color32::from_rgb(36, 44, 58), 0.55),
            "the factory preset keeps the pre-existing AuroraDefault cap"
        );
        let q = Id::unique(("bp-osk-k", 1usize, 1usize));
        let original_rect = ctx.read_response(q).expect("visible search Q cap").rect;
        assert!(original_rect.center().y > 400.0, "bottom dock");
        for (delta, expected) in [
            (1, OskThemePreset::NightShift),
            (1, OskThemePreset::HighContrast),
            (-1, OskThemePreset::NightShift),
            (-1, from),
        ] {
            let target = step_osk_theme(bp.settings.osk_prefs.theme, delta);
            assert_eq!(target, expected);
            set_osk_theme(&mut bp.settings, &ctx, target, |prefs| writes.push(prefs.theme));
            let fill = next_painted_q(&ctx, target);
            if target == from {
                assert_eq!(fill, original_fill, "restore the exact original Aurora cap");
            } else {
                assert_eq!(fill, OskSkinColors::for_preset(target).key_idle);
                assert_ne!(fill, original_fill);
            }
            assert_eq!(ctx.read_response(q).expect("visible search Q cap").rect, original_rect);
            assert_eq!(current_active_skin(&ctx, &mut bp.settings), ActiveSkin::AuroraDefault);
            assert_eq!(bp.settings.osk_prefs.position, OskPositionMode::DockBottom);
        }
        assert_eq!(writes, [OskThemePreset::NightShift, OskThemePreset::HighContrast, OskThemePreset::NightShift, from]);
    }

    #[test]
    fn m5_osk_theme_host_cancel_focus_stale_and_default_keep_original_route() {
        use super::super::Press;
        let ctx = egui::Context::default();
        let mut bp = virtual_position_host(&ctx, OskPositionMode::DockBottom);
        let original = bp.settings.osk_prefs.theme;
        let mut writes = Vec::new();
        virtual_osk_theme_open(&ctx, &mut bp);
        virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::A, false), (Press::B, false)], vec![], true, &mut writes);
        assert!(matches!(bp.page(), Page::Settings));
        assert_eq!(bp.focus.current, Some(osk_position_dropdown::theme_root_focus_id()));
        assert!(!settings_dropdown_open(&bp));

        virtual_osk_theme_open(&ctx, &mut bp);
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            bp.back(1.0);
            assert!(!try_open_osk_theme_row(&mut bp, &ctx, osk_position_dropdown::THEME_ROW_KEY, true, true));
            assert!(!try_open_osk_position_row(&mut bp, &ctx, osk_position_dropdown::ROW_KEY, true, true));
            let mut same_frame = vec![(Press::A, false)];
            assert!(capture_skin_dropdown(&mut bp, &ctx, &mut same_frame, true, true).blocks_background);
            assert!(same_frame.is_empty());
        });
        out.textures_delta.clear();

        virtual_osk_theme_open(&ctx, &mut bp);
        let escape = egui::Event::Key {
            key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::A, false)], vec![escape], true, &mut writes);
        assert!(!settings_dropdown_open(&bp));
        assert_eq!(bp.settings.osk_prefs.theme, original);

        virtual_osk_theme_open(&ctx, &mut bp);
        virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::A, false)], vec![egui::Event::WindowFocused(false)], false, &mut writes);
        assert!(!settings_dropdown_open(&bp));
        assert_eq!(bp.settings.osk_prefs.theme, original);

        virtual_osk_theme_open(&ctx, &mut bp);
        set_osk_theme(&mut bp.settings, &ctx, OskThemePreset::OdinDark, |_| {});
        virtual_osk_theme_frame(&ctx, &mut bp, vec![(Press::A, false)], vec![], true, &mut writes);
        assert_eq!(bp.settings.osk_prefs.theme, OskThemePreset::OdinDark);
        assert!(!settings_dropdown_open(&bp));
        assert!(writes.is_empty());
        assert_eq!(bp.scroller("rows").target, 53.0);

        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::AuroraDefault, None);
        bp.sync_skin_with_ctx(&ctx);
        assert!(!try_open_osk_theme_row(&mut bp, &ctx, osk_position_dropdown::THEME_ROW_KEY, true, true));
        assert!(matches!(osk_theme_row(&bp.settings.osk_prefs, i18n::language()), Row::Choice { at_end: true, .. }));
        assert_eq!(step_osk_theme(OskThemePreset::OdinDark, 2), original);
    }

    fn virtual_skin_host(ctx: &egui::Context) -> BigPicture {
        let mut bp = BigPicture::default();
        bp.open_settings_at(APPEARANCE, 0.0);
        apply_live_skin_with_path(ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(ctx);
        bp.scroller("rows").pos = 22.0;
        bp.scroller("rows").target = 22.0;
        bp
    }

    fn virtual_skin_open(ctx: &egui::Context, bp: &mut BigPicture) {
        let mut frame = ctx.run_ui(egui::RawInput::default(), |_| {
            assert!(try_open_skin_row(bp, ctx, INTERFACE_SKIN, true, true));
        });
        frame.textures_delta.clear();
    }

    fn virtual_skin_frame(
        ctx: &egui::Context,
        bp: &mut BigPicture,
        mut presses: Vec<(super::super::Press, bool)>,
        events: Vec<egui::Event>,
        observed_writes: &mut Vec<ActiveSkin>,
    ) {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut frame = ctx.run_ui(
            egui::RawInput { events, screen_rect: Some(screen), ..Default::default() },
            |ui| {
                let input = capture_skin_dropdown(bp, ctx, &mut presses, true, true);
                assert!(presses.is_empty());
                resolve_skin_dropdown(bp, ui, screen, 1.0, &input, |bp, ctx, delta| {
                    step_interface_skin(ctx, &mut bp.settings, delta, |ctx, settings, skin| {
                        observed_writes.push(skin);
                        apply_live_skin_with_path(ctx, settings, skin, None);
                    });
                });
            },
        );
        frame.textures_delta.clear();
    }

    #[test]
    fn m5_settings_picker_host_paints_all_three_lists_and_routes_real_keyboard_frames() {
        use super::super::{Press, steam_skin::SpPalette};

        #[derive(Clone, Copy, Debug)]
        enum Case { Position, Theme, Skin }

        fn visible_label(shape: &egui::Shape, clip: Rect, row: Rect, label: &str) -> bool {
            match shape {
                egui::Shape::Text(t) => t.galley.job.text == label
                    && !t.galley.elided && clip.intersect(row).contains(t.pos),
                egui::Shape::Vec(parts) => parts.iter().any(|part| visible_label(part, clip, row, label)),
                _ => false,
            }
        }

        let viewport = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
        let modal_screen = Rect::from_min_max(viewport.min, pos2(viewport.right(), 680.0));
        let lang = i18n::language();
        let token = SpPalette::MODAL_SCRIM_40;
        let scrim = egui::Color32::from_rgba_unmultiplied(token.r(), token.g(), token.b(), token.a());
        for case in [Case::Position, Case::Theme, Case::Skin] {
            let ctx = egui::Context::default();
            let mut bp = match case {
                Case::Position | Case::Theme => virtual_position_host(&ctx, OskPositionMode::DockBottom),
                Case::Skin => virtual_skin_host(&ctx),
            };
            set_osk_position(&mut bp.settings, &ctx, OskPositionMode::DockBottom, |_| {});
            let (root, title, choices, from, to, direction) = match case {
                Case::Position => (
                    osk_position_dropdown::root_focus_id(), t!("Keyboard position"),
                    OskPositionMode::ALL.map(|item| item.display_name(lang)).to_vec(), 1, 2, egui::Key::ArrowDown,
                ),
                Case::Theme => (
                    osk_position_dropdown::theme_root_focus_id(), t!("Keyboard theme"),
                    OskThemePreset::ALL.map(|item| item.display_name(lang)).to_vec(), 0, 1, egui::Key::ArrowDown,
                ),
                Case::Skin => (
                    skin_dropdown::root_focus_id(), t!("Interface Skin"),
                    vec![t!("Aurora Default"), t!("Steam Game Mode")], 1, 0, egui::Key::ArrowUp,
                ),
            };

            let mut osk_writes = Vec::new();
            let mut skin_writes = Vec::new();
            let mut frame = |bp: &mut BigPicture, key: Option<egui::Key>, open: bool, visible: bool| {
                let mut footer = false;
                let events = key.into_iter().flat_map(|key| [true, false].map(|pressed| egui::Event::Key {
                    key, physical_key: Some(key), pressed, repeat: false, modifiers: egui::Modifiers::NONE,
                })).collect();
                let mut out = ctx.run_ui(
                    egui::RawInput { focused: true, screen_rect: Some(viewport), events, ..Default::default() },
                    |ui| {
                        let mut presses = bp.drain_pad_and_keys(&ctx, false);
                        let input = capture_skin_dropdown(bp, &ctx, &mut presses, true, super::super::handoff::focused(&ctx));
                        if open {
                            assert!(!input.blocks_background);
                            assert!(presses.iter().any(|&(p, keyboard)| p == Press::A && keyboard));
                            let rect = Rect::from_min_size(pos2(420.0, 125.0), vec2(450.0, 56.0));
                            bp.focus.current = Some(root);
                            bp.focus.begin(ui, None, true);
                            let hit = bp.focus.item(ui, root, rect, modal_screen, Place::Bar);
                            let opened = match case {
                                Case::Position => try_open_osk_position_row(bp, &ctx, osk_position_dropdown::ROW_KEY, true, hit.activated),
                                Case::Theme => try_open_osk_theme_row(bp, &ctx, osk_position_dropdown::THEME_ROW_KEY, true, hit.activated),
                                Case::Skin => try_open_skin_row(bp, &ctx, INTERFACE_SKIN, true, hit.activated),
                            };
                            assert!(opened && settings_dropdown_visible(bp), "{case:?}: picker owns opening frame");
                        } else {
                            assert!(input.blocks_background && presses.is_empty(), "{case:?}: no keys leak");
                        }
                        assert_eq!(
                            draw_settings_dropdown_host(
                                bp, ui, modal_screen, 0.85, &input,
                                |_| footer = true,
                                |bp, ctx, delta| {
                                    step_interface_skin(ctx, &mut bp.settings, delta, |ctx, store, skin| {
                                        skin_writes.push(skin);
                                        apply_live_skin_with_path(ctx, store, skin, None);
                                    });
                                },
                                |prefs| osk_writes.push(prefs.clone()),
                            ),
                            visible, "{case:?}: foreground host ownership"
                        );
                    },
                );
                assert_eq!(footer, visible);
                out.textures_delta.clear();
                out
            };

            let selected_rect = |out: &egui::FullOutput, focused| {
                let mut focus_rect = None;
                for (i, label) in choices.iter().enumerate() {
                    let id = Id::unique(("sp-dropdown-opt", title, i));
                    let r = ctx.read_response(id).expect("actual picker option Response").interact_rect;
                    assert!(r.is_positive() && modal_screen.contains_rect(r), "{case:?}: visible option {label}");
                    assert!(out.shapes.iter().any(|s| visible_label(&s.shape, s.clip_rect, r, label)),
                        "{case:?}: clipped label {label} must really be painted");
                    if i == focused {
                        focus_rect = Some(r);
                    }
                }
                let r = focus_rect.unwrap();
                assert!(out.shapes.iter().any(|s| s.clip_rect.contains_rect(r)
                    && matches!(&s.shape, egui::Shape::Rect(rs)
                        if rs.rect == r && rs.fill == SpPalette::FOCUS_BG)),
                    "{case:?}: focused option must have a visible highlight");
                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(rs)
                    if rs.rect == modal_screen && rs.fill == scrim)),
                    "{case:?}: the modal paints a scrim and real text, not only a dim background");
            };

            frame(&mut bp, Some(egui::Key::Enter), true, true);
            selected_rect(&frame(&mut bp, None, false, true), from);
            selected_rect(&frame(&mut bp, Some(direction), false, true), to);
            let dismissed = frame(&mut bp, Some(egui::Key::Escape), false, false);
            assert!(dismissed.shapes.iter().all(|s| !matches!(&s.shape, egui::Shape::Rect(rs)
                if rs.rect == modal_screen && rs.fill == scrim)));
            assert!(!settings_dropdown_visible(&bp));
            assert_eq!(bp.page(), Page::Settings);
            assert_eq!(bp.focus.current, Some(root));
            assert_eq!(bp.settings.osk_prefs.position, OskPositionMode::DockBottom);
            assert_eq!(bp.settings.osk_prefs.theme, OskThemePreset::SteamDeckDefault);
            assert_eq!(current_active_skin(&ctx, &mut bp.settings), ActiveSkin::SteamGameMode);

            frame(&mut bp, Some(egui::Key::Enter), true, true);
            selected_rect(&frame(&mut bp, None, false, true), from);
            frame(&mut bp, Some(direction), false, true);
            frame(&mut bp, Some(egui::Key::Enter), false, true);
            assert!(!settings_dropdown_visible(&bp));
            assert_eq!(bp.focus.current, Some(root));
            match case {
                Case::Position => {
                    assert!(skin_writes.is_empty() && osk_writes.len() == 1);
                    assert_eq!(osk_writes[0].position, OskPositionMode::DockTop);
                }
                Case::Theme => {
                    assert!(skin_writes.is_empty() && osk_writes.len() == 1);
                    assert_eq!(osk_writes[0].theme, OskThemePreset::NightShift);
                }
                Case::Skin => {
                    assert!(osk_writes.is_empty());
                    assert_eq!(skin_writes, [ActiveSkin::AuroraDefault]);
                }
            }
        }
    }

    #[test]
    fn w183_settings_use_real_product_review_and_readonly_cloud_status() {
        assert!(matches!(library_product_row(), Row::Button { key, danger: false, .. } if key == "library-activate"));
        let mut bridge_rows = vec![library_product_row()];
        ensure_library_product_row(&mut bridge_rows);
        assert_eq!(bridge_rows.len(), 1);
        let mut base_rows = Vec::new();
        ensure_library_product_row(&mut base_rows);
        ensure_library_product_row(&mut base_rows);
        assert_eq!(base_rows.len(), 1);
        assert!(matches!(controller_cloud_row(), Row::Info { .. }));
        assert!(matches!(hidden_manager_row(7, true), Row::Button { key, .. } if key == "manage-hidden-games"));
        assert!(matches!(hidden_manager_row(0, true), Row::Info { .. }));
        assert!(matches!(hidden_manager_row(7, false), Row::Info { .. }));
    }

    #[test]
    fn m5_interface_skin_host_real_back_and_escape_preserve_the_parent_and_scroll() {
        use super::super::Press;
        let ctx = egui::Context::default();
        let mut bp = virtual_skin_host(&ctx);
        let mut writes = Vec::new();
        assert!(skin_dropdown_root(&bp));
        virtual_skin_open(&ctx, &mut bp);
        // Actual polled A/B batch, including a duplicate B, may not reach either layer.
        virtual_skin_frame(&ctx, &mut bp, vec![(Press::A, false), (Press::B, false), (Press::B, false)], vec![], &mut writes);
        assert!(!skin_dropdown_open(&bp));
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.focus.current, Some(skin_dropdown::root_focus_id()));

        virtual_skin_open(&ctx, &mut bp);
        let mut direct_back = ctx.run_ui(egui::RawInput::default(), |_| {
            bp.back(1.0); // The other real Back path, outside the batch dispatcher.
            assert!(!try_open_skin_row(&mut bp, &ctx, INTERFACE_SKIN, true, true));
            let mut old_burst = vec![(Press::A, false), (Press::B, false)];
            assert!(capture_skin_dropdown(&mut bp, &ctx, &mut old_burst, true, true).blocks_background);
            assert!(old_burst.is_empty());
        });
        direct_back.textures_delta.clear();
        assert!(!skin_dropdown_open(&bp));
        assert_eq!(bp.page(), Page::Settings);

        virtual_skin_open(&ctx, &mut bp);
        let escape = egui::Event::Key {
            key: egui::Key::Escape, physical_key: None, pressed: true,
            repeat: false, modifiers: egui::Modifiers::NONE,
        };
        virtual_skin_frame(&ctx, &mut bp, vec![(Press::A, false)], vec![escape], &mut writes);
        assert!(!skin_dropdown_open(&bp));
        assert!(writes.is_empty());
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.scroller("rows").pos, 22.0);
        assert_eq!(bp.scroller("rows").target, 22.0);
        assert_eq!(current_active_skin(&ctx, &mut bp.settings), ActiveSkin::SteamGameMode);
        bp.back(2.0);
        assert_ne!(bp.page(), Page::Settings);
    }

    #[test]
    fn m5_interface_skin_host_pointer_and_a_select_once_through_the_real_in_memory_transaction() {
        use super::super::Press;
        let ctx = egui::Context::default();
        let mut bp = virtual_skin_host(&ctx);
        let mut writes = Vec::new();
        virtual_skin_open(&ctx, &mut bp);
        virtual_skin_frame(&ctx, &mut bp, vec![], vec![], &mut writes);
        let i = ActiveSkin::ALL.iter().position(|&skin| skin == ActiveSkin::AuroraDefault).unwrap();
        let id = Id::unique(("sp-dropdown-opt", t!("Interface Skin"), i));
        let pos = ctx.read_response(id).expect("real option response").rect.center();
        let pointer = |pressed| vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                pressed, modifiers: egui::Modifiers::NONE },
        ];
        virtual_skin_frame(&ctx, &mut bp, vec![(Press::A, false)], pointer(true), &mut writes);
        assert!(writes.is_empty());
        virtual_skin_frame(&ctx, &mut bp, vec![(Press::A, false), (Press::A, false)], pointer(false), &mut writes);
        assert_eq!(writes, [ActiveSkin::AuroraDefault]);
        assert_eq!(current_active_skin(&ctx, &mut bp.settings), ActiveSkin::AuroraDefault);
        assert!(!skin_dropdown_open(&bp));
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.focus.current, Some(skin_dropdown::root_focus_id()));
        bp.sync_skin_with_ctx(&ctx);
        assert!(!try_open_skin_row(&mut bp, &ctx, INTERFACE_SKIN, true, true));
    }

    #[test]
    fn m5_interface_skin_host_invalidated_selection_cannot_apply_or_escape() {
        use super::super::Press;
        let ctx = egui::Context::default();
        let mut bp = virtual_skin_host(&ctx);
        let mut writes = Vec::new();
        virtual_skin_open(&ctx, &mut bp);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::AuroraDefault, None);
        // The stored live skin can change before the frame skin is synchronized.
        virtual_skin_frame(&ctx, &mut bp, vec![(Press::A, false)], vec![], &mut writes);
        assert!(writes.is_empty());
        assert_eq!(bp.page(), Page::Settings);
        assert!(!skin_dropdown_open(&bp));
        assert_eq!(bp.focus.current, Some(skin_dropdown::root_focus_id()));
    }


    fn theme_id(key: &str) -> Id { Id::unique(("bp-set-row", APPEARANCE, key)) }

    /// No SteamApp, manager, account, settings store, or effect is created.
    /// Use the real host builders, Row act, egui focus and typed navigation.
    fn themed_rows(bp: &BigPicture, steam_skin: bool) -> Vec<Row> {
        let themes = vec![(None, t!("Default").to_owned())];
        let mut source = appearance_identity_and_theme_rows(
            if steam_skin { ActiveSkin::SteamGameMode } else { ActiveSkin::AuroraDefault },
            &themes,
            None,
        );
        source.push(appearance_reload_theme_row());
        settings_rows_for_skin(bp, source, steam_skin)
    }

    fn input_theme_frame(
        ctx: &egui::Context,
        bp: &mut BigPicture,
        dir: Option<Dir>,
        confirm: bool,
        pointer_events: Vec<egui::Event>,
    ) -> Vec<String> {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(720.0, 180.0));
        let area = Rect::from_min_max(pos2(320.0, 25.0), pos2(697.0, 139.0));
        let mut ids = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events: pointer_events, ..Default::default() }, |ui| {
            bp.focus.begin(ui, dir, confirm);
            steam_theme_nav::apply_transition_focus(bp);
            let scroll = bp.scroller("rows").pos;
            let mut picked = None;
            for (index, row) in themed_rows(bp, true).into_iter().enumerate() {
                let (key, label, act) = match row {
                    Row::Button { key, label, act, .. } => (key, label, Some(act)),
                    Row::Choice { key, label, .. } => (key, label, None),
                    _ => panic!("unexpected row in the real no-installed-theme list"),
                };
                let rect = Rect::from_min_size(pos2(area.left(), area.top() + index as f32 * 74.0 - scroll), vec2(area.width(), 64.0));
                let id = theme_id(&key);
                let painter = ui.painter().with_clip_rect(area);
                let hit = steam_settings_row_item(&mut bp.focus, ui, &painter, id, rect, area, 1.0, false);
                ui.painter().with_clip_rect(area).text(rect.center(), Align2::CENTER_CENTER, &label, w::font(15.0), Color32::WHITE);
                if hit.focused {
                    bp.settings.last_row_index = Some(index);
                    bp.settings.last_focus = Some(id);
                }
                if hit.activated {
                    match act {
                        Some(Act::Themes(intent)) => picked = Some(intent),
                        _ => panic!("a settings-writing row was activated in a navigation-only fixture"),
                    }
                }
                ids.push(key);
            }
            if let Some(intent) = picked {
                intent.apply(bp);
                ui.ctx().request_repaint();
            }
            bp.focus.end(&[], theme_id(INTERFACE_SKIN));
        });
        out.textures_delta.clear();
        ids
    }

    #[test]
    fn flat_settings_row_a_and_pointer_dispatch_the_original_action_once() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(720.0, 280.0));
        let row = Rect::from_min_size(pos2(320.0, 64.0), vec2(368.0, 64.0));
        let id = theme_id(THEME_NAV_ENTRY);
        for (a, click, disabled) in [(true, false, false), (false, true, false), (true, true, false), (true, true, true)] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            bp.open(Page::Settings, 1.0);
            bp.settings.section = APPEARANCE;
            bp.focus.current = Some(id);
            let frame = |bp: &mut BigPicture, confirm, events| {
                let mut applied = 0;
                let mut toasts = Vec::new();
                let mut out = ctx.run_ui(
                    egui::RawInput { focused: true, screen_rect: Some(screen), events, ..Default::default() },
                    |ui| {
                        bp.focus.begin(ui, None, confirm);
                        if let Some(act) = themed_rows(bp, true).into_iter().find_map(|r| match r {
                            Row::Button { key, act, .. } if key == THEME_NAV_ENTRY => Some(act),
                            _ => None,
                        }) {
                            let painter = ui.painter().with_clip_rect(screen);
                            let hit = steam_settings_row_item(&mut bp.focus, ui, &painter, id, row, screen, 1.0, false);
                            let mut picked = None;
                            route_settings_action(
                                &mut picked, &mut toasts, hit.activated,
                                disabled.then_some("Unavailable in this state"), act,
                            );
                            if let Some(act) = picked {
                                let Act::Themes(intent) = act else {
                                    panic!("the pre-existing Themes action must be preserved");
                                };
                                assert_eq!(intent, steam_theme_nav::ThemeIntent::Enter);
                                applied += 1;
                                intent.apply(bp);
                            }
                        }
                        bp.focus.end(&[], id);
                    },
                );
                out.textures_delta.clear();
                (applied, toasts)
            };

            let pointer = |pressed| vec![
                egui::Event::PointerMoved(row.center()),
                egui::Event::PointerButton {
                    pos: row.center(),
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ];
            assert_eq!(frame(&mut bp, false, vec![]).0, 0);
            if click {
                assert_eq!(frame(&mut bp, false, pointer(true)).0, 0);
            }
            let (count, toasts) = frame(&mut bp, a, if click { pointer(false) } else { vec![] });
            assert_eq!(count, if disabled { 0 } else { 1 }, "A={a} click={click} disabled={disabled}");
            assert_eq!(bp.settings.steam_theme_nav.is_open(), !disabled);
            if disabled {
                assert!(matches!(toasts.as_slice(), [Action::Toast(text)] if text == "Unavailable in this state"));
            } else {
                assert!(toasts.is_empty());
            }
            let (count, toasts) = frame(&mut bp, false, vec![]);
            assert_eq!(count, 0, "a passive frame must not replay the action");
            assert!(toasts.is_empty());
        }
    }

    #[test]
    fn m5_themes_real_rows_keyboard_pad_return_restore_semantic_focus_and_scroll() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        assert!(bp.skin.set_skin(ActiveSkin::SteamGameMode));
        bp.settings.open_at(APPEARANCE);
        // The surrounding launcher is not required to exercise this existing
        // Settings page. Start there without going through real PIN/account setup.
        bp.stack.push(Page::Settings);
        bp.focus.current = Some(theme_id(INTERFACE_SKIN));
        assert_eq!(input_theme_frame(&ctx, &mut bp, None, false, vec![]), [INTERFACE_SKIN, THEME_NAV_ENTRY]);
        bp.scroller("rows").target = 22.0;
        bp.scroller("rows").pos = 22.0;
        input_theme_frame(&ctx, &mut bp, Some(Dir::Down), false, vec![]);
        assert_eq!(bp.focus.current, Some(theme_id(THEME_NAV_ENTRY)));
        input_theme_frame(&ctx, &mut bp, None, true, vec![]);
        assert!(bp.settings.steam_theme_nav.is_open());
        assert_eq!(bp.scroller("rows").pos, 0.0);
        let child = input_theme_frame(&ctx, &mut bp, None, false, vec![]);
        assert_eq!(child, [THEME_NAV_CRUMB, THEME_DEFAULT, THEME_REFRESH]);
        assert_eq!(bp.focus.current, Some(theme_id(THEME_DEFAULT)));

        bp.back(1.0);
        assert!(matches!(bp.page(), Page::Settings));
        assert!(!bp.settings.steam_theme_nav.is_open());
        assert_eq!(input_theme_frame(&ctx, &mut bp, None, false, vec![]), [INTERFACE_SKIN, THEME_NAV_ENTRY]);
        assert_eq!(bp.focus.current, Some(theme_id(THEME_NAV_ENTRY)));
        assert_eq!(bp.settings.last_row_index, Some(1));
        assert_eq!(bp.scroller("rows").pos, 22.0);
        assert_eq!(bp.scroller("rows").target, 22.0);
        assert_eq!(bp.settings.rows_paused, Some(theme_id(THEME_NAV_ENTRY)));
        bp.back(2.0);
        assert!(!matches!(bp.page(), Page::Settings));
    }

    #[test]
    fn m5_themes_real_breadcrumb_click_does_not_activate_a_setting() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.settings.open_at(APPEARANCE);
        bp.stack.push(Page::Settings);
        bp.focus.current = Some(theme_id(THEME_NAV_ENTRY));
        input_theme_frame(&ctx, &mut bp, None, true, vec![]);
        input_theme_frame(&ctx, &mut bp, None, false, vec![]);
        let point = pos2(417.0, 49.0);
        for down in [true, false] {
            input_theme_frame(&ctx, &mut bp, None, false, vec![
                egui::Event::PointerMoved(point),
                egui::Event::PointerButton {
                    pos: point, button: egui::PointerButton::Primary,
                    pressed: down, modifiers: egui::Modifiers::NONE,
                },
            ]);
            assert_eq!(bp.settings.steam_theme_nav.is_open(), down);
        }
        assert_eq!(input_theme_frame(&ctx, &mut bp, None, false, vec![]), [INTERFACE_SKIN, THEME_NAV_ENTRY]);
        assert_eq!(bp.focus.current, Some(theme_id(THEME_NAV_ENTRY)));
    }

    #[test]
    fn m5_themes_legacy_order_and_original_row_actions_remain() {
        let mut bp = BigPicture::default();
        bp.settings.open_at(APPEARANCE);
        let rows = themed_rows(&bp, false);
        assert!(matches!(&rows[0], Row::Choice { key, .. } if key == INTERFACE_SKIN));
        assert!(matches!(&rows[1], Row::Button { key, act: Act::Effect(_), .. } if key == THEME_DEFAULT));
        assert!(matches!(&rows[2], Row::Button { key, act: Act::Effect(_), .. } if key == THEME_REFRESH));
        let mut order: Vec<_> = steam_theme_nav::rail_entries()
            .filter_map(steam_theme_nav::RailEntry::section)
            .collect();
        order.sort_unstable();
        assert_eq!(order, (0..sections().len()).collect::<Vec<_>>());
        assert!(!consume_themes_back(&mut bp));
    }


    #[test]
    fn m5_controller_shared_inspection_uses_only_the_previous_visit_cadence() {
        let mut settings = SettingsState::default();
        let ctx = egui::Context::default();
        let start = Instant::now();
        let (snapshot, settled) = settings.observe_controllers_with(0, &ctx, start, client::DetectionSnapshot::default);
        assert!(snapshot.backend.is_empty() && !settled);
        let (_, settled) = settings.observe_controllers_with(0, &ctx, start + Duration::from_millis(159),
            || panic!("overview must not create a second reader or poll before the 160 ms follow-up"));
        assert!(!settled);
        let (snapshot, settled) = settings.observe_controllers_with(0, &ctx, start + Duration::from_millis(160),
            || client::DetectionSnapshot { backend: "SDL3", ..Default::default() });
        assert!(settled);
        assert_eq!(snapshot.backend, "SDL3");
        assert!(snapshot.controllers.is_empty());
        let (_, settled) = settings.observe_controllers_with(0, &ctx, start + Duration::from_secs(1),
            || panic!("cached visit should not reread an already attested snapshot"));
        assert!(settled);
        let (_, settled) = settings.observe_controllers_with(2, &ctx, start + Duration::from_secs(1),
            || client::DetectionSnapshot { backend: "SDL3", ..Default::default() });
        assert!(!settled, "connection-count changes invalidate confidence, not invent two devices");
        let (snapshot, settled) = settings.observe_controllers_with(2, &ctx, start + Duration::from_secs(4),
            || client::DetectionSnapshot { backend: "Linux evdev/js", ..Default::default() });
        assert_eq!(snapshot.backend, "Linux evdev/js");
        assert!(settled && snapshot.controllers.is_empty());
    }

    #[test]
    fn focused_setting_tracks_reflow_without_undoing_manual_scroll() {
        let mut paused = None;
        let row = |id, top| Some((nav_id(id), top, top + 64.0));
        assert_eq!(follow_row(&mut paused, row(5, 350.0), false, false), Some((350.0, 414.0)));
        assert_eq!(follow_row(&mut paused, row(5, 430.0), false, false), Some((430.0, 494.0)));
        assert_eq!(follow_row(&mut paused, row(5, 430.0), true, false), None);
        assert_eq!(follow_row(&mut paused, row(5, 430.0), false, false), None);
        assert!(follow_row(&mut paused, row(5, 430.0), false, true).is_some());
        assert_eq!(follow_row(&mut paused, row(5, 430.0), true, false), None);
        assert!(follow_row(&mut paused, row(6, 500.0), false, false).is_some());
    }

    #[test]
    fn choice_stepping_clamps_left_and_wraps_on_confirm() {
        assert_eq!(step_index(4, 0, -1, false), 0);
        assert_eq!(step_index(4, 2, -1, false), 1);
        assert_eq!(step_index(4, 2, 1, false), 3);
        assert_eq!(step_index(4, 3, 1, false), 3);
        assert_eq!(step_index(4, 3, 2, true), 0);
        assert_eq!(step_index(0, 0, 1, true), 0);
    }

    #[test]
    fn w198_gap7_launcher_home_focus_order_and_toggle_values_survive_fallback_geometry() {
        let mut rows = vec![
            toggle("home-store-recs", "Store", "Original note", true, act(|_, _, _| {})),
            local_home_news_row(false, act(|_, _, _| {}), true),
            Row::Info { label: "Hidden".into(), value: "Unavailable".into() },
        ];
        w198_home_controls(&mut rows, false, true);
        assert_eq!(rows.len(), 5);
        assert!(matches!(&rows[0], Row::Toggle { key, on:false, .. } if key == "gap7-home-art"));
        assert!(matches!(&rows[1], Row::Toggle { key, on:true, .. } if key == "home-store-recs"));
        assert!(matches!(&rows[2], Row::Toggle { key, on:true, .. } if key == "gap7-news-updates"));
        assert!(matches!(&rows[3], Row::Info { .. }));
        assert!(matches!(&rows[4], Row::Toggle { key, on:false, .. } if key == "lib-whats-new"));
    }

    #[test]
    fn w20_local_home_and_chat_rows_reuse_real_keys_without_access_settings() {
        let no_op = || act(|_, _, _| {});
        let [popup, preview] = local_chat_notification_rows(false, true, no_op(), no_op());
        assert!(matches!(popup, Row::Toggle{key,on:false,enabled:true,..} if key=="notif-chat"));
        assert!(matches!(preview, Row::Toggle{key,on:true,enabled:true,..} if key=="notif-hide-chat"));
        let home = local_home_news_row(false, no_op(), true);
        let library = local_home_news_row(true, no_op(), false);
        assert!(matches!(home, Row::Toggle{key,on:false,enabled:true,..} if key=="lib-whats-new"));
        assert!(matches!(library, Row::Toggle{key,on:true,enabled:true,..} if key=="lib-whats-new"));
        for section in [FRIENDS_CHAT, SETTINGS_HOME, INTERFACE, CLOUD_READOUT, FAMILY_READOUT] {
            assert!(is_new_local_steam_category(section));
            assert!(section > ACCESSIBILITY);
        }
        for section in [GENERAL, LIBRARY, NOTIFICATIONS, ACCOUNT, SECURITY] {
            assert!(!is_new_local_steam_category(section));
        }
    }

    #[test]
    fn w21_settings_launcher_action_field_matches_the_reference_card_and_button() {
        let s = 430.0 / 240.0;
        let layout = steam_settings_layout(Rect::from_min_size(pos2(0.0, 72.0), vec2(1920.0, 936.0)), s);
        let control = steam_settings_control_scale(s, true);
        // Measure the matching official control, not the unrelated second controller.
        let h = settings_action_card_height(32.0, control);
        let card = Rect::from_min_size(pos2(layout.content_x, 262.0), vec2(layout.content_w, h));
        let field = settings_action_field(card, control).unwrap();
        assert!((h - 122.0).abs() < 0.6);
        assert!((field.button.width() - 304.0).abs() < 0.5);
        assert!((field.button.height() - 76.0).abs() < 0.3);
        assert!((field.button.left() - 1540.0).abs() < 1.0);
        assert!((field.button.top() - 285.0).abs() < 0.5);
        assert!(field.title.right() < field.button.left());
        assert!(settings_action_card_height(103.0, control) > h);
    }

    #[test]
    fn w21_settings_launcher_wide_slider_tracks_keep_visible_and_click_endpoints_in_sync() {
        let s = 430.0 / 240.0;
        let layout = steam_settings_layout(Rect::from_min_size(pos2(0.0, 72.0), vec2(1920.0, 936.0)), s);
        let control = steam_settings_control_scale(s, true);
        for (kind, steps, h, left, cy) in [
            (WideSliderKind::Brightness, 96, 140.0, 593.0, 289.0),
            (WideSliderKind::TextScale, 6, 176.0, 533.0, 296.5),
        ] {
            let height = settings_wide_slider_height(kind, control);
            assert!((height - h).abs() < 1.4);
            let card = Rect::from_min_size(pos2(layout.content_x, layout.rows_top), vec2(layout.content_w, height));
            let (bounds, _) = settings_wide_slider_track(card, kind, control);
            let line = primitives::compute_sp_slider_geometry(bounds, 0.40, control).track;
            assert!((line.left() - left).abs() < 0.9);
            assert!((line.right() - 1844.0).abs() < 0.9);
            assert!((line.center().y - cy).abs() < 0.4);
            assert_eq!(settings_wide_slider_index(line.left(), 0.40, line, steps), Some(0));
            assert_eq!(settings_wide_slider_index(line.right(), 0.40, line, steps), Some(steps - 1));
            assert_eq!(settings_wide_slider_index(line.left() + line.width() * 0.40, 0.40, line, steps), None);
        }
    }

    #[test]
    fn w21_settings_launcher_switch_top_alignment_matches_o82_and_wrap_never_hits_it() {
        let s = 430.0 / 240.0;
        let control = steam_settings_control_scale(s, true);
        let card = Rect::from_min_size(pos2(510.0, 382.0), vec2(1357.0, 121.0));
        let short = steam_skin_settings::settings_toggle_geometry(card, control, true);
        let tall = steam_skin_settings::settings_toggle_geometry(card.expand2(vec2(0.0, 24.0)).translate(vec2(0.0, 24.0)), control, true);
        let no_note = steam_skin_settings::settings_toggle_geometry(card, control, false);
        assert!((short.track.size() - vec2(72.0, 42.0)).length() < 0.4);
        assert!((short.track.left() - 1765.0).abs() < 0.6);
        assert!((short.track.top() - 405.0).abs() < 0.3);
        assert_eq!(short.track, tall.track);
        assert_eq!(no_note.track.center().y, card.center().y);
        assert!(short.label.right() < short.track.left());
    }

    #[test]
    fn w21_settings_overlay_scale_and_narrow_action_fallback_remain_safe() {
        let s = 430.0 / 240.0;
        assert_eq!(steam_settings_control_scale(s, false), s);
        assert!(steam_settings_control_scale(f32::NAN, true).is_finite());
        assert_eq!(steam_settings_control_scale(100.0, true), primitives::sanitize_scale(100.0));
        assert_eq!(steam_settings_control_scale(100.0, true), primitives::sanitize_scale(100.0));
        assert_eq!(steam_settings_control_scale(100.0, true), primitives::sanitize_scale(100.0));
        let control = steam_settings_control_scale(s, true);
        let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(230.0 * control, 63.0 * control));
        assert!(settings_action_field(narrow, control).is_none());
        let (track, has_icon) = settings_wide_slider_track(narrow, WideSliderKind::Brightness, control);
        assert!(narrow.contains_rect(track));
        assert!(has_icon);
    }

    #[test]
    fn w23_system_update_projection_preserves_existing_values_and_keeps_legacy_order() {
        let row = |label: &str, value: &str| Row::Info { label: label.into(), value: value.into() };
        let make = |steam| system_update_summary_rows(
            vec![row("Battery","live"), row("Wi-Fi","live"), row("Version","build"),
                 row("Source","workflow"), row("Mode","manual")],
            4, row("Updates","Manual updates only"),
            [row("GitHub Actions","repo"), row("Linux ARM64","branch"), row("Archive","archive"),
             row("Pending","none staged"), row("System and driver updates","OS-managed")],
            steam, false,
        );
        let new = make(true);
        let old = make(false);
        let labels = |rows: &[Row]| rows.iter().map(|row| match row {
            Row::Info { label, .. } => label.clone(),
            Row::SystemGroupHeading { group } => format!("# {}", group.title()),
            _ => panic!("no new actionable update route"),
        }).collect::<Vec<_>>();
        let restored = labels(&old);
        assert_eq!(restored,
            ["Battery","Wi-Fi","Version","Source","Updates","Mode","GitHub Actions",
             "Linux ARM64","Archive","Pending","System and driver updates"]);
        let grouped = labels(&new);
        assert!(grouped[0].starts_with("# "));
        assert_eq!(&grouped[1..3], &["Updates", "System and driver updates"]);
        assert!(grouped[3].starts_with("# "));
        let facts = |rows: Vec<Row>| {
            let mut facts = rows.into_iter().filter_map(|row| match row {
                Row::Info { label, value } => Some((label,value)),
                Row::SystemGroupHeading { .. } => None,
                _ => panic!("projection must stay read-only"),
            }).collect::<Vec<_>>();
            facts.sort_unstable();
            facts
        };
        assert_eq!(facts(new), facts(old));
    }

    #[test]
    fn w23_system_update_heading_anchors_to_reference_without_changing_the_parent_card() {
        let layout = steam_system_group_rect(pos2(510.0, 326.8), 1357.0, 1.9);
        assert_eq!(layout.left(), 510.0);
        assert!((layout.center().y - 395.0).abs() < 0.4);
        assert!((layout.bottom() + 11.4 - 429.0).abs() < 0.6);
    }

    #[test]
    fn w23_system_status_is_readable_in_two_fields_or_stacked_when_narrow() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let scale = 1.9;
        for (width, label, value, is_stack) in [
            (1357.0, "Updates", "Manual updates only", false),
            (320.0, "System and driver updates",
                "Managed separately by the OS; Aurora never installs or reboots", true),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let layout = layout_steam_system_status(ui.painter(), label, value, width, scale);
                assert_eq!(layout.stacked, is_stack);
                let value_size = layout.value.as_ref().unwrap().size();
                let h = layout.height;
                if is_stack {
                    assert!(layout.label.size().y + 4.0 * scale + value_size.y < h);
                    assert!(value_size.y > w::font(16.0 * scale).size * 1.5);
                } else {
                    assert!((h - 89.3).abs() < 1.0);
                }
                paint_steam_system_status(ui.painter(),
                    Rect::from_min_size(pos2(510.0, 429.0), vec2(width, h)), layout);
            });
            out.textures_delta.clear();
            let mut text = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some((s.clip_rect, t)),
                _ => None,
            });
            let (label_clip, label_shape) = text.next().unwrap();
            let (value_clip, value_shape) = text.next().unwrap();
            assert!(text.next().is_none());
            assert_eq!(label_shape.galley.job.text, label);
            assert_eq!(value_shape.galley.job.text, value);
            if is_stack {
                assert_eq!(label_clip, value_clip);
                assert!(value_shape.pos.y > label_shape.pos.y + label_shape.galley.size().y);
            } else {
                assert!(label_clip.right() < value_clip.left());
                assert!((value_clip.right() - 1844.2).abs() < 0.1);
                assert!((value_shape.pos.x + value_shape.galley.size().x - value_clip.right()).abs() < 0.01);
            }
        }
    }

    #[test]
    fn w24_settings_rail_inset_aligns_to_reference_without_moving_the_right_cards() {
        let scale = 430.0 / 240.0;
        let view = Rect::from_min_size(pos2(0.0, 72.0), vec2(1920.0, 936.0));
        let old = steam_settings_layout(view, scale);
        let layout = steam_settings_paint_layout(view, scale, true);
        assert!((layout.list.top() - 76.0).abs() < 0.6);
        assert!((layout.list.bottom() - 1003.0).abs() < 0.6);
        assert!((layout.list.width() - 456.0).abs() < 1.0);
        assert_eq!(layout.rail_scale, old.rail_scale);
        assert_eq!(layout.rail, old.rail);
        assert_eq!(layout.pane, old.pane);
        assert_eq!((layout.content_x, layout.content_w, layout.rows_top),
                   (old.content_x, old.content_w, old.rows_top));

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let hit_h = steam_skin_settings::scaled_rail_row_height(layout.rail_scale);
        let row = Rect::from_min_size(layout.list.min, vec2(layout.list.width(), hit_h));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            steam_skin_settings::paint_settings_rail_row(
                &ui.painter().with_clip_rect(layout.list), row,
                steam_skin_settings::SteamSettingsCategory::System, i18n::Lang::SimplifiedChinese,
                steam_skin_settings::SettingsRailRowState { selected: true, focused: true, launcher_reference_icons: true },
                layout.rail_scale, view.width(),
            );
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|q| q.clip_rect == layout.list && matches!(&q.shape,
            egui::Shape::Rect(r) if r.fill == steam_skin_settings::COLOR_ACCENT
                && r.rect.min == row.min && (r.rect.height() - hit_h).abs() < 0.01)));
    }

    #[test]
    fn w24_settings_heading_uses_larger_ink_on_the_same_column_and_keeps_the_clip() {
        let s = 430.0 / 240.0;
        let view = Rect::from_min_size(pos2(0.0, 72.0), vec2(1920.0, 936.0));
        let layout = steam_settings_paint_layout(view, s, true);
        let (legacy, old_scale) = steam_settings_heading_geometry(layout, s, false);
        let (header, title_scale) = steam_settings_heading_geometry(layout, s, true);
        assert!((title_scale / old_scale - 1.08).abs() < 0.001);
        assert!((header.size() - legacy.size()).length() < 0.01);
        assert_eq!(header.left(), legacy.left());
        assert!((legacy.top() - header.top() - 1.0).abs() < 0.1);
        assert!(header.bottom() < layout.rows_top);
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let clip = header.shrink2(vec2(2.0, 0.0));
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            steam_skin_settings::paint_settings_page_title(
                &ui.painter().with_clip_rect(clip), header, "辅助功能", title_scale);
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|q| q.clip_rect == clip
            && matches!(&q.shape, egui::Shape::Text(t) if t.galley.job.text == "辅助功能"
                && (t.galley.job.sections[0].format.font_id.size - super::super::steam_skin::SpTypography::PAGE_TITLE * title_scale).abs() < 0.01)));
    }

    #[test]
    fn w24_settings_overlay_boundaries_and_tiny_launcher_remain_safe() {
        let tiny = Rect::from_min_size(pos2(10.0, 7.0), vec2(96.0, 28.0));
        let overlay = steam_settings_paint_layout(tiny, 3.2, false);
        let launcher = steam_settings_paint_layout(tiny, 3.2, true);
        assert_eq!(overlay.list, overlay.rail);
        let (header, scale) = steam_settings_heading_geometry(overlay, 3.2, false);
        assert_eq!(header.top(), overlay.header_top);
        assert_eq!(scale, 3.2);
        assert!(launcher.rail.contains_rect(launcher.list));
        assert!(launcher.list.height() >= 0.76 * tiny.height() - 0.01);
        assert!(launcher.list.height() <= tiny.height());
        assert_eq!(steam_settings_heading_geometry(launcher, 4.0, true).1, 4.0);
    }

    #[test]
    fn w25_keyboard_theme_keeps_label_and_selector_left_and_reserves_matching_swatch() {
        let s = 430.0 / 240.0;
        let row = Rect::from_min_size(pos2(510.0, 194.0), vec2(1357.0, 121.0));
        let standard = settings_dropdown_layout(row.width(), s, steam_skin_settings::SETTINGS_SELECTOR_WIDTH);
        let layout = settings_keyboard_theme_layout(standard, 242.0, true);
        let old_box = settings_dropdown_box(row, standard.paint_scale, standard.columns);
        let new_box = settings_dropdown_box(row, layout.paint_scale, layout.columns);
        let preview = settings_keyboard_theme_swatch_rect(row, layout).unwrap();
        assert_eq!(old_box.left(), new_box.left());
        assert_eq!(layout.columns.label_right, standard.columns.label_right);
        assert!((new_box.width() - 380.0).abs() < 0.4);
        assert!((new_box.right() - 1749.0).abs() < 0.5);
        assert!((preview.left() - 1768.0).abs() < 0.5);
        assert!((preview.width() - 76.0).abs() < 0.3);
        assert_eq!(preview.top(), new_box.top());
        assert!(new_box.right() < preview.left() && row.contains_rect(preview));
    }

    #[test]
    fn w25_keyboard_theme_swatch_uses_real_preset_colors_and_respects_clip() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let rect = Rect::from_min_size(pos2(1768.0, 217.0), vec2(76.0, 76.0));
        let clip = rect.translate(vec2(0.0, 3.0)).intersect(rect);
        let mut backgrounds = Vec::new();
        for preset in OskThemePreset::ALL {
            let colors = super::super::steam_skin_osk::OskSkinColors::for_preset(preset);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_settings_keyboard_theme_swatch(&ui.painter().with_clip_rect(clip), rect, colors, 1.9);
            });
            out.textures_delta.clear();
            let shapes = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) => {
                    assert_eq!(s.clip_rect, clip);
                    assert!(rect.contains_rect(r.rect));
                    Some(r)
                }
                _ => None,
            }).collect::<Vec<_>>();
            assert!(shapes.iter().any(|r| r.fill == colors.shell_bg && r.rect != rect));
            assert!(shapes.iter().any(|r| r.fill == colors.key_idle));
            assert!(shapes.iter().any(|r| r.fill == colors.key_accent));
            assert!(!backgrounds.contains(&colors.shell_bg));
            backgrounds.push(colors.shell_bg);
        }
    }

    #[test]
    fn w25_keyboard_theme_does_not_sacrifice_long_labels_or_other_selectors() {
        let s = 1.9;
        let roomy = settings_dropdown_layout(1357.0, s / 1.06, steam_skin_settings::SETTINGS_SELECTOR_WIDTH);
        let small = settings_dropdown_layout(360.0, s / 1.06, steam_skin_settings::SETTINGS_SELECTOR_WIDTH);
        for (base, label, show_theme) in [
            (roomy, 260.0, false), (small, 100.0, true), (roomy, 310.0, true), (roomy, f32::NAN, true),
        ] {
            let next = settings_keyboard_theme_layout(base, label, show_theme);
            assert!(next.theme_swatch_left.is_none());
            assert_eq!(next.columns.selector_right, base.columns.selector_right);
            assert_eq!(next.columns.label_left, base.columns.label_left);
        }
    }

    #[test]
    fn w26_display_refresh_places_the_real_color_card_back_near_o78() {
        let s = 430.0 / 240.0;
        assert!(settings_compact_display_refresh(true, true, "disp-refresh-rate"));
        let height = settings_display_refresh_row_height(34.0, Some(25.0), s);
        let row = Rect::from_min_size(pos2(510.0, 346.0), vec2(1357.0, height));
        let columns = settings_dropdown_columns(row.width(), s, 160.0);
        let legacy = settings_dropdown_box(row, s, columns);
        let compact = settings_display_refresh_selector_box(row, s, columns);
        assert!((height - 88.0).abs() < 0.5);
        assert!((row.bottom() + steam_settings_card_gap(s) - 445.0).abs() < 0.6);
        assert!((compact.height() - 57.3).abs() < 0.2);
        assert!(compact.height() > 44.0 && row.contains_rect(compact));
        assert_eq!((compact.left(), compact.right(), compact.center().y),
                   (legacy.left(), legacy.right(), legacy.center().y));
    }

    #[test]
    fn w26_display_refresh_preserves_real_caption_including_wrapped_support_text() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = 430.0 / 240.0;
        let snippet = "出厂默认 · 120Hz 56 / 60Hz 2006";
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            let p = ui.painter();
            let label = layout_wrapped(p, "刷新率目标", w::font(16.0 * s), Color32::WHITE, 960.0, 2);
            let note = layout_wrapped(p, snippet, w::font(12.0 * s), Color32::GRAY, 960.0, 3);
            let normal = settings_display_refresh_row_height(label.size().y, Some(note.size().y), s);
            assert!((normal - 88.0).abs() < 0.5);
            let wrap = layout_wrapped(p, snippet, w::font(12.0 * s), Color32::GRAY, 125.0, 3);
            let narrow = settings_display_refresh_row_height(label.size().y, Some(wrap.size().y), s);
            assert!(wrap.size().y > note.size().y && narrow > normal);
            assert!(narrow >= label.size().y + wrap.size().y + settings_dropdown_note_gap(true, s));
            assert_eq!(wrap.job.text, snippet);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn w26_display_refresh_compaction_does_not_escape_the_single_launcher_selector() {
        for (root, listed, key) in [
            (false, true, "disp-refresh-rate"), (true, false, "disp-refresh-rate"),
            (true, true, "disp-color-preset"), (false, true, "osk-theme"),
        ] {
            assert!(!settings_compact_display_refresh(root, listed, key));
        }
        assert_eq!(settings_dropdown_note_gap(false, 1.0), 6.0);
        assert!(settings_display_refresh_row_height(10.0, None, 0.5) >= 44.0);
    }

    #[test]
    fn w27_controller_headings_follow_real_inventory_count_and_reference_pitch() {
        let s = 430.0 / 240.0;
        let cs = steam_settings_control_scale(s, true);
        let width = 1357.0;
        let inventory = steam_controller_heading_rect(pos2(510.0, 194.0), width, cs, false);
        let gap = steam_settings_card_gap(s);
        let first_card = inventory.bottom() + gap;
        let pitch = settings_action_card_height(0.0, cs) + gap;
        assert!((first_card - 262.0).abs() < 0.6);
        assert!((pitch - 133.0).abs() < 0.6);
        for (pads, expected) in [(0, 498.0), (1, 631.0), (2, 764.0), (3, 897.0)] {
            // The refresh row remains one real action even with no detected pads.
            let y = first_card + (pads + 1) as f32 * pitch;
            let h = steam_controller_heading_rect(pos2(510.0, y), width, cs, true);
            assert!(h.top() > y && h.width() == width);
            assert!((h.bottom() - expected).abs() < 1.0, "pads={pads}, {h:?}");
        }
    }

    #[test]
    fn w27_controller_headings_paint_the_real_count_and_clip_with_the_pane() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
        let clip = Rect::from_min_max(pos2(204.0, 40.0), pos2(620.0, 260.0));
        let count = "7";
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(clip);
            let inventory = steam_controller_heading_rect(pos2(210.0, 42.0), 395.0, 1.0, false);
            let advanced = steam_controller_heading_rect(pos2(210.0, 176.0), 395.0, 1.0, true);
            let outside = steam_controller_heading_rect(pos2(210.0, 270.0), 395.0, 1.0, true);
            paint_steam_controller_heading(&p, inventory, "已连接的控制器", Some((count, w::font(12.0))), 1.0);
            if advanced.is_positive() {
                paint_steam_controller_heading(&p, advanced, "高级设置", None, 1.0);
            }
            paint_steam_controller_heading(&p, outside, "off screen", None, 1.0);
        });
        out.textures_delta.clear();
        let mut found = Vec::new();
        for shape in &out.shapes {
            let egui::Shape::Text(text) = &shape.shape else { continue; };
            match text.galley.job.text.as_str() {
                "off screen" => panic!("an off-screen heading should not paint"),
                "已连接的控制器" | "高级设置" | "7" => {
                    assert!(clip.contains_rect(shape.clip_rect));
                    assert!(shape.clip_rect.contains_rect(text.galley.rect.translate(text.pos.to_vec2())));
                    found.push(text.galley.job.text.as_str());
                }
                _ => {}
            }
        }
        assert_eq!(found, ["已连接的控制器", count, "高级设置"]);
    }

    #[test]
    fn w27_controller_advanced_heading_cannot_escape_its_one_existing_entry() {
        assert!(steam_controller_advanced_heading(true, CONTROLLER_CALIBRATION_ENTRY));
        assert!(!steam_controller_advanced_heading(false, CONTROLLER_CALIBRATION_ENTRY));
        for key in ["ctrl-test-fixture", "ctrl-refresh", "ctrl-advanced", "ctrl-back-calibration-test", "osk-theme"] {
            assert!(!steam_controller_advanced_heading(true, key), "key={key}");
        }
    }

    #[test]
    fn w28_customization_intro_matches_reference_card_pitch_without_new_items() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let origin = pos2(510.0, 194.0);
        let s = 430.0 / 240.0;
        let title = "界面外观";
        let note = "在这里切换界面皮肤，或选择 Aurora 的本机主题。";
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(view);
            let cs = steam_settings_control_scale(s, true);
            let next = paint_steam_customization_intro(&p, origin, 1357.0, cs, title, note);
            let card_h = steam_field_height(34.0, 25.0, true, s);
            assert!((next - 304.0).abs() < 1.5, "first card {next}");
            assert!((next + card_h + steam_settings_card_gap(s) - 437.0).abs() < 1.5);
        });
        out.textures_delta.clear();
        let texts = out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some((text.galley.job.text.as_str(), text.pos)),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(texts.len(), 2, "only two text shapes; no fake action or preview");
        assert_eq!(texts[0].0, title);
        assert_eq!(texts[1].0, note);
        assert!((texts[0].1.y - 207.3).abs() < 0.4 && texts[1].1.y > 255.0);
        assert_eq!(texts[0].1.x, origin.x);
        assert_eq!(texts[1].1.x, origin.x);
    }

    #[test]
    fn w28_customization_intro_wraps_before_the_original_row_at_small_width() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
        let panel = Rect::from_min_max(pos2(205.0, 42.0), pos2(350.0, 274.0));
        let title = "界面外观";
        let note = "在这里切换界面皮肤，或选择 Aurora 的本机主题。";
        let mut next = 0.0;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(panel);
            next = paint_steam_customization_intro(&p, panel.min, panel.width(), 1.4, title, note);
            let outside = pos2(panel.left(), panel.bottom() + 8.0);
            paint_steam_customization_intro(&p, outside, panel.width(), 1.4, "off screen", "off screen");
        });
        out.textures_delta.clear();
        assert!(next > panel.top() + 58.0 * 1.4 && next < panel.bottom());
        let mut seen = Vec::new();
        for shape in &out.shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                assert!(panel.contains_rect(shape.clip_rect));
                assert!(shape.clip_rect.contains_rect(text.galley.rect.translate(text.pos.to_vec2())));
                if text.galley.job.text == note {
                    assert!(text.galley.rows.len() > 1);
                    assert!(!text.galley.elided, "the supported note fits at this width");
                    assert!(text.pos.y + text.galley.size().y < next);
                }
                seen.push(text.galley.job.text.as_str());
            }
        }
        assert_eq!(seen, [title, note]);
    }

    #[test]
    fn w28_customization_intro_respects_skin_section_child_and_exact_row_key() {
        let key = skin_dropdown::ROW_KEY;
        assert!(steam_customization_intro_visible(true, APPEARANCE, false, key));
        assert!(!steam_customization_intro_visible(false, APPEARANCE, false, key));
        assert!(!steam_customization_intro_visible(true, APPEARANCE, true, key));
        assert!(!steam_customization_intro_visible(true, SYSTEM, false, key));
        for other in ["theme-default", "theme-reload", "osk-theme", "family-pin"] {
            assert!(!steam_customization_intro_visible(true, APPEARANCE, false, other));
        }
    }

    #[test]
    fn w29_text_scale_default_marker_and_card_fit_actual_settings_ruler() {
        let s = 430.0 / 240.0;
        let cs = steam_settings_control_scale(s, true);
        let h = settings_wide_slider_row_height(WideSliderKind::TextScale, cs, true);
        let card = Rect::from_min_size(pos2(510.0, 194.0), vec2(1357.0, h));
        assert!((card.bottom() - 370.0).abs() < 0.6);
        assert!((card.bottom() + steam_settings_card_gap(s) - 382.0).abs() < 0.6);
        let (field, _) = settings_wide_slider_track(card, WideSliderKind::TextScale, cs);
        let [a, b, tip] = settings_text_scale_default_marker(card, field, cs).unwrap();
        let line = primitives::compute_sp_slider_geometry(field, 0.6, cs).track;
        assert_eq!(TEXT_SCALE_STEPS[0], accessibility::DEFAULT_UI_TEXT_SCALE_PCT);
        assert!((tip.x - line.left()).abs() < 0.01);
        assert!((tip.y - 273.0).abs() < 0.5 && (a.y - 261.0).abs() < 0.5);
        assert!((b.x - a.x - 23.0).abs() < 0.5);
        assert_eq!(settings_wide_slider_index(tip.x, 0.6, line, TEXT_SCALE_STEPS.len()), Some(0));
        assert_eq!(settings_wide_slider_index(tip.x, 0.0, line, TEXT_SCALE_STEPS.len()), None);
    }

    #[test]
    fn w29_text_scale_default_marker_is_paint_only_and_legend_moves_within_the_card() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let k = WideSliderKind::TextScale;
        let scale = 1.9;
        let slider = WideSlider { kind: k, steps: TEXT_SCALE_STEPS.len(), enabled: true };
        let draw = |launcher| ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            let h = settings_wide_slider_row_height(k, scale, launcher);
            let card = Rect::from_min_size(pos2(510.0, 194.0), vec2(1357.0, h));
            let field = paint_settings_wide_slider(ui.painter(), card, slider, 0.6, "UI 比例",
                "130%", "", false, scale, launcher);
            let (old_field, _) = settings_wide_slider_track(card, k, scale);
            assert_eq!(field, old_field, "decorative marker cannot change the pointer mapping");
        });
        let mut new = draw(true);
        let mut legacy = draw(false);
        let triangle_count = |output: &egui::FullOutput| output.shapes.iter().filter(|s|
            matches!(&s.shape, egui::Shape::Path(p) if p.points.len() == 3
                && p.fill == steam_skin_settings::COLOR_TEXT_SECONDARY && p.points[2].y < 274.0
                && p.points[2].x < 534.0 && s.clip_rect.contains(p.points[2]))).count();
        let legend_top = |output: &egui::FullOutput| output.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.job.text == t!("Smaller text") => Some(t.pos.y),
            _ => None,
        }).unwrap();
        let observed = (triangle_count(&new), triangle_count(&legacy),
            legend_top(&new), legend_top(&legacy));
        new.textures_delta.clear();
        legacy.textures_delta.clear();
        assert_eq!(observed.0, 1);
        assert_eq!(observed.1, 0);
        assert!(observed.2 + 2.0 < observed.3);
    }

    #[test]
    fn w29_text_scale_marker_does_not_affect_brightness_or_squeeze_into_tiny_cards() {
        let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(20.0, 90.0));
        let (field, _) = settings_wide_slider_track(narrow, WideSliderKind::TextScale, 1.9);
        assert!(settings_text_scale_default_marker(narrow, field, 1.9).is_none());
        for launcher in [true, false] {
            assert_eq!(
                settings_wide_slider_row_height(WideSliderKind::Brightness, 1.9, launcher),
                settings_wide_slider_height(WideSliderKind::Brightness, 1.9),
            );
        }
        assert_eq!(
            settings_wide_slider_row_height(WideSliderKind::TextScale, 1.9, false),
            settings_wide_slider_height(WideSliderKind::TextScale, 1.9),
        );
    }

    #[test]
    fn w30_controller_compact_heading_uses_rendered_inventory_without_losing_calibration() {
        let s = 430.0 / 240.0;
        let cs = steam_settings_control_scale(s, true);
        let width = 1357.0;
        let inventory = steam_controller_heading_rect(pos2(510.0, 194.0), width, cs, false);
        let row_gap = steam_settings_card_gap(s);
        let first = inventory.bottom() + row_gap;
        let pitch = settings_action_card_height(0.0, cs) + row_gap;
        assert!((first - 262.0).abs() < 0.6, "R14 first card must not move");
        for (cards, expected) in [(0, 439.0), (1, 572.0), (2, 764.0), (3, 897.0)] {
            let cursor = first + (cards + 1) as f32 * pitch;
            let origin = pos2(510.0, cursor);
            let heading = steam_controller_advanced_heading_rect(origin, width, cs, cards);
            let full = steam_controller_heading_rect(origin, width, cs, true);
            assert!((heading.bottom() - expected).abs() < 1.0, "cards={cards}, {heading:?}");
            if cards < 2 {
                assert_eq!(heading.top(), cursor);
                assert!(full.bottom() - heading.bottom() > 58.0);
            } else {
                assert_eq!(heading, full);
            }
            let action_row = Rect::from_min_size(pos2(510.0, heading.bottom()),
                vec2(width, settings_action_card_height(0.0, cs)));
            let button = settings_action_field(action_row, cs).unwrap().button;
            assert!(action_row.contains_rect(button) && button.top() > heading.bottom());
        }
    }

    #[test]
    fn w30_controller_inventory_ink_moves_and_short_group_still_paints_clipped_text() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
        let pane = Rect::from_min_max(pos2(205.0, 70.0), pos2(630.0, 299.0));
        let s = 1.08;
        let inv = steam_controller_heading_rect(pos2(210.0, 77.0), 395.0, s, false);
        let group = steam_controller_advanced_heading_rect(pos2(210.0, 227.0), 395.0, s, 1);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(pane);
            paint_steam_controller_heading(&p, inv, "已连接的控制器", Some(("1", w::font(12.0 * s))), s);
            paint_steam_controller_heading(&p, group, "高级设置", None, s);
        });
        let text = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some((t.galley.job.text.clone(),
                t.galley.rect.translate(t.pos.to_vec2()), s.clip_rect)),
            _ => None,
        }).collect::<Vec<_>>();
        out.textures_delta.clear();
        assert_eq!(text.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), ["已连接的控制器", "1", "高级设置"]);
        assert!((text[0].1.center().y - inv.center().y - 2.0 * s).abs() < 0.8);
        assert!((text[1].1.center().y - inv.center().y - 2.0 * s).abs() < 0.8);
        assert!((text[2].1.center().y - group.center().y).abs() < 0.8);
        assert!(text.iter().all(|(_, bounds, clip)| pane.contains_rect(*clip) && clip.contains_rect(*bounds)));
    }

    #[test]
    fn w199_home_library_store_and_recording_keep_distinct_navigation_targets() {
        use super::steam_skin_settings::SteamSettingsCategory as C;
        for reference in [false, true] {
            let live: Vec<_> = steam_theme_nav::rail_entries()
                .filter_map(|entry| gap1a::reference_slot(entry, reference).section())
                .collect();
            let home = live.iter().position(|&s| s == SETTINGS_HOME).unwrap();
            assert_eq!(&live[home..home + 4], &[SETTINGS_HOME, LIBRARY, STORE_SETTINGS, ACCOUNT]);
            assert_eq!(live.last(), Some(&GAME_RECORDING));
            for (s, category) in [(LIBRARY, C::Library), (STORE_SETTINGS, C::Store), (GAME_RECORDING, C::GameRecording)] {
                assert_eq!(live.iter().filter(|&&id| id == s).count(), 1);
                assert_eq!(section_to_steam_category(s), category);
            }
        }
    }

    #[test]
    fn w181_store_is_live_and_not_an_alias_for_general() {
        use super::steam_skin_settings::SteamSettingsCategory;
        assert_ne!(STORE_SETTINGS, FAMILY_READOUT);
        assert_eq!(section_to_steam_category(STORE_SETTINGS), SteamSettingsCategory::Store);
        assert!(is_new_local_steam_category(STORE_SETTINGS));
        assert_eq!(sections()[STORE_SETTINGS].1, t!("Store"));
    }

    #[test]
    fn sections_constants_match_list_order() {
        let s = sections();
        assert_eq!(s[GENERAL].1, t!("General"));
        assert_eq!(s[DOWNLOADS].1, t!("Downloads"));
        assert_eq!(s[STORAGE].1, t!("Storage"));
        assert_eq!(s[LIBRARY].1, t!("Library"));
        assert_eq!(s[NOTIFICATIONS].1, t!("Notifications"));
        assert_eq!(s[CONTROLLER].1, t!("Controller"));
        assert_eq!(s[OVERLAY].1, t!("In-game overlay"));
        assert_eq!(s[APPEARANCE].1, t!("Appearance"));
        assert_eq!(s[ACCOUNT].1, t!("Account"));
        assert_eq!(s[SYSTEM].1, t!("System"));
        assert_eq!(s[FRIENDS_CHAT].1, t!("Friends & Chat"));
        assert_eq!(s[SETTINGS_HOME].1, t!("Home"));
        assert_eq!(s[INTERFACE].1, t!("Interface"));
        assert_eq!(s[CLOUD_READOUT].1, t!("Cloud"));
        assert_eq!(s[FAMILY_READOUT].1, t!("Family"));
        assert_eq!(s[STORE_SETTINGS].1, t!("Store"));
        assert_eq!(s.len(), STORE_SETTINGS + 1);
    }

    #[test]
    fn system_mode_label_preserves_deck_desktop_and_dedicated_odin_rules() {
        let base = super::super::ModeLabelsInput {
            linux_arm64: true,
            odin_session: true,
            steam_deck: false,
            deck_preview: true,
            windowed: false,
            probe: false,
            demo: false,
        };
        assert_eq!(base.system_mode(), t!("Odin 3 game mode"));
        assert_eq!(super::super::ModeLabelsInput { windowed: true, ..base }.system_mode(), t!("Steam Deck preview"));
        assert_eq!(super::super::ModeLabelsInput { probe: true, ..base }.system_mode(), t!("Steam Deck preview"));
        assert_eq!(super::super::ModeLabelsInput { demo: true, ..base }.system_mode(), t!("Steam Deck preview"));
        assert_eq!(super::super::ModeLabelsInput { steam_deck: true, ..base }.system_mode(), t!("Steam Deck"));
        assert_eq!(super::super::ModeLabelsInput { deck_preview: false, ..base }.system_mode(), t!("Big Picture"));
    }

    fn installed_row(app_id: u32, lib: &str, bucket: &str, folder: &str, size_on_disk: u64) -> model::InstalledGame {
        let library = PathBuf::from(lib);
        model::InstalledGame {
            app_id,
            name: folder.into(),
            install_dir: library.join("steamapps").join(bucket).join(folder),
            library,
            size_on_disk,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        }
    }

    #[test]
    fn storage_summaries_separate_soundtracks_from_games_per_library() {
        let lib_a = PathBuf::from("/mnt/internal/Steam");
        let lib_b = PathBuf::from("/mnt/sd/SteamLibrary");
        let copies = vec![
            installed_row(100, "/mnt/internal/Steam", "common", "Game A", 1_000),
            installed_row(101, "/mnt/internal/Steam", "common", "Game B", 2_000),
            // Soundtrack scanned under steamapps/music
            installed_row(200, "/mnt/internal/Steam", "music", "Game A OST", 500),
            // Soundtrack whose folder collided with common, classified via PICS kind
            installed_row(201, "/mnt/internal/Steam", "common", "Colliding OST", 300),
            installed_row(300, "/mnt/sd/SteamLibrary", "common", "Game C", 4_000),
        ];
        let summaries = summarize_libraries(&[lib_a.clone(), lib_b.clone()], &copies, |g| {
            local::is_soundtrack(g) || g.app_id == 201
        });
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].0, lib_a);
        assert_eq!(summaries[0].1.games, 2);
        assert_eq!(summaries[0].1.soundtracks, 2);
        assert_eq!(summaries[0].1.game_bytes, 3_000);
        assert_eq!(summaries[0].1.soundtrack_bytes, 800);
        assert_eq!(summaries[0].1.bytes(), 3_800);

        assert_eq!(summaries[1].0, lib_b);
        assert_eq!(summaries[1].1.games, 1);
        assert_eq!(summaries[1].1.soundtracks, 0);
        assert_eq!(summaries[1].1.game_bytes, 4_000);
        assert_eq!(summaries[1].1.soundtrack_bytes, 0);
    }

    #[test]
    fn storage_detail_formats_games_and_soundtracks_separately() {
        let games_only = local::ContentSummary {
            games: 13,
            soundtracks: 0,
            game_bytes: 2 * 1024 * 1024 * 1024,
            soundtrack_bytes: 0,
        };
        let detail_games = format_storage_detail(games_only, Some(10 * 1024 * 1024 * 1024));
        assert_eq!(
            detail_games,
            format!(
                "{} · {}",
                t!("{n} games · {size}", n = 13, size = ui::bytes(games_only.bytes())),
                t!("{free} free", free = ui::bytes(10 * 1024 * 1024 * 1024)),
            )
        );

        let mixed = local::ContentSummary {
            games: 108,
            soundtracks: 1,
            game_bytes: 50 * 1024 * 1024 * 1024,
            soundtrack_bytes: 256 * 1024 * 1024,
        };
        let detail_mixed = format_storage_detail(mixed, None);
        assert_eq!(
            detail_mixed,
            format!(
                "{} · —",
                t!(
                    "{n} games · {m} soundtracks · {size}",
                    n = 108,
                    m = 1,
                    size = ui::bytes(mixed.bytes()),
                ),
            )
        );
    }

    #[test]
    fn scale_and_scroll_speed_bounds_clamp_cleanly_and_keep_desktop_scale_independent() {
        // Out-of-bounds and non-finite scale values clamp cleanly to [0.85, 1.5] (fallback 1.0).
        assert_eq!(clamp_bp_scale(0.1), 0.85);
        assert_eq!(clamp_bp_scale(0.85), 0.85);
        assert_eq!(clamp_bp_scale(1.5), 1.5);
        assert_eq!(clamp_bp_scale(3.0), 1.5);
        assert_eq!(clamp_bp_scale(0.0), 1.0);
        assert_eq!(clamp_bp_scale(-2.0), 1.0);
        assert_eq!(clamp_bp_scale(f32::NAN), 1.0);
        assert_eq!(clamp_bp_scale(f32::INFINITY), 1.0);

        // Out-of-bounds and non-finite scroll speed values clamp cleanly to [0.75, 4.0] (fallback 2.0).
        assert_eq!(clamp_scroll_speed(0.25), 0.75);
        assert_eq!(clamp_scroll_speed(0.75), 0.75);
        assert_eq!(clamp_scroll_speed(4.0), 4.0);
        assert_eq!(clamp_scroll_speed(9.5), 4.0);
        assert_eq!(clamp_scroll_speed(0.0), 2.0);
        assert_eq!(clamp_scroll_speed(-1.0), 2.0);
        assert_eq!(clamp_scroll_speed(f32::NAN), 2.0);
        assert_eq!(clamp_scroll_speed(f32::NEG_INFINITY), 2.0);

        // Stepping clamps on Left/Right and wraps on A (delta > 1) without mutating desktop zoom.
        let mut prefs = crate::app::Prefs::default();
        prefs.zoom = 1.25;
        prefs.bigpicture_scale = 0.2;
        prefs.bigpicture_scale = step_bp_scale(prefs.bigpicture_scale, -1);
        assert_eq!(prefs.bigpicture_scale, 0.85);
        assert_eq!(prefs.zoom, 1.25);
        for expected in [1.0, 1.15, 1.3, 1.5, 1.5] {
            prefs.bigpicture_scale = step_bp_scale(prefs.bigpicture_scale, 1);
            assert_eq!(prefs.bigpicture_scale, expected);
            assert_eq!(prefs.zoom, 1.25);
        }
        prefs.bigpicture_scale = step_bp_scale(prefs.bigpicture_scale, 2);
        assert_eq!(prefs.bigpicture_scale, 0.85);
        assert_eq!(prefs.zoom, 1.25);

        // Scroll speed stepping bounds.
        assert_eq!(step_scroll_speed(0.5, -1), 0.75);
        assert_eq!(step_scroll_speed(0.75, 1), 1.0);
        assert_eq!(step_scroll_speed(4.0, 1), 4.0);
        assert_eq!(step_scroll_speed(4.0, 2), 0.75);
    }

    #[test]
    fn reduced_motion_themes_and_button_hints_persist_and_preserve_focus() {
        let mut prefs = crate::app::Prefs::default();
        prefs.zoom = 1.35;
        prefs.bigpicture_scale = 1.5;
        prefs.bigpicture_instant_menus = true;
        prefs.smooth_scroll = false;
        prefs.active_theme_id = Some("odin-oled".into());
        prefs.bigpicture_hints = step_button_hints(ButtonHintMode::Auto, 1);
        assert_eq!(prefs.bigpicture_hints, ButtonHintMode::Controller);
        assert_eq!(step_button_hints(ButtonHintMode::Controller, 1), ButtonHintMode::Keyboard);
        assert_eq!(step_button_hints(ButtonHintMode::Keyboard, 1), ButtonHintMode::Keyboard);
        assert_eq!(step_button_hints(ButtonHintMode::Keyboard, 2), ButtonHintMode::Auto);
        assert_eq!(step_button_hints(ButtonHintMode::Auto, -1), ButtonHintMode::Auto);

        let encoded = serde_json::to_string(&prefs).unwrap();
        let decoded: crate::app::Prefs = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.zoom, 1.35);
        assert_eq!(decoded.bigpicture_scale, 1.5);
        assert!(decoded.bigpicture_instant_menus);
        assert!(!decoded.smooth_scroll);
        assert_eq!(decoded.active_theme_id.as_deref(), Some("odin-oled"));
        assert_eq!(decoded.bigpicture_hints, ButtonHintMode::Controller);

        // Gamepad focus remains on the exact row across theme/hint/scale edits,
        // and recovers to the nearest surviving row if a theme-option row vanishes.
        let r0 = Id::unique(("bp-set-row", APPEARANCE, "theme-default"));
        let r1 = Id::unique(("bp-set-row", APPEARANCE, "theme-odin-oled"));
        let r_opt = Id::unique(("bp-set-row", APPEARANCE, "theme-opt-odin-oled-glow"));
        let r2 = Id::unique(("bp-set-row", APPEARANCE, "theme-reload"));
        assert_eq!(resolve_row_focus(Some(r1), &[r0, r1, r_opt, r2], Some(1)), Some(r1));
        assert_eq!(resolve_row_focus(Some(r_opt), &[r0, r1, r2], Some(2)), Some(r2));
        assert_eq!(resolve_row_focus(Some(r_opt), &[r0, r1], Some(5)), Some(r1));
        assert_eq!(resolve_row_focus(Some(r_opt), &[], Some(0)), None);
    }

    #[test]
    fn high_scale_layout_preserves_room_and_wraps_chinese_labels_at_150_percent() {
        for (viewport_w, s) in [(1280.0_f32, 1.38_f32), (1280.0, 1.5), (1920.0, 1.5)] {
            let pad = (48.0 * s).min(viewport_w * 0.1);
            let total_w = viewport_w - 2.0 * pad;
            let nav_w = nav_column_width(total_w, s);
            let right_w = (total_w - nav_w - 30.0 * s).min(1120.0 * s);
            // Left rail stays wide enough for Chinese section labels without starving the right pane.
            assert!(nav_w >= 240.0 * s * 0.95 && nav_w <= total_w * 0.32 + 0.5);
            assert!(right_w >= total_w * 0.58, "right pane too narrow ({right_w}) at {viewport_w} / {s}");
            let val_max = choice_value_max_width(right_w, s);
            let label_room = right_w - 48.0 * s - (val_max + 66.0 * s);
            assert!(label_room >= 200.0, "label room too narrow ({label_room}) at {viewport_w} / {s}");
        }
        // Multi-line Chinese label + note at 150% expands row height instead of clipping.
        let s = 1.5_f32;
        let single_line_h = compute_row_height(26.0 * s, 0.0, false, s);
        let wrapped_cjk_h = compute_row_height(64.0 * s, 72.0 * s, true, s);
        assert!(single_line_h >= 76.0 * s);
        assert!(wrapped_cjk_h > 98.0 * s);
        assert!(wrapped_cjk_h >= 16.0 * s + 64.0 * s + 6.0 * s + 72.0 * s + 16.0 * s);
    }

    #[test]
    fn extended_sections_preserve_existing_indices_and_add_display_and_audio() {
        let s = sections();
        assert_eq!(s[DISPLAY].1, t!("Display"));
        assert_eq!(s[AUDIO].1, t!("Audio"));
        assert_eq!(s[BLUETOOTH].1, t!("Bluetooth"));
        assert_eq!(s[INTERNET].1, t!("Internet"));
        assert_eq!(s[POWER].1, t!("Power"));
        assert_eq!(s[SECURITY].1, t!("Security"));
        assert!(s.len() >= 16);
    }

    #[test]
    fn night_mode_schedule_persists_and_survives_toggle() {
        let mut st = SettingsState::default();
        st.night_mode.use_schedule = true;
        st.night_mode.schedule = display_ergonomics::NightModeSchedule::from_hm(21, 0, 6, 0);
        st.night_mode.color_temp_kelvin = 3400;
        st.color_engine.settings.set_vibrancy(1.3);
        st.color_engine.settings.set_temperature_k(5500);

        // Toggling Night Mode enabled must NOT clear use_schedule.
        st.night_mode.enabled = !st.night_mode.enabled;
        assert!(st.night_mode.enabled);
        assert!(st.night_mode.use_schedule);

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("aurora-disp-color-test-{unique}"));
        let path = dir.join(DISPLAY_COLOR_FILENAME);
        let payload = DisplayColorPersist {
            color_settings: st.color_engine.settings,
            night_mode: st.night_mode,
        };
        save_display_color_to_path(&path, &payload).expect("save display-color.json");
        let loaded = load_display_color_from_path(&path);
        assert!(loaded.night_mode.enabled);
        assert!(loaded.night_mode.use_schedule);
        assert_eq!(loaded.night_mode.schedule.format_window(), "21:00 - 06:00");
        assert_eq!(loaded.night_mode.color_temp_kelvin, 3400);
        assert!((loaded.color_settings.vibrancy - 1.3).abs() < 1e-3);
        assert_eq!(loaded.color_settings.temperature_k, 5500);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_mixer_wpctl_empty_snapshot_does_not_panic_and_clamps_ceiling() {
        let empty = audio_mixer::parse_wpctl_status("");
        assert!(empty.sinks.is_empty());
        assert!(empty.sources.is_empty());
        assert!(empty.streams.is_empty());
        let prefs = audio_mixer::AudioUiPrefs {
            ui_sounds_enabled: true,
            auto_mute_on_unplug: true,
            max_safe_volume_pct: 250,
        };
        assert_eq!(prefs.sanitized().max_safe_volume_pct, audio_mixer::MAX_SAFE_VOLUME_PCT);
    }

    #[test]
    fn nav_row_height_meets_44px_touch_floor_at_odin_scale() {
        let s = 0.67_f32;
        assert!(steam_skin_settings::scaled_rail_row_height(s) >= 44.0);
        assert!(compute_row_height(16.0 * s, 0.0, false, s) >= 44.0);
    }

    #[test]
    fn bluetooth_power_commands_never_touch_wifi_or_rfkill_all() {
        let rfkill = vec![
            bluez_manager::RfkillEntry {
                index: 0,
                name: "hci0".into(),
                raw_type: "Bluetooth".into(),
                kind: bluez_manager::RfkillKind::Bluetooth,
                soft_blocked: true,
                hard_blocked: false,
            },
            bluez_manager::RfkillEntry {
                index: 1,
                name: "phy0".into(),
                raw_type: "Wireless LAN".into(),
                kind: bluez_manager::RfkillKind::Wifi,
                soft_blocked: false,
                hard_blocked: false,
            },
        ];
        for enable in [true, false] {
            let cmds = bluez_manager::build_set_adapter_power_cmds(enable, &rfkill).expect("bt cmds");
            for cmd in &cmds {
                assert!(bluez_manager::validate_safe_radio_command(cmd, &rfkill).is_ok());
                assert!(!cmd.args.iter().any(|a| a == "all" || a == "wifi" || a == "wlan" || a == "1"));
            }
        }
    }

    #[test]
    fn hardware_npu_summary_is_strictly_read_only() {
        let npu = hardware_info::ReadOnlyNpuSummary::parse_read_only(
            "active",
            "balanced",
            Some("42500"),
            Some("41000"),
            Some("39000"),
        );
        assert!(npu.is_read_only());
        assert!(!npu.writable());
    }

    #[test]
    fn live_skin_switch_updates_ctx_temp_data_immediately_without_restart() {
        let ctx = egui::Context::default();
        let mut st = SettingsState::default();
        // Default must be AuroraDefault (zero-regression invariant).
        assert_eq!(st.skin_store.active_skin(), ActiveSkin::AuroraDefault);

        apply_live_skin_with_path(&ctx, &mut st, ActiveSkin::SteamGameMode, None);
        assert_eq!(
            ctx.data(|d| d.get_temp::<ActiveSkin>(Id::unique(ACTIVE_SKIN_CTX_KEY))),
            Some(ActiveSkin::SteamGameMode)
        );
        assert_eq!(current_active_skin(&ctx, &mut st), ActiveSkin::SteamGameMode);

        apply_live_skin_with_path(&ctx, &mut st, ActiveSkin::AuroraDefault, None);
        assert_eq!(
            ctx.data(|d| d.get_temp::<ActiveSkin>(Id::unique(ACTIVE_SKIN_CTX_KEY))),
            Some(ActiveSkin::AuroraDefault)
        );
        assert_eq!(current_active_skin(&ctx, &mut st), ActiveSkin::AuroraDefault);
    }

    #[test]
    fn choice_arrows_are_symmetric_and_at_least_46s_wide() {
        for s in [1.0_f32, 1.25, 1.5] {
            for val_w in [16.0 * s, 90.0 * s, 220.0 * s] {
                let (left_x, val_right_x, right_x, left_hit, right_hit) =
                    choice_arrow_geometry(1000.0, 120.0, 76.0 * s, val_w, s);
                let val_left_x = val_right_x - val_w;
                // Strictly symmetric distance from value edges to left/right arrow centers.
                assert!(((val_left_x - left_x) - (right_x - val_right_x)).abs() <= 1e-3);
                // Pointer/touch hit targets meet >= 46*s QoL invariant and never overlap.
                assert!(left_hit.width() >= 46.0 * s);
                assert!(right_hit.width() >= 46.0 * s);
                assert!(left_hit.right() <= right_hit.left() + 1e-3);
            }
        }
    }

    #[test]
    fn disabled_toggle_toast_uses_explanatory_note_or_fallback() {
        assert_eq!(
            disabled_toggle_toast("Locked while Steam is running"),
            "Locked while Steam is running"
        );
        assert!(!disabled_toggle_toast("   ").is_empty());
    }

    #[test]
    fn steam_rail_width_uses_280px_and_clamps_on_narrow_viewports() {
        // Keep the pre-W06 CI selector, not its obsolete fixed-width assumption.
        assert_eq!(steam_rail_width(1280.0, 1.0), 256.0);
        assert_eq!(steam_rail_width(1920.0, 1.0), 384.0);
        assert!(steam_rail_width(600.0, 1.0) <= 600.0 * 0.34 + 1e-3);
    }

    #[test]
    fn inline_clock_diag_status_reflects_sync_in_progress_and_http_skew() {
        let mut bp = BigPicture::default();
        bp.clock_recovery_status = clock_recovery::ClockRecoveryStatus::SyncInProgress;
        let in_progress = format_clock_diag_status(&bp);
        assert!(in_progress.contains("NTP"));

        bp.clock_recovery_status = clock_recovery::ClockRecoveryStatus::Synced;
        bp.settings.clock_probe = Some((
            Instant::now(),
            ClockDiagSnapshot {
                timedatectl: None,
                chrony: None,
                http_utc: Some(1_800_000_000),
                status: clock_recovery::ClockRecoveryStatus::SkewDetectedViaHttpDate {
                    local_utc: 1_799_999_880,
                    network_utc: 1_800_000_000,
                    delta_secs: -120,
                },
                checked_unix: 1_799_999_880,
            },
        ));
        let skew = format_clock_diag_status(&bp);
        assert!(skew.contains("-120s"));
        assert!(skew.contains("HTTP Date OK"));
    }

    #[test]
    fn family_pin_controller_mut_initializes_and_locks_when_configured() {
        let mut bp = BigPicture::default();
        {
            let ctrl = bp.pin_controller_mut();
            assert!(!ctrl.is_configured());
            assert_eq!(ctrl.state(), family_pin::PinLockState::Unlocked);

            let pin = family_pin::PinCode::from_digits("1234").expect("valid 4-digit pin");
            ctrl.set_pin(&pin);
            assert!(ctrl.is_configured());
            ctrl.lock();
            assert_eq!(ctrl.state(), family_pin::PinLockState::Locked);
        }
        assert!(bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings));
        assert!(bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Store));
    }

    #[test]
    fn storage_entry_drive_health_and_shader_cache_breakdown_are_consistent() {
        let mount = hardware_info::StorageMountSummary {
            label: "/run/media/mmcblk0p1/SteamLibrary".into(),
            mount_point: "/run/media/mmcblk0p1/SteamLibrary".into(),
            kind: hardware_info::classify_storage_kind(std::path::Path::new(
                "/run/media/mmcblk0p1/SteamLibrary",
            )),
            total_bytes: 512_000_000_000,
            available_bytes: 256_000_000_000,
            filesystem: "btrfs".into(),
        };
        assert_eq!(mount.kind, hardware_info::StorageKind::MicroSd);
        assert_eq!(mount.health_level(), hardware_info::DriveHealthLevel::Healthy);
        let badge = mount.format_drive_health_badge(hardware_info::DisplayLocale::En);
        assert!(badge.contains("Healthy"));
        assert!(badge.contains("btrfs"));
    }

    #[test]
    fn keyboard_and_game_recording_sections_map_to_steam_categories() {
        let s = sections();
        assert_eq!(s[KEYBOARD].1, t!("Keyboard"));
        assert_eq!(s[GAME_RECORDING].1, t!("Game Recording"));

        use steam_skin_settings::SteamSettingsCategory as C;
        assert_eq!(section_to_steam_category(GENERAL), C::General);
        assert_eq!(section_to_steam_category(LIBRARY), C::Library);
        assert_eq!(section_to_steam_category(OVERLAY), C::Overlay);
        assert_eq!(section_to_steam_category(ACCOUNT), C::Account);
        assert_eq!(section_to_steam_category(POWER), C::Power);
        assert_eq!(section_to_steam_category(SECURITY), C::Security);
        assert_eq!(section_to_steam_category(KEYBOARD), C::Keyboard);
        assert_eq!(section_to_steam_category(ACCESSIBILITY), C::Accessibility);
        assert_eq!(section_to_steam_category(GAME_RECORDING), C::GameRecording);
        assert_eq!(section_to_steam_category(CLOUD_READOUT), C::Cloud);
        assert_eq!(section_to_steam_category(FAMILY_READOUT), C::Family);
        #[cfg(target_os = "linux")]
        assert_eq!(section_to_steam_category(COMPATIBILITY), C::Compatibility);
    }

    #[test]
    fn keyboard_settings_state_transitions_clamp_and_preserve_languages() {
        assert_eq!(step_osk_theme(OskThemePreset::SteamDeckDefault, 1), OskThemePreset::NightShift);
        assert_eq!(step_osk_theme(OskThemePreset::OdinDark, 2), OskThemePreset::SteamDeckDefault);
        assert_eq!(step_osk_position(OskPositionMode::AutoAvoidFocus, 1), OskPositionMode::DockBottom);
        assert_eq!(step_osk_position(OskPositionMode::DockTop, 2), OskPositionMode::AutoAvoidFocus);

        assert_eq!(step_osk_scale_pct(75, -1), 75);
        assert_eq!(step_osk_scale_pct(100, 1), 105);
        assert_eq!(step_osk_scale_pct(125, 1), 125);
        assert_eq!(step_osk_opacity_pct(60, -1), 60);
        assert_eq!(step_osk_opacity_pct(90, 1), 95);
        assert_eq!(step_osk_opacity_pct(100, 1), 100);
        assert_eq!(step_osk_trackpad_sensitivity_pct(50, -1), 50);
        assert_eq!(step_osk_trackpad_sensitivity_pct(100, 1), 125);
        assert_eq!(step_osk_trackpad_sensitivity_pct(200, 1), 200);

        let mut prefs = OskPreferences::default();
        assert!(prefs.toggle_language(OskInputLanguage::RuRu));
        assert!(prefs.enabled_languages.contains(&OskInputLanguage::RuRu));
        assert!(prefs.toggle_language(OskInputLanguage::RuRu));
        assert!(!prefs.enabled_languages.contains(&OskInputLanguage::RuRu));
        assert!(prefs.toggle_language(OskInputLanguage::EnUsQwerty));
        // Final remaining language cannot be disabled.
        assert!(!prefs.toggle_language(OskInputLanguage::ZhCnPinyin));
        assert_eq!(prefs.enabled_languages, vec![OskInputLanguage::ZhCnPinyin]);
    }

    #[test]
    fn w201_recording_slider_focus_and_activation_are_inert() {
        // Navigation onto/away from the row has no edit intent, even if an
        // old step or an overlapping arrow response is present in that frame.
        for dir in [Some(Dir::Down), Some(Dir::Up)] {
            for pending in [None, Some(-1), Some(1)] {
                for arrows in [(false, false), (true, false), (false, true)] {
                    assert_eq!(recording_slider_input_delta(dir, pending, arrows, (false, false)), None);
                }
            }
        }
        // Activation/body click has no directed tap or D-pad step.
        assert_eq!(recording_slider_input_delta(None, None, (false, false), (false, false)), None);
        // A horizontal key entering from the rail is not an edit to the new row.
        assert_eq!(recording_slider_input_delta(Some(Dir::Right), None, (false, false), (false, false)), None);
        assert_eq!(recording_slider_input_delta(Some(Dir::Left), Some(1), (false, false), (false, false)), None);
    }

    #[test]
    fn w201_recording_slider_edits_only_the_selected_direction_once() {
        let no_tap = (false, false);
        let middle = (false, false);
        let mut quota = 8;
        let mut writes = 0;
        for (dir, pending, want) in [
            (Some(Dir::Down), None, 8),
            (Some(Dir::Left), Some(-1), 4),
            (Some(Dir::Down), None, 4),
            (None, None, 4),
            (Some(Dir::Right), Some(1), 8),
        ] {
            if let Some(delta) = recording_slider_input_delta(dir, pending, no_tap, middle) {
                quota = step_recording_storage_gb(quota, delta);
                writes += 1;
            }
            assert_eq!(quota, want);
        }
        assert_eq!(writes, 2);
        assert_eq!(recording_slider_input_delta(None, None, (true, false), middle), Some(-1));
        assert_eq!(recording_slider_input_delta(None, None, (false, true), middle), Some(1));
        assert_eq!(recording_slider_input_delta(None, None, (true, true), middle), None);
        assert_eq!(recording_slider_input_delta(Some(Dir::Left), Some(-1), no_tap, (true, false)), None);
        assert_eq!(recording_slider_input_delta(Some(Dir::Right), Some(1), no_tap, (false, true)), None);
    }

    #[test]
    fn game_recording_and_charge_limit_state_transitions_clamp_cleanly() {
        use recording::{RecordingMode, RecordingQuality};
        assert_eq!(step_recording_mode(RecordingMode::Off, 1), RecordingMode::Manual);
        assert_eq!(step_recording_mode(RecordingMode::Manual, 1), RecordingMode::Background);
        assert_eq!(step_recording_mode(RecordingMode::Background, 1), RecordingMode::Background);
        assert_eq!(step_recording_mode(RecordingMode::Background, 2), RecordingMode::Off);
        assert_eq!(recording_mode_label(RecordingMode::Off), t!("Off"));
        assert_eq!(recording_mode_label(RecordingMode::Manual), t!("Manual recording"));
        assert_eq!(recording_mode_label(RecordingMode::Background), t!("Background recording"));

        assert_eq!(step_recording_quality(RecordingQuality::Low, 1), RecordingQuality::Medium);
        assert_eq!(step_recording_quality(RecordingQuality::Medium, 1), RecordingQuality::High);
        assert_eq!(step_recording_quality(RecordingQuality::High, 2), RecordingQuality::Low);
        assert_eq!(recording_quality_label(RecordingQuality::Low), t!("Low"));
        assert_eq!(recording_quality_label(RecordingQuality::Medium), t!("Normal"));
        assert_eq!(recording_quality_label(RecordingQuality::High), t!("High"));

        assert_eq!(step_recording_buffer_minutes(5, -1), 5);
        assert_eq!(step_recording_buffer_minutes(30, 1), 45);
        assert_eq!(step_recording_buffer_minutes(120, 1), 120);
        assert_eq!(step_recording_storage_gb(1, -1), 1);
        assert_eq!(step_recording_storage_gb(16, 1), 32);
        assert_eq!(step_recording_storage_gb(64, 1), 64);

        assert_eq!(step_charge_limit_pct(60, -1), 60);
        assert_eq!(step_charge_limit_pct(80, 1), 85);
        assert_eq!(step_charge_limit_pct(100, 1), 100);
    }

    #[test]
    fn active_color_pass_plan_loads_accessibility_without_clobbering_merged_decky_keys() {
        let ctx = egui::Context::default();
        let mut settings = SettingsState::default();
        settings.accessibility_loaded = true;
        settings.accessibility_cfg = accessibility::AccessibilityConfig {
            high_contrast: true,
            reduced_motion: false,
            ui_text_scale_pct: 125,
            colorblind_mode: accessibility::ColorblindFilterMode::Deuteranopia,
            colorblind_strength: 1.0,
            ..Default::default()
        };
        settings.color_loaded = true;

        let mut prefs = crate::app::Prefs::default();
        prefs.bigpicture_instant_menus = true;
        prefs.fps_high_contrast = false;
        prefs.bigpicture_scale = 1.0;

        let published = super::super::publish_decky_live_accessibility_keys(
            &ctx,
            &prefs,
            settings.ensure_accessibility_loaded(),
        );
        assert_eq!(published, (true, true, 125));
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_decky_live_theme_css"), "cached-css".to_owned());
        });

        let plan = settings.active_color_pass_plan(&ctx, "12:00");
        assert!(
            matches!(plan, color_pass::ColorPassPlan::Tier2ViewportOverlay { tint_rgba: [_, _, _, a], .. } if a > 0),
            "expected active Deuteranopia plan, got {plan:?}"
        );

        let (rm, hc, sc, css) = ctx.data(|d| {
            (
                d.get_temp::<bool>(Id::unique("aurora_decky_live_reduced_motion")),
                d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")),
                d.get_temp::<u8>(Id::unique("aurora_decky_live_scale_pct")),
                d.get_temp::<String>(Id::unique("aurora_decky_live_theme_css")),
            )
        });
        assert_eq!(rm, Some(true));
        assert_eq!(hc, Some(true));
        assert_eq!(sc, Some(125));
        assert_eq!(css.as_deref(), Some("cached-css"));
    }

    #[test]
    fn family_pin_rows_includes_remove_pin_only_when_configured_and_unlocked() {
        let mut bp = BigPicture::default();
        // Unconfigured -> no Remove PIN button.
        let rows_unconfigured = family_pin_rows(&mut bp, "test-pin");
        assert!(!rows_unconfigured.iter().any(|r| matches!(r, Row::Button { key, .. } if key == "test-pin-remove")));

        // Configured & Unlocked -> Remove PIN button present.
        let pin = family_pin::PinCode::from_digits("2468").expect("valid pin");
        bp.pin_controller_mut().set_pin(&pin);
        let rows_unlocked = family_pin_rows(&mut bp, "test-pin");
        assert!(rows_unlocked.iter().any(|r| matches!(r, Row::Button { key, .. } if key == "test-pin-remove")));

        // Locked -> Remove PIN button hidden until unlocked.
        bp.pin_controller_mut().lock();
        let rows_locked = family_pin_rows(&mut bp, "test-pin");
        assert!(!rows_locked.iter().any(|r| matches!(r, Row::Button { key, .. } if key == "test-pin-remove")));
    }

    #[test]
    fn power_sleep_policy_contract_round_trip_clamping_and_atomic_save() {
        let def = PowerSleepPolicy::default();
        assert_eq!(def.version, 1);
        assert_eq!(def.ac_sleep_mins, 0);
        assert_eq!(def.battery_sleep_mins, 15);
        assert_eq!(def.ac_dim_mins, 0);
        assert_eq!(def.battery_dim_mins, 5);
        assert!(def.inhibit_during_activity);
        assert_eq!(def.inhibit_what, display_ergonomics::KeepAliveWhat::IdleAndSleep);

        let raw = r#"{
            "version": 99,
            "ac_sleep_mins": 999,
            "battery_sleep_mins": 30,
            "ac_dim_mins": 500,
            "battery_dim_mins": 10,
            "inhibit_during_activity": false,
            "inhibit_what": "bogus",
            "unknown_future_field": true
        }"#;
        let parsed: PowerSleepPolicy = serde_json::from_str::<PowerSleepPolicy>(raw)
            .expect("parse power_sleep_policy.json")
            .sanitized();
        assert_eq!(parsed.version, 99);
        assert_eq!(parsed.ac_sleep_mins, POWER_SLEEP_MAX_MINS);
        assert_eq!(parsed.battery_sleep_mins, 30);
        assert_eq!(parsed.ac_dim_mins, POWER_SLEEP_MAX_MINS);
        assert_eq!(parsed.battery_dim_mins, 10);
        assert!(!parsed.inhibit_during_activity);
        assert_eq!(parsed.inhibit_what, display_ergonomics::KeepAliveWhat::IdleAndSleep);

        let idle_only = PowerSleepPolicy {
            inhibit_what: display_ergonomics::KeepAliveWhat::Idle,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(idle_only.inhibit_what, display_ergonomics::KeepAliveWhat::Idle);

        // Atomic write + read round-trip to temp path.
        let dir = std::env::temp_dir().join(format!(
            "aurora-power-sleep-policy-test-{}",
            std::process::id()
        ));
        let path = dir.join(POWER_SLEEP_POLICY_FILENAME);
        let custom = PowerSleepPolicy {
            version: 1,
            ac_sleep_mins: 0,
            battery_sleep_mins: 30,
            ac_dim_mins: 15,
            battery_dim_mins: 5,
            inhibit_during_activity: true,
            inhibit_what: display_ergonomics::KeepAliveWhat::IdleAndSleep,
        };
        custom.save_to_path(&path).expect("save power_sleep_policy.json");
        let loaded = PowerSleepPolicy::load_from_path(&path);
        assert_eq!(loaded, custom);
        let _ = std::fs::remove_dir_all(&dir);

        // Preset stepping and label formatting.
        assert_eq!(step_power_sleep_preset(0, 1), 5);
        assert_eq!(step_power_sleep_preset(5, -1), 0);
        assert_eq!(step_power_sleep_preset(60, 1), 60);
        assert_eq!(format_power_sleep_mins(0, false), t!("Never sleep"));
        assert_eq!(format_power_sleep_mins(0, true), t!("Never dim"));
    }

    #[test]
    fn active_color_pass_plan_gates_dock_hdr_on_docked_mode() {
        let ctx = egui::Context::default();
        let mut settings = SettingsState::default();
        settings.color_loaded = true;
        settings.accessibility_loaded = true;
        settings.night_mode.enabled = true;
        settings.night_mode.use_schedule = false;
        settings.night_mode.color_temp_kelvin = 3400;

        let mut dock = dock_profile::DockStateMachine::with_defaults();
        let dp_hdr = [dock_profile::ExternalDisplayProbe {
            connector_id: "DP-1".into(),
            connected: true,
            mode: Some(dock_profile::DisplayMode::new(2560, 1440, 120)),
            hdr_active: true,
        }];
        let _ = dock.reconcile_hotplug(&dp_hdr);
        settings.dock_machine = Some(dock);

        assert_eq!(
            settings.active_color_pass_plan(&ctx, "12:00"),
            color_pass::ColorPassPlan::BypassedForHdr
        );

        // Undock -> Handheld SDR must resume Tier-2 color pass instead of staying HDR-bypassed.
        let _ = settings
            .dock_machine
            .as_mut()
            .expect("dock machine")
            .reconcile_hotplug(&[]);
        assert!(matches!(
            settings.active_color_pass_plan(&ctx, "12:00"),
            color_pass::ColorPassPlan::Tier2ViewportOverlay {
                tint_rgba: [_, _, _, a],
                ..
            } if a > 0
        ));

        // Re-dock on DP-1 -> saved per-connector HDR flag re-engages BypassedForHdr.
        let dp_redock = [dock_profile::ExternalDisplayProbe {
            connector_id: "DP-1".into(),
            connected: true,
            mode: Some(dock_profile::DisplayMode::new(2560, 1440, 120)),
            hdr_active: false,
        }];
        let _ = settings
            .dock_machine
            .as_mut()
            .expect("dock machine")
            .reconcile_hotplug(&dp_redock);
        assert_eq!(
            settings.active_color_pass_plan(&ctx, "12:00"),
            color_pass::ColorPassPlan::BypassedForHdr
        );
    }

    #[test]
    fn dock_scaling_label_covers_all_variants() {
        let mut seen = std::collections::HashSet::new();
        for mode in dock_profile::ScalingMode::ALL {
            let label = dock_scaling_label(mode);
            assert!(!label.is_empty());
            assert!(seen.insert(label), "duplicate scaling label: {label}");
        }
        assert_eq!(seen.len(), dock_profile::ScalingMode::ALL.len());
    }

    #[test]
    fn leading_info_top_reveal_and_wrapped_row_height() {
        let first_id = Id::unique("rec-mode");
        let second_id = Id::unique("rec-quality");
        let first_row = Some((first_id, 106.0, 178.0));

        // Returning focus to first_row with a leading Row::Info above it reveals from 0.0
        // when 0.0..=bottom fits in the viewport, so the scroller returns all the way to 0.0.
        let adjusted = adjust_first_row_reveal(Some((106.0, 178.0)), Some(first_id), first_row, 520.0);
        assert_eq!(adjusted, Some((0.0, 178.0)));
        let mut bp = BigPicture::default();
        let sc = bp.scroller("rows");
        sc.target = 200.0;
        let (a, b) = adjusted.expect("adjusted span");
        sc.reveal(a, b, 520.0, 20.0);
        assert_eq!(sc.target, 0.0);

        // If leading info rows exceed the viewport, keep the original first_row span.
        assert_eq!(
            adjust_first_row_reveal(Some((480.0, 560.0)), Some(first_id), Some((first_id, 480.0, 560.0)), 520.0),
            Some((480.0, 560.0))
        );

        // Non-first rows and paused/manual scroll (None) remain unchanged.
        assert_eq!(
            adjust_first_row_reveal(Some((188.0, 260.0)), Some(second_id), first_row, 520.0),
            Some((188.0, 260.0))
        );
        assert_eq!(adjust_first_row_reveal(None, Some(first_id), first_row, 520.0), None);

        // Wrapped SteamOS Row::Info height enforces the standard floor and expands for multi-line text.
        let min_h = steam_wrapped_info_row_height(10.0, 10.0, 1.0);
        assert!(min_h >= steam_skin_settings::STANDARD_ROW_HEIGHT);
        let two_line_h = steam_wrapped_info_row_height(20.0, 42.0, 1.0);
        assert_eq!(two_line_h, 20.0 + 6.0 + 42.0 + 24.0);
        let three_line_h = steam_wrapped_info_row_height(20.0, 63.0, 1.0);
        assert!(three_line_h > two_line_h);
    }
}

#[cfg(test)]
mod responsive_display_metric_tests {
    use super::*;
    #[test]
    fn launcher_metric_is_positive_on_handheld_dock_and_ultrawide_without_a_device_or_dpi_flag() {
        for (w, h, s) in [(1280.0, 800.0, 1.25), (1920.0, 1080.0, 1.8),
            (2560.0, 1440.0, 1.5), (3440.0, 1440.0, 2.0), (800.0, 600.0, 1.0)] {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(w, h));
            let body = Rect::from_min_max(pos2(0.0, 40.0), pos2(w, h - 40.0));
            let unit = launcher_settings_unit(screen, body, s).unwrap();
            assert!(unit > 0.0 && unit <= s);
            assert!(unit * 1920.0 <= w + 0.001);
            assert_eq!(launcher_settings_unit(screen, body, f32::NAN), None);
        }
    }
}
