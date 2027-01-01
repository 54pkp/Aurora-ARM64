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

// Only explicitly public rows qualify. The Device group can also contain
// identifiers and diagnostic output that must never be announced.
fn system_version_labels(lang: i18n::Lang) -> [&'static str; 4] {
    [i18n::t!("Aurora version", @lang lang), i18n::t!("OS Version", @lang lang),
        i18n::t!("Kernel", @lang lang), i18n::t!("Mesa Driver", @lang lang)]
}

fn public_system_device_labels(lang: i18n::Lang) -> impl Iterator<Item = &'static str> {
    system_version_labels(lang).into_iter().chain(system::steam_device_sample_labels(lang))
}

pub(super) fn system_version_focus(focus: Option<egui::Id>, lang: i18n::Lang) -> bool {
    focus.is_some_and(|id| public_system_device_labels(lang)
        .any(|label| id == egui::Id::unique(("bp-status", SYSTEM, label))))
}

#[test]
fn w53_system_reader_scope_excludes_unfocused_private_and_cross_section_rows() {
    for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
        assert!(!system_version_focus(None, lang));
        let id = |section, label: &str| Some(egui::Id::unique(("bp-status", section, label)));
        assert!(!system_version_focus(id(SYSTEM, "Device serial"), lang));
        assert!(!system_version_focus(id(SYSTEM, "NPU power status (read-only)"), lang));
        for label in public_system_device_labels(lang) {
            assert!(system_version_focus(id(SYSTEM, label), lang));
            assert!(!system_version_focus(id(ACCOUNT, label), lang));
        }
    }
}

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
    launcher_page_scale: Option<f32>,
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
pub(super) use account::account_avatar_snapshot;
pub(crate) use account::{
    clamp_bp_scale, clamp_scroll_speed, step_bp_scale, step_scroll_speed, step_button_hints,
};
mod notifications;
pub(in crate::bigpicture) use notifications::quick_chat;
#[path = "steam_ui/settings_pages/quick_chat.rs"]
pub(in crate::bigpicture) mod quick_chat_host;
use notifications::notification_provider;
use notifications::*;
pub(crate) use notifications::{
    step_osk_theme, step_osk_position, step_osk_scale_pct, step_osk_opacity_pct,
    step_osk_trackpad_sensitivity_pct,
};
mod dropdowns;
#[cfg(test)]
pub(crate) use dropdowns::apply_live_skin_with_path;
use dropdowns::*;
pub(super) use dropdowns::consume_themes_back;

pub(super) fn layout_checklist_visible(bp: &BigPicture) -> bool { dropdowns::layout_checklist_visible(bp) }
pub(super) fn settings_dropdown_visible(bp: &BigPicture) -> bool {
    downloads::cap_editor_visible(bp) || dropdowns::settings_dropdown_visible(bp)
}

pub(super) fn capture_settings_dropdown(
    bp: &mut BigPicture,
    ctx: &egui::Context,
    presses: &mut Vec<(super::Press, bool)>,
    foreground: bool,
    focused: bool,
) -> SettingsDropdownFrame {
    let mut input = dropdowns::capture_settings_dropdown(bp, ctx, presses, foreground, focused);
    let cap_foreground = foreground && !input.blocks_background;
    input.blocks_background |= downloads::capture_cap_editor(bp, ctx, presses, cap_foreground, focused);
    input
}

pub(super) fn draw_settings_dropdown(
    bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, screen: Rect, input: &SettingsDropdownFrame,
    draw_cancel_footer: impl FnOnce(&mut BigPicture),
) -> bool {
    if downloads::cap_editor_visible(bp) {
        draw_cancel_footer(bp);
        downloads::draw_cap_editor(bp, ui, f, screen);
        return true;
    }
    dropdowns::draw_settings_dropdown(bp, ui, f, screen, input, draw_cancel_footer)
}
pub(crate) use dropdowns::{
    CHOICE_ARROW_HIT_WIDTH, current_active_skin,
    choice_arrow_geometry, step_index, choice_value_max_width,
};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) mod game_input;
pub(super) mod property_input;
pub(super) mod recording_property_input;
mod system;
#[cfg(target_os = "linux")]
pub(super) use system::{cancel_recording_recovery_view,retire_unpresented_recording_recovery};
#[cfg(all(target_os="linux",target_arch="aarch64"))]
pub(super) use system::GameAudioReadback;
mod display;
mod mono_audio;
mod power;
mod controller;
mod downloads;
pub(super) use downloads::queue_readout::StorageIssue;
pub(super) use downloads::current_install_root_preference;
mod security;
// Keep the existing crate-level stepping API; implementation belongs to each page.
pub(crate) use power::step_charge_limit_pct;
pub(crate) use system::{
    step_recording_buffer_minutes, step_recording_mode, step_recording_quality, step_recording_storage_gb,
};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use system::{SystemGroup, WifiModalState};
use system::{
    BluetoothProbeSnapshot, BtPairModal, ClockDiagSnapshot, ClockProbeReceipt, SettingsAudioReadback,
    EjectConfirmState, HardwareProbeSnapshot, SettingsClockReadback, current_wake_epoch, insert_gap2_clock,
    recording_slider_input_delta, network_details_open, enter_network_details,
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
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) use system::{qam_paired_devices, RadioSettingsVisit as QamPairedVisit};
pub(super) use display::{persist_display_color_parts, report_display_color_save};
pub(super) use display::{apply_reader_view,reader_view_snapshot,reader_view_hint_allowed,layout_reader_view_hint,paint_reader_view_hint};
use display::{
    display_color_labels, load_accessibility_from_disk,
    ensure_display_color_loaded, accessibility_rows,
    DISPLAY_COLOR_DISCLOSURE, display_color_group_member,
};
use downloads::{STORAGE_PREFS_FILENAME,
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
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(in crate::bigpicture) use pad_test::{LayoutGyroCalibration, layout_gyro_choices};
mod controller_wizard;
use controller_wizard::Panel as ControllerPanel;
pub(super) use pad_test::input_test;

use super::color_pass;
use super::focus::{Dir, Focus, Hit, Place};
#[path = "steam_ui/settings.rs"]
mod steam_theme_nav;
#[path = "steam_ui/settings_osk_position_dropdown.rs"]
mod osk_position_dropdown;
mod keyboard_preview;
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

use downloads::{StorageDetailParent, StorageEntry, StorageUiPrefs};

pub(crate) use power::{PowerSleepPolicy, POWER_SLEEP_POLICY_FILENAME, POWER_SLEEP_MAX_MINS, POWER_SLEEP_PRESETS_MINS};

const ACCESSIBILITY_FILENAME: &str = "accessibility.json";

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
    crate::bigpicture::steam_ui::settings_paint::rail_width(total_w, s)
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
impl BigPicture {
    /// Route the overlay to the root-owned consent/settings surface. Navigation
    /// on its own neither requests a capture nor supplies any recording grant.
    pub(crate) fn open_recording_authorization(&mut self, now: f64) {
        self.open_settings_at(GAME_RECORDING, now);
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

// Navigation-only display visit used by the SDR editor and the local HDR preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DisplayColorVisit {
    owner: model::SteamId,
    launch: u64,
    connection: Option<u64>,
    epochs: (u64, u64),
    page: u64,
    page_since: u64,
    viewport: egui::ViewportId,
}

const HDR_DISCLOSURE: &str = "disp-hdr-tuning-preview";

// The draft belongs to the Settings visit, not the renderer or the confirmed
// output broker. Context-free Back and rail retirement can discard it directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HdrDraft {
    visit: DisplayColorVisit,
    wake: u64,
    generation: u64,
    revision: u64,
    open: bool,
    steps: [usize; 4],
}

/// Local, same-visit navigation only; no preference or capture authority.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecordingHotkeyStage { Reveal, Active, ReturnRequested, ReturnReveal }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RecordingHotkeyRoute {
    owner: crate::app::ScreenshotUiScope,
    visit: u64,
    opened: u64,
    viewport: egui::ViewportId,
    stage: RecordingHotkeyStage,
}

/// What Big Picture's settings remember while open (including cached probes).
#[derive(Default)]
pub struct SettingsState {
    family_readout: family_readout::FamilyReadout,
    // Current read-only actor visit, never a persisted filtering preference.
    chat_filter: account::chat_filter::UiState,
    /// Transient disclosure UI; contains no account, device or preference data.
    gap1a_fold_toggled: [bool; 4],
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) layout: super::screens::controller_layout::Picker,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) layout_view: super::screens::controller_view::ViewState,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) controller_device_menu: super::screens::controller_device_menu::State,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) controller_templates: super::screens::controller_templates_preview::State,
    section: usize,
    section_initialized: bool,
    quick_chat_owned: bool,
    quick_chat_back_pending: bool,
    // Only a weak cancellation route for the currently painted account-email review.
    email_review_back: Option<notification_provider::notification_email::Back>,
    download_cap_editor: Option<downloads::DownloadCapEditor>,
    download_cap_back_pending: bool,
    download_cap_fenced_on: Option<(egui::ViewportId, u64)>,
    /// Local to this launcher session; no OS clock, timezone or RTC writes.
    gap2_clock_zone: usize,
    steam_theme_nav: steam_theme_nav::Navigation,
    osk_position_dropdown: osk_position_dropdown::PositionDropdown,
    osk_theme_dropdown: osk_position_dropdown::ThemeDropdown,
    keyboard_preview: keyboard_preview::Preview,
    listed_dropdown: ListedDropdown,
    network_details: network_details::Navigation,
    network_transition_focus: Option<(Id, Option<usize>)>,
    // Transient view identity; never the preferred installation drive.
    storage_volume_view: Option<storage_details::VolumeKey>,
    // Transient read-only explanation, never a storage setting or operation.
    storage_other_info: Option<storage_details::RootOtherInfoVisit>,
    // Back can arrive without a Context. The next Storage pass must still
    // validate the exact viewport, account, connection and rendered visit.
    storage_rank_back: Option<(storage_details::StorageRootFocusScope, bool)>,
    storage_volume_tab_ids: Vec<Id>,
    storage_copy_return: Option<downloads::StorageCopyReturn>,
    storage_detail_parent: Option<StorageDetailParent>,
    storage_transition_focus: Option<(Id, Option<usize>)>,
    storage_return_expected: Option<Id>,
    bluetooth_overview_parent: Option<BluetoothOverviewParent>,
    bluetooth_transition_focus: Option<(Id, Option<usize>)>,
    // A local controller-to-Bluetooth navigation lease; no radio permission.
    add_controller_visit: Option<gap18_inventory::AddControllerVisit>,
    controller_hub: Option<ControllerHub>,
    calibration_reset_review: Option<controller::CalibrationResetReview>,
    gap18_advanced_parent: Option<HubBookmark>,
    controller_calibration_parent: Option<ControllerCalibrationParent>,
    controller_calibration_transition: Option<(Id, Option<usize>)>,
    /// Local display-page disclosure only, not a persisted color setting.
    display_color_expanded: bool,
    /// Launcher-only color readout; restores the Display parent's scroll on Back.
    display_color_readout_parent: Option<(f32, f32)>,
    display_color_readout_focus_pending: bool,
    // Strong visit owner; workers and egui temp state hold only Weak. Back,
    // rail reset or replacement of SettingsState retires this editor alone.
    display_color_editor_lease: Option<std::sync::Arc<()>>,
    /// In-memory preview only; never read by the confirmed color broker.
    hdr_preview_draft: Option<HdrDraft>,
    hdr_preview_generation: u64,
    hdr_preview_lease: Option<std::sync::Arc<()>>,
    // Last observed eligibility and actual managed receipt scope (not TTL).
    hdr_preview_output: Option<(bool, Option<((u64,u64,i64,i64),u64,u64,u64)>)>,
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
    // Last actual paired notification draw, scoped to visit, frame and viewport.
    notification_matrix_receipt: Option<(u64, u64, egui::ViewportId)>,
    // An unpainted parent (or another page) has no body to consume Back.
    // Unlike individual row IDs this survives a root reflow.
    root_rendered: bool,
    /// Last focused row index in the right pane for focus recovery on reflow.
    last_row_index: Option<usize>,
    // Actual read-only download app rows from the prior projection. Their
    // semantic identities must never be replaced by a positional fallback.
    download_readout_rows: Vec<Id>,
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
    mono_audio: mono_audio::Panel,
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
    audio_readback: SettingsAudioReadback,
    audio_output_idx: usize,
    audio_input_idx: usize,
    audio_input_muted: bool,
    audio_input_gain_pct: Option<u8>,
    /// Stage 2: BlueZ Bluetooth async snapshot & bounded 15s scan handle (SSH-safe hci*-only).
    bt_cache: Option<(Instant, BluetoothProbeSnapshot)>,
    bt_rx: Option<std::sync::mpsc::Receiver<BluetoothProbeSnapshot>>,
    bt_scan: Option<bluez_manager::BluetoothScanSession>,
    bt_pair_session: Option<std::sync::Arc<bluez_manager::BtPairSession>>,
    bt_pair_origin: Option<system::BtPairOrigin>,
    bt_pair_modal: Option<BtPairModal>,
    bt_forget_confirm: Option<system::BtForgetConfirm>,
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
    eject_back_pending: bool,
    // (page visit, page opening, an already-routed Back edge).
    pub(in crate::bigpicture) network_privacy_back: Option<(u64, u64, bool)>,
    recording_hotkey_route: Option<RecordingHotkeyRoute>,
    /// Wave 26 (`A4`): Native Big Picture Wi-Fi password / hidden-SSID / forget modal state.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    wifi_modal: Option<WifiModalState>,
    /// In-memory, exact-AP presentation of the accepted Settings action only.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    wifi_card_attempt: Option<system::WifiCardAttempt>,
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
    pub(super) fn retire_chat_filter_visit(&mut self) {
        if self.chat_filter.retire() {
            // A hidden policy row must not become the next underlying action.
            self.root_rendered=false;
            self.root_row_ids.clear();
            self.pending_step=None;
            self.last_row_index=None;
            self.last_focus=None;
        }
    }

    /// Synchronous visit retirement, not a menu dismiss or a device change.
    pub(super) fn retire_audio_visit(&mut self) {
        self.audio_readback.retire();
    }

    /// Current logical section, independent of transient rail focus.
    pub(super) fn is_section(&self, section: usize) -> bool {
        self.section == section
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
const VOICE_READOUT: usize = REMOTE_READOUT + 1;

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


type SettingsEffect = Box<dyn FnOnce(&mut BigPicture, &mut Frame, &egui::Context)>;
enum Act {
    Effect(SettingsEffect),
    OpenDownloadCap(downloads::DownloadCapOffer),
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
    InspectStorageCopy(storage_details::StorageCopyRow),
    SelectStorageVolume {
        before: storage_details::VolumeKey,
        after: storage_details::VolumeKey,
    },
}

fn act(f: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context) + 'static) -> Act {
    Act::Effect(Box::new(f))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct DownloadReadoutKey {
    owner: model::SteamId,
    login_epoch: u64,
    app: model::AppId,
}

impl DownloadReadoutKey {
    fn focus_id(self) -> Id {
        Id::unique(("bp-download-readout", self))
    }
}

/// A real adjacent radiogroup, not a dropdown or independently toggled bits.
struct RadioOption {
    key: &'static str,
    label: String,
    selected: bool,
    act: Act,
}

enum Row {
    Radio {
        key: &'static str,
        label: String,
        options: [RadioOption;3],
    },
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
    // Read-only, already-admitted queue row. There is intentionally no Act.
    DownloadReadout {
        identity: DownloadReadoutKey,
        label: String,
        value: String,
    },
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    SystemGroupHeading { group: SystemGroup },
    StorageTabs {
        tabs: Vec<storage_details::VolumeTab>,
        selected: storage_details::VolumeKey,
    },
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
    let rows = SettingsPageLayout::rows(bp, f, ctx, steam_skin, _gap2_system);
    // The existing managed Bluetooth builder remains the sole producer of
    // actual power/scan/refresh rows. The Add route can only focus one of them.
    gap18_inventory::observe_add_rows(bp, f, ctx, steam_skin, &rows);
    rows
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

use downloads::STORAGE_DETAILS_MAX_AGE;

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
    // Only the selected calibration surface owns this passive subscription.
    stick_readback: Option<controller::SelectedStickReadback>,
    panel: ControllerPanel,
    row_index: Option<usize>,
    scroll: f32,
    scroll_target: f32,
}

fn focus_current_section_rail(bp: &mut BigPicture) { SettingsPageLayout::focus_current_section_rail(bp) }
impl SettingsState {
    fn retire_display_color_editor(&mut self) {
        self.display_color_editor_lease = None;
    }

    /// Color-editor-only retirement for real launcher/page/account exit.
    /// No persisted preferences, device state or shared QAM receipt touched.
    pub(super) fn retire_color_navigation(&mut self) {
        self.retire_display_color_editor();
        self.display_color_readout_parent = None;
        self.display_color_readout_focus_pending = false;
        if self.hdr_preview_draft.is_some() || self.hdr_preview_lease.is_some() ||
            self.hdr_preview_output.is_some() {
            self.retire_hdr_preview();
        }
    }

    fn retire_hdr_preview(&mut self) {
        self.hdr_preview_draft = None;
        self.hdr_preview_lease = None;
        self.hdr_preview_output = None;
        // An old painted action must not compare equal after Back or rail ABA.
        self.hdr_preview_generation = self.hdr_preview_generation.saturating_add(1);
    }
}

fn consume_hdr_preview_back(bp: &mut BigPicture, wake: u64) -> bool {
    if bp.settings.section != DISPLAY || bp.in_game() || !bp.settings.root_rendered
        || bp.settings.input_test.is_some() || bp.settings.steam_theme_nav.is_open()
        || bp.settings.display_color_readout_parent.is_some()
        || !listed_dropdown_root(bp) || settings_dropdown_open(bp)
    {
        return false;
    }
    let Some(draft) = bp.settings.hdr_preview_draft else { return false; };
    if draft.generation != bp.settings.hdr_preview_generation
        || draft.visit.page != bp.page_focus_epoch
        || draft.visit.page_since != bp.page_since.to_bits()
        || draft.visit.viewport != egui::ViewportId::ROOT || draft.wake != wake
    {
        bp.settings.retire_hdr_preview();
        return false;
    }
    if !draft.open { return false; }
    bp.settings.retire_hdr_preview();
    let id = Id::unique(("bp-set-row", DISPLAY, HDR_DISCLOSURE));
    bp.focus.take_press();
    bp.focus.suppress_drawer_pointer();
    bp.focus.redirect_direction(id);
    bp.settings.last_focus = Some(id);
    bp.settings.last_row_index = None;
    bp.settings.rows_paused = None;
    bp.settings.pending_step = None;
    true
}

fn back_from_root_body(bp: &mut BigPicture) -> bool { SettingsPageLayout::back_from_root_body(bp) }

/// One active Settings layer handles Back, before the launcher pops the page.
/// The real Customization root, shared by the preview owner and the opener.
pub(super) fn saver_customization_root(bp: &BigPicture) -> bool {
    listed_dropdown_root(bp) && bp.settings.section == APPEARANCE
        && !bp.settings.steam_theme_nav.is_open() && !settings_dropdown_open(bp)
        && !bp.in_game()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SaverPowerVisit {
    owner: model::SteamId,
    login: u64,
    visit: u64,
    since: u64,
    wake: u64,
}

impl SaverPowerVisit {
    fn live(bp: &BigPicture, f: &Frame<'_>) -> Option<Self> {
        let owner = crate::offline_ui::session_owner(&f.app.state)?;
        (bp.active && bp.is_steam_skin() && bp.page() == Page::Settings && !bp.in_game()
            && !f.app.demo && !f.app.exiting && f.app.state.online()
            && f.app.state.launch_epoch != 0
            && !bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Settings))
            .then_some(Self { owner, login: f.app.state.launch_epoch, visit: bp.page_focus_epoch,
                since: bp.page_since.to_bits(), wake: super::screen_saver::saver_wake_epoch() })
    }
    fn same_page(self, bp: &BigPicture) -> bool {
        bp.page() == Page::Settings && bp.settings.section == POWER && bp.is_steam_skin()
            && !bp.in_game() && self.visit == bp.page_focus_epoch && self.since == bp.page_since.to_bits()
            && self.wake == super::screen_saver::saver_wake_epoch()
    }
}

#[derive(Clone, Copy)]
struct SaverPowerOrigin {
    scope: SaverPowerVisit,
    opener: Id,
    scroll: (f32, f32),
    painted_frame: u64,
    back_pending: Option<u64>,
}
impl SaverPowerOrigin {
    fn can_restore(self, current: Option<SaverPowerVisit>, power: bool, root: bool, frame: u64) -> bool {
        power && root && current == Some(self.scope)
            && self.back_pending.is_some_and(|at| frame.checked_sub(at).is_some_and(|age| age <= 2))
    }
}
thread_local! {
    static SAVER_POWER_ORIGIN: std::cell::Cell<Option<SaverPowerOrigin>> = const { std::cell::Cell::new(None) };
}

/// Navigate within the actual Settings visit. open_settings_at would push a
/// second Page::Settings, but SettingsState.section is a singleton, not stack
/// state. Preserve the exact opener and the parent's existing rows scroll.
fn open_saver_power(bp: &mut BigPicture, f: &Frame<'_>, ctx: &egui::Context, opener: Id) {
    if ctx.viewport_id() != egui::ViewportId::ROOT || ctx.will_discard()
        || !saver_customization_root(bp) || !super::handoff::focused(ctx) { return; }
    let Some(scope) = SaverPowerVisit::live(bp, f) else { return; };
    let scroll = bp.scroller("rows");
    let origin = SaverPowerOrigin { scope, opener, scroll: (scroll.pos, scroll.target), painted_frame: ctx.cumulative_frame_nr(), back_pending: None };
    SAVER_POWER_ORIGIN.with(|slot| slot.set(Some(origin)));
    bp.settings.open_at(POWER);
    let scroll = bp.scroller("rows");
    scroll.pos = 0.0; scroll.target = 0.0;
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    SettingsPageLayout::focus_current_section_rail(bp);
    bp.preferred = Some(nav_id(POWER));
    ctx.request_repaint();
}

/// Do not keep the origin while independently navigating the rail.
fn retire_saver_power_on_section_change(bp: &BigPicture) {
    if bp.settings.section != POWER {
        SAVER_POWER_ORIGIN.with(|slot| slot.set(None));
    }
}

/// Back is context-free at this point. Reserve just this edge after all
/// modal and body-to-rail owners; verify the real current login on paint.
fn consume_saver_power_back(bp: &mut BigPicture) -> bool {
    SAVER_POWER_ORIGIN.with(|slot| {
        let Some(mut origin) = slot.get() else { return false; };
        if !origin.scope.same_page(bp) { slot.set(None); return false; }
        origin.back_pending = Some(origin.painted_frame);
        slot.set(Some(origin));
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        true
    })
}

fn observe_saver_power_return(bp: &mut BigPicture, f: &Frame<'_>, ctx: &egui::Context) {
    let Some(origin) = SAVER_POWER_ORIGIN.with(|slot| slot.get()) else { return; };
    let live = SaverPowerVisit::live(bp, f);
    if !origin.scope.same_page(bp) || live != Some(origin.scope)
        || ctx.viewport_id() != egui::ViewportId::ROOT {
        SAVER_POWER_ORIGIN.with(|slot| slot.set(None));
        return;
    }
    // A modal or foreground loss cannot turn a remembered Back into a new
    // navigation after the modal closes. Drop the pending edge, keep only
    // the original route if a fresh explicit Back is later valid.
    let root = listed_dropdown_root(bp) && !settings_dropdown_open(bp)
        && !ctx.will_discard() && super::handoff::focused(ctx);
    let frame = ctx.cumulative_frame_nr();
    if origin.back_pending.is_none() {
        if root { SAVER_POWER_ORIGIN.with(|slot| slot.set(Some(SaverPowerOrigin { painted_frame: frame, ..origin }))); }
        return;
    }
    if ctx.will_discard() { return; }
    if !origin.can_restore(live, true, root, frame) {
        SAVER_POWER_ORIGIN.with(|slot| slot.set(Some(SaverPowerOrigin { back_pending: None, ..origin })));
        return;
    }
    SAVER_POWER_ORIGIN.with(|slot| slot.set(None));
    bp.settings.open_at(APPEARANCE);
    let scroll = bp.scroller("rows");
    scroll.pos = origin.scroll.0; scroll.target = origin.scroll.1;
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.redirect_direction(origin.opener);
    bp.preferred = Some(origin.opener);
    bp.settings.last_focus = Some(origin.opener);
    bp.settings.last_row_index = None;
    bp.settings.nav_paused = None;
    bp.settings.rows_paused = None;
    bp.settings.pending_step = None;
    ctx.request_repaint();
}

#[test]
fn w52_saver_power_return_requires_exact_live_origin_and_fresh_back() {
    let scope = SaverPowerVisit { owner: 42, login: 1, visit: 2, since: 3, wake: 4 };
    let origin = SaverPowerOrigin { scope, opener: Id::new("fixture"), scroll: (40.0, 50.0), painted_frame: 20, back_pending: None };
    assert!(!origin.can_restore(Some(scope), true, true, 21));
    let armed = SaverPowerOrigin { back_pending: Some(20), ..origin };
    assert!(armed.can_restore(Some(scope), true, true, 21));
    assert!(!armed.can_restore(Some(scope), true, true, 23));
    assert!(!armed.can_restore(Some(scope), true, true, 19));
    assert!(!armed.can_restore(None, true, true, 21));
    assert!(!armed.can_restore(Some(scope), true, false, 21));
    assert!(!armed.can_restore(Some(scope), false, true, 21));
    for other in [SaverPowerVisit { owner: 43, ..scope }, SaverPowerVisit { login: 2, ..scope },
        SaverPowerVisit { visit: 3, ..scope }, SaverPowerVisit { since: 4, ..scope },
        SaverPowerVisit { wake: 5, ..scope }] {
        assert!(!armed.can_restore(Some(other), true, true, 21));
    }
    assert_eq!(armed.opener, origin.opener);
    assert_eq!(armed.scroll, (40.0, 50.0));
}

pub(super) fn prepare_chat_filter_root(bp:&mut BigPicture,state:&client::State,
    demo:bool,exiting:bool,ctx:&egui::Context)
{
    account::chat_filter::prepare(bp,state,demo,exiting,ctx);
}

pub(super) fn consume_active_settings_back(bp: &mut BigPicture) -> bool {
    // Context-free callers cannot act on the private draft. Defer only the
    // already-owned Back to its next real root pass, never pop the parent.
    if bp.settings.quick_chat_owned {
        bp.settings.quick_chat_back_pending = true;
        return true;
    }
    if matches!(bp.page(), Page::Settings) && bp.settings.eject_confirm.is_some() {
        // B and the globally bridged Escape belong to the existing sheet.
        // Consume the entire edge here; its next paint has the Context to clear the exact ticket.
        bp.settings.eject_back_pending = true;
        return true;
    }
    if let Some((visit, opened, false)) = bp.settings.network_privacy_back
        && visit == bp.page_focus_epoch && opened == bp.page_since.to_bits()
        && bp.settings.section == OVERLAY && listed_dropdown_root(bp)
        && bp.w21_settings_body_confirm_scope() {
        bp.settings.network_privacy_back = Some((visit, opened, true));
        return true;
    }
    if account::consume_signout_review_back(bp) { return true; }
    if notification_provider::notification_email::consume_back(bp) { return true; }
    if controller::cancel_calibration_reset_back(bp) { return true; }
    if downloads::reserve_cap_back(bp) { return true; }
    if matches!(bp.page(), Page::Settings) {
        if system::cancel_pair_back(bp) { return true; }
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        if system::wifi_back(bp) { return true; }
    }
    (listed_dropdown_root(bp) && consume_listed_back(bp))
        || consume_osk_position_back(bp) || consume_osk_theme_back(bp)
        || keyboard_preview::reserve_back(bp)
        || downloads::reserve_recorded_storage_back(bp)
        || close_storage_details(bp)
        || account::chat_filter::back(bp)
        || SettingsPageLayout::close_display_color_readout(bp)
        || close_network_details(bp) || close_bluetooth_overview(bp)
        || gap18_inventory::back_add(bp)
        || navigate_controller_panel(bp, false) || back_hub(bp) || gap18_inventory::back(bp) || consume_themes_back(bp)
        || (matches!(bp.page(), Page::Settings)
            && super::quick_access::steam_offline_switch::cancel_settings_review(bp))
        || (matches!(bp.page(), Page::Settings) && bp.settings.section == STORE_SETTINGS
            && account::consume_store_preferences_back(bp))
        || consume_hdr_preview_back(bp, current_wake_epoch())
        || back_from_root_body(bp)
        || consume_saver_power_back(bp)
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

use downloads::gap8_download_key;

/// The settings page: scrollable sections on the left, scrollable rows on the right.
// Stable event x channel coordinates. Never focus a cell not registered in
// the actual previous draw, and never interpret a direction as activation.
fn notification_matrix_position(source: Id, rendered: &[Id]) -> Option<(usize,usize)> {
    let id = |key: &str| Id::unique(("bp-set-row", NOTIFICATIONS, key));
    if !rendered.contains(&source) { return None; }
    notifications::NOTIFICATION_PAIR_KEYS.iter().enumerate().find_map(|(row, keys)|
        keys[..2].iter().position(|key| id(key) == source).map(|column| (row,column)))
}

fn notification_matrix_neighbour(source: Id, dir: Dir, rendered: &[Id]) -> Option<Id> {
    let id = |key: &str| Id::unique(("bp-set-row", NOTIFICATIONS, key));
    let (r,c) = notification_matrix_position(source, rendered)?;
    let (dr,dc) = match dir { Dir::Left => (0,-1), Dir::Right => (0,1), Dir::Up => (-1,0), Dir::Down => (1,0) };
    let (mut row,mut column) = (r as isize,c as isize);
    loop {
        row += dr; column += dc;
        let key = *notifications::NOTIFICATION_PAIR_KEYS.get(usize::try_from(row).ok()?)?
            .get(..2)?.get(usize::try_from(column).ok()?)?;
        let target = id(key);
        if rendered.contains(&target) { return Some(target); }
    }
}

fn notification_matrix_receipt_id(viewport: egui::ViewportId) -> Id {
    Id::unique(("w46-notification-matrix-render", viewport))
}

fn notification_matrix_current(receipt: Option<(u64,u64,egui::ViewportId)>, frame: u64,
    visit: u64, viewport: egui::ViewportId) -> bool {
    receipt.is_some_and(|(previous, previous_visit, previous_viewport)|
        previous.checked_add(1) == Some(frame) && previous_visit == visit && previous_viewport == viewport)
}


type AccountNoticeScope=(model::SteamId,u64,u64,egui::ViewportId);

#[derive(Clone)]
struct AccountMatrixReceipt {
    scope: AccountNoticeScope,
    frame: u64,
    rows: Vec<Id>,
    visible: Vec<(Id,Rect,bool,bool)>,
}
impl AccountMatrixReceipt {
    fn precedes(&self, scope:AccountNoticeScope, frame:u64)->bool {
        self.scope==scope && self.frame.checked_add(1)==Some(frame)
    }
    fn presented(&self,scope:AccountNoticeScope,frame:u64,witness:(Id,Rect,bool,bool))->bool{
        self.precedes(scope,frame)&&self.visible.contains(&witness)
    }
}

#[derive(Clone,Copy)]
struct AccountNoticeBookmark { owner:model::SteamId, login:u64, viewport:egui::ViewportId, cell:Id }
impl AccountNoticeBookmark {
    fn matches(self,scope:AccountNoticeScope)->bool {
        (self.owner,self.login,self.viewport)==(scope.0,scope.1,scope.3)
    }
}
#[derive(Clone,Copy)]
struct AccountNoticeRestore { scope:AccountNoticeScope, cell:Id, waiting_at:Id }

fn account_matrix_receipt_key(viewport:egui::ViewportId)->Id {Id::new(("w48-account-matrix",viewport))}
fn account_matrix_bookmark_key(viewport:egui::ViewportId)->Id {Id::new(("w48-account-bookmark",viewport))}
fn account_matrix_restore_key(viewport:egui::ViewportId)->Id {Id::new(("w48-account-restore",viewport))}

// Preserve the original delivery-only fixture API and physical cell IDs.
#[cfg(test)]
fn account_matrix_cell(row:usize,col:usize)->Option<Id> {
    Some(Id::unique(("bp-set-row",NOTIFICATIONS,notification_provider::matrix_key(row,col)?.as_str())))
}
fn account_matrix_nav_cell(row:usize,col:usize)->Option<Id> {
    Some(Id::unique(("bp-set-row",NOTIFICATIONS,notification_provider::matrix_navigation_key(row,col)?.as_str())))
}
fn account_matrix_neighbour(source: Id, dir: Dir, rows: &[Id]) -> Option<Id> {
    // The key catalogue is static; enablement and ordering come exclusively
    // from this visit's immediately preceding, real painter receipt.
    static ADDRESSES: std::sync::OnceLock<std::collections::HashMap<Id, (usize, usize)>> =
        std::sync::OnceLock::new();
    let addresses = ADDRESSES.get_or_init(|| {
        (0..notification_provider::matrix_navigation_len()).flat_map(|row| {
            (0..4).filter_map(move |col| Some((account_matrix_nav_cell(row, col)?, (row, col))))
        }).collect()
    });
    notifications::four_column_neighbour(source, dir, rows, |id| addresses.get(&id).copied())
}

#[test]
fn w48_account_matrix_traversal_stays_same_axis_and_checks_scope() {
    let a=account_matrix_cell(0,1).unwrap();let b=account_matrix_cell(1,1).unwrap();
    let c=account_matrix_cell(3,1).unwrap();let last=account_matrix_cell(3,2).unwrap();
    let rows=vec![a,b,c,last];
    assert_eq!(account_matrix_neighbour(a,Dir::Down,&rows),Some(b));
    assert_eq!(account_matrix_neighbour(b,Dir::Down,&rows),Some(c)); // unreturned category skipped
    assert_eq!(account_matrix_neighbour(c,Dir::Right,&rows),Some(last));
    assert_eq!(account_matrix_neighbour(last,Dir::Right,&rows),None);
    let mail=account_matrix_nav_cell(0,0).unwrap();
    let popup=account_matrix_nav_cell(0,1).unwrap();
    let mail_only=account_matrix_nav_cell(9,0).unwrap();
    let all=vec![mail,popup,a,mail_only,c,last];
    assert_eq!(account_matrix_neighbour(mail,Dir::Right,&all),Some(popup));
    assert_eq!(account_matrix_neighbour(popup,Dir::Left,&all),Some(mail));
    assert_eq!(account_matrix_neighbour(mail,Dir::Down,&all),Some(mail_only));
    assert_eq!(account_matrix_neighbour(mail_only,Dir::Right,&all),None);
    assert_eq!(account_matrix_neighbour(c,Dir::Right,&all),Some(last));
    assert_eq!(account_matrix_neighbour(last,Dir::Right,&all),None);
    assert_eq!(account_matrix_neighbour(a,Dir::Left,&rows),None);
    let scope=(7,9,11,egui::ViewportId::ROOT);
    let rect=Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(60.0,55.0));
    let witness=(a,rect,true,true);
    let receipt=AccountMatrixReceipt{scope,frame:3,rows,visible:vec![witness]};
    assert!(receipt.precedes(scope,4));
    assert!(receipt.presented(scope,4,witness));
    assert!(!receipt.presented(scope,4,(a,rect,false,true))); // changed true readback
    assert!(!receipt.presented(scope,4,(a,rect,true,false))); // newly pending
    assert!(!receipt.presented(scope,4,(a,rect.translate(egui::vec2(0.0,5.0)),true,true)));
    assert!(!receipt.presented(scope,4,(b,rect,true,true))); // not actually visible
    assert!(!receipt.presented(scope,5,witness));
    assert!(!receipt.precedes((8,9,11,scope.3),4));
    assert!(!receipt.precedes((7,10,11,scope.3),4));
    assert!(!receipt.precedes((7,9,12,scope.3),4));
    assert!(!receipt.precedes(scope,5));
    let bookmark=AccountNoticeBookmark{owner:7,login:9,viewport:scope.3,cell:a};
    assert!(bookmark.matches((7,9,12,scope.3)));
    assert!(!bookmark.matches((7,10,12,scope.3)));
}

fn qam_audio_settings_row(direction: super::steam_ui::qam::quick_settings::AudioDirection) -> Id {
    Id::unique(("bp-set-row", AUDIO, direction.settings_key()))
}

/// A QAM shortcut selects only the existing row after it has actually
/// registered in this new Settings visit. It never opens a chooser, restores
/// an old endpoint or submits an action on that first pass.
fn prepare_qam_audio_focus(bp: &mut BigPicture, ui: &Ui, f: &Frame<'_>) -> Option<Id> {
    let visit = bp.qam_audio_return.as_ref()?;
    let ctx = ui.ctx();
    let valid = bp.active && bp.is_steam_skin() && !bp.in_game()
        && bp.page() == Page::Settings && bp.settings.section == AUDIO
        && bp.stack.len() == visit.depth + 1 && bp.page_focus_epoch == visit.child_visit
        && !f.app.demo && !f.app.exiting && !f.app.login.cancelling && f.app.login.signing_in.is_none()
        && visit.recall.same_identity(&f.app.state, f.app.qam_identity_epochs().0,
            ctx.viewport_id(), ctx.pixels_per_point().to_bits())
        && !bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Settings);
    if !valid {
        bp.qam_audio_return = None;
        bp.qam_return_section = None;
        return None;
    }
    if !visit.focus_pending { return None; }
    let elapsed = f.now - visit.opened;
    let direction = visit.recall.direction;
    let deliberate = bp.focus.last_dir.is_some() || f.stick_scroll != 0. || f.lt || f.rt
        || f.lb || f.rb || f.x || f.y || f.start || bp.focus.take_press();
    let pointer = ui.input(|i| i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released());
    if deliberate || !elapsed.is_finite() || !(0.0..=2.5).contains(&elapsed)
        || !super::handoff::focused(ctx) || bp.pin_modal_open() || bp.osk_open()
        || settings_dropdown_open(bp) || (pointer && elapsed > 0.15)
    {
        if let Some(visit) = bp.qam_audio_return.as_mut() { visit.focus_pending = false; }
        return None;
    }
    if pointer || ctx.will_discard() {
        ctx.request_repaint();
        return None;
    }
    Some(qam_audio_settings_row(direction))
}

#[test]
fn w52_qam_audio_settings_target_is_the_existing_direction_device_not_gain() {
    use super::steam_ui::qam::quick_settings::AudioDirection;
    let output = qam_audio_settings_row(AudioDirection::Output);
    let input = qam_audio_settings_row(AudioDirection::Input);
    assert_eq!(output, Id::unique(("bp-set-row", AUDIO, "audio-output-device")));
    assert_eq!(input, Id::unique(("bp-set-row", AUDIO, "audio-input-source")));
    assert_ne!(output, input);
}

pub fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame) -> f32 {
    controller::reconcile_calibration_reset(bp, f, ui.ctx());
    let audio_focus = prepare_qam_audio_focus(bp, ui, f);
    prepare_chat_filter_root(bp,&f.app.state,f.app.demo,f.app.exiting,ui.ctx());
    if bp.settings.section != AUDIO || f.app.demo { bp.settings.retire_audio_visit(); }
    // The same ROOT counters can recur in another egui context. The proof
    // must be present in this context's own memory as well as this visit.
    let account_key=account_matrix_receipt_key(ui.ctx().viewport_id());
    let account=ui.ctx().data(|d|d.get_temp::<AccountMatrixReceipt>(account_key));
    let account_scope=notification_provider::matrix_scope(bp,f,ui.ctx());
    if bp.is_steam_skin() && bp.settings.section==NOTIFICATIONS
        && !bp.focus.by_pointer && !settings_dropdown_open(bp) && !settings_dropdown_closed_this_frame(bp,ui.ctx())
        && !bp.settings.steam_theme_nav.is_open() && bp.settings.controller_hub.is_none()
        && bp.settings.gap18_advanced_parent.is_none()
        && let (Some(prior),Some(scope))=(account.as_ref(),account_scope)
        && prior.precedes(scope,ui.ctx().cumulative_frame_nr())
        && let (Some((from,_)),Some(dir))=(bp.focus.direction_source(),bp.focus.last_dir)
        && let Some(target)=account_matrix_neighbour(from,dir,&prior.rows)
            .or_else(||notifications::four_column_edge(from,dir,&prior.rows,
                &bp.settings.root_row_ids,bp.focus.current))
    {
        bp.focus.take_press();
        bp.focus.redirect_direction(target);
        bp.settings.last_focus=Some(target);
        bp.settings.rows_paused=None;
        bp.focus.last_dir=None;
    }
    let matrix_receipt_id = notification_matrix_receipt_id(ui.ctx().viewport_id());
    let context_receipt = ui.ctx().data(|d| d.get_temp::<(u64,u64,egui::ViewportId)>(matrix_receipt_id));
    if bp.is_steam_skin() && bp.settings.section == NOTIFICATIONS
        && !bp.focus.by_pointer && !settings_dropdown_open(bp) && !settings_dropdown_closed_this_frame(bp, ui.ctx())
        && !bp.settings.steam_theme_nav.is_open() && bp.settings.controller_hub.is_none()
        && bp.settings.gap18_advanced_parent.is_none()
        && bp.settings.notification_matrix_receipt == context_receipt
        && notification_matrix_current(context_receipt,
            ui.ctx().cumulative_frame_nr(), bp.page_focus_epoch, ui.ctx().viewport_id())
        && let (Some((from, _)), Some(dir)) = (bp.focus.direction_source(), bp.focus.last_dir)
        && let Some(target) = notification_matrix_neighbour(from, dir, &bp.settings.root_row_ids)
            // Right at the last column stays on that actual cell instead of
            // wandering to a top bar or another setting. Left at Pop-ups
            // still uses the ordinary return-to-rail path.
            .or_else(|| (dir == Dir::Right
                && notification_matrix_position(from, &bp.settings.root_row_ids).is_some_and(|(_,c)| c==1))
                .then_some(from))
    {
        bp.focus.take_press(); // A bundled with direction cannot toggle the arrival cell.
        bp.focus.redirect_direction(target);
        bp.settings.last_focus = Some(target);
        bp.settings.rows_paused = None;
        bp.focus.last_dir = None; // Arrived: do not pass the same left/right edge to rail navigation.
    }
    // A page early-return or overlay may not leave a stale matrix receipt.
    bp.settings.notification_matrix_receipt = None;
    ui.ctx().data_mut(|d| d.remove::<(u64,u64,egui::ViewportId)>(matrix_receipt_id));
    let height = SettingsPageLayout::draw_page(bp, ui, f);
    if let Some(target) = audio_focus {
        // Real current row registration is authoritative, including a
        // provider's disabled/unknown presentation. No guessed row focus.
        if bp.settings.root_rendered && bp.settings.root_row_ids.contains(&target)
            && bp.focus.exists(target) && !ui.ctx().will_discard()
        {
            bp.focus.take_press();
            bp.focus.redirect_direction(target);
            bp.settings.last_focus = Some(target);
            bp.settings.last_row_index = bp.settings.root_row_ids.iter().position(|id| *id == target);
            bp.settings.rows_paused = None;
            if let Some(visit) = bp.qam_audio_return.as_mut() { visit.focus_pending = false; }
        }
        ui.ctx().request_repaint();
    }
    let scope=notification_provider::matrix_scope(bp,f,ui.ctx());
    let frame=ui.ctx().cumulative_frame_nr();
    let painted=ui.ctx().data(|d|d.get_temp::<AccountMatrixReceipt>(account_key))
        .is_some_and(|receipt|Some(receipt.scope)==scope && receipt.frame==frame);
    if !painted {ui.ctx().data_mut(|d|d.remove::<AccountMatrixReceipt>(account_key));}
    if bp.page() != Page::Settings || bp.settings.section != AUDIO || f.app.demo {
        bp.settings.retire_audio_visit();
    }
    prepare_chat_filter_root(bp,&f.app.state,f.app.demo,f.app.exiting,ui.ctx());
    height
}

#[cfg(test)]
#[test]
fn w11_matrix_skips_missing_cells_and_leaves_real_edges_to_standard_navigation() {
    let id = |s: &str| Id::unique(("bp-set-row", NOTIFICATIONS, s));
    let all: Vec<_> = notifications::NOTIFICATION_PAIR_KEYS.iter()
        .flat_map(|keys| keys[..2].iter().map(|key| id(key))).collect();
    let origin = id("notif-achievements");
    assert_eq!(notification_matrix_neighbour(origin, Dir::Right, &all), Some(id("notif-achievements-sound")));
    assert_eq!(notification_matrix_neighbour(origin, Dir::Left, &all), None);
    // Preserve the old same-column/skip-missing assertions, now in the actual
    // official friend game-start, online, direct chat order.
    assert_eq!(notification_matrix_neighbour(id("notif-screenshot-sound"), Dir::Down, &all), Some(id("notif-recording-sound")));
    assert_eq!(notification_matrix_neighbour(id("notif-recording-sound"), Dir::Down, &all), Some(id("notif-friend-ingame-sound")));
    assert_eq!(notification_matrix_neighbour(id("notif-recording"), Dir::Right, &all), Some(id("notif-recording-sound")));
    let no_recording: Vec<_> = all.iter().copied().filter(|&k| k != id("notif-recording-sound")).collect();
    assert_eq!(notification_matrix_neighbour(id("notif-screenshot-sound"), Dir::Down, &no_recording), Some(id("notif-friend-ingame-sound")));
    let subset: Vec<_> = no_recording.into_iter().filter(|&k| k != id("notif-screenshot-sound")).collect();
    assert_eq!(notification_matrix_neighbour(id("notif-downloads-sound"), Dir::Down, &subset), Some(id("notif-friend-ingame-sound")));
    assert!(notification_matrix_neighbour(id("notif-screenshot-sound"), Dir::Down, &subset).is_none());
    assert_eq!(notification_matrix_neighbour(id("notif-friend-ingame-sound"), Dir::Left, &all), Some(id("notif-friend-ingame")));
    assert_eq!(notification_matrix_neighbour(id("notif-friend-ingame"), Dir::Down, &all), Some(id("notif-friend-online")));
    assert_eq!(notification_matrix_neighbour(id("notif-friend-online"), Dir::Down, &all), Some(id("notif-chat-message-toast")));
    assert!(notification_matrix_neighbour(id("notif-chat-message-sound"), Dir::Right, &all).is_none());
    assert!(notification_matrix_neighbour(id("notif-achievements-ingame"), Dir::Right, &all).is_none());
    let frame = Some((6,9,egui::ViewportId::ROOT));
    assert!(notification_matrix_current(frame,7,9,egui::ViewportId::ROOT));
    assert!(!notification_matrix_current(frame,6,9,egui::ViewportId::ROOT));
    assert!(!notification_matrix_current(frame,8,9,egui::ViewportId::ROOT));
    assert!(!notification_matrix_current(frame,7,10,egui::ViewportId::ROOT));
    assert!(!notification_matrix_current(frame,7,9,egui::ViewportId::from_hash_of("other")));
    assert!(!notification_matrix_current(None,7,9,egui::ViewportId::ROOT));
}

#[cfg(test)]
mod tests;
#[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
tests::register_wave7_root_test!();
