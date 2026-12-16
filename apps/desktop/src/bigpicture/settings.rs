//! Big Picture & Steam Deck settings: couch- and handheld-friendly sections on
//! the left, scrollable settings rows on the right. Left/Right step choices
//! (returning to the section rail from the leftmost value or non-choice rows),
//! A toggles/advances, and slow filesystem/hardware queries are TTL-cached.

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) mod game_input;
mod pad_details;
mod pad_test;
pub(super) use pad_test::input_test;

use super::focus::{Dir, Place};
use super::steam_skin_settings;
use super::steam_skin_switch::{ActiveSkin, SkinPreferenceStore};
use super::system::{
    audio_mixer, color_adjust, display_ergonomics, dock_profile, family_pin, hardware_info,
    net_diag,
    power::{ConfirmContext, ConfirmFocus, ConfirmModal, DestructiveAction, active_download_id},
    wifi_clock,
};
use super::{BigPicture, ButtonHintMode, Frame, Page, paint};
use crate::builtin::downloads::{DownloadSettings, Downloads};
use crate::builtin::settings::{AppFlags, FpsCorner};
use client::Command;
use egui::{Align2, Color32, CornerRadius, Id, Rect, Stroke, StrokeKind, Ui, pos2, vec2};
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
}

/// What Big Picture's settings remember while open (including cached probes).
#[derive(Default)]
pub struct SettingsState {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) layout: super::screens::controller_layout::Picker,
    section: usize,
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
    color_engine: color_adjust::DisplayColorEngine,
    /// UI-selected color temperature in Kelvin (`2700..=9300 K`, default `6500 K`).
    display_temp_k: Option<u32>,
    /// Stage 2: Night Mode schedule and warmth configuration.
    night_mode: display_ergonomics::NightModeConfig,
    /// Stage 2: Docked / Handheld external display profile state machine.
    dock_machine: Option<dock_profile::DockStateMachine>,
    /// Stage 2: Cold-boot clock sync guard (`clock_anchor.json`).
    clock_guard: Option<wifi_clock::ClockGuard>,
    clock_guard_loaded: bool,
    /// Stage 2: Audio mixer UI preferences & device selection state.
    audio_prefs: audio_mixer::AudioUiPrefs,
    audio_output_idx: usize,
    audio_input_muted: bool,
    audio_input_gain_pct: Option<u8>,
    /// Stage 2: Family View / Lock Screen PIN controller.
    pin_controller: Option<family_pin::PinLockController>,
}

impl SettingsState {
    pub(super) fn stop_input_test(&mut self) {
        self.input_test = None;
    }

    /// Open on this section (previews, Quick Access shortcuts).
    pub fn open_at(&mut self, section: usize) {
        self.stop_input_test();
        self.section = section.min(sections().len().saturating_sub(1));
        self.confirm_until = 0.0;
        self.signout_guard = None;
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

    /// Sync live Display Color & Night Mode state with `egui::Context` temp storage
    /// (shared with Quick Access Menu) and evaluate the 2-Tier SDR color pipeline plan.
    ///
    /// Strictly bypasses whenever native HDR or Auto-HDR is active (`BypassedForHdr`).
    pub(super) fn active_color_pass_plan(
        &mut self,
        ctx: &egui::Context,
        clock_hm: &str,
    ) -> super::color_pass::ColorPassPlan {
        if let Some(cfg) = ctx.data(|d| {
            d.get_temp::<display_ergonomics::NightModeConfig>(Id::unique("aurora_night_mode_config"))
        }) && cfg != self.night_mode
        {
            self.night_mode = cfg;
        }
        if let Some(eng) = ctx.data(|d| {
            d.get_temp::<color_adjust::DisplayColorEngine>(Id::unique("aurora_display_color_engine"))
        }) && eng != self.color_engine
        {
            self.color_engine = eng;
            self.display_temp_k = None;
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
            let plan = d.active_plan();
            plan.auto_hdr_preserved || plan.hdr_enabled
        });
        let hdr_or_auto_hdr_active =
            self.color_engine.hdr_guard.is_hdr_protected() || env_hdr || dock_hdr;

        let night_active = self.night_mode.enabled
            && (!self.night_mode.use_schedule
                || parse_clock_minute_of_day(clock_hm)
                    .is_some_and(|m| self.night_mode.schedule.is_active_at(m)));
        let night_mode_strength = if night_active {
            let k = f32::from(self.night_mode.clamped_kelvin());
            let span = (super::color_pass::TEMPERATURE_DEFAULT_K
                - super::color_pass::TEMPERATURE_MIN_K) as f32;
            ((super::color_pass::TEMPERATURE_DEFAULT_K as f32 - k) / span).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let color_profile = match self.color_engine.settings.preset {
            color_adjust::ColorPreset::Native | color_adjust::ColorPreset::Custom => {
                super::color_pass::ColorGamutProfile::Native
            }
            color_adjust::ColorPreset::Srgb => super::color_pass::ColorGamutProfile::Srgb,
            color_adjust::ColorPreset::Boosted => super::color_pass::ColorGamutProfile::Boosted,
        };
        let params = super::color_pass::DisplayColorParams {
            vibrancy: self.color_engine.settings.vibrancy,
            temperature_k: self
                .display_temp_k
                .unwrap_or(self.color_engine.settings.temperature_k),
            night_mode_enabled: night_active,
            night_mode_strength,
            color_profile,
        };
        super::color_pass::evaluate_color_pipeline(&params, hdr_or_auto_hdr_active, false)
    }
}

fn parse_clock_minute_of_day(clock_hm: &str) -> Option<u16> {
    let (h, m) = clock_hm.split_once(':')?;
    let hh: u16 = h.trim().parse().ok()?;
    let mm: u16 = m.trim().parse().ok()?;
    (hh < 24 && mm < 60).then_some(hh * 60 + mm)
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

const ACTIVE_SKIN_CTX_KEY: &str = "aurora_active_skin";
const DISPLAY_VIBRANCY_STEPS: [f32; 16] = [
    0.5, 0.6, 0.7, 0.8, 0.9, 1.0, 1.1, 1.2, 1.3, 1.4, 1.5, 1.6, 1.7, 1.8, 1.9, 2.0,
];
const DISPLAY_TEMP_STEPS_K: [u32; 14] = [
    2700, 3500, 4000, 4500, 5000, 5500, 6000, 6500, 7000, 7500, 8000, 8500, 9000, 9300,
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
fn bi(en: &'static str, zh: &'static str) -> &'static str {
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
        bi(
            "This setting is currently locked and cannot be changed.",
            "此设置当前已锁定，无法更改。",
        )
        .to_string()
    }
}

/// Steam Game Mode left category rail width (`sp.css` 280px, clamped cleanly on narrow screens).
pub(crate) fn steam_rail_width(total_w: f32, s: f32) -> f32 {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let total_w = if total_w.is_finite() && total_w > 0.0 { total_w } else { 0.0 };
    let target = steam_skin_settings::RAIL_WIDTH * s;
    let max_w = (total_w * 0.34).max(0.0);
    target.min(max_w)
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

type Act = Box<dyn FnOnce(&mut BigPicture, &mut Frame, &egui::Context)>;
type StepAct = Box<dyn FnOnce(&mut BigPicture, &mut Frame, &egui::Context, i32)>;

fn act(f: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context) + 'static) -> Act {
    Box::new(f)
}

fn step_act(f: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context, i32) + 'static) -> StepAct {
    Box::new(f)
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
    Row::Choice { key: key.into(), label: label.into(), note: note.into(), value, at_start, at_end, step }
}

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
    let min_h = if has_note { 98.0 } else { 76.0 } * s;
    let content_h = if has_note {
        16.0 * s + label_h + 6.0 * s + note_h + 16.0 * s
    } else {
        18.0 * s + label_h + 18.0 * s
    };
    content_h.max(min_h)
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
        let mut l = flags.lock().unwrap();
        let v = get(&mut l);
        *v = !*v;
    })
}

fn controller_change(change: impl FnOnce(&mut client::ControllerSettings) + 'static) -> Act {
    act(move |_, _, _| {
        let mut settings = client::controller_settings();
        change(&mut settings);
        client::set_controller_settings(settings);
    })
}

fn controller_toggle(key: &str, label: &str, value: bool, field: fn(&mut client::ControllerSettings) -> &mut bool) -> Row {
    toggle(
        key,
        label,
        "",
        value,
        controller_change(move |settings| {
            let current = field(settings);
            *current = !*current;
        }),
    )
}

fn deadzone(key: &str, label: &str, value: f32, field: fn(&mut client::PadCalibration) -> &mut f32) -> Row {
    let cur = (value * 20.0).round().clamp(0.0, 10.0) as usize;
    choice(
        key,
        label,
        t!("Left/Right adjusts by 5% (0%–50%)."),
        format!("{}%", cur * 5),
        cur == 0,
        cur == 10,
        step_act(move |_, _, _, delta| {
            let mut settings = client::controller_settings();
            let v = field(&mut settings.calibration);
            let now = (*v * 20.0).round().clamp(0.0, 10.0) as usize;
            let next = step_index(11, now, delta, delta > 1);
            *v = next as f32 / 20.0;
            client::set_controller_settings(settings);
        }),
    )
}

fn with_downloads<R>(f: &mut Frame, g: impl FnOnce(&mut Downloads, &mut extensions::Ctx) -> R) -> Option<R> {
    let app = &mut *f.app;
    let env = extensions::Env {
        state: &app.state,
        local: &app.local,
        theme: &app.prefs.theme,
        zoom: app.prefs.zoom,
        client: &app.client,
        actions: &mut *f.actions,
    };
    app.registry.with_ext::<Downloads, R>("downloads", env, g)
}

/// Change the download settings (the Downloads page applies them).
fn dl(change: impl FnOnce(&mut DownloadSettings) + 'static) -> Act {
    act(move |_, f, _| {
        with_downloads(f, |d, cx| {
            let mut s = d.tv_settings();
            change(&mut s);
            d.tv_apply(cx, s);
        });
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
    list.push((icons::SPEAKER_HIGH, bi("Audio", "音频")));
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

fn summarize_libraries(
    libraries: &[PathBuf],
    copies: &[model::InstalledGame],
    is_soundtrack: impl Fn(&model::InstalledGame) -> bool,
) -> Vec<(PathBuf, local::ContentSummary)> {
    libraries
        .iter()
        .map(|lib| {
            let summary = local::summarize_installed_with(
                copies.iter().filter(|g| &g.library == lib),
                &is_soundtrack,
            );
            (lib.clone(), summary)
        })
        .collect()
}

fn storage_summaries(f: &Frame) -> Vec<(PathBuf, local::ContentSummary)> {
    // An app can have a real copy on each drive. The library grid has
    // already collapsed those copies to one tile.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let copies = &f.app.local.installations;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let copies = &f.app.local.games;
    summarize_libraries(&f.app.local.libraries, copies, |game| {
        crate::builtin::is_soundtrack_app(&f.app.state, &f.app.local, game.app_id)
    })
}

fn format_storage_detail(summary: local::ContentSummary, free_bytes: Option<u64>) -> String {
    let size = ui::bytes(summary.bytes());
    let installed = if summary.soundtracks == 0 {
        t!("{n} games · {size}", n = summary.games, size = size)
    } else {
        t!(
            "{n} games · {m} soundtracks · {size}",
            n = summary.games,
            m = summary.soundtracks,
            size = size
        )
    };
    let free_text = free_bytes
        .map(|b| t!("{free} free", free = ui::bytes(b)))
        .unwrap_or_else(|| "—".into());
    format!("{installed} · {free_text}")
}

fn start_storage_probe(
    f: &Frame,
    ctx: egui::Context,
    summaries: Vec<(PathBuf, local::ContentSummary)>,
) -> std::sync::mpsc::Receiver<(Vec<StorageEntry>, u64)> {
    let (tx, rx) = std::sync::mpsc::channel();
    f.app._rt.spawn_blocking(move || {
        let entries = summaries
            .into_iter()
            .map(|(path, summary)| StorageEntry {
                free_bytes: local::manage::available_space(&path),
                path,
                summary,
            })
            .collect();
        let cache = crate::image_cache::size();
        let _ = tx.send((entries, cache));
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    });
    rx
}

fn rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) -> Vec<Row> {
    let screen = ctx.content_rect().size();
    let flags = *f.app.shared_flags().lock().unwrap();
    match bp.settings.section {
        DOWNLOADS => {
            use crate::builtin::downloads::download_step;
            let (s, regions) = with_downloads(f, |d, cx| (d.tv_settings(), d.tv_regions(cx))).unwrap_or_default();
            let region = if s.region == "auto" {
                t!("Automatic (recommended)").to_string()
            } else {
                regions.iter().find(|(id, _)| *id == s.region).map(|(_, n)| n.clone()).unwrap_or_else(|| s.region.clone())
            };
            let mut ids: Vec<String> = std::iter::once("auto".to_string()).chain(regions.into_iter().map(|(id, _)| id)).collect();
            // Keep a saved region reachable while the result list is empty or has changed.
            if client::STANDALONE_ARM && !ids.contains(&s.region) {
                ids.insert(1, s.region.clone());
            }
            let at = ids.iter().position(|i| *i == s.region).unwrap_or(0);
            let count = ids.len();
            let mut out = vec![
                toggle(
                    "dl-auto-updates",
                    t!("Automatic updates"),
                    t!("Keep installed games up to date. Turn off to update only when you choose (or when you launch a game)."),
                    flags.auto_updates,
                    flag(|x| &mut x.auto_updates),
                ),
                toggle(
                    "dl-while-playing",
                    t!("Allow downloads while playing"),
                    t!("Pause Aurora's own downloads automatically while a game is running."),
                    s.while_playing,
                    dl(|d| d.while_playing = !d.while_playing),
                ),
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                toggle(
                    "dl-steam-gameplay",
                    t!("Allow downloads during gameplay"),
                    t!("Let Steam update other games and download shaders while you play. Off uses less memory."),
                    client::gameplay_downloads(),
                    act(|_, _, _| {
                        client::set_gameplay_downloads(!client::gameplay_downloads());
                        client::apply_steam_prefs();
                    }),
                ),
                choice(
                    "dl-region",
                    t!("Download region"),
                    t!("Measured from this PC: the closest servers usually download fastest."),
                    region,
                    at == 0,
                    at + 1 >= count,
                    step_act(move |_, f, _, delta| {
                        let next_idx = step_index(count, at, delta, delta > 1);
                        let chosen = ids[next_idx].clone();
                        with_downloads(f, |d, cx| {
                            let mut st = d.tv_settings();
                            st.region = chosen;
                            d.tv_apply(cx, st);
                        });
                    }),
                ),
                toggle("dl-limit-bw", t!("Limit bandwidth"), "", s.limit_bandwidth, dl(|d| d.limit_bandwidth = !d.limit_bandwidth)),
            ];
            if s.limit_bandwidth {
                let speeds: &'static [u32] = if client::STANDALONE_ARM {
                    &[256, 500, 1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000]
                } else { &SPEEDS_KBPS };
                let speed_idx = speeds.iter().position(|x| *x == s.limit_kbps).unwrap_or(0);
                let shown = if client::STANDALONE_ARM {
                    format!("{} KiB/s", s.limit_kbps)
                } else { format!("{:.1} MB/s", s.limit_kbps as f32 / 1000.0) };
                out.push(choice(
                    "dl-speed",
                    t!("Speed limit"),
                    "",
                    shown,
                    if client::STANDALONE_ARM { s.limit_kbps <= speeds[0] } else { speed_idx == 0 },
                    if client::STANDALONE_ARM { s.limit_kbps >= speeds[speeds.len() - 1] } else { speed_idx + 1 >= speeds.len() },
                    step_act(move |_, f, _, delta| {
                        with_downloads(f, |d, cx| {
                            let mut st = d.tv_settings();
                            st.limit_kbps = if client::STANDALONE_ARM {
                                download_step(speeds, st.limit_kbps, delta)
                            } else { step_in(speeds, st.limit_kbps, delta) };
                            d.tv_apply(cx, st);
                        });
                    }),
                ));
            }
            let (label, note) = if client::STANDALONE_ARM {
                let note = if s.schedule && s.schedule_from == s.schedule_to {
                    t!("Equal hours block all new automatic updates.")
                } else {
                    t!("Local time. Existing downloads continue. No scheduled wake.")
                };
                (t!("Queue automatic updates only between"), note)
            } else { (t!("Only auto-update games between"), "") };
            out.push(toggle("dl-schedule", label, note, s.schedule, dl(|d| d.schedule = !d.schedule)));
            if s.schedule {
                out.push(choice(
                    "dl-from",
                    t!("From"),
                    "",
                    hour(s.schedule_from),
                    s.schedule_from == 0,
                    s.schedule_from == 23,
                    step_act(|_, f, _, delta| {
                        with_downloads(f, |d, cx| {
                            let mut st = d.tv_settings();
                            st.schedule_from = step_index(24, st.schedule_from as usize, delta, delta > 1) as u8;
                            d.tv_apply(cx, st);
                        });
                    }),
                ));
                out.push(choice(
                    "dl-to",
                    t!("To"),
                    "",
                    hour(s.schedule_to),
                    s.schedule_to == 0,
                    s.schedule_to == 23,
                    step_act(|_, f, _, delta| {
                        with_downloads(f, |d, cx| {
                            let mut st = d.tv_settings();
                            st.schedule_to = step_index(24, st.schedule_to as usize, delta, delta > 1) as u8;
                            d.tv_apply(cx, st);
                        });
                    }),
                ));
            }
            let conn_idx = CONNECTIONS.iter().position(|x| *x == s.connections).unwrap_or(0);
            out.push(choice(
                "dl-connections",
                t!("Parallel connections"),
                "",
                s.connections.to_string(),
                if client::STANDALONE_ARM { s.connections <= CONNECTIONS[0] } else { conn_idx == 0 },
                if client::STANDALONE_ARM { s.connections >= CONNECTIONS[CONNECTIONS.len() - 1] } else { conn_idx + 1 >= CONNECTIONS.len() },
                step_act(|_, f, _, delta| {
                    with_downloads(f, |d, cx| {
                        let mut st = d.tv_settings();
                        st.connections = if client::STANDALONE_ARM {
                            download_step(&CONNECTIONS, st.connections, delta)
                        } else { step_in(&CONNECTIONS, st.connections, delta) };
                        d.tv_apply(cx, st);
                    });
                }),
            ));
            out.push(toggle(
                "dl-bits",
                t!("Show speeds in bits per second"),
                "",
                s.show_bits,
                dl(|d| d.show_bits = !d.show_bits),
            ));

            // Shader pre-caching & Vulkan pre-compilation.
            let locked = client::steam_settings_locked();
            if let Some(precache) = client::steam_setting(client::SteamSetting::ShaderPreCaching) {
                let note = locked
                    .map(|why| i18n::tr_dyn(why).to_string())
                    .unwrap_or_else(|| t!("Download shaders already compiled for your GPU and driver, so games stutter less.").into());
                out.push(toggle_enabled(
                    "dl-shader-precache",
                    t!("Enable shader pre-caching"),
                    &note,
                    precache,
                    locked.is_none(),
                    act(move |_, _, _| {
                        let _ = client::set_steam_setting(client::SteamSetting::ShaderPreCaching, !precache);
                    }),
                ));
            }
            #[cfg(not(windows))]
            {
                let precompile = client::shaders::precompile();
                out.push(toggle(
                    "dl-shader-precompile",
                    t!("Compile shaders before a game starts"),
                    t!("Compile missing Vulkan shaders on launch instead of running Steam's background shader worker."),
                    precompile,
                    act(move |_, _, _| {
                        client::shaders::set_precompile(!precompile);
                        client::apply_steam_prefs();
                    }),
                ));
                if !precompile
                    && let Some(bg) = client::steam_setting(client::SteamSetting::ShaderBackgroundProcessing)
                {
                    let note = locked
                        .map(|why| i18n::tr_dyn(why).to_string())
                        .unwrap_or_else(|| t!("Steam compiles downloaded shaders while it's open and idle.").into());
                    out.push(toggle_enabled(
                        "dl-shader-bg",
                        t!("Allow background processing of Vulkan shaders"),
                        &note,
                        bg,
                        locked.is_none(),
                        act(move |_, _, _| {
                            let _ = client::set_steam_setting(client::SteamSetting::ShaderBackgroundProcessing, !bg);
                        }),
                    ));
                }
            }
            #[cfg(windows)]
            if let Some(bg) = client::steam_setting(client::SteamSetting::ShaderBackgroundProcessing) {
                let note = locked
                    .map(|why| i18n::tr_dyn(why).to_string())
                    .unwrap_or_else(|| t!("Steam compiles downloaded shaders while it's open and idle.").into());
                out.push(toggle_enabled(
                    "dl-shader-bg",
                    t!("Allow background processing of Vulkan shaders"),
                    &note,
                    bg,
                    locked.is_none(),
                    act(move |_, _, _| {
                        let _ = client::set_steam_setting(client::SteamSetting::ShaderBackgroundProcessing, !bg);
                    }),
                ));
            }
            out
        }
        STORAGE => {
            if let Some(rx) = &bp.settings.storage_rx {
                match rx.try_recv() {
                    Ok((entries, cache_size)) => {
                        bp.settings.storage_cache = Some((Instant::now(), entries, cache_size));
                        bp.settings.storage_rx = None;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        bp.settings.storage_rx = None;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
            }
            let current = storage_summaries(f);
            let need_refresh = bp.settings.storage_cache.as_ref().is_none_or(|(at, entries, _)| {
                at.elapsed() > Duration::from_secs(15)
                    || entries.len() != current.len()
                    || entries
                        .iter()
                        .zip(&current)
                        .any(|(entry, (path, summary))| entry.path != *path || entry.summary != *summary)
            });
            if need_refresh && bp.settings.storage_rx.is_none() {
                bp.settings.storage_rx = Some(start_storage_probe(f, ctx.clone(), current));
            }
            let (entries, cache_size) = bp
                .settings
                .storage_cache
                .as_ref()
                .map(|(_, e, c)| (e.clone(), *c))
                .unwrap_or_default();

            let mut out = Vec::new();
            if entries.is_empty() {
                out.push(Row::Info {
                    label: t!("Library folders").into(),
                    value: t!("None found").into(),
                });
            } else {
                for entry in entries {
                    out.push(Row::Info {
                        label: entry.path.display().to_string(),
                        value: format_storage_detail(entry.summary, entry.free_bytes),
                    });
                }
            }
            out.push(Row::Info {
                label: t!("Picture cache").into(),
                value: ui::bytes(cache_size),
            });
            out.push(Row::Button {
                key: "storage-clear-cache".into(),
                icon: icons::TRASH,
                label: t!("Clear picture cache").into(),
                danger: false,
                checked: false,
                act: act(|bp, f, ctx| {
                    crate::image_cache::clear(ctx);
                    bp.settings.storage_cache = None;
                    f.actions.push(Action::Toast(t!("Picture cache cleared").into()));
                }),
            });
            out.push(Row::Button {
                key: "storage-refresh".into(),
                icon: icons::REFRESH,
                label: t!("Refresh storage info").into(),
                danger: false,
                checked: false,
                act: act(|bp, f, _| {
                    bp.settings.storage_cache = None;
                    f.actions.push(Action::ReloadLocal);
                }),
            });
            out.push(Row::Button {
                key: "storage-desktop".into(),
                icon: icons::FOLDER,
                label: t!("Add library folder or restore backup (desktop)").into(),
                danger: false,
                checked: false,
                act: act(|bp, f, ctx| {
                    bp.leave(ctx);
                    f.actions.push(Action::Navigate { page: "settings".into(), arg: None });
                }),
            });
            out
        }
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
                    step_act(|bp, f, _, delta| {
                        let cur = f.app.prefs.bigpicture_library.min(2) as usize;
                        let next = step_index(3, cur, delta, delta > 1) as u8;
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
                toggle(
                    "lib-whats-new",
                    t!("Show What's new"),
                    t!("Show recent news from the games you play on the library home."),
                    flags.show_whats_new,
                    flag(|x| &mut x.show_whats_new),
                ),
                Row::Info {
                    label: super::remote_play::SETTINGS_TITLE.into(),
                    value: super::remote_play::SETTINGS_SHORT_STATUS.into(),
                },
            ];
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
            out
        }
        NOTIFICATIONS => vec![
            toggle(
                "notif-quiet",
                t!("Do Not Disturb"),
                t!("Pause chat, Steam and achievement pop-ups without changing the settings below."),
                flags.do_not_disturb,
                flag(|x| &mut x.do_not_disturb),
            ),
            toggle(
                "notif-chat",
                t!("New chat messages"),
                t!("Show a pop-up when a friend messages you."),
                flags.toast_messages,
                flag(|x| &mut x.toast_messages),
            ),
            toggle(
                "notif-hide-chat",
                t!("Hide chat previews"),
                t!("Hide names and messages in pop-ups. Notification history stays visible."),
                flags.hide_chat_previews,
                flag(|x| &mut x.hide_chat_previews),
            ),
            toggle(
                "notif-steam",
                t!("Steam notifications"),
                t!("Show a pop-up for gifts, items, friend requests, sales and more."),
                flags.toast_notifications,
                flag(|x| &mut x.toast_notifications),
            ),
            Row::Button {
                key: "notif-open-inbox".into(),
                icon: icons::BELL,
                label: t!("Open notifications").into(),
                danger: false,
                checked: false,
                act: act(|bp, f, _| bp.open(Page::Notifications, f.now)),
            },
        ],
        CONTROLLER => {
            let p = &f.app.prefs;
            let (swap, repeat, stick) = (p.bigpicture_swap_ab, p.bigpicture_repeat.min(2), p.bigpicture_stick.min(2));
            let hints = p.bigpicture_hints;
            let cfg = client::controller_settings();
            let cal = cfg.calibration;
            let now = Instant::now();
            let due = bp.settings.controller_follow_up.is_some_and(|when| now >= when);
            let cold = bp.settings.controller_cache.is_none() || bp.settings.controller_count != Some(bp.pads);
            bp.settings.controller_count = Some(bp.pads);
            let need_poll = cold || due || bp.settings.controller_cache.as_ref().is_some_and(|(at, _)| at.elapsed() > Duration::from_secs(3));
            if need_poll {
                bp.settings.controller_cache = Some((now, client::poll_controllers()));
                bp.settings.controller_follow_up = cold.then_some(now + Duration::from_millis(160));
            }
            if let Some(at) = bp.settings.controller_follow_up {
                ctx.request_repaint_after(at.saturating_duration_since(now));
            }
            let devices = bp.settings.controller_cache.as_ref().unwrap().1.clone();
            let mut out = vec![
                Row::Info {
                    label: t!("Controllers connected").to_string(),
                    value: bp.pads.max(devices.controllers.len()).to_string(),
                },
                Row::Button {
                    key: "ctrl-refresh".into(),
                    icon: icons::REFRESH,
                    label: t!("Refresh controllers").into(),
                    danger: false,
                    checked: false,
                    act: act(|bp, _, _| {
                        client::refresh_controllers();
                        bp.settings.controller_cache = None;
                    }),
                },
                choice(
                    "ctrl-hints",
                    t!("Button hints"),
                    "",
                    hints.label().into(),
                    hints == ButtonHintMode::Auto,
                    hints == ButtonHintMode::Keyboard,
                    step_act(|_, f, _, delta| {
                        f.app.prefs.bigpicture_hints = step_button_hints(f.app.prefs.bigpicture_hints, delta);
                    }),
                ),
                toggle(
                    "ctrl-swap-ab",
                    t!("Swap A and B"),
                    t!("For controllers that have A and B the other way round."),
                    swap,
                    act(|_, f, _| f.app.prefs.bigpicture_swap_ab = !f.app.prefs.bigpicture_swap_ab),
                ),
                choice(
                    "ctrl-repeat",
                    t!("Held button repeat"),
                    t!("How fast the selection moves while you hold a direction."),
                    speed_name(repeat).to_string(),
                    repeat == 0,
                    repeat == 2,
                    step_act(|_, f, _, delta| {
                        let cur = f.app.prefs.bigpicture_repeat.min(2) as usize;
                        f.app.prefs.bigpicture_repeat = step_index(3, cur, delta, delta > 1) as u8;
                    }),
                ),
                choice(
                    "ctrl-stick",
                    t!("Stick sensitivity"),
                    t!("How little you need to push the stick to move the selection."),
                    level_name(stick).to_string(),
                    stick == 0,
                    stick == 2,
                    step_act(|_, f, _, delta| {
                        let cur = f.app.prefs.bigpicture_stick.min(2) as usize;
                        f.app.prefs.bigpicture_stick = step_index(3, cur, delta, delta > 1) as u8;
                    }),
                ),
                controller_toggle("ctrl-fam-xbox", t!("Enable Steam Input for Xbox controllers"), cfg.families.xbox, |c| &mut c.families.xbox),
                controller_toggle("ctrl-fam-ps", t!("Enable Steam Input for PlayStation controllers"), cfg.families.playstation, |c| &mut c.families.playstation),
                controller_toggle("ctrl-fam-switch", t!("Enable Steam Input for Switch Pro controllers"), cfg.families.switch_pro, |c| &mut c.families.switch_pro),
                controller_toggle("ctrl-fam-generic", t!("Enable Steam Input for generic controllers"), cfg.families.generic, |c| &mut c.families.generic),
                controller_toggle("ctrl-rumble", t!("Controller vibration (rumble)"), cal.rumble_enabled, |c| &mut c.calibration.rumble_enabled),
                toggle(
                    "ctrl-osk-haptics",
                    t!("Keyboard touchpad haptics"),
                    t!("Subtle vibration when moving across on-screen keyboard keys with touchpads."),
                    f.app.prefs.osk_touchpad_haptics,
                    act(|_, f, _| f.app.prefs.osk_touchpad_haptics = !f.app.prefs.osk_touchpad_haptics),
                ),
                controller_toggle("ctrl-gyro", t!("Enable gyroscope & motion sensors"), cal.gyro_enabled, |c| &mut c.calibration.gyro_enabled),
            ];
            if !bp.in_game() {
                out.insert(2, pad_details::shortcuts(ctx, swap));
            }
            out.splice(2..2, pad_test::rows(bp, &devices));
            if cal.gyro_enabled {
                let g_step = (cal.gyro_sensitivity * 4.0).round().clamp(1.0, 16.0) as usize;
                out.push(choice(
                    "ctrl-gyro-sens",
                    t!("Gyro sensitivity"),
                    "",
                    format!("{:.2}×", cal.gyro_sensitivity),
                    g_step <= 1,
                    g_step >= 16,
                    step_act(|_, _, _, delta| {
                        let mut c = client::controller_settings();
                        let cur = (c.calibration.gyro_sensitivity * 4.0).round().clamp(1.0, 16.0) as usize - 1;
                        let next = step_index(16, cur, delta, delta > 1) + 1;
                        c.calibration.gyro_sensitivity = next as f32 / 4.0;
                        client::set_controller_settings(c);
                    }),
                ));
            }
            out.extend([
                controller_toggle("ctrl-nintendo", t!("Use Nintendo button layout"), cal.nintendo_layout, |c| &mut c.calibration.nintendo_layout),
                deadzone("ctrl-ldz", t!("Left stick deadzone"), cal.left_deadzone, |c| &mut c.left_deadzone),
                deadzone("ctrl-rdz", t!("Right stick deadzone"), cal.right_deadzone, |c| &mut c.right_deadzone),
                deadzone("ctrl-trig", t!("Trigger threshold"), cal.trigger_threshold, |c| &mut c.trigger_threshold),
                Row::Button {
                    key: "ctrl-reset".into(),
                    icon: icons::RESTORE,
                    label: t!("Reset calibration").into(),
                    danger: false,
                    checked: false,
                    act: controller_change(|c| c.calibration = client::PadCalibration::default()),
                },
                Row::Button {
                    key: "ctrl-advanced".into(),
                    icon: icons::GEAR,
                    label: t!("Advanced controller settings (desktop)").into(),
                    danger: false,
                    checked: false,
                    act: act(|bp, f, ctx| {
                        bp.leave(ctx);
                        f.actions.push(Action::Navigate { page: "settings".into(), arg: Some("controller".into()) });
                    }),
                },
            ]);
            for (index, pad) in devices.controllers.iter().enumerate() {
                out.push(pad_details::device(ctx, index, &devices.controllers, &cfg.families));
                if pad.has_rumble && cal.rumble_enabled && pad_details::addressable(&devices.controllers, pad) {
                    let pad_id = pad.id.clone();
                    out.push(Row::Button {
                        key: format!("ctrl-rumble-{}", pad.id),
                        icon: icons::CONTROLLER,
                        label: t!("Test vibration: {controller}", controller = format!("#{} · {}", index + 1, pad_details::controller_label(pad))),
                        danger: false,
                        checked: false,
                        act: act(move |_, _, _| client::trigger_test_rumble(&pad_id)),
                    });
                }
            }
            out
        }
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
                    step_act(|_, f, _, delta| {
                        let flags = f.app.shared_flags();
                        let mut l = flags.lock().unwrap();
                        l.fps_counter = step_in(&CORNERS, l.fps_counter, delta);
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
            let skin_idx = ActiveSkin::ALL
                .iter()
                .position(|skin| *skin == active_skin)
                .unwrap_or(0);
            let themes_list = bp
                .settings
                .themes
                .get_or_insert_with(|| {
                    let state = f.app.themes.lock().unwrap();
                    std::iter::once((None, t!("Default").into()))
                        .chain(state.manager.installed.iter().map(|theme| {
                            let meta = &theme.manifest.meta;
                            (Some(meta.id.clone()), meta.name.clone())
                        }))
                        .collect()
                })
                .clone();

            let mut out: Vec<Row> = vec![choice(
                "appearance-interface-skin",
                bi("Interface Skin", "界面皮肤"),
                active_skin.description_for_lang(i18n::language()),
                active_skin.label().to_string(),
                skin_idx == 0,
                skin_idx + 1 >= ActiveSkin::ALL.len(),
                step_act(move |bp, f, ctx, delta| {
                    let cur = current_active_skin(ctx, &mut bp.settings);
                    let cur_idx = ActiveSkin::ALL.iter().position(|s| *s == cur).unwrap_or(0);
                    let next_idx = step_index(ActiveSkin::ALL.len(), cur_idx, delta, delta > 1);
                    let next_skin = ActiveSkin::ALL[next_idx];
                    apply_live_skin(ctx, &mut bp.settings, next_skin);
                    f.actions.push(Action::Toast(format!(
                        "{}: {}",
                        bi("Interface Skin", "界面皮肤"),
                        next_skin.label()
                    )));
                }),
            )];
            out.extend(themes_list.iter().map(|(id, name)| {
                let selected = id.clone();
                Row::Button {
                    key: format!("theme-{}", id.as_deref().unwrap_or("default")),
                    icon: icons::PAINT,
                    label: name.clone(),
                    danger: false,
                    checked: *id == f.app.prefs.active_theme_id,
                    act: act(move |_, f, _| f.actions.push(Action::ActivateTheme(selected))),
                }
            }));

            // Active theme options (Bool, Select, Slider) right inside Big Picture!
            let active_options = {
                let st = f.app.themes.lock().unwrap();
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
                                step_act(move |_, f, _, delta| {
                                    let next = step_index(choices.len(), idx, delta, delta > 1);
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

            out.push(Row::Button {
                key: "theme-reload".into(),
                icon: icons::REFRESH,
                label: t!("Reload themes").into(),
                danger: false,
                checked: false,
                act: act(|bp, f, _| {
                    bp.settings.themes = None;
                    f.actions.push(Action::ReloadThemes);
                }),
            });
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
                    step_act(move |_, f, _, delta| {
                        f.app.client.send(Command::SetPersonaState(step_in(&STATUSES, me, delta)));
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
            // Stage 2: Family View / Lock Screen PIN settings (family_pin.rs).
            let pin_ctrl = bp
                .settings
                .pin_controller
                .get_or_insert_with(family_pin::PinLockController::unconfigured);
            let pin_configured = pin_ctrl.is_configured();
            let pin_state = pin_ctrl.state();
            let pin_policy = pin_ctrl.policy();
            let pin_status = match (pin_configured, pin_state) {
                (false, _) => bi("Not configured", "未设置 PIN 码"),
                (true, family_pin::PinLockState::Locked) => bi("PIN configured · Locked", "已设置 PIN 码 · 已锁定"),
                (true, family_pin::PinLockState::Unlocked) => bi("PIN configured · Unlocked", "已设置 PIN 码 · 已解锁"),
                (true, family_pin::PinLockState::CooldownUntil(_)) => {
                    bi("PIN configured · Cooldown active", "已设置 PIN 码 · 冷却保护中")
                }
            };
            out.extend([
                Row::Info {
                    label: bi("Family View & Lock Screen PIN", "家庭监护与锁屏 PIN 码").into(),
                    value: pin_status.into(),
                },
                toggle(
                    "acct-pin-wake",
                    bi("Lock on wake from sleep", "休眠唤醒时锁定"),
                    bi(
                        "Require your Family View PIN after waking the handheld from sleep.",
                        "从休眠唤醒掌机时需要输入锁屏 PIN 码。",
                    ),
                    pin_policy.lock_on_wake,
                    act(|bp, _, _| {
                        let ctrl = bp
                            .settings
                            .pin_controller
                            .get_or_insert_with(family_pin::PinLockController::unconfigured);
                        let mut pol = ctrl.policy();
                        pol.lock_on_wake = !pol.lock_on_wake;
                        ctrl.set_policy(pol);
                    }),
                ),
                toggle(
                    "acct-pin-login",
                    bi("Lock on startup / sign-in", "开机与登录时锁定"),
                    bi(
                        "Require PIN before entering Big Picture on startup or sign-in.",
                        "开机或登录进入游戏模式前要求验证 PIN 码。",
                    ),
                    pin_policy.lock_on_login,
                    act(|bp, _, _| {
                        let ctrl = bp
                            .settings
                            .pin_controller
                            .get_or_insert_with(family_pin::PinLockController::unconfigured);
                        let mut pol = ctrl.policy();
                        pol.lock_on_login = !pol.lock_on_login;
                        ctrl.set_policy(pol);
                    }),
                ),
                toggle(
                    "acct-pin-desktop",
                    bi("Lock when switching to Desktop Mode", "切换至桌面模式时锁定"),
                    bi(
                        "Protect switching out of Game Mode with your Lock Screen PIN.",
                        "离开游戏模式切换到桌面模式时需要验证 PIN 码。",
                    ),
                    pin_policy.lock_on_desktop_switch,
                    act(|bp, _, _| {
                        let ctrl = bp
                            .settings
                            .pin_controller
                            .get_or_insert_with(family_pin::PinLockController::unconfigured);
                        let mut pol = ctrl.policy();
                        pol.lock_on_desktop_switch = !pol.lock_on_desktop_switch;
                        ctrl.set_policy(pol);
                    }),
                ),
                toggle(
                    "acct-pin-restrict",
                    bi("Restrict Store & Settings in Family View", "家庭监护限制商店与设置"),
                    bi(
                        "Require PIN unlock to access Store purchases and system settings.",
                        "锁定状态下限制访问商店购买与系统设置页面。",
                    ),
                    pin_policy.restrict_store_and_settings,
                    act(|bp, _, _| {
                        let ctrl = bp
                            .settings
                            .pin_controller
                            .get_or_insert_with(family_pin::PinLockController::unconfigured);
                        let mut pol = ctrl.policy();
                        pol.restrict_store_and_settings = !pol.restrict_store_and_settings;
                        ctrl.set_policy(pol);
                    }),
                ),
                Row::Button {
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
                },
            ]);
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
        SYSTEM => {
            let mode = bp.system_mode_label(f.app.demo);
            let mut display = format!("{:.0}×{:.0} · {:.0}%", screen.x, screen.y, f.s * 100.0);
            if let Some(ppi) = bp.sys_status.display_ppi {
                display.push_str(&format!(" · {ppi:.0} PPI"));
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let [version, source, updates] = crate::updater::details().map(|(label, value)| Row::Info { label, value });
            let mut out = vec![
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                version,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                source,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                updates,
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                Row::Info { label: t!("Aurora version").into(), value: env!("CARGO_PKG_VERSION").into() },
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Row::Info { label: "steam://".into(), value: t!("Aurora does not change the system default for steam:// links.").into() },
                Row::Info { label: t!("Mode").into(), value: mode.into() },
                Row::Info { label: t!("Session").into(), value: bp.sys_status.session_label.clone() },
                Row::Info {
                    label: t!("Display").into(),
                    value: display,
                },
                Row::Info {
                    label: t!("Touchscreen").into(),
                    value: if bp.system.has_touchscreen() { t!("Detected") } else { t!("Not detected") }.into(),
                },
                Row::Info { label: t!("Controllers connected").into(), value: bp.pads.to_string() },
            ];
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                out.extend(crate::updater::manual_check().map(|(label, value)| Row::Info {
                    label: label.into(), value: value.into(),
                }));
                out.insert(0, Row::Info { label: t!("Wi-Fi").into(), value: bp.sys_status.wifi_detail().into() });
                out.insert(0, Row::Info { label: t!("Battery").into(), value: bp.sys_status.battery_detail() });
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            if let Some(pct) = bp.sys_status.battery_percent {
                let label = if bp.sys_status.battery_charging {
                    format!("{pct}% ({})", t!("Charging"))
                } else {
                    format!("{pct}%")
                };
                out.push(Row::Info { label: t!("Battery").into(), value: label });
            }
            // Stage 2: Cold-Boot Clock Sync status & diagnostics (wifi_clock.rs + net_diag.rs).
            if !bp.settings.clock_guard_loaded {
                bp.settings.clock_guard_loaded = true;
                bp.settings.clock_guard =
                    wifi_clock::ClockGuard::default_anchor_path().map(wifi_clock::ClockGuard::new);
            }
            let now_unix = net_diag::current_unix_secs();
            let anchor_secs = bp.settings.clock_guard.as_ref().and_then(|g| g.anchor_utc_secs());
            let clock_diag = wifi_clock::diagnose_clock(now_unix.unwrap_or(0), anchor_secs, None);
            let clock_report = net_diag::ClockSyncReport::evaluate(None, None, now_unix);
            let clock_plan = clock_diag.recovery_plan();
            let clock_status_val = if !clock_diag.is_healthy() {
                if is_zh_cn() {
                    clock_plan.message_zh_cn.to_string()
                } else {
                    clock_plan.message_en.to_string()
                }
            } else if clock_report.is_waiting_for_ntp() {
                bi(
                    "Waiting for NTP time sync (cold-boot RTC check)",
                    "正在等待 NTP 网络时间同步（冷启动 RTC 校验）",
                )
                .to_string()
            } else {
                bi("Healthy · Cold-boot RTC guard active", "正常 · 冷启动时间保护已就绪").to_string()
            };
            out.push(Row::Info {
                label: bi("Cold-Boot Clock Sync", "冷启动时钟同步状态").into(),
                value: clock_status_val,
            });
            out.push(Row::Button {
                key: "sys-clock-sync-check".into(),
                icon: icons::REFRESH,
                label: bi("Run Clock Sync Diagnostics", "执行网络时间同步诊断").into(),
                danger: false,
                checked: false,
                act: act(|bp, f, _| {
                    let now_secs = net_diag::current_unix_secs();
                    let anchor = bp.settings.clock_guard.as_ref().and_then(|g| g.anchor_utc_secs());
                    let diag = wifi_clock::diagnose_clock(now_secs.unwrap_or(0), anchor, None);
                    let plan = diag.recovery_plan();
                    if diag.is_healthy() {
                        if let (Some(guard), Some(secs)) = (bp.settings.clock_guard.as_mut(), now_secs) {
                            let _ = guard.record_known_good(secs);
                        }
                        f.actions.push(Action::Toast(
                            if is_zh_cn() { plan.message_zh_cn } else { plan.message_en }.into(),
                        ));
                    } else {
                        let hint = plan
                            .commands
                            .first()
                            .map(|c| c.display_command())
                            .unwrap_or_default();
                        let msg = if is_zh_cn() {
                            format!("{} ({})", plan.message_zh_cn, hint)
                        } else {
                            format!("{} ({})", plan.message_en, hint)
                        };
                        f.actions.push(Action::Toast(msg));
                    }
                }),
            });
            // Stage 2: Strictly read-only Hardware / NPU info (hardware_info.rs).
            // Redline: Odin3 NPU Power 0.1.1 is strictly read-only; never writes to /run/vela-npu/power/.
            let npu_summary = hardware_info::ReadOnlyNpuSummary::default();
            debug_assert!(npu_summary.is_read_only());
            out.push(Row::Info {
                label: bi("Hardware / NPU Telemetry (Read-Only)", "硬件 / NPU 遥测（只读）").into(),
                value: npu_summary.format_summary(hardware_info::DisplayLocale::current()),
            });
            out
        }
        DISPLAY => {
            let zh = is_zh_cn();
            let color_settings = bp.settings.color_engine.settings;
            let color_output = bp.settings.color_engine.evaluate();
            let preset_idx = color_adjust::ColorPreset::ALL
                .iter()
                .position(|p| *p == color_settings.preset)
                .unwrap_or(0);
            let preset_label = if zh {
                color_settings.preset.label_zh()
            } else {
                color_settings.preset.label_en()
            };
            let vib_idx = nearest_f32_index(&DISPLAY_VIBRANCY_STEPS, color_settings.vibrancy);
            let temp_k = bp
                .settings
                .display_temp_k
                .unwrap_or(color_settings.temperature_k);
            let temp_idx = DISPLAY_TEMP_STEPS_K
                .iter()
                .enumerate()
                .min_by_key(|&(_, &t)| t.abs_diff(temp_k))
                .map(|(i, _)| i)
                .unwrap_or(7);
            let night_cfg = bp.settings.night_mode;
            let night_temp_idx = NIGHT_MODE_TEMP_STEPS_K
                .iter()
                .enumerate()
                .min_by_key(|&(_, &t)| t.abs_diff(night_cfg.color_temp_kelvin))
                .map(|(i, _)| i)
                .unwrap_or(2);
            let hdr_guard_notice = if color_output.bypassed_for_hdr {
                if zh {
                    color_output.notice_zh.unwrap_or(display_ergonomics::HDR_NIGHT_MODE_BYPASS_NOTICE)
                } else {
                    color_output.notice_en.unwrap_or(
                        "HDR is active; display color adjustment is paused to preserve hardware HDR LUTs.",
                    )
                }
                .to_string()
            } else {
                bi(
                    "SDR active · Hardware HDR / Auto-HDR LUTs are automatically protected when enabled.",
                    "SDR 模式正常 · 启用 HDR / Auto-HDR 时将自动暂停软件调色以保护硬件 LUT。",
                )
                .to_string()
            };
            let dock = bp
                .settings
                .dock_machine
                .get_or_insert_with(dock_profile::DockStateMachine::with_defaults);
            let plan = dock.active_plan();
            let dock_summary = match &plan.mode_state {
                dock_profile::DockMode::Handheld => format!(
                    "{} · {} ({}×{}@{}Hz) · {:?} · {}",
                    bi("Handheld", "掌机模式"),
                    plan.connector_id,
                    plan.display_mode.width,
                    plan.display_mode.height,
                    plan.display_mode.refresh_hz,
                    plan.scaling,
                    if plan.auto_hdr_preserved { "Auto-HDR" } else { "SDR" },
                ),
                dock_profile::DockMode::Docked { connector_id, .. } => format!(
                    "{} · {} ({}×{}@{}Hz) · {:?} · {}",
                    bi("Docked External", "底座外接显示"),
                    connector_id,
                    plan.display_mode.width,
                    plan.display_mode.height,
                    plan.display_mode.refresh_hz,
                    plan.scaling,
                    plan.audio_sink,
                ),
            };
            let mut out = vec![
                choice(
                    "disp-color-preset",
                    bi("Color Gamut Preset", "显示色域预设"),
                    bi(
                        "Switch between Native panel gamut, calibrated sRGB, Boosted, or Custom.",
                        "在原生色域、sRGB 标准、鲜艳与自定义调色之间切换。",
                    ),
                    preset_label.to_string(),
                    preset_idx == 0,
                    preset_idx + 1 >= color_adjust::ColorPreset::ALL.len(),
                    step_act(|bp, _, ctx, delta| {
                        let cur = bp.settings.color_engine.settings.preset;
                        let idx = color_adjust::ColorPreset::ALL
                            .iter()
                            .position(|p| *p == cur)
                            .unwrap_or(0);
                        let next = color_adjust::ColorPreset::ALL
                            [step_index(color_adjust::ColorPreset::ALL.len(), idx, delta, delta > 1)];
                        bp.settings.color_engine.settings.apply_preset(next);
                        bp.settings.display_temp_k = Some(bp.settings.color_engine.settings.temperature_k);
                        let eng = bp.settings.color_engine;
                        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_display_color_engine"), eng));
                    }),
                ),
                choice(
                    "disp-vibrancy",
                    bi("Display Vibrancy", "显示鲜艳度"),
                    bi(
                        "Adjust Rec.709 luma-preserving saturation (0.50× to 2.00×).",
                        "调节 Rec.709 保亮度饱和度（0.50× 至 2.00×）。",
                    ),
                    format!("{:.2}×", color_settings.vibrancy),
                    vib_idx == 0,
                    vib_idx + 1 >= DISPLAY_VIBRANCY_STEPS.len(),
                    step_act(|bp, _, ctx, delta| {
                        let next = step_f32(&DISPLAY_VIBRANCY_STEPS, bp.settings.color_engine.settings.vibrancy, delta);
                        bp.settings.color_engine.settings.set_vibrancy(next);
                        let eng = bp.settings.color_engine;
                        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_display_color_engine"), eng));
                    }),
                ),
                choice(
                    "disp-color-temp",
                    bi("Color Temperature", "显示色温"),
                    bi(
                        "Adjust white-point warmth from 2700K (warm) to 9300K (cool).",
                        "调节屏幕白点色温（2700K 暖色至 9300K 冷色，默认 6500K）。",
                    ),
                    format!("{temp_k}K"),
                    temp_idx == 0,
                    temp_idx + 1 >= DISPLAY_TEMP_STEPS_K.len(),
                    step_act(|bp, _, ctx, delta| {
                        let cur = bp
                            .settings
                            .display_temp_k
                            .unwrap_or(bp.settings.color_engine.settings.temperature_k);
                        let idx = DISPLAY_TEMP_STEPS_K
                            .iter()
                            .enumerate()
                            .min_by_key(|&(_, &t)| t.abs_diff(cur))
                            .map(|(i, _)| i)
                            .unwrap_or(7);
                        let next = DISPLAY_TEMP_STEPS_K
                            [step_index(DISPLAY_TEMP_STEPS_K.len(), idx, delta, delta > 1)];
                        bp.settings.display_temp_k = Some(next);
                        bp.settings.color_engine.settings.set_temperature_k(next);
                        let eng = bp.settings.color_engine;
                        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_display_color_engine"), eng));
                    }),
                ),
                toggle(
                    "disp-night-mode",
                    bi("Night Mode", "夜间模式"),
                    &format!(
                        "{} ({}, {}K)",
                        bi("Reduce blue light with a warm tint", "降低蓝光并使用暖色调"),
                        night_cfg.schedule.format_window(),
                        night_cfg.color_temp_kelvin,
                    ),
                    night_cfg.enabled,
                    act(|bp, _, ctx| {
                        bp.settings.night_mode.enabled = !bp.settings.night_mode.enabled;
                        if bp.settings.night_mode.enabled {
                            bp.settings.night_mode.use_schedule = false;
                        }
                        let cfg = bp.settings.night_mode;
                        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_night_mode_config"), cfg));
                    }),
                ),
            ];
            if night_cfg.enabled {
                out.push(choice(
                    "disp-night-temp",
                    bi("Night Mode Warmth", "夜间模式色温"),
                    bi(
                        "Target Night Mode color temperature (2700K–6500K).",
                        "夜间模式目标色温（2700K–6500K）。",
                    ),
                    format!("{}K", night_cfg.color_temp_kelvin),
                    night_temp_idx == 0,
                    night_temp_idx + 1 >= NIGHT_MODE_TEMP_STEPS_K.len(),
                    step_act(|bp, _, ctx, delta| {
                        let cur = bp.settings.night_mode.color_temp_kelvin;
                        let idx = NIGHT_MODE_TEMP_STEPS_K
                            .iter()
                            .enumerate()
                            .min_by_key(|&(_, &t)| t.abs_diff(cur))
                            .map(|(i, _)| i)
                            .unwrap_or(2);
                        let next = NIGHT_MODE_TEMP_STEPS_K
                            [step_index(NIGHT_MODE_TEMP_STEPS_K.len(), idx, delta, delta > 1)];
                        bp.settings.night_mode.color_temp_kelvin =
                            display_ergonomics::clamp_color_temp_kelvin(next);
                        let cfg = bp.settings.night_mode;
                        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_night_mode_config"), cfg));
                    }),
                ));
            }
            out.extend([
                Row::Info {
                    label: bi("HDR Color Guard", "HDR 色彩保护").into(),
                    value: hdr_guard_notice,
                },
                Row::Info {
                    label: bi("Dock & External Display Profile", "底座与外接显示配置").into(),
                    value: dock_summary,
                },
                Row::Button {
                    key: "disp-color-reset".into(),
                    icon: icons::RESTORE,
                    label: bi("Reset Display Colors to Default", "重置显示颜色为默认值").into(),
                    danger: false,
                    checked: false,
                    act: act(|bp, f, ctx| {
                        bp.settings.color_engine.reset_to_default();
                        bp.settings.display_temp_k = Some(color_adjust::DEFAULT_TEMPERATURE_K);
                        let eng = bp.settings.color_engine;
                        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_display_color_engine"), eng));
                        f.actions.push(Action::Toast(
                            bi("Display colors reset to Native (6500K).", "显示颜色已重置为原生色域（6500K）。")
                                .into(),
                        ));
                    }),
                },
            ]);
            out
        }
        AUDIO => {
            let zh = is_zh_cn();
            let out_idx = bp.settings.audio_output_idx.min(AUDIO_OUTPUT_KINDS.len() - 1);
            let out_kind = AUDIO_OUTPUT_KINDS[out_idx];
            let out_label = match bp.sys_status.volume_percent {
                Some(pct) if bp.sys_status.volume_muted => {
                    format!("{} ({} · {pct}%)", out_kind.display_name(zh), bi("Muted", "已静音"))
                }
                Some(pct) => format!("{} ({pct}%)", out_kind.display_name(zh)),
                None => out_kind.display_name(zh).to_string(),
            };
            let mic_gain = bp
                .settings
                .audio_input_gain_pct
                .unwrap_or(100)
                .min(audio_mixer::MAX_VOLUME_PCT);
            let mic_gain_idx = AUDIO_GAIN_STEPS_PCT
                .iter()
                .enumerate()
                .min_by_key(|&(_, &g)| g.abs_diff(mic_gain))
                .map(|(i, _)| i)
                .unwrap_or(10);
            let safe_ceil = bp.settings.audio_prefs.sanitized().max_safe_volume_pct;
            let safe_ceil_idx = SAFE_VOLUME_STEPS_PCT
                .iter()
                .enumerate()
                .min_by_key(|&(_, &v)| v.abs_diff(safe_ceil))
                .map(|(i, _)| i)
                .unwrap_or(5);
            vec![
                choice(
                    "audio-output-device",
                    bi("Output Device", "音频输出设备"),
                    bi(
                        "Select preferred PipeWire output sink (Speakers, Headphones, HDMI/DP, Bluetooth, USB).",
                        "选择首选音频输出设备（内置扬声器、有线耳机、HDMI/DP、蓝牙或 USB）。",
                    ),
                    out_label,
                    out_idx == 0,
                    out_idx + 1 >= AUDIO_OUTPUT_KINDS.len(),
                    step_act(|bp, _, _, delta| {
                        let cur = bp.settings.audio_output_idx.min(AUDIO_OUTPUT_KINDS.len() - 1);
                        bp.settings.audio_output_idx =
                            step_index(AUDIO_OUTPUT_KINDS.len(), cur, delta, delta > 1);
                    }),
                ),
                toggle(
                    "audio-mic-mute",
                    bi("Mute Microphone Input", "静音麦克风输入"),
                    bi(
                        "Mute the default capture microphone across games and voice chat.",
                        "静音默认麦克风采集设备，适用于游戏与语音聊天。",
                    ),
                    bp.settings.audio_input_muted,
                    act(|bp, _, _| {
                        bp.settings.audio_input_muted = !bp.settings.audio_input_muted;
                    }),
                ),
                choice(
                    "audio-mic-gain",
                    bi("Microphone Gain", "麦克风增益"),
                    bi(
                        "Adjust input capture gain (0% to 150%).",
                        "调节麦克风输入增益（0% 至 150%）。",
                    ),
                    format!("{mic_gain}%"),
                    mic_gain_idx == 0,
                    mic_gain_idx + 1 >= AUDIO_GAIN_STEPS_PCT.len(),
                    step_act(|bp, _, _, delta| {
                        let cur = bp.settings.audio_input_gain_pct.unwrap_or(100);
                        let idx = AUDIO_GAIN_STEPS_PCT
                            .iter()
                            .enumerate()
                            .min_by_key(|&(_, &g)| g.abs_diff(cur))
                            .map(|(i, _)| i)
                            .unwrap_or(10);
                        let next = AUDIO_GAIN_STEPS_PCT
                            [step_index(AUDIO_GAIN_STEPS_PCT.len(), idx, delta, delta > 1)];
                        bp.settings.audio_input_gain_pct =
                            Some(next.min(audio_mixer::MAX_VOLUME_PCT));
                    }),
                ),
                toggle(
                    "audio-unplug-mute",
                    bi("Auto-Mute Speakers on Headphone Unplug", "拔出耳机时自动静音扬声器"),
                    bi(
                        "Automatically mute built-in speakers when wired or Bluetooth headphones disconnect.",
                        "当有线或蓝牙耳机断开连接时自动静音内置扬声器，防止声音外放。",
                    ),
                    bp.settings.audio_prefs.auto_mute_on_unplug,
                    act(|bp, _, _| {
                        bp.settings.audio_prefs.auto_mute_on_unplug =
                            !bp.settings.audio_prefs.auto_mute_on_unplug;
                    }),
                ),
                choice(
                    "audio-safe-ceiling",
                    bi("Safe Volume Ceiling", "安全音量上限"),
                    bi(
                        "Limit maximum output volume (50%–150%).",
                        "限制最大输出音量上限（50%–150%）。",
                    ),
                    format!("{safe_ceil}%"),
                    safe_ceil_idx == 0,
                    safe_ceil_idx + 1 >= SAFE_VOLUME_STEPS_PCT.len(),
                    step_act(|bp, _, _, delta| {
                        let cur = bp.settings.audio_prefs.sanitized().max_safe_volume_pct;
                        let idx = SAFE_VOLUME_STEPS_PCT
                            .iter()
                            .enumerate()
                            .min_by_key(|&(_, &v)| v.abs_diff(cur))
                            .map(|(i, _)| i)
                            .unwrap_or(5);
                        let next = SAFE_VOLUME_STEPS_PCT
                            [step_index(SAFE_VOLUME_STEPS_PCT.len(), idx, delta, delta > 1)];
                        bp.settings.audio_prefs.max_safe_volume_pct = next;
                        bp.settings.audio_prefs = bp.settings.audio_prefs.sanitized();
                    }),
                ),
                toggle(
                    "audio-ui-sounds",
                    t!("UI navigation sounds"),
                    t!("Play subtle audio cues when moving focus, confirming, going back, or switching tabs."),
                    f.app.prefs.ui_nav_sounds,
                    act(|bp, f, _| {
                        f.app.prefs.ui_nav_sounds = !f.app.prefs.ui_nav_sounds;
                        bp.settings.audio_prefs.ui_sounds_enabled = f.app.prefs.ui_nav_sounds;
                    }),
                ),
            ]
        }
        _ => {
            let lang = i18n::language();
            let langs = i18n::Lang::ALL;
            let lang_idx = langs.iter().position(|l| *l == lang).unwrap_or(0);
            let bp_scale = clamp_bp_scale(f.app.prefs.bigpicture_scale);
            let size_idx = nearest_f32_index(&SIZES, bp_scale);
            let scroll_speed = clamp_scroll_speed(flags.scroll_speed);
            let scroll_idx = nearest_f32_index(&SCROLL_SPEEDS, scroll_speed);
            vec![
                choice(
                    "gen-scale",
                    t!("Interface size"),
                    t!("Scales Big Picture text and tiles for your TV or handheld screen."),
                    format!("{}%", (bp_scale * 100.0).round() as u32),
                    size_idx == 0,
                    size_idx + 1 >= SIZES.len(),
                    step_act(|_, f, _, delta| {
                        f.app.prefs.bigpicture_scale = step_bp_scale(f.app.prefs.bigpicture_scale, delta);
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
                choice(
                    "gen-lang",
                    t!("Language"),
                    "",
                    lang.native_name().to_string(),
                    lang_idx == 0,
                    lang_idx + 1 >= langs.len(),
                    step_act(move |_, f, _, delta| {
                        let next = langs[step_index(langs.len(), lang_idx, delta, delta > 1)];
                        f.actions.push(Action::SetLanguage(next.code().into()));
                    }),
                ),
                choice(
                    "gen-scroll",
                    t!("Scroll speed"),
                    t!("How far the mouse wheel and touchpad scroll."),
                    format!("{:.2}×", scroll_speed),
                    scroll_idx == 0,
                    scroll_idx + 1 >= SCROLL_SPEEDS.len(),
                    step_act(|_, f, _, delta| {
                        let next = {
                            let flags = f.app.shared_flags();
                            let mut l = flags.lock().unwrap();
                            l.scroll_speed = step_scroll_speed(l.scroll_speed, delta);
                            l.scroll_speed
                        };
                        f.app.prefs.scroll_speed = next;
                    }),
                ),
                toggle(
                    "gen-smooth-scroll",
                    t!("Smooth scrolling"),
                    t!("Glide each mouse wheel step over a few frames. Off: the page jumps the whole step at once."),
                    flags.smooth_scroll,
                    act(|_, f, _| {
                        let next = {
                            let flags = f.app.shared_flags();
                            let mut l = flags.lock().unwrap();
                            l.smooth_scroll = !l.smooth_scroll;
                            l.smooth_scroll
                        };
                        f.app.prefs.smooth_scroll = next;
                    }),
                ),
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
    let left = f.view.left() + f.pad;
    let top = f.view.top() + 8.0 * s - 88.0 * s * bp.bar_hide;
    let p = ui.painter().clone();
    let title_color = if steam_skin { steam_skin_settings::COLOR_TEXT_PRIMARY } else { f.t.text };
    p.text(pos2(left, top), Align2::LEFT_TOP, t!("Settings"), w::font_bold(38.0 * s), title_color);
    let body_top = top + 68.0 * s;

    let list = sections();
    bp.settings.section = bp.settings.section.min(list.len().saturating_sub(1));
    let cur = bp.focus.current;
    let was = bp.settings.last_focus;
    let is_nav = |id: Option<Id>| (0..list.len()).any(|i| id == Some(nav_id(i)));
    let is_tab = |id: Option<Id>| super::TABS.iter().any(|tab| id == Some(super::tab_id(*tab)));
    let from_row = was.is_some() && !is_nav(was) && !is_tab(was);
    let dir = bp.focus.last_dir;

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

    // Responsive rail width: Aurora default keeps exact baseline; Steam Game Mode uses sp.css 280px rail.
    let total_w = f.view.width() - 2.0 * f.pad;
    let nav_w = if steam_skin {
        steam_rail_width(total_w, s)
    } else {
        nav_column_width(total_w, s)
    };
    let nav_h = if steam_skin { 52.0 * s } else { 64.0 * s };
    let nav_gap = if steam_skin { 4.0 * s } else { 6.0 * s };
    let nav_area = Rect::from_min_max(
        pos2(left - 8.0 * s, body_top - 6.0 * s),
        pos2(left + nav_w + 8.0 * s, f.view.bottom() - 6.0 * s),
    );
    let x = left + nav_w + 30.0 * s;
    let max_right_w = if steam_skin {
        steam_skin_settings::MAX_CONTENT_WIDTH * s
    } else {
        1120.0 * s
    };
    let width = (f.view.right() - f.pad - x).max(160.0).min(max_right_w);

    if steam_skin {
        let divider_x = left + nav_w + 14.0 * s;
        let rail_bg = Rect::from_min_max(
            pos2(f.view.left(), body_top - 10.0 * s),
            pos2(divider_x, f.view.bottom()),
        );
        let divider_rect = Rect::from_min_max(
            pos2(divider_x, body_top - 10.0 * s),
            pos2(divider_x + 1.0, f.view.bottom()),
        );
        let pane_bg = Rect::from_min_max(
            pos2(divider_x + 1.0, body_top - 10.0 * s),
            pos2(f.view.right(), f.view.bottom()),
        );
        p.rect_filled(rail_bg, CornerRadius::ZERO, steam_skin_settings::COLOR_RAIL_BG);
        p.rect_filled(divider_rect, CornerRadius::ZERO, steam_skin_settings::COLOR_DIVIDER);
        p.rect_filled(pane_bg, CornerRadius::ZERO, steam_skin_settings::COLOR_CONTENT_BG);
    }

    // A shortcut opens with no current ID. Focus::end assigns the preferred
    // section after painting, so position the rail before its first hit test.
    let opening = bp.focus.current.is_none();
    let nav_index = if opening {
        Some(bp.settings.section)
    } else {
        (0..list.len()).find(|&i| bp.focus.current == Some(nav_id(i)))
    };
    let nav_wheel = if ui.rect_contains_pointer(nav_area) {
        ui.input(|i| i.smooth_scroll_delta.y)
    } else {
        0.0
    };
    let nav_reveal = follow_row(
        &mut bp.settings.nav_paused,
        nav_index.map(|i| {
            let y = i as f32 * (nav_h + nav_gap);
            (nav_id(i), y, y + nav_h)
        }),
        !opening && (nav_wheel != 0.0 || bp.focus.by_pointer),
        opening || dir.is_some(),
    );
    let nav_view = nav_area.height() - 8.0 * s;
    let nsc = bp.scroller("nav");
    nsc.target -= nav_wheel;
    if let Some((a, b)) = nav_reveal {
        nsc.reveal(a, b, nav_view, 16.0 * s);
    }
    nsc.clamp(list.len() as f32 * (nav_h + nav_gap), nav_view);
    if opening || reduced_motion {
        nsc.pos = nsc.target;
    }
    nsc.step(ui);
    let nav_pos = nsc.pos;
    let mut nav_child = ui.new_child(egui::UiBuilder::new().max_rect(nav_area));
    let nav_clip = nav_area.intersect(ui.clip_rect());
    nav_child.set_clip_rect(nav_clip);
    let np = nav_child.painter().clone();
    let mut enter_rows = false;
    for (i, (icon, label)) in list.iter().enumerate() {
        let row_y = i as f32 * (nav_h + nav_gap);
        let r = Rect::from_min_size(pos2(left, body_top + row_y - nav_pos), vec2(nav_w, nav_h));
        let hit = bp.focus.item(&nav_child, nav_id(i), r, nav_clip, Place::Bar);
        if hit.focused && bp.settings.section != i {
            bp.settings.section = i;
            bp.settings.confirm_until = 0.0;
            bp.settings.signout_guard = None;
            bp.settings.last_row_index = None;
            let sc = bp.scroller("rows");
            sc.pos = 0.0;
            sc.target = 0.0;
        }
        let on = bp.settings.section == i;
        if steam_skin {
            let rounding = CornerRadius::same(4);
            if hit.focused {
                np.rect_filled(r, rounding, steam_skin_settings::COLOR_FOCUS_PILL);
                np.rect_stroke(
                    r,
                    rounding,
                    Stroke::new(1.5, steam_skin_settings::COLOR_ACCENT),
                    StrokeKind::Inside,
                );
            } else if on {
                np.rect_filled(r, rounding, steam_skin_settings::COLOR_RAIL_ACTIVE_IDLE);
                let bar = Rect::from_min_size(
                    pos2(r.left() + 2.0, r.top() + 8.0 * s),
                    vec2(3.0, (r.height() - 16.0 * s).max(0.0)),
                );
                if bar.height() > 0.0 {
                    np.rect_filled(bar, CornerRadius::same(2), steam_skin_settings::COLOR_ACCENT);
                }
            }
            let (icon_c, text_c) = if hit.focused {
                (steam_skin_settings::COLOR_FOCUS_TEXT, steam_skin_settings::COLOR_FOCUS_TEXT)
            } else if on {
                (steam_skin_settings::COLOR_ACCENT, steam_skin_settings::COLOR_TEXT_PRIMARY)
            } else {
                (steam_skin_settings::COLOR_TEXT_SECONDARY, steam_skin_settings::COLOR_TEXT_PRIMARY)
            };
            np.text(pos2(r.left() + 26.0 * s, r.center().y), Align2::CENTER_CENTER, *icon, w::font(20.0 * s), icon_c);
            paint::line(
                &np,
                pos2(r.left() + 50.0 * s, r.center().y),
                Align2::LEFT_CENTER,
                label,
                if hit.focused || on { w::font_semibold(18.0 * s) } else { w::font(18.0 * s) },
                text_c,
                (r.width() - 60.0 * s).max(40.0),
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

    // The rows on the right, scrolling on their own with semantic IDs & clipped focus ring.
    let section_header_h = if steam_skin { 42.0 * s } else { 0.0 };
    if steam_skin {
        let header_rect = Rect::from_min_size(pos2(x, body_top - 2.0 * s), vec2(width, 34.0 * s));
        let active_title = list.get(bp.settings.section).map(|(_, l)| *l).unwrap_or("");
        steam_skin_settings::paint_settings_section_header(&p, header_rect, active_title, None);
    }
    let rows_top = body_top + section_header_h;
    let area = Rect::from_min_max(
        pos2(x - 12.0 * s, rows_top - 8.0 * s),
        pos2(x + width + 12.0 * s, f.view.bottom() - 6.0 * s),
    );
    let mut list_rows = rows(bp, f, ui.ctx());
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
    let section = bp.settings.section;
    let pos = bp.scroller("rows").pos;
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
    let row_clip = area.intersect(ui.clip_rect());
    child.set_clip_rect(row_clip);
    let q = child.painter().clone();
    let mut y = rows_top - pos;
    let mut picked: Option<Act> = None;
    let mut picked_step: Option<(StepAct, i32)> = None;
    let mut first_row = None;
    let mut reveal = None;
    let mut rendered_rows: Vec<(Id, f32, f32)> = Vec::new();
    let row_top = y;

    bp.settings.choice_ids.clear();
    bp.settings.choice_can_step_left.clear();

    let surface_col = f.t.surface;
    let surface_hover_col = f.t.surface_hover;
    let register_row = |bp: &mut BigPicture,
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
        let hit = bp.focus.item(&child, id, r, row_clip, Place::Bar);
        if hit.focused {
            bp.settings.last_row_index = Some(row_idx);
            *reveal = Some(bounds);
        }
        if steam_skin {
            let rounding = CornerRadius::same(4);
            if hit.focused {
                q.rect_filled(r, rounding, steam_skin_settings::COLOR_FOCUS_PILL);
                q.rect_stroke(
                    r,
                    rounding,
                    Stroke::new(1.5, steam_skin_settings::COLOR_ACCENT),
                    StrokeKind::Inside,
                );
            } else {
                q.rect_filled(r, rounding, steam_skin_settings::COLOR_ROW_SURFACE);
            }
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

    for row in list_rows {
        match row {
            Row::Info { label, value } => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                // Read-only status rows must be reachable with a controller too.
                if matches!(section, SYSTEM | LIBRARY | STORAGE) {
                    let storage_info = section == STORAGE;
                    let full = (width - 32.0 * s).max(40.0);
                    let id = Id::unique(("bp-status", section, label.as_str()));
                    let predicted_focus = steam_skin && bp.focus.current == Some(id);
                    let (mut text_col, mut dim_col) = if steam_skin {
                        if predicted_focus {
                            (steam_skin_settings::COLOR_FOCUS_TEXT, steam_skin_settings::COLOR_FOCUS_SECONDARY_TEXT)
                        } else {
                            (steam_skin_settings::COLOR_TEXT_PRIMARY, steam_skin_settings::COLOR_TEXT_SECONDARY)
                        }
                    } else {
                        (f.t.text, f.t.text_dim)
                    };
                    let (h, mut status_galley) = if storage_info {
                        (98.0 * s, None)
                    } else {
                        let g = layout_wrapped(&q, &format!("{label} · {value}"), w::font(17.5 * s), text_col, full, 3);
                        ((g.size().y + 20.0 * s).max(76.0 * s), Some(g))
                    };
                    let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                    y += h + 10.0 * s;
                    let bounds = (id, r.top() - row_top, r.bottom() - row_top);
                    let row_idx = rendered_rows.len();
                    rendered_rows.push(bounds);
                    first_row.get_or_insert(bounds);
                    let hit = bp.focus.item(&child, id, r, row_clip, Place::Bar);
                    if steam_skin {
                        let rounding = CornerRadius::same(4);
                        if hit.focused {
                            q.rect_filled(r, rounding, steam_skin_settings::COLOR_FOCUS_PILL);
                            q.rect_stroke(
                                r,
                                rounding,
                                Stroke::new(1.5, steam_skin_settings::COLOR_ACCENT),
                                StrokeKind::Inside,
                            );
                        } else {
                            q.rect_filled(r, rounding, steam_skin_settings::COLOR_ROW_SURFACE);
                        }
                        if hit.focused != predicted_focus {
                            text_col = if hit.focused {
                                steam_skin_settings::COLOR_FOCUS_TEXT
                            } else {
                                steam_skin_settings::COLOR_TEXT_PRIMARY
                            };
                            dim_col = if hit.focused {
                                steam_skin_settings::COLOR_FOCUS_SECONDARY_TEXT
                            } else {
                                steam_skin_settings::COLOR_TEXT_SECONDARY
                            };
                            if !storage_info {
                                status_galley = Some(layout_wrapped(
                                    &q,
                                    &format!("{label} · {value}"),
                                    w::font(17.5 * s),
                                    text_col,
                                    full,
                                    3,
                                ));
                            }
                        }
                    } else {
                        q.rect_filled(r, paint::radius(14.0 * s), f.t.surface.gamma_multiply(0.55));
                    }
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
                    } else if let Some(g) = status_galley {
                        q.galley(pos2(r.left() + 16.0 * s, r.center().y - g.size().y * 0.5), g, text_col);
                    }
                    continue;
                }
                let (info_label_col, info_val_col, info_bg, info_rad) = if steam_skin {
                    (
                        steam_skin_settings::COLOR_TEXT_SECONDARY,
                        steam_skin_settings::COLOR_TEXT_PRIMARY,
                        steam_skin_settings::COLOR_ROW_SURFACE,
                        CornerRadius::same(4),
                    )
                } else {
                    (f.t.text_dim, f.t.text, f.t.surface.gamma_multiply(0.55), paint::radius(14.0 * s))
                };
                let label_g = layout_wrapped(&q, &label, w::font_semibold(21.0 * s), info_label_col, (width * 0.54 - 24.0 * s).max(60.0), 2);
                let val_g = layout_wrapped(&q, &value, w::font_medium(21.0 * s), info_val_col, (width * 0.42 - 24.0 * s).max(60.0), 2);
                let h = (label_g.size().y.max(val_g.size().y) + 32.0 * s).max(76.0 * s);
                let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                y += h + 10.0 * s;
                q.rect_filled(r, info_rad, info_bg);
                q.galley(pos2(r.left() + 24.0 * s, r.center().y - label_g.size().y * 0.5), label_g, info_label_col);
                let vr = Align2::RIGHT_CENTER.anchor_size(pos2(r.right() - 24.0 * s, r.center().y), val_g.size());
                q.galley(vr.min, val_g, info_val_col);
            }
            Row::Toggle { key, label, note, on, enabled, act } => {
                let predicted_focus =
                    steam_skin && bp.focus.current == Some(Id::unique(("bp-set-row", section, key.as_str())));
                let toggle_colors = |focused: bool| -> (Color32, Color32) {
                    if steam_skin {
                        if focused {
                            (
                                if enabled {
                                    steam_skin_settings::COLOR_FOCUS_TEXT
                                } else {
                                    steam_skin_settings::COLOR_FOCUS_SECONDARY_TEXT
                                },
                                steam_skin_settings::COLOR_FOCUS_SECONDARY_TEXT,
                            )
                        } else {
                            (
                                if enabled {
                                    steam_skin_settings::COLOR_TEXT_PRIMARY
                                } else {
                                    steam_skin_settings::COLOR_TEXT_SECONDARY
                                },
                                steam_skin_settings::COLOR_TEXT_SECONDARY,
                            )
                        }
                    } else {
                        (if enabled { f.t.text } else { f.t.text_faint }, f.t.text_dim)
                    }
                };
                let (mut label_col, mut note_col) = toggle_colors(predicted_focus);
                let room = (width - 48.0 * s - 68.0 * s - 18.0 * s).max(80.0);
                let mut label_g = layout_wrapped(&q, &label, w::font_semibold(22.0 * s), label_col, room, 2);
                let mut note_g = (!note.is_empty()).then(|| layout_wrapped(&q, &note, w::font(17.5 * s), note_col, room, 3));
                let h = compute_row_height(label_g.size().y, note_g.as_ref().map_or(0.0, |g| g.size().y), note_g.is_some(), s);
                let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                y += h + 10.0 * s;
                let (id, hit, shown) = register_row(bp, &mut rendered_rows, &mut first_row, &mut reveal, &key, r);
                if steam_skin && hit.focused != predicted_focus {
                    let (lc, nc) = toggle_colors(hit.focused);
                    label_col = lc;
                    note_col = nc;
                    label_g = layout_wrapped(&q, &label, w::font_semibold(22.0 * s), label_col, room, 2);
                    note_g = (!note.is_empty()).then(|| layout_wrapped(&q, &note, w::font(17.5 * s), note_col, room, 3));
                }
                let text_x = shown.left() + 24.0 * s;
                let right = shown.right() - 24.0 * s;
                let switch_secs = if reduced_motion { 0.0 } else { 0.14 };
                let k = child.ctx().animate_bool_with_time(id.with("switch"), on, switch_secs);
                let track = Rect::from_center_size(pos2(right - 34.0 * s, shown.center().y), vec2(68.0 * s, 36.0 * s));
                let fill = if steam_skin {
                    let off_track = if hit.focused {
                        steam_skin_settings::COLOR_DIVIDER
                    } else {
                        Color32::from_rgb(0x48, 0x50, 0x5e)
                    };
                    if enabled {
                        w::mix(off_track, steam_skin_settings::COLOR_ACCENT, k)
                    } else {
                        off_track.gamma_multiply(0.5)
                    }
                } else if enabled {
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
                if hit.activated {
                    if enabled {
                        picked = Some(act);
                    } else {
                        f.actions.push(Action::Toast(disabled_toggle_toast(&note)));
                    }
                }
            }
            Row::Choice { key, label, note, value, at_start, at_end, step } => {
                let predicted_focus =
                    steam_skin && bp.focus.current == Some(Id::unique(("bp-set-row", section, key.as_str())));
                let choice_colors = |focused: bool| -> (Color32, Color32, Color32, Color32) {
                    if steam_skin {
                        if focused {
                            (
                                steam_skin_settings::COLOR_FOCUS_TEXT,
                                steam_skin_settings::COLOR_FOCUS_SECONDARY_TEXT,
                                steam_skin_settings::COLOR_FOCUS_TEXT,
                                steam_skin_settings::COLOR_TEXT_SECONDARY,
                            )
                        } else {
                            (
                                steam_skin_settings::COLOR_TEXT_PRIMARY,
                                steam_skin_settings::COLOR_TEXT_SECONDARY,
                                steam_skin_settings::COLOR_ACCENT,
                                steam_skin_settings::COLOR_DIVIDER,
                            )
                        }
                    } else {
                        (f.t.text, f.t.text_dim, f.t.accent, f.t.text_faint)
                    }
                };
                let (mut label_col, mut note_col, mut val_col, mut faint_col) = choice_colors(predicted_focus);
                let val_max = choice_value_max_width(width, s);
                let mut val_g = layout_wrapped(&q, &value, w::font_medium(22.0 * s), val_col, val_max, 1);
                let val_w = val_g.size().x.min(val_max);
                let controls_w = 10.0 * s + 18.0 * s + val_w + 18.0 * s + 18.0 * s;
                let room = (width - 48.0 * s - controls_w).max(100.0 * s);
                let mut label_g = layout_wrapped(&q, &label, w::font_semibold(22.0 * s), label_col, room, 2);
                let mut note_g = (!note.is_empty()).then(|| layout_wrapped(&q, &note, w::font(17.5 * s), note_col, room, 3));
                let h = compute_row_height(label_g.size().y, note_g.as_ref().map_or(0.0, |g| g.size().y), note_g.is_some(), s);
                let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                y += h + 10.0 * s;
                let (id, hit, shown) = register_row(bp, &mut rendered_rows, &mut first_row, &mut reveal, &key, r);
                if steam_skin && hit.focused != predicted_focus {
                    let (lc, nc, vc, fc) = choice_colors(hit.focused);
                    label_col = lc;
                    note_col = nc;
                    val_col = vc;
                    faint_col = fc;
                    val_g = layout_wrapped(&q, &value, w::font_medium(22.0 * s), val_col, val_max, 1);
                    label_g = layout_wrapped(&q, &label, w::font_semibold(22.0 * s), label_col, room, 2);
                    note_g = (!note.is_empty()).then(|| layout_wrapped(&q, &note, w::font(17.5 * s), note_col, room, 3));
                }
                let text_x = shown.left() + 24.0 * s;
                let right = shown.right() - 24.0 * s;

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
                q.galley(vr.min, val_g, val_col);
                let left_arrow = pos2(left_arrow_x, shown.center().y);
                let left_col = if at_start { faint_col } else { val_col };
                q.text(left_arrow, Align2::CENTER_CENTER, icons::CARET_LEFT, w::font(20.0 * s), left_col);

                // Pointer/touch clicks on the symmetric >= 46*s arrow targets step backward/forward directly.
                let left_clicked = child
                    .interact(left_hit.intersect(row_clip), id.with("dec"), egui::Sense::click())
                    .clicked();
                let right_clicked = child
                    .interact(right_hit.intersect(row_clip), id.with("inc"), egui::Sense::click())
                    .clicked();

                let total_h = label_g.size().y + note_g.as_ref().map_or(0.0, |g| 6.0 * s + g.size().y);
                let label_y = shown.center().y - total_h * 0.5;
                q.galley(pos2(text_x, label_y), label_g, label_col);
                if let Some(ng) = note_g {
                    q.galley(pos2(text_x, label_y + total_h - ng.size().y), ng, note_col);
                }

                if left_clicked {
                    picked_step = Some((step, -1));
                } else if right_clicked {
                    picked_step = Some((step, 1));
                } else if let Some((target_id, delta)) = bp.settings.pending_step
                    && target_id == id
                {
                    picked_step = Some((step, delta));
                } else if hit.activated {
                    // A / Enter wraps forward so single-button cycling still works.
                    picked_step = Some((step, 2));
                }
            }
            Row::Button { key, icon, label, danger, checked, act } => {
                let predicted_focus =
                    steam_skin && bp.focus.current == Some(Id::unique(("bp-set-row", section, key.as_str())));
                let btn_color = |focused: bool| -> Color32 {
                    if steam_skin {
                        if danger {
                            Color32::from_rgb(0xd9, 0x41, 0x26)
                        } else if focused {
                            steam_skin_settings::COLOR_FOCUS_TEXT
                        } else {
                            steam_skin_settings::COLOR_TEXT_PRIMARY
                        }
                    } else if danger {
                        f.t.danger
                    } else {
                        f.t.text
                    }
                };
                let mut c = btn_color(predicted_focus);
                let room = (width - 48.0 * s - 48.0 * s - if checked { 42.0 * s } else { 12.0 * s }).max(80.0);
                let mut label_g = layout_wrapped(&q, &label, w::font_semibold(22.0 * s), c, room, 2);
                let h = compute_row_height(label_g.size().y, 0.0, false, s);
                let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                y += h + 10.0 * s;
                let (_, hit, shown) = register_row(bp, &mut rendered_rows, &mut first_row, &mut reveal, &key, r);
                if steam_skin && hit.focused != predicted_focus {
                    c = btn_color(hit.focused);
                    label_g = layout_wrapped(&q, &label, w::font_semibold(22.0 * s), c, room, 2);
                }
                let text_x = shown.left() + 24.0 * s;
                let right = shown.right() - 24.0 * s;
                q.text(pos2(text_x + 14.0 * s, shown.center().y), Align2::CENTER_CENTER, icon, w::font(25.0 * s), c);
                q.galley(pos2(text_x + 48.0 * s, shown.center().y - label_g.size().y * 0.5), label_g, c);
                if checked {
                    let check_col = if steam_skin {
                        if hit.focused {
                            steam_skin_settings::COLOR_FOCUS_TEXT
                        } else {
                            steam_skin_settings::COLOR_ACCENT
                        }
                    } else {
                        f.t.accent
                    };
                    q.text(pos2(right - 14.0 * s, shown.center().y), Align2::CENTER_CENTER, icons::CHECK, w::font(25.0 * s), check_col);
                }
                if hit.activated {
                    picked = Some(act);
                }
            }
        }
    }
    let height = y - row_top;
    let view = area.height() - 8.0 * s;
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
    if let Some((s_act, delta)) = picked_step {
        s_act(bp, f, &ctx, delta);
    } else if let Some(a) = picked {
        a(bp, f, &ctx);
    }
    f.view.height()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(!s[AUDIO].1.is_empty());
        assert!(s.len() > AUDIO);
    }

    #[test]
    fn live_skin_switch_updates_ctx_temp_data_immediately_without_restart() {
        let ctx = egui::Context::default();
        let mut st = SettingsState::default();
        // Default must be AuroraDefault (zero-regression invariant).
        assert_eq!(st.skin_store.active_skin(), ActiveSkin::AuroraDefault);
        assert!(!st.skin_store.requires_restart());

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
        assert_eq!(steam_rail_width(1280.0, 1.0), 280.0);
        assert_eq!(steam_rail_width(1920.0, 1.0), 280.0);
        assert!(steam_rail_width(600.0, 1.0) <= 600.0 * 0.34 + 1e-3);
    }
}
