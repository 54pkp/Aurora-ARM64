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

/// PagedSettingsDialog (sp.css 91371): use the 20vw column, with a 240 logical
/// px minimum. On very narrow/high-zoom windows, preserve the detail pane.
pub(crate) fn steam_rail_width(total_w: f32, s: f32) -> f32 {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let total_w = if total_w.is_finite() && total_w > 0.0 { total_w } else { 0.0 };
    // total_w is already in viewport points: only the CSS px minimum scales.
    (total_w * 0.20).max(steam_skin_settings::MIN_RAIL_WIDTH * s).min(total_w * 0.34)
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
fn default_settings_columns(view: Rect, pad: f32, scale: f32) -> (Rect, Rect) {
    SettingsPageLayout::default_settings_columns(view, pad, scale)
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
    let s = primitives::sanitize_scale(scale);
    (label_h + 24.0 * s).max(64.0 * s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX)
}
fn settings_action_field(row: Rect, scale: f32) -> Option<SettingsActionField> {
    SettingsPageLayout::settings_action_field(row, scale)
}
fn steam_step_value_font(steam_skin: bool, scale: f32) -> egui::FontId {
    if steam_skin { w::font(16.0 * scale) } else { w::font_medium(22.0 * scale) }
}
/// Existing W10/ref rasters: update cards occupy 122 px, the time-zone card
/// 183 px at the 1.9 control scale. Wrapped content remains the lower bound.
fn gap2_system_card_height(measured: f32, control_scale: f32, time_zone: bool) -> f32 {
    measured.max((if time_zone { 96.0 } else { 64.0 }) * primitives::sanitize_scale(control_scale))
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
    SettingsPageLayout::section_to_steam_category(section)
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
    SettingsPageLayout::sections()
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
    SettingsPageLayout::rows(bp, f, ctx, steam_skin, _gap2_system)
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

fn settings_rows_for_skin(bp: &BigPicture, rows: Vec<Row>, steam_skin: bool) -> Vec<Row> {
    SettingsPageLayout::settings_rows_for_skin(bp, rows, steam_skin)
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
    SettingsPageLayout::steam_settings_row_item(focus, ui, painter, id, rect, clip, scale, gap2)
}

fn route_settings_action(
    picked: &mut Option<Act>,
    actions: &mut Vec<Action>,
    activated: bool,
    disabled_note: Option<&str>,
    act: Act,
) {
    SettingsPageLayout::route_settings_action(picked, actions, activated, disabled_note, act)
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
    SettingsPageLayout::draw_columns(bp, ui, f, steam_skin, s)
}

#[cfg(test)]
mod tests;
#[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
tests::register_wave7_root_test!();
