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
/// Stateless settings presentation. Its implementations live in the existing Steam settings-pages
/// module, not in a second renderer. Keep legacy entry points for callers shared by both skins.
struct SettingsPageLayout;

/// Snapshot of the page projection used to draw both skins. The page owns
/// selection, scrolling and effect dispatch; the renderer reports real row bounds.
struct SettingsRowPass {
    area: Rect,
    rows_top: f32,
    x: f32,
    width: f32,
    reduced_motion: bool,
    header_scrolls: bool,
    steam_skin: bool,
    steam_launcher: bool,
    reference: Option<gap1a::Reference>,
    gap_style: Option<gap1a::Reference>,
    gap_group: Option<gap1a::Group>,
    gap2: bool,
    gap2_system: bool,
    gap7_screen: bool,
    gap8_downloads: bool,
    gap1b_cards: bool,
    gap19_security: bool,
    download_unit: Option<f32>,
    controller_inventory: bool,
    visible_controller_cards: usize,
    gap18_inventory: bool,
    gap18_advanced: bool,
    security_grouped: bool,
    security_more_open: bool,
    security_more_id: Id,
    skin_overlay: bool,
    dir: Option<Dir>,
}

type RowBounds = (Id, f32, f32);

struct RenderedSettingsRows {
    height: f32,
    first_row: Option<RowBounds>,
    reveal: Option<RowBounds>,
    rendered_rows: Vec<RowBounds>,
    picked: Option<Act>,
    picked_step: Option<(StepAct, ChoiceChange)>,
}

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
// Keep the existing crate-level stepping API; implementation belongs to each page.
pub(crate) use power::step_charge_limit_pct;
pub(crate) use system::{
    step_recording_buffer_minutes, step_recording_mode, step_recording_quality, step_recording_storage_gb,
};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use system::{SystemGroup, WifiModalState};
use system::{
    AudioProbeSnapshot, BluetoothProbeSnapshot, BtPairModal, ClockDiagSnapshot, ClockProbeReceipt,
    EjectConfirmState, HardwareProbeSnapshot, SettingsClockReadback, current_wake_epoch, insert_gap2_clock,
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
pub(super) use display::{persist_display_color_parts, report_display_color_save};
use display::{
    display_color_labels, load_accessibility_from_disk,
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
use security::{family_pin_rows, w201_security_role, w201_security_summary};
#[cfg(test)]
use security::{self as gap19_presentation, gap19_security_order};
#[cfg(test)]
use display::{
    steam_display_rows, steam_display_with_color_disclosure, load_display_color_from_path, save_display_color_to_path,
    DisplayColorPersist, DISPLAY_COLOR_FILENAME, display_color_action_field,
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

const ACCESSIBILITY_FILENAME: &str = "accessibility.json";
const STORAGE_PREFS_FILENAME: &str = "storage_prefs.json";

fn save_json_atomic(path: &std::path::Path, json: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

pub(crate) fn steam_rail_width(total_w: f32, s: f32) -> f32 {
    SettingsPageLayout::steam_rail_width(total_w, s)
}
pub(crate) fn nav_column_width(total_w: f32, s: f32) -> f32 {
    SettingsPageLayout::nav_column_width(total_w, s)
}
fn default_settings_columns(view: Rect, pad: f32, scale: f32) -> (Rect, Rect) {
    SettingsPageLayout::default_settings_columns(view, pad, scale)
}
fn settings_detail_row(span: egui::Rangef, top: f32, height: f32, scale: f32) -> Rect {
    SettingsPageLayout::settings_detail_row(span, top, height, scale)
}
fn settings_picker_fits(screen: Rect, scale: f32) -> bool {
    SettingsPageLayout::settings_picker_fits(screen, scale)
}
pub(crate) fn compute_row_height(label_h: f32, note_h: f32, has_note: bool, s: f32) -> f32 {
    SettingsPageLayout::compute_row_height(label_h, note_h, has_note, s)
}
fn steam_field_height(label_h: f32, note_h: f32, has_note: bool, s: f32) -> f32 {
    SettingsPageLayout::steam_field_height(label_h, note_h, has_note, s)
}
fn steam_settings_control_scale(scale: f32, launcher: bool) -> f32 {
    SettingsPageLayout::steam_settings_control_scale(scale, launcher)
}
pub(crate) fn resolve_row_focus(current: Option<Id>, rendered: &[Id], fallback_index: Option<usize>) -> Option<Id> {
    SettingsPageLayout::resolve_row_focus(current, rendered, fallback_index)
}
fn layout_wrapped(painter: &egui::Painter, text: &str, font: egui::FontId, color: Color32, max_width: f32, max_rows: usize) -> std::sync::Arc<egui::Galley> {
    SettingsPageLayout::layout_wrapped(painter, text, font, color, max_width, max_rows)
}
fn launcher_settings_unit(screen: Rect, view: Rect, scale: f32) -> Option<f32> {
    SettingsPageLayout::launcher_settings_unit(screen, view, scale)
}
fn follow_row(paused: &mut Option<Id>, row: Option<(Id, f32, f32)>, manual: bool, navigating: bool) -> Option<(f32, f32)> {
    SettingsPageLayout::follow_row(paused, row, manual, navigating)
}
fn adjust_first_row_reveal(reveal: Option<(f32, f32)>, focused: Option<Id>, first_row: Option<(Id, f32, f32)>, view: f32) -> Option<(f32, f32)> {
    SettingsPageLayout::adjust_first_row_reveal(reveal, focused, first_row, view)
}
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn steam_system_group_rect(origin: egui::Pos2, width: f32, scale: f32) -> Rect {
    SettingsPageLayout::steam_system_group_rect(origin, width, scale)
}
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn layout_steam_system_status(p: &Painter, label: &str, value: &str, width: f32, scale: f32) -> SteamSystemStatus {
    SettingsPageLayout::layout_steam_system_status(p, label, value, width, scale)
}
fn settings_action_card_height(label_h: f32, scale: f32) -> f32 {
    SettingsPageLayout::settings_action_card_height(label_h, scale)
}
fn settings_action_field(row: Rect, scale: f32) -> Option<SettingsActionField> {
    SettingsPageLayout::settings_action_field(row, scale)
}
fn steam_step_value_font(steam_skin: bool, scale: f32) -> egui::FontId {
    SettingsPageLayout::steam_step_value_font(steam_skin, scale)
}
fn gap2_system_card_height(measured: f32, control_scale: f32, time_zone: bool) -> f32 {
    SettingsPageLayout::gap2_system_card_height(measured, control_scale, time_zone)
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

impl SettingsState {
    pub(super) fn observe_family_event(
        &mut self, state: &client::State, event: &client::Event, received: Option<FamilyReceiptStamp>,
    ) {
        self.family_readout.observe(state, event, received, FamilyReceiptStamp::now());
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

fn action_row(key: &str, icon: &'static str, label: &str, action: Act) -> Row {
    Row::Button { key: key.into(), icon, label: label.into(), danger: false, checked: false, act: action }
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

fn nav_id(i: usize) -> Id {
    Id::unique(("bp-set-nav", i))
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
    let column_move = SettingsPageLayout::settings_column_move(dir, was, is_nav(was), &bp.settings.root_row_ids,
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
    let security_grouped = gap19_security && security::project(&mut list_rows, security_more_open, w201_security_role);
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
    let RenderedSettingsRows { height, first_row, mut reveal, rendered_rows, picked, picked_step } =
        SettingsRowPass {
            area, rows_top, x, width, header_scrolls, reduced_motion,
            steam_skin, steam_launcher, reference, gap_style, gap_group,
            gap2, gap2_system, gap7_screen, gap8_downloads, gap1b_cards,
            gap19_security, download_unit, controller_inventory, visible_controller_cards, gap18_inventory,
            gap18_advanced, security_grouped, security_more_open, security_more_id, skin_overlay,
            dir,
        }.render(bp, ui, f, list_rows);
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
mod tests;
#[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
tests::register_wave7_root_test!();
