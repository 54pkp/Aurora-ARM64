//! Per-game and global Performance & Display profile persistence and QAM controls (S04).
//!
//! Design invariants:
//! - Per-game profiles are bound strictly to a non-zero `AppId`. Turning off
//!   "Use per-game profile", exiting a game, or switching to another game
//!   immediately falls back to the global profile (or the new game's own
//!   enabled profile) with zero cross-game leakage.
//! - Persistence uses atomic temp-file + sync + rename under Aurora's config
//!   directory (`perf_profiles.json`), refusing symlinks and safely falling
//!   back to defaults on corrupt/truncated/unreadable files.
//! - Runtime/MangoHud environment export is a pure function that preserves
//!   Auto-HDR, Armada Control, LSFG-VK, and Vela variables untouched, and
//!   never touches Odin 3 NPU Power settings (100% read-only invariant).

use super::super::perf_hud_layout::{HudLocale, PerfOverlayLevel};
#[cfg(target_os = "linux")]
use super::super::steam_skin::SpPalette;
use super::super::steam_skin_panels::{QAM_CONTENT_PAD_X, SteamSkinPalette};
use super::super::steam_ui::qam::performance::{DisabledToggleRow, PERFORMANCE_SETTINGS_SECTION_GAP};
use super::super::system::armada_power::{
    self, ArmadaPowerError, ArmadaPowerProfile, ArmadaPowerTelemetry, ArgvCommand, GpuPolicyState,
};
use super::super::system::panel_refresh::{
    self, OdinRefreshRate, PanelRefreshError, PanelRefreshReceipt, PanelRefreshRequest,
    PanelRefreshScope,
};
use super::framegen_status::{PipelineIntent, PipelinePreferenceScope, current_pipeline_preference,
    game_pipeline_intent, publish_pipeline_preference};
use super::{
    DrawerRows, Frame, Step, game_name, paint, qa_button, qa_caption, qa_choice, qa_id, qa_tile,
    qa_notch_slider, qa_perf_reset, qa_steam_perf_notches, qa_steam_perf_preset, qa_toggle, stepped,
};
use super::super::focus::{Dir, Focus, Place};
use super::super::input::Press;
use super::super::steam_ui::primitives::{SpDropdownOutcome, sp_dropdown_overlay_with_backdrop};
use client::perf_profile::{
    FpsLimit, LaunchFrameLimitSource, LoadStatus, MAX_SHARPNESS, NativePerfContext, NativePerfFeedback, NativePerfPhase,
    NativePerfTicket, OverlayLevel, PerformanceProfile, PowerProfilePreset,
    ProfileScope, ProfileStore, ProfilePersistenceStatus, ProfilePersistenceTracker,
    RefreshTarget, ScalingFilter, ScalingMode, clamp_sharpness,
    default_profiles_path, is_profile_edit_conflict, open_for_edit, save_scoped_verified, ProfileSaveIntent,
};
#[cfg(test)]
use client::perf_profile::{RuntimeEnvBaseline, load_from_path, save_to_path, save_to_path_verified, transition_runtime_env};
#[cfg(any(test, target_os = "linux"))]
use client::perf_profile::{PluginConflictKind, PluginConflictNotice};
#[cfg(target_os = "linux")]
use client::perf_profile::{PluginConflictSeverity, PluginOverlapInput, evaluate_plugin_overlaps, read_armada_tweaks_active};
use egui::{Align2, Id, Rect, pos2, vec2};
use i18n::t;
use model::AppId;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use ui::{icons, widgets as w};

// Use distinct glyphs from the already bundled MIT Phosphor font. These
// represent opposing passes, a shading grid, a clock, and thermal power,
// rather than reusing the Performance tab's lightning mark.
const FPS_TOGGLE_ICON: &str = icons::CHART_BAR;
const TEARING_ICON: &str = icons::SWAP;
const HALF_RATE_ICON: &str = icons::GRID;
const GPU_CLOCK_ICON: &str = icons::CLOCK;
const TDP_ICON: &str = icons::FIRE;

fn telemetry_quantity(value: impl std::fmt::Display, unit: &str) -> String {
    format!("{value}\u{00A0}{unit}")
}

// Use the same bounded system-pack sample as the Odin HUD. Terminal or charger
// watts alone do not establish whole-device power. Never touch sysfs on a UI frame.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn system_draw_readout(pack: super::super::perf_hud_layout::PackReadout) -> Option<String> {
    let watts = pack.system_power_watts.filter(|w| w.is_finite() && (0.0..=250.0).contains(w))?;
    Some(format!("{}: {}", t!("System power"), telemetry_quantity(format_args!("{watts:.1}"), "W")))
}

fn scheduler_readout(enabled: bool) -> String {
    let state = if enabled { t!("On") } else { t!("Off") };
    t!("LAVD CPU scheduler: {state}", state = state)
}

// Wrap between complete readings first. This also works for languages that
// allow a line break between almost any two characters.
fn telemetry_lines(parts: &[String], width: f32, mut measure: impl FnMut(&str) -> f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for part in parts {
        if current.is_empty() {
            current.push_str(part);
        } else {
            let joined = format!("{current} · {part}");
            if measure(&joined) <= width {
                current = joined;
            } else {
                lines.push(std::mem::replace(&mut current, part.clone()));
            }
        }
    }
    if !current.is_empty() { lines.push(current); }
    lines
}

fn telemetry_note(rows: &mut DrawerRows<'_>, parts: &[String]) {
    if parts.is_empty() { return; }
    let painter = rows.ui.painter();
    let width = (rows.span.span() - 8.0 * rows.s).max(40.0);
    let x = rows.span.min + 4.0 * rows.s;
    let font = w::font(17.5 * rows.s);
    let lines = telemetry_lines(parts, width, |s| paint::text_width(painter, s, font.clone()));
    for line in lines {
        // Only an individual reading wider than the entire panel needs to wrap.
        let rect = paint::wrapped(painter, pos2(x, rows.y), &line, font.clone(), rows.theme.text_dim, width, 4);
        rows.y = rect.bottom() + 2.0 * rows.s;
    }
    rows.y += 14.0 * rows.s;
}

const SHARPNESS_LEVELS: [u8; 6] = [0, 1, 2, 3, 4, 5];
pub(super) const ACTIVE_PERF_PROFILE_CTX_KEY: &str = "aurora_active_perf_profile";
#[cfg(target_os = "linux")]
pub(super) const ACTIVE_LAUNCH_OPTIONS_CTX_KEY: &str = "aurora_active_launch_options";
const SAVE_DEBOUNCE: Duration = Duration::from_millis(150);
const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);
/// Minimum accessible touch/controller target height for QAM performance rows.
#[cfg(test)]
pub(super) const MIN_PERF_CONTROL_HEIGHT_PX: f32 = 44.0;

pub(crate) const fn armada_from_preset(preset: PowerProfilePreset) -> ArmadaPowerProfile {
    match preset {
        PowerProfilePreset::Eco => ArmadaPowerProfile::Eco,
        PowerProfilePreset::Balanced => ArmadaPowerProfile::Balanced,
        PowerProfilePreset::Performance => ArmadaPowerProfile::Performance,
    }
}

pub(crate) const fn preset_from_armada(profile: ArmadaPowerProfile) -> PowerProfilePreset {
    match profile {
        ArmadaPowerProfile::Eco => PowerProfilePreset::Eco,
        ArmadaPowerProfile::Balanced => PowerProfilePreset::Balanced,
        ArmadaPowerProfile::Performance => PowerProfilePreset::Performance,
    }
}

fn scaling_mode_label(mode: ScalingMode) -> &'static str {
    match mode {
        ScalingMode::Auto => t!("Auto"),
        ScalingMode::Integer => t!("Integer"),
        ScalingMode::Fit => t!("Fit"),
        ScalingMode::Fill => t!("Fill"),
        ScalingMode::Stretch => t!("Stretch"),
    }
}

// Official QAM presentation order only. Keep the backend enum and serialized profile untouched.
const QAM_SCALING_MODES: [ScalingMode; 5] = [ScalingMode::Auto, ScalingMode::Integer,
    ScalingMode::Fit, ScalingMode::Stretch, ScalingMode::Fill];

fn scaling_mode_step(mode: ScalingMode, delta: i32) -> ScalingMode {
    stepped(&ScalingMode::ALL, mode, delta)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ExtraPerfOptions {
    scaling_mode: ScalingMode,
    half_rate_shading: bool,
}

/// Returns `true` only when running inside a Gamescope session where scaling
/// mode and half-rate shading controls are backed by the compositor.
fn is_gamescope_session() -> bool {
    std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

// Never infer native or generated FPS from refresh rate or from a multiplier.
// Read game settings and measured compositor feedback independently.
// Use the same range for observed Hz on the rail and the frame generation
// budget. An invalid compositor sample must not override a configured target.
fn valid_refresh_mhz(mhz: u32) -> bool {
    (20_000..=360_000).contains(&mhz)
}

/// The raw value lives only for the current draw. Scaling and plugin
/// diagnostics also need options which are not represented in PipelineIntent.
pub(super) struct LaunchPreference {
    options: Option<String>,
    saved: Option<PipelineIntent>,
}

fn refresh_launch_preference(
    ctx: &egui::Context, scope: Option<PipelinePreferenceScope>, options: Option<String>, now: Instant,
) -> LaunchPreference {
    // An edit (including clearing a setting) need not change the running
    // launch's revision. Revalidate the in-memory value even inside the TTL.
    let intent = options.as_deref().map(game_pipeline_intent);
    publish_pipeline_preference(ctx, scope, intent, now);
    let saved = match scope {
        Some(key) => current_pipeline_preference(ctx, key, now).and_then(|receipt| receipt.intent),
        None => intent, // Idle detail preview only, never published as a live launch.
    };
    LaunchPreference { options, saved }
}

pub(super) fn launch_preference(
    rows: &DrawerRows<'_>, bp: &super::super::BigPicture, f: &mut Frame<'_>, app: Option<AppId>,
) -> LaunchPreference {
    use super::super::Playback;
    let ctx = rows.ui.ctx();
    let state = &f.app.state;
    let eligible = rows.active && rows.ui.is_visible() && rows.clip.intersect(rows.ui.clip_rect()).is_positive()
        && bp.active && !bp.chat_input_blocked && super::super::handoff::focused(ctx)
        && super::native_qam_uncovered(bp, ctx) && !ctx.will_discard()
        && !f.app.demo && !f.app.exiting && std::env::var("AURORA_ISOLATED_PROBE").as_deref() != Ok("1")
        && state.phase == client::state::Phase::LoggedIn && state.account != "demo"
        && state.steam_id != 0 && state.launch_epoch != 0 && state.launching.is_none();
    let app = app.filter(|&id| eligible && id != 0);
    let scope = app.filter(|&id| bp.playback == Playback::Steam(id) && state.playing == Some(id)
        && bp.in_game_normal_play()).and_then(|id| {
            PipelinePreferenceScope::new(state.steam_id, state.launch_epoch, id, state.playing_revision,
                ctx.viewport_id(), super::super::qam_visible_configure_generation(ctx, true)?)
        });
    // A detail page can preview scaling and conflicts for an idle game.
    // Never borrow its Steam options for a shortcut or mixed playback.
    #[cfg(target_os = "linux")]
    let options = app.filter(|_| scope.is_some() || (bp.playback == Playback::Idle && state.playing.is_none()))
        .and_then(|id| super::decky::performance_launch_options(f, id));
    #[cfg(not(target_os = "linux"))]
    let options = None;
    refresh_launch_preference(ctx, scope, options, Instant::now())
}

fn timing_notices(
    app: Option<AppId>, revision: u64, effect: super::framegen_status::ConfiguredPipeline,
    profile: PerformanceProfile, sample: super::framegen_status::TimingSample,
) -> (bool, Option<(u32, u8, u32)>) {
    use super::framegen_status::ConfiguredPipeline::*;
    if app.filter(|id| *id != 0).is_none() || app != sample.app || revision != sample.revision
        || !sample.current(Instant::now()) {
        return (false, Option::None);
    }
    // The launcher's own process environment does not belong to this game.
    // Never borrow a session multiplier for an absent/disabled per-game setting.
    let multiplier = match effect {
        FrameGeneration(m) => m,
        Upscale | None => Option::None,
    };
    let layer = !matches!(effect, None);
    let projected = crate::bigpicture::frame_pacer::projected_output_excess(
        profile.fps_limit.as_u32(), multiplier, sample.refresh_mhz.filter(|&mhz| valid_refresh_mhz(mhz)),
        profile.refresh_target.as_hz(),
    );
    (layer && sample.direct, projected)
}

fn render_timing_notices(rows: &mut DrawerRows<'_>, notices: (bool, Option<(u32,u8,u32)>)) {
    if notices.0 {
        // Direct presentation is the only observation here. A saved effect
        // is neither an active layer nor evidence of generated frames.
        rows.note(&format!("{}: {}", t!("Direct scanout"), t!("Observed")));
    }
    if let Some((cap, multiplier, hz)) = notices.1 {
        rows.note(&t!("A {cap} FPS input cap at {multiplier}x would exceed {hz} Hz. Profile and refresh settings were not changed.",
                      cap = cap, multiplier = multiplier, hz = hz));
    }
}

// Use existing localized labels, keeping the possible overlap separate from
// any current-launch readout. Even a loaded plugin is not a Vulkan frame.
#[cfg(any(test, target_os = "linux"))]
fn framegen_overlap_text(
    kind: PluginConflictKind,
    plugins: &str,
    lang: i18n::Lang,
    separator: &str,
) -> String {
    let tr = |label| i18n::tr_for_language(lang, label);
    let generation = tr("Frame generation");
    let area = if kind == PluginConflictKind::FrameGenVsAuroraPerf {
        format!("{generation} / {}", tr("Performance profile"))
    } else {
        generation.to_owned()
    };
    format!(
        "{area}: {plugins}{separator}{}: {}",
        tr("Compatibility"),
        tr("Not confirmed")
    )
}

/// Format a localized, strictly read-only conflict/coexistence notice (`P10.08` / `A5`).
#[cfg(any(test, target_os = "linux"))]
pub(super) fn format_conflict_notice(notice: &PluginConflictNotice) -> String {
    let plugins = notice.plugins.join(" / ");
    match notice.kind {
        PluginConflictKind::DualFrameGen | PluginConflictKind::FrameGenVsAuroraPerf => {
            framegen_overlap_text(notice.kind, &plugins, i18n::language(), "\n")
        }
        PluginConflictKind::PowerProfileOverlap => {
            t!(
                "Power/performance overlap with {plugins}: review per-game overrides to avoid competing profiles.",
                plugins = plugins
            )
        }
        PluginConflictKind::MangoHudContradiction => {
            t!("MANGOHUD=0 in launch options overrides Aurora FPS limit and performance HUD.").to_owned()
        }
        PluginConflictKind::NpuReadOnlyInvariant => {
            npu_read_only_notice(&plugins, t!("Read-only"))
        }
    }
}

/// Keep the literal path on its own line rather than wrapping it inside parentheses.
#[cfg(any(test, target_os = "linux"))]
fn npu_read_only_notice(plugins: &str, read_only: &str) -> String {
    format!("{plugins}: {read_only}\n/run/vela-npu/power/")
}

#[cfg(any(test, target_os = "linux"))]
fn conflict_banner_text_width(width: f32, scale: f32, inset: f32) -> f32 {
    (width - 4.0 * scale - 2.0 * inset).max(40.0)
}

/// Keep the two-part notice and normal word wrapping on regular surfaces. If it
/// would consume the entire short viewport, reclaim horizontal inset and let
/// the status follow the plugin list without forcing another paragraph.
#[cfg(any(test, target_os = "linux"))]
fn layout_conflict_banner(
    painter: &egui::Painter,
    notice: &PluginConflictNotice,
    lang: i18n::Lang,
    viewport: egui::Vec2,
    s: f32,
    color: egui::Color32,
) -> (Arc<egui::Galley>, f32) {
    let font = w::font_medium(15.5 * s);
    let framegen_plugins = matches!(
        notice.kind,
        PluginConflictKind::DualFrameGen | PluginConflictKind::FrameGenVsAuroraPerf
    )
    .then(|| notice.plugins.join(" / "));
    let message = match &framegen_plugins {
        Some(plugins) => framegen_overlap_text(notice.kind, plugins, lang, "\n"),
        None => format_conflict_notice(notice),
    };
    let inset = 12.0 * s;
    let width = conflict_banner_text_width(viewport.x, s, inset);
    let mut best = (painter.layout(message, font.clone(), color, width), inset);
    let fits = |galley: &egui::Galley| galley.size().y + 16.0 * s < viewport.y;
    let Some(plugins) = framegen_plugins else {
        return best;
    };
    if !viewport.y.is_finite() || viewport.y <= 0.0 || fits(&best.0) {
        return best;
    }

    let compact_inset = 5.0 * s;
    let compact_width = conflict_banner_text_width(viewport.x, s, compact_inset);
    let message = framegen_overlap_text(notice.kind, &plugins, lang, " · ");
    let mut job = egui::text::LayoutJob::simple(message, font, color, compact_width);
    let word_wrapped = painter.layout_job(job.clone());
    if !word_wrapped.elided && word_wrapped.size().y < best.0.size().y {
        best = (word_wrapped, compact_inset);
    }
    if fits(&best.0) {
        return best;
    }

    // Use glyph wrapping only when it avoids scrolling altogether. Otherwise
    // prefer the easier-to-read, full word-wrapped text in the scroll content.
    job.wrap.break_anywhere = true;
    let packed = painter.layout_job(job);
    if !packed.elided && fits(&packed) {
        return (packed, compact_inset);
    }
    best
}

/// The performance pane has a compact mode. Keep the original list intact
/// for Decky and its management page, which have no advanced view.
#[cfg(any(test, target_os = "linux"))]
fn performance_notices(mut notices: Vec<PluginConflictNotice>, advanced: bool,
    app: Option<AppId>) -> Vec<PluginConflictNotice> {
    use client::perf_profile::PluginConflictSeverity::{Info, Warning};
    use PluginConflictKind::*;
    // The same two inventory names can generate both an unconfirmed pair
    // and a more specific profile overlap. Never collapse an explicit warning.
    if let Some(pair) = notices.iter().position(|n| n.kind == DualFrameGen && n.severity == Info)
        && notices.iter().any(|n| n.kind == FrameGenVsAuroraPerf && n.plugins == notices[pair].plugins)
    {
        notices.remove(pair);
    }
    if !advanced {
        notices.retain(|notice| match notice.kind {
            MangoHudContradiction => true,
            DualFrameGen | FrameGenVsAuroraPerf | NpuReadOnlyInvariant => notice.severity == Warning,
            // The no-app probe includes tweaks for unrelated games. A plugin
            // name alone also gets Warning even without an effective override.
            PowerProfileOverlap => app.is_some_and(|id| id != 0) && notice.armada_tweaks_active,
        });
    }
    notices
}

/// Render compact, non-focusable (D-pad safe) read-only conflict & coexistence
/// callout cards in QAM (`QAM -> Performance`, `QAM -> Decky`, `Manage plugins`).
#[cfg(target_os = "linux")]
pub(super) fn render_conflict_banners(rows: &mut DrawerRows<'_>, notices: &[PluginConflictNotice]) {
    if notices.is_empty() {
        return;
    }
    let s = rows.s;
    let pad_y = 8.0 * s;
    let bar_w = 4.0 * s;
    // The UI viewport is stable across clipping/scroll offsets.
    let viewport = vec2(rows.span.span(), rows.ui.max_rect().height());
    let painter = rows.ui.painter();

    for notice in notices {
        let accent = match notice.severity {
            PluginConflictSeverity::Warning => SpPalette::AMBER,
            PluginConflictSeverity::Info => rows.theme.accent,
        };
        let fill = match notice.severity {
            PluginConflictSeverity::Warning => SpPalette::AMBER.gamma_multiply(0.12),
            PluginConflictSeverity::Info => rows.theme.accent.gamma_multiply(0.12),
        };
        let (galley, inset) =
            layout_conflict_banner(painter, notice, i18n::language(), viewport, s, rows.theme.text);
        let text_x = rows.span.min + bar_w + inset;
        let card_h = galley.size().y + pad_y * 2.0;
        let rect = Rect::from_min_size(pos2(rows.span.min, rows.y), vec2(rows.span.span(), card_h));
        if rect.intersects(rows.clip) {
            painter.rect_filled(rect, paint::radius(8.0 * s), fill);
            let bar = Rect::from_min_size(rect.min, vec2(bar_w, rect.height()));
            painter.rect_filled(bar, paint::radius(2.0 * s), accent);
            painter.galley(pos2(text_x, rect.top() + pad_y), galley, rows.theme.text);
        }
        rows.y = rect.bottom() + 8.0 * s;
    }
}

#[cfg(test)]
pub(super) fn perf_control_height(base: f32, scale: f32) -> f32 {
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let b = if base.is_finite() && base > 0.0 { base } else { MIN_PERF_CONTROL_HEIGHT_PX };
    (b * s).max(MIN_PERF_CONTROL_HEIGHT_PX)
}

fn fps_limit_label(limit: FpsLimit) -> String {
    limit.as_u32().map_or_else(|| t!("Off").to_owned(), |fps| format!("{fps} FPS"))
}

/// Use only values the backend can serialize and apply. In particular, adding a
/// new preset does not require another exhaustive match or a hardcoded UI list.
fn finite_fps_limits() -> Vec<FpsLimit> {
    let mut limits: Vec<_> = FpsLimit::ALL.into_iter()
        .filter(|limit| limit.as_u32().is_some()).collect();
    limits.sort_by_key(|limit| limit.as_u32());
    limits.dedup_by_key(|limit| limit.as_u32());
    limits
}

pub(super) fn nearest_fps_limit(limits: &[FpsLimit], fps: f32) -> Option<FpsLimit> {
    if !fps.is_finite() { return None; }
    limits.iter().copied().filter_map(|limit| {
        Some((limit, (limit.as_u32()? as f32 - fps).abs()))
    }).min_by(|(_, a), (_, b)| a.total_cmp(b)).map(|(value, _)| value)
}

// The paired rail is a bounded preference, not a wrapping choice. A reader
// that no longer matches a supported finite stop cannot create a new edit.
fn step_finite_fps_limit(limits: &[FpsLimit], selected: FpsLimit, delta: i32) -> Option<FpsLimit> {
    selected.as_u32()?;
    let index = limits.iter().position(|&cap| cap == selected)?;
    let next = match delta.signum() {
        -1 => index.checked_sub(1)?,
        1 => index.checked_add(1)?,
        _ => return None,
    };
    let cap = *limits.get(next)?;
    cap.as_u32()?;
    (cap != selected).then_some(cap)
}

/// One authoritative, representable QAM cap. Panel Hz, launch receipts and
/// transient UI history cannot supply a remembered preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FpsSelection {
    selected: FpsLimit,
    resume: FpsLimit,
}

impl FpsSelection {
    fn new(selected: FpsLimit, remembered: Option<FpsLimit>, limits: &[FpsLimit]) -> Option<Self> {
        let finite = |limit: FpsLimit| limit.as_u32().is_some() && limits.contains(&limit);
        if selected != FpsLimit::Off && !finite(selected) { return None; }
        let resume = [Some(selected), remembered, limits.last().copied()]
            .into_iter().flatten().find(|&limit| finite(limit))?;
        Some(Self { selected, resume })
    }

    fn enabled(self) -> bool { self.selected != FpsLimit::Off }

    // A readback belongs to the choice actually painted in this frame, not
    // the newly accepted preference (or a different remembered Off value).
    fn receipt_target(self, current: Option<Self>) -> Option<FpsLimit> {
        (current == Some(self)).then_some(self.selected)
    }

    fn edit(self, rail: Option<FpsLimit>, disabled: Option<bool>, limits: &[FpsLimit]) -> Option<FpsLimit> {
        let next = match (rail, disabled) {
            // A single input intent owns the frame. Never persist two partial
            // actions based on different snapshots of the same preference.
            (Some(_), Some(_)) => return None,
            (Some(cap), None) if self.enabled() && cap.as_u32().is_some() && limits.contains(&cap) => cap,
            (None, Some(true)) if self.enabled() => FpsLimit::Off,
            (None, Some(false)) if !self.enabled() => self.resume,
            _ => return None,
        };
        (next != self.selected).then_some(next)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FpsToggleStamp {
    frame: u64,
    owner: egui::Id,
    selection: FpsSelection,
}

impl FpsToggleStamp {
    fn same_choice(self, other: Self) -> bool {
        self.owner == other.owner && self.selection == other.selection
    }
}

#[derive(Clone, Default)]
struct FpsToggleHistory {
    previous: Option<FpsToggleStamp>,
    current: Option<FpsToggleStamp>,
    contact: Option<FpsToggleStamp>,
}

impl FpsToggleHistory {
    fn observe(&mut self, stamp: FpsToggleStamp, active: bool, press: bool, release: bool, down: bool) -> bool {
        if self.current.is_none_or(|current| current.frame != stamp.frame) {
            self.previous = self.current;
        }
        self.current = active.then_some(stamp);
        let stable = active && self.previous.is_some_and(|before|
            before.frame.checked_add(1) == Some(stamp.frame) && before.same_choice(stamp));
        if !stable || self.contact.is_some_and(|before| !before.same_choice(stamp)) {
            self.contact = None;
        }
        if press { self.contact = stable.then_some(stamp); }
        let eligible = stable && (!release || self.contact.is_some_and(|before| before.same_choice(stamp)));
        if release || (!down && !press) { self.contact = None; }
        eligible
    }
}

fn fps_toggle_choice_current(rows: &DrawerRows<'_>, app: Option<AppId>, scope: ProfileScope,
    selection: FpsSelection) -> bool
{
    let ctx = rows.ui.ctx();
    let (press, release, down) = rows.ui.input(|i|
        (i.pointer.primary_pressed(), i.pointer.primary_released(), i.pointer.primary_down()));
    let discard = ctx.will_discard();
    ctx.data_mut(|data| {
        let frame = data.get_temp::<super::QamPerfEditGate>(super::qam_perf_edit_key())
            .and_then(|gate| gate.current);
        let history = data.get_temp_mut_or_default::<FpsToggleHistory>(egui::Id::unique("qam-fps-toggle-choice"));
        let Some(frame) = frame else {
            *history = FpsToggleHistory::default();
            return false;
        };
        let stamp = FpsToggleStamp {
            frame: frame.number, owner: egui::Id::new((frame.owner, frame.profile, app, fps_scope_key(scope))),
            selection,
        };
        history.observe(stamp, rows.active && rows.ui.is_enabled() && frame.input.eligible
            && frame.profile.is_some() && !discard, press, release, down)
    })
}

// Pair a configured cap with an independent, current compositor observation.
// Never use the requested refresh target or the cap itself as observed Hz.
fn observed_refresh_for_scope(
    store: &ProfileStore, scope: ProfileScope, running: Option<AppId>, revision: u64,
    sample: Option<super::framegen_status::TimingSample>, floor: Option<Instant>, now: Instant,
) -> Option<u32> {
    let sample = sample?;
    let at = sample.sampled_at?;
    if !store.scope_applies_live(scope, running) || sample.app != running || sample.revision != revision
        || !sample.current(now) || floor.is_some_and(|lower| at < lower) {
        return None;
    }
    sample.refresh_mhz.filter(|&mhz| valid_refresh_mhz(mhz))
}

fn fps_and_observed_refresh(limit: FpsLimit, enabled: bool, refresh_mhz: Option<u32>) -> String {
    let fps = if enabled { fps_limit_label(limit) } else { t!("Off").to_owned() };
    let Some(mhz) = refresh_mhz.filter(|&mhz| valid_refresh_mhz(mhz)) else {
        return format!("{fps} ({} Hz)", t!("Unknown"));
    };
    // Preserve the reported millihertz rather than rounding up a lower
    // output ceiling. This is the panel mode, not measured renderer FPS.
    let hz = super::perf_status::format_refresh_hz(mhz)
        .unwrap_or_else(|| format!("{} Hz", t!("Unknown")));
    if enabled && limit.as_u32().is_some_and(|desired| desired * 1000 > mhz) {
        // Keep the selected cap and the rail at the desired value. A lower
        // display mode is a readout, never an edit or a limiter receipt.
        format!("{fps} ({} ≤{hz})", t!("Display"))
    } else {
        format!("{fps} ({hz})")
    }
}

#[derive(Clone, Copy)]
struct FpsRailEditEcho {
    frame: u64,
    owner: egui::Id,
    selected: u32,
}

fn fps_rail_edit_echo_id() -> egui::Id {
    egui::Id::unique("perf-profile-fps-rail-edit-echo")
}

fn remember_fps_rail_edit(ctx: &egui::Context, selected: FpsLimit) {
    let Some(selected) = selected.as_u32() else { return; };
    ctx.data_mut(|data| {
        let receipt = data.get_temp::<super::QamPerfEditGate>(super::qam_perf_edit_key())
            .and_then(|gate| gate.current)
            .filter(|frame| frame.fps.is_some())
            .map(|frame| FpsRailEditEcho { frame: frame.number, owner: frame.owner, selected });
        if let Some(receipt) = receipt {
            data.insert_temp(fps_rail_edit_echo_id(), receipt);
        }
    });
}

// None is a first/unrelated paint, not a change to an already owned value.
// Some(false) retires the existing relative-input lease even on a frame
// without a directional repeat; otherwise a held key/pad can cross the change.
fn fps_rail_step_base_current(ctx: &egui::Context, selected: u32) -> Option<bool> {
    ctx.data(|data| {
        let gate = data.get_temp::<super::QamPerfEditGate>(super::qam_perf_edit_key())?;
        let (before, frame) = (gate.previous?, gate.current?);
        if before.number.checked_add(1) != Some(frame.number)
            || before.owner != frame.owner || before.profile != frame.profile {
            return None;
        }
        // An accepted edit supersedes the pre-edit paint of that frame.
        // A late readback of the old cap must retire the held input, not
        // replay the same step. Without an immediate echo, use the paint.
        before.fps.map(|paint| {
            let expected = data.get_temp::<FpsRailEditEcho>(fps_rail_edit_echo_id())
                .filter(|echo| echo.frame == before.number && echo.owner == before.owner)
                .map_or(paint.selected, |echo| echo.selected);
            selected == expected
        })
    })
}

fn repeated_fps_toggle_key(events: &[egui::Event], delta: i32) -> bool {
    use egui::{Event, Key};
    if delta == 0 { return false; }
    let mut repeated = false;
    let mut fresh = false;
    for event in events {
        if let Event::Key { key, pressed: true, repeat, .. } = *event {
            let key_delta = match key {
                Key::ArrowLeft | Key::A => -1,
                Key::ArrowRight | Key::D => 1,
                _ => continue,
            };
            if key_delta == delta.signum() {
                repeated |= repeat;
                fresh |= !repeat;
            }
        }
    }
    repeated && !fresh
}

fn performance_scope_toggle(
    rows: &mut DrawerRows<'_>, mut step: Step, item: egui::Id, icon: &str, label: &str, on: bool,
) -> Option<bool> {
    // These switches set a side, not a repeating numeric step. A key still
    // held from another app/view cannot write the new target after settling.
    // The parent still owns A/touch and the normal controller direction gate.
    if super::is_steam_skin(rows.ui.ctx()) && step.item == Some(item)
        && rows.ui.input(|input| repeated_fps_toggle_key(&input.raw.events, step.delta))
    {
        step.delta = 0;
    }
    qa_toggle(rows, step, item, icon, label, on)
}

// Preserve the proportional rail, existing focus key and independent observed
// Hz label. Only a settled same-scope gesture may edit a visible tick.
fn paired_fps_slider(rows: &mut DrawerRows<'_>, step: Step, limits: &[FpsLimit],
    selected: FpsLimit, enabled: bool, refresh_mhz: Option<u32>,
    idle_missing: Option<QamNominalMissing>) -> Option<FpsLimit> {
    let min = limits.first()?.as_u32()?;
    let max = limits.last()?.as_u32()?;
    let current = selected.as_u32()?;
    if min >= max { return None; }
    let item = qa_id("perf-profile-fps-limit");
    let title = t!("FPS limit");
    let caption = fps_and_nominal_status(selected, enabled, refresh_mhz, idle_missing);
    let width = rows.span.span() + 2.0 * QAM_CONTENT_PAD_X * rows.s;
    let height = super::super::steam_ui::qam::performance::paired_performance_row_height(
        rows.ui.painter(), width, rows.s, title, &caption);
    let rect = super::steam_qam_field_rect(rows, height);
    let clip = rows.clip.intersect(rows.ui.clip_rect()).intersect(rows.ui.painter().clip_rect());
    let visible = rect.intersect(clip);
    let interactive = enabled && rows.active && rows.ui.is_enabled() && !rows.ui.ctx().will_discard();
    let focused = if enabled {
        let hit = rows.focus.item(rows.ui, item, rect,
            if interactive { clip } else { egui::Rect::NOTHING }, rows.place);
        if let Some(response) = hit.response {
            response.on_hover_text(launch_control_help(LaunchHelpControl::FrameLimit, i18n::language()));
        }
        hit.focused && interactive
    } else { false };
    let mut painter = rows.ui.painter().with_clip_rect(visible);
    if !enabled { painter.set_opacity(rows.ui.opacity() * 0.55); }
    let fraction = (current.saturating_sub(min) as f32 / (max - min) as f32).clamp(0.0, 1.0);
    let min_text = min.to_string();
    let max_text = max.to_string();
    let ticks = [min_text.as_str(), max_text.as_str()];
    let bar = super::super::steam_ui::qam::performance::paint_performance_slider(
        &painter, rect, title, &caption, enabled.then_some(fraction), &ticks, focused, rows.s,
        interactive.then_some(super::primitives::SpSliderFocus { id: item, animate: visible.is_positive() }),
    );
    // The painter's returned travel is also the edit contract. A clipped
    // or too narrow rail may remain a logical focus/reveal anchor, but must
    // not claim Left/Right as a step when no stop can actually be edited.
    if interactive && bar.is_finite() && bar.is_positive() {
        rows.focus.mark_steppable(item);
    }
    if !interactive || !visible.is_positive() {
        let _ = super::primitives::visible_selection_pointer(
            rows.ui, item.with("paired-fps-rail"), egui::Rect::NOTHING, egui::Rect::NOTHING,
            false, false, false,
        );
        return None;
    }
    let paint = super::QamPerfFpsPaint { item, bar, visible, selected: current };
    let base = fps_rail_step_base_current(rows.ui.ctx(), current);
    let stale_relative_step = step.for_item(item, false) != 0 && base != Some(true);
    let step = if stale_relative_step { Step { delta: 0, ..step } } else { step };
    let edit = super::qam_perf_fps_edit(rows, step, paint, focused, |edit| {
        let next = match edit {
            super::QamPerfFpsInput::Pointer(pointer) => {
                let x = ((pointer.x - bar.left()) / bar.width()).clamp(0.0, 1.0);
                nearest_fps_limit(limits, min as f32 + x * (max - min) as f32)?
            }
            super::QamPerfFpsInput::Step(delta) => step_finite_fps_limit(limits, selected, delta)?,
        };
        if next == selected { return None; }
        let center = (next.as_u32()?.checked_sub(min)? as f32) / (max - min) as f32;
        Some((next, center))
    });
    if stale_relative_step || base == Some(false) {
        // Retire both relative-input leases on the actual change frame, not
        // merely its next repeat. Keep first paint registration without a
        // step, so a new rail still admits a fresh controller/keyboard edge.
        let ctx = rows.ui.ctx();
        ctx.data_mut(|data| {
            let gate = data.get_temp_mut_or_default::<super::QamPerfEditGate>(super::qam_perf_edit_key());
            if let Some(frame) = &mut gate.current {
                frame.fps_keys_owned = false;
                frame.fps_pad_hold = None;
                frame.fps_pad_scope = None;
            }
        });
        ctx.request_repaint();
    }
    let (next, by_pointer) = edit?;
    if by_pointer {
        rows.focus.current = Some(item);
        rows.focus.by_pointer = true;
    }
    Some(next)
}

// The real Steam tearing row has the same activation and step implementation
// as qa_toggle. Attach the contextual reading help to that existing hit, not
// a second or overlapping action. Controller users access the header info.
fn tearing_with_help(rows: &mut DrawerRows<'_>, step: Step, on: bool) -> Option<bool> {
    let item = qa_id("perf-profile-tearing");
    if !super::is_steam_skin(rows.ui.ctx()) {
        return qa_toggle(rows, step, item, TEARING_ICON, t!("Allow tearing"), on);
    }
    rows.focus.mark_steppable(item);
    let rect = super::steam_qam_switch_rect(rows, item, TEARING_ICON, t!("Allow tearing"));
    let clip = if rows.active { rows.clip } else { egui::Rect::NOTHING };
    let hit = rows.focus.item(rows.ui, item, rect, clip, rows.place);
    super::paint_steam_sp_toggle_row(rows.ui.painter(), rect, item, TEARING_ICON,
        t!("Allow tearing"), on, hit.focused, rows.s, &SteamSkinPalette::steam_deck_dark());
    if hit.focused {
        let label = super::reader_switch(t!("Allow tearing"), on);
        super::offer_qam_reader(rows, item, &label);
    }
    let delta = super::qa_value_step(rows, step, item, rect, &hit);
    if let Some(response) = hit.response {
        response.on_hover_text(launch_control_help(LaunchHelpControl::Tearing, i18n::language()));
    }
    let next = match delta {
        0 => return None,
        d if d > 1 => !on,
        d if d < 0 => false,
        _ => true,
    };
    (on != next).then_some(next)
}

fn primary_filter_label(filter: ScalingFilter) -> &'static str {
    match filter {
        ScalingFilter::Nearest => t!("Pixel"),
        ScalingFilter::Fsr => "FSR",
        _ => scaling_filter_label(filter),
    }
}

fn reset_profile_row(rows: &mut DrawerRows<'_>, has_override: bool) -> bool {
    if has_override || !super::is_steam_skin(rows.ui.ctx()) {
        return qa_perf_reset(rows, has_override);
    }
    qa_perf_reset(rows, false);
    rows.note(t!("Already using default settings"));
    false
}

fn refresh_target_label(target: RefreshTarget) -> &'static str {
    match target {
        RefreshTarget::Auto => t!("Auto"),
        RefreshTarget::Hz60 => "60 Hz",
        RefreshTarget::Hz120 => "120 Hz",
    }
}

fn overlay_level_label(level: OverlayLevel) -> &'static str {
    PerfOverlayLevel::from_profile_level(level).label(HudLocale::current())
}

fn scaling_filter_label(filter: ScalingFilter) -> &'static str {
    match filter {
        ScalingFilter::Linear => t!("Linear"),
        ScalingFilter::Nearest => t!("Nearest"),
        ScalingFilter::Integer => t!("Integer"),
        ScalingFilter::Fsr => "FSR",
    }
}

// ---- Async debounced atomic persistence worker ----

#[derive(Default)]
struct SaverState {
    pending: Option<(PathBuf, ProfileSaveIntent, u64)>,
    last_owned: Option<(PathBuf, Vec<ProfileScope>)>,
    last_conflict: Option<u64>,
    pending_hardware: bool,
    refresh_waiter: Option<(u64, oneshot::Sender<()>)>,
    refresh_retired_through: u64,
    deadline: Option<Instant>,
    flush_now: bool,
    shutdown: bool,
    in_flight: bool,
    flushed_gen: u64,
    last_error: Option<(u64, std::io::ErrorKind)>,
    last_verified: Option<(u64, ProfileStore)>,
    wake_ctx: Option<egui::Context>,
}

impl SaverState {
    fn bind_prior_write(&self, path: &std::path::Path, intent: &mut ProfileSaveIntent) {
        if let (Some((revision, disk)), Some((prior_path, owned))) = (&self.last_verified, &self.last_owned)
            && path == prior_path {
            intent.follow_write(*revision, disk, owned);
        }
    }

    fn wake_refresh_waiter(&mut self) {
        if self.refresh_waiter.as_ref().is_some_and(|(rev, _)| *rev <= self.flushed_gen)
            && let Some((_, tx)) = self.refresh_waiter.take() {
            let _ = tx.send(());
        }
    }
}

struct AsyncSaver {
    shared: Arc<(Mutex<SaverState>, Condvar)>,
    worker: Option<std::thread::JoinHandle<()>>,
    next_gen: u64,
}

impl Default for AsyncSaver {
    fn default() -> Self {
        Self {
            shared: Arc::new((Mutex::new(SaverState::default()), Condvar::new())),
            worker: None,
            next_gen: 0,
        }
    }
}

impl Drop for AsyncSaver {
    fn drop(&mut self) {
        if self.worker.is_none() && self.next_gen == 0 { return; }
        {
            // Also retire the no-worker synchronous fallback's editor. Its
            // last verified revision is not authority for a late explicit retry.
            let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            st.flush_now = true;
            st.shutdown = true;
            st.wake_ctx = None;
            self.shared.1.notify_all();
        }
        if let Some(handle) = self.worker.take() { let _ = handle.join(); }
    }
}

// The existing local save and its verified publication form one ordered
// receipt across drawer saver instances. Usually this lock is taken on the
// existing background IO worker; the old no-worker synchronous fallback
// already performs the same file transaction.
fn save_profile_with_hardware_receipt(path: &std::path::Path, intent: &ProfileSaveIntent,
    _hardware: bool) -> std::io::Result<ProfileStore> {
    #[cfg(all(target_os = "linux", not(test)))]
    static RECEIPT_ORDER: Mutex<()> = Mutex::new(());
    #[cfg(all(target_os = "linux", not(test)))]
    let _order = _hardware.then(|| RECEIPT_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
    let result = save_scoped_verified(path, intent);
    #[cfg(all(target_os = "linux", not(test)))]
    if _hardware && let Ok(readback) = &result {
        armada_power::confirm_saved_hardware_profiles(readback);
    }
    result
}

fn saver_worker(shared: Arc<(Mutex<SaverState>, Condvar)>) {
    let (lock, cv) = &*shared;
    loop {
        let task = {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if st.pending.is_none() {
                    if st.shutdown {
                        return;
                    }
                    st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                if st.flush_now || st.shutdown {
                    break;
                }
                let now = Instant::now();
                if let Some(deadline) = st.deadline
                    && deadline > now
                {
                    let (guard, _) = cv
                        .wait_timeout(st, deadline.saturating_duration_since(now))
                        .unwrap_or_else(|e| e.into_inner());
                    st = guard;
                    continue;
                }
                break;
            }
            st.deadline = None;
            st.flush_now = false;
            let task = st.pending.take();
            let hardware = std::mem::take(&mut st.pending_hardware);
            st.in_flight = task.is_some();
            task.map(|(path, mut intent, seq)| {
                st.bind_prior_write(&path, &mut intent);
                ((path, intent, seq), hardware)
            })
        };
        let Some(((path, intent, seq), _hardware)) = task else {
            continue;
        };
        // The same genuine whole-store readback that settles persistence also
        // updates future policy even if the drawer disappeared.
        let result = save_profile_with_hardware_receipt(&path, &intent, _hardware);
        // A verified global value is current; on possibly partial failure
        // withdraw it and let the next ROOT frame read the actual store.
        let launcher_refresh = settle_launcher_level_for_save(&path,
            result.as_ref().ok().map(|readback| readback.global.overlay_level));
        let wake = {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.in_flight = false;
            st.flushed_gen = st.flushed_gen.max(seq);
            match result {
                Ok(readback) => {
                    st.last_owned = Some((path, intent.scopes()));
                    st.last_verified = Some((seq, readback));
                }
                Err(err) => {
                    tracing::warn!("could not save performance profiles to {}: {err}", path.display());
                    st.last_conflict = is_profile_edit_conflict(&err).then_some(seq);
                    st.last_error = Some((seq, err.kind()));
                }
            }
            st.wake_refresh_waiter();
            cv.notify_all();
            if st.pending.is_none() {
                st.wake_ctx.take()
            } else {
                st.wake_ctx.clone()
            }
        };
        if let Some(ctx) = wake {
            ctx.request_repaint();
            if launcher_refresh { ctx.request_repaint_of(egui::ViewportId::ROOT); }
        }
    }
}

// A TEAR1 Off edit is authorized once at the actual toggle, but cannot
// withdraw anything until the exact existing profile write is read back.
// This is a read-only subscriber: no disk writes, worker changes or retry.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct TearingOffReadback {
    app: AppId,
    scope: ProfileScope,
    write_revision: u64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl TearingOffReadback {
    fn observed(&self, state: &SaverState) -> Option<bool> {
        let seq = self.write_revision;
        if seq == 0 || state.last_error.is_some_and(|(failed, _)| failed >= seq) {
            return Some(false);
        }
        if let Some((saved, store)) = &state.last_verified && *saved >= seq {
            // Never substitute a later coincident Off (including a reset or
            // another profile), or an earlier write that happens to match.
            let active = Some(self.app);
            return Some(*saved == seq && self.app != 0
                && store.scope_applies_live(self.scope, active)
                && store.active_scope(active) == self.scope
                && !store.active_profile(active).allow_tearing);
        }
        if state.flushed_gen >= seq { return Some(false); } // Retired or coalesced without a receipt.
        None
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn wait(&self, saver: &(Mutex<SaverState>, Condvar)) -> bool {
        // Keep the observer bounded if a writer stalls. No proof by the
        // deadline stays unknown; normal persistence keeps its own lifetime.
        let deadline = Instant::now() + FLUSH_TIMEOUT * 3;
        let (lock, wake) = saver;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(verified) = self.observed(&state) { return verified; }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else { return false; };
            let (current, result) = wake.wait_timeout(state, remaining).unwrap_or_else(|e| e.into_inner());
            state = current;
            if result.timed_out() { return self.observed(&state) == Some(true); }
        }
    }
}

#[cfg(test)]
#[test]
fn w52_tearing_off_requires_the_exact_verified_write_and_scope() {
    use std::io::ErrorKind;
    let proof = TearingOffReadback { app: 42, scope: ProfileScope::Global, write_revision: 9 };
    let mut store = ProfileStore::default();
    store.global.allow_tearing = false;
    let mut state = SaverState::default();
    assert_eq!(proof.observed(&state), None);
    state.last_verified = Some((8, store.clone()));
    assert_eq!(proof.observed(&state), None);
    state.flushed_gen = 9;
    assert_eq!(proof.observed(&state), Some(false)); // Dropped debounce/retired save.
    state.last_verified = Some((10, store.clone()));
    assert_eq!(proof.observed(&state), Some(false)); // Off seen in another write.
    state.last_verified = Some((9, store.clone()));
    state.last_error = Some((9, ErrorKind::Other));
    assert_eq!(proof.observed(&state), Some(false));
    state.last_error = Some((8, ErrorKind::Other));
    assert_eq!(proof.observed(&state), Some(true));
    assert_eq!(TearingOffReadback { scope: ProfileScope::PerGame(42), ..proof }.observed(&state), Some(false));
    store.global.allow_tearing = true;
    state.last_verified = Some((9, store));
    assert_eq!(proof.observed(&state), Some(false));
}

// A HUD selection is an accepted preference, not a hardware/present receipt.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct HudProfileValue {
    scope: ProfileScope,
    level: OverlayLevel,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl HudProfileValue {
    fn for_app(store: &ProfileStore, app: AppId) -> Self {
        Self {
            scope: store.active_scope(Some(app)),
            level: store.active_profile(Some(app)).overlay_level,
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone)]
pub(super) struct HudEdit {
    value: HudProfileValue,
    sequence: u64,
    write_revision: u64,
    saver: Arc<(Mutex<SaverState>, Condvar)>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl HudEdit {
    fn new(value: HudProfileValue, saver: &AsyncSaver) -> Option<Self> {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        if saver.next_gen == 0 {
            return None;
        }
        let sequence = SEQUENCE.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .ok()? + 1;
        Some(Self { value, sequence, write_revision: saver.next_gen, saver: Arc::clone(&saver.shared) })
    }

    pub(super) fn sequence(&self) -> u64 { self.sequence }

    pub(super) fn level(&self) -> PerfOverlayLevel {
        PerfOverlayLevel::from_profile_level(self.value.level)
    }

    pub(super) fn verified_store(&self, app: AppId) -> Option<ProfileStore> {
        let st = self.saver.0.lock().unwrap_or_else(|e| e.into_inner());
        let (revision, store) = st.last_verified.as_ref()?;
        if *revision >= self.write_revision
            && st.last_error.is_none_or(|(error, _)| error < *revision)
            && HudProfileValue::for_app(store, app) == self.value
        {
            Some(store.clone())
        } else {
            None
        }
    }

    fn failed(&self) -> bool {
        let st = self.saver.0.lock().unwrap_or_else(|e| e.into_inner());
        st.last_error.is_some_and(|(error, _)| error >= self.write_revision
            && st.last_verified.as_ref().is_none_or(|(ok, _)| *ok < error))
    }
}

impl AsyncSaver {
    fn ensure_worker(&mut self) -> bool {
        if self.worker.is_some() {
            return true;
        }
        let shared = Arc::clone(&self.shared);
        match std::thread::Builder::new()
            .name("perf-profile-io".into())
            .spawn(move || saver_worker(shared))
        {
            Ok(handle) => {
                self.worker = Some(handle);
                true
            }
            Err(_) => false,
        }
    }

    // Low-level worker fixtures supply the baseline they actually reviewed.
    #[cfg(test)]
    fn enqueue(&mut self, path: PathBuf, base: &ProfileStore, status: LoadStatus,
        store: &ProfileStore, ctx: Option<egui::Context>) -> Result<u64, String> {
        let mut tracker = ProfilePersistenceTracker::default();
        tracker.load(base, status, 0);
        self.enqueue_profile(path, tracker.save_intent(store), ctx, false)
    }

    fn enqueue_profile(
        &mut self, path: PathBuf, mut intent: ProfileSaveIntent, ctx: Option<egui::Context>,
        hardware: bool,
    ) -> Result<u64, String> {
        // Allocate the revision before either execution path. A synchronous
        // fallback must never claim revision zero or lack actual readback.
        self.next_gen = self.next_gen.checked_add(1).ok_or_else(|| "profile save revision exhausted".to_owned())?;
        let seq = self.next_gen;
        if !self.ensure_worker() {
            self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).bind_prior_write(&path, &mut intent);
            let result = save_profile_with_hardware_receipt(&path, &intent, hardware);
            if settle_launcher_level_for_save(&path,
                result.as_ref().ok().map(|readback| readback.global.overlay_level))
                && let Some(ctx) = &ctx {
                ctx.request_repaint_of(egui::ViewportId::ROOT);
            }
            let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            st.flushed_gen = seq;
            let result = match result {
                Ok(readback) => {
                    st.last_owned = Some((path, intent.scopes()));
                    st.last_verified = Some((seq, readback));
                    Ok(seq)
                }
                Err(err) => {
                    st.last_conflict = is_profile_edit_conflict(&err).then_some(seq);
                    st.last_error = Some((seq, err.kind()));
                    Err(err.to_string())
                }
            };
            st.wake_refresh_waiter();
            return result;
        }
        let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        st.pending = Some((path, intent, seq));
        st.pending_hardware = hardware;
        st.deadline = Some(Instant::now() + SAVE_DEBOUNCE);
        if let Some(ctx) = ctx {
            st.wake_ctx = Some(ctx);
        }
        self.shared.1.notify_all();
        Ok(seq)
    }

    fn request_flush_async(&self) {
        if self.worker.is_none() {
            return;
        }
        let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if st.pending.is_some() {
            st.flush_now = true;
            self.shared.1.notify_all();
        }
    }

    fn flush(&self) {
        if self.worker.is_none() {
            return;
        }
        let target = self.next_gen;
        let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if st.pending.is_none() && !st.in_flight && st.flushed_gen >= target {
            return;
        }
        st.flush_now = true;
        self.shared.1.notify_all();
        let deadline = Instant::now() + FLUSH_TIMEOUT;
        while st.pending.is_some() || st.in_flight || st.flushed_gen < target {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (guard, timeout) = self
                .shared
                .1
                .wait_timeout(st, rem)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            if timeout.timed_out() {
                break;
            }
        }
    }

    fn retire_unstarted(&self) {
        let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, revision)) = st.pending.take() {
            // A retired request is neither a readback nor a failure. An
            // older write already in the OS must still drain before loading.
            st.flushed_gen = st.flushed_gen.max(revision);
        }
        st.pending_hardware = false;
        st.refresh_retired_through = self.next_gen;
        st.wake_refresh_waiter();
        st.deadline = None;
        st.flush_now = false;
        st.wake_ctx = None;
        self.shared.1.notify_all();
    }

    fn refresh_readback(&self, plan: PanelRefreshSyncPlan, retry: bool) -> RefreshReadback {
        let revision = self.next_gen;
        let (tx, ready) = oneshot::channel();
        let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.flushed_gen >= revision {
            let _ = tx.send(());
        } else {
            // At most one stopped-game selection can be current. Replacing a
            // subscriber closes its old receiver; no waiter occupies an IO worker.
            state.refresh_waiter = Some((revision, tx));
        }
        RefreshReadback { ready, proof: SavedRefreshProof { revision, plan, retry, writer: Arc::clone(&self.shared) } }
    }

    fn drained(&self) -> bool {
        let st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        st.pending.is_none() && !st.in_flight && st.flushed_gen >= self.next_gen
    }

    fn needs_conflict_review(&self, revision: u64) -> bool {
        let st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        st.last_conflict == Some(revision) && st.last_error.is_some_and(|(bad, _)| bad == revision)
            && st.last_verified.as_ref().is_none_or(|(ok, _)| *ok < revision)
    }

    // Avoid cloning the full readback each frame after it has already been seen.
    #[cfg(test)]
    fn receipts_after(&self, verified: u64, failed: u64)
        -> (Option<(u64, ProfileStore)>, Option<(u64, std::io::ErrorKind)>)
    {
        let (disk, error) = self.scoped_receipts_after(verified, failed);
        (disk.map(|(seq, store, _)| (seq, store)), error)
    }

    fn scoped_receipts_after(&self, verified: u64, failed: u64)
        -> (Option<(u64, ProfileStore, Vec<ProfileScope>)>, Option<(u64, std::io::ErrorKind)>)
    {
        let st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        (st.last_verified.as_ref().filter(|(seq, _)| *seq > verified).map(|(seq, store)|
             (*seq, store.clone(), st.last_owned.as_ref().map(|(_, owned)| owned.clone()).unwrap_or_default())),
            st.last_error.filter(|(seq, _)| *seq > failed))
    }

    #[cfg(test)]
    fn committed(&self, revision: u64) -> bool {
        let st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        st.last_verified.as_ref().is_some_and(|(seq, _)| *seq == revision
            && st.last_error.is_none_or(|(error, _)| error < *seq))
    }

    #[cfg(test)]
    fn poll_status(&self) -> (bool, bool) {
        let st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        let ok = st.last_verified.as_ref().map(|(seq, _)| *seq);
        (st.last_error.is_some_and(|(e, _)| ok.is_none_or(|rev| e > rev)), ok.is_some())
    }
}

/// Returns `Some(app_id)` when the user is editing a per-game profile on a
/// game's Detail or Manage page before launching it (`S04.10` / `S04.11`).
pub(super) fn pre_launch_target(active_app: Option<AppId>, running_app: Option<AppId>) -> Option<AppId> {
    let active = active_app.filter(|&id| id != 0)?;
    (running_app != Some(active)).then_some(active)
}

#[derive(Clone, Copy)]
enum ScopeEdit {
    PerGame(bool),
    Reset,
}

fn armada_target(profile: PerformanceProfile) -> ArmadaPowerProfile {
    profile.armada_power_profile.map(armada_from_preset).unwrap_or_default()
}

pub(super) const fn panel_refresh_request_from_target(target: RefreshTarget) -> PanelRefreshRequest {
    match target {
        RefreshTarget::Auto => PanelRefreshRequest::Auto,
        RefreshTarget::Hz60 => PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60),
        RefreshTarget::Hz120 => PanelRefreshRequest::Explicit(OdinRefreshRate::Hz120),
    }
}

pub(super) const fn panel_refresh_scope_from_profile(scope: ProfileScope) -> PanelRefreshScope {
    match scope {
        ProfileScope::Global => PanelRefreshScope::Global,
        ProfileScope::PerGame(id) => PanelRefreshScope::PerGame(id),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PanelRefreshSyncPlan {
    pub(super) scope: PanelRefreshScope,
    pub(super) request: PanelRefreshRequest,
    pub(super) apply_hardware: bool,
}

impl PanelRefreshSyncPlan {
    fn stopped_game(self, running: Option<AppId>) -> bool {
        matches!(self.scope, PanelRefreshScope::PerGame(id) if id != 0 && Some(id) != running)
            && !self.apply_hardware
    }

    fn matches_saved_override(self, store: &ProfileStore) -> bool {
        let PanelRefreshScope::PerGame(id) = self.scope else { return false };
        let request = if store.is_per_game_enabled(Some(id)) {
            panel_refresh_request_from_target(store.active_profile(Some(id)).refresh_target)
        } else {
            PanelRefreshRequest::Auto // Disabling the per-game profile clears its override.
        };
        id != 0 && !self.apply_hardware && self.request == request
    }
}

struct SavedRefreshProof {
    revision: u64,
    plan: PanelRefreshSyncPlan,
    retry: bool,
    writer: Arc<(Mutex<SaverState>, Condvar)>,
}

impl SavedRefreshProof {
    fn current(&self) -> bool {
        let st = self.writer.0.lock().unwrap_or_else(|e| e.into_inner());
        self.revision > st.refresh_retired_through && st.flushed_gen == self.revision
            && (!self.retry || !st.shutdown) && !st.in_flight && st.pending.is_none()
            && st.last_error.is_none_or(|(bad, _)| bad < self.revision)
            && st.last_verified.as_ref().is_some_and(|(saved, store)|
                *saved == self.revision && self.plan.matches_saved_override(store))
    }
}

struct RefreshReadback {
    ready: oneshot::Receiver<()>,
    proof: SavedRefreshProof,
}

/// The actual QAM worker. Both stores are injectable in regression tests;
/// live operations and the checked panel writer keep their existing authority.
async fn dispatch_refresh_after_save(
    saved: Option<RefreshReadback>,
    selected: impl Fn() -> bool + Send + 'static,
    apply: impl FnOnce(&dyn Fn() -> bool) -> Result<PanelRefreshReceipt, PanelRefreshError> + Send + 'static,
) -> Result<PanelRefreshReceipt, PanelRefreshError> {
    let proof = if let Some(RefreshReadback { ready, proof }) = saved {
        if ready.await.is_err() || !proof.current() {
            return Err(PanelRefreshError::ApplyFailed("performance profile save not verified; panel preference unchanged"));
        }
        Some(proof)
    } else { None };
    tokio::task::spawn_blocking(move || {
        let current = || selected() && proof.as_ref().is_none_or(SavedRefreshProof::current);
        if !current() {
            return Err(PanelRefreshError::ApplyFailed("superseded by newer refresh selection"));
        }
        apply(&current)
    }).await.unwrap_or(Err(PanelRefreshError::ApplyFailed("panel refresh worker panicked")))
}

#[derive(Clone, Copy)]
struct StoppedRefreshEdit {
    session: ProfileSaveSession,
    view: RefreshEditView,
    live: LiveProfileContext,
    revision: u64,
    plan: PanelRefreshSyncPlan,
    retry: bool,
}

fn refresh_scope_affects_live_display(
    scope: ProfileScope,
    running: Option<AppId>,
    running_has_refresh_override: bool,
) -> bool {
    let running_norm = running.filter(|&id| id != 0);
    match scope {
        ProfileScope::Global => running_norm.is_none() || !running_has_refresh_override,
        ProfileScope::PerGame(app_id) => running_norm == Some(app_id),
    }
}

fn running_game_has_refresh_override(store: &ProfileStore, running: Option<AppId>) -> bool {
    running.filter(|&id| id != 0).is_some_and(|id| {
        store.is_per_game_enabled(Some(id))
            && store.active_profile(Some(id)).refresh_target != RefreshTarget::Auto
    })
}

pub(super) fn plan_refresh_target_sync_for_running(
    scope: ProfileScope,
    target: RefreshTarget,
    running: Option<AppId>,
    running_has_refresh_override: bool,
) -> PanelRefreshSyncPlan {
    PanelRefreshSyncPlan {
        scope: panel_refresh_scope_from_profile(scope),
        request: panel_refresh_request_from_target(target),
        apply_hardware: refresh_scope_affects_live_display(
            scope,
            running,
            running_has_refresh_override,
        ),
    }
}

#[cfg(test)]
pub(super) fn plan_refresh_target_sync(
    scope: ProfileScope,
    target: RefreshTarget,
    _active_app: Option<AppId>,
    running: Option<AppId>,
) -> PanelRefreshSyncPlan {
    plan_refresh_target_sync_for_running(scope, target, running, false)
}

fn plan_scope_refresh_sync_for_running(
    before_scope: ProfileScope,
    before_target: RefreshTarget,
    after_scope: ProfileScope,
    after_target: RefreshTarget,
    running: Option<AppId>,
    running_has_refresh_override: bool,
    edit: ScopeEdit,
) -> Option<PanelRefreshSyncPlan> {
    match edit {
        ScopeEdit::PerGame(false) => {
            let ProfileScope::PerGame(app_id) = before_scope else {
                return None;
            };
            if before_target == RefreshTarget::Auto {
                return None;
            }
            let live = refresh_scope_affects_live_display(
                ProfileScope::PerGame(app_id),
                running,
                false,
            );
            Some(PanelRefreshSyncPlan {
                scope: PanelRefreshScope::PerGame(app_id),
                request: PanelRefreshRequest::Auto,
                apply_hardware: live && before_target != after_target,
            })
        }
        ScopeEdit::PerGame(true) => {
            let ProfileScope::PerGame(app_id) = after_scope else {
                return None;
            };
            if after_target == RefreshTarget::Auto {
                return None;
            }
            let live = refresh_scope_affects_live_display(
                ProfileScope::PerGame(app_id),
                running,
                false,
            );
            Some(PanelRefreshSyncPlan {
                scope: PanelRefreshScope::PerGame(app_id),
                request: panel_refresh_request_from_target(after_target),
                apply_hardware: live && before_target != after_target,
            })
        }
        ScopeEdit::Reset => {
            if before_target == RefreshTarget::Auto {
                return None;
            }
            Some(PanelRefreshSyncPlan {
                scope: panel_refresh_scope_from_profile(before_scope),
                request: PanelRefreshRequest::Auto,
                apply_hardware: refresh_scope_affects_live_display(
                    before_scope,
                    running,
                    running_has_refresh_override,
                ),
            })
        }
    }
}

#[cfg(test)]
fn plan_scope_refresh_sync(
    before_scope: ProfileScope,
    before_target: RefreshTarget,
    after_scope: ProfileScope,
    after_target: RefreshTarget,
    _active_app: Option<AppId>,
    running: Option<AppId>,
    edit: ScopeEdit,
) -> Option<PanelRefreshSyncPlan> {
    plan_scope_refresh_sync_for_running(
        before_scope,
        before_target,
        after_scope,
        after_target,
        running,
        false,
        edit,
    )
}

fn format_refresh_error_note(err: &PanelRefreshError) -> String {
    match err {
        PanelRefreshError::PersistFailed(_) | PanelRefreshError::StoreLockPoisoned => {
            t!("Could not save the display refresh rate.").to_owned()
        }
        PanelRefreshError::InvalidAppId
        | PanelRefreshError::ApplyFailed(_)
        | PanelRefreshError::ReadbackMismatch { .. } => {
            t!("Hardware did not confirm the requested performance settings.").to_owned()
        }
    }
}

/// Mutate the saved scope first. Only the resulting effective profile describes
/// the hardware target. A pre-launch edit still persists but never touches the device.
fn edit_scope(
    store: &mut ProfileStore, app: Option<AppId>, running: Option<AppId>, edit: ScopeEdit,
) -> (bool, Option<ArmadaPowerProfile>) {
    let before_profile = store.active_profile(app);
    let before = armada_target(before_profile);
    let changed = match edit {
        ScopeEdit::PerGame(on) => app.is_some_and(|id| store.set_per_game_enabled(id, on)),
        ScopeEdit::Reset => store.reset_active(app),
    };
    if !changed || pre_launch_target(app, running).is_some() {
        return (changed, None);
    }
    let after = armada_target(store.active_profile(app));
    // A reset of an explicit power override may restore implicit Balanced.
    // Resetting only an FPS profile/remembered cap is not a power operation.
    let apply = before != after
        || (matches!(edit, ScopeEdit::Reset) && before_profile.armada_power_profile.is_some());
    (true, apply.then_some(after))
}

/// A configuration/request trace, not a claim that hardware confirmed the value.
fn trace_scope(
    store: &ProfileStore, app: Option<AppId>, action: &'static str,
    store_ready: bool, request: Option<ArmadaPowerProfile>,
) {
    let profile = store.active_profile(app);
    tracing::info!(
        target: "aurora-perf",
        action, app_id = ?app, scope = ?store.active_scope(app),
        armada_target = armada_target(profile).as_dbus_str(),
        fps_limit = ?profile.fps_limit.as_u32(), refresh_target = ?profile.refresh_target.as_hz(),
        store_ready, armada_request = ?request, "effective performance profile"
    );
}

/// Builds a validated `busctl` command to switch the Armada power profile,
/// strictly enforcing `FORBIDDEN_NPU_PREFIX` (zero writes to `/run/vela-npu/power/`).
pub(super) fn build_armada_profile_command(profile: ArmadaPowerProfile) -> Result<ArgvCommand, ArmadaPowerError> {
    let cmd = armada_power::cmd_set_profile(profile);
    cmd.validate()?;
    if armada_power::is_forbidden_npu_str(&cmd.program)
        || cmd.args.iter().any(|arg| armada_power::is_forbidden_npu_str(arg))
    {
        return Err(ArmadaPowerError::ForbiddenNpuWrite {
            path: armada_power::FORBIDDEN_NPU_PREFIX.to_owned(),
        });
    }
    Ok(cmd)
}

#[cfg(any(test, target_os = "linux"))]
fn validated_panel_telemetry(raw: &armada_power::ArmadaBusctlRawOutputs<'_>) -> ArmadaPowerTelemetry {
    ArmadaPowerTelemetry::from_busctl_outputs(raw).unwrap_or_else(|_| {
        // A new governor spelling or an unreadable sensor must not hide a valid D-Bus Profile.
        ArmadaPowerTelemetry::from_busctl_outputs(&armada_power::ArmadaBusctlRawOutputs {
            profile: raw.profile,
            ..Default::default()
        }).unwrap_or_default()
    })
}

#[cfg(target_os = "linux")]
fn armada_provider(bus: &str, service: &str) -> Option<ArmadaProvider> {
    const DBUS: &[&str] = &["call", "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus"];
    let read = |method: &[&str]| {
        let output = std::process::Command::new(armada_power::BUSCTL_PROGRAM)
            .args([bus, "--timeout=2s"]).args(DBUS).args(method).output().ok()?;
        output.status.success().then_some(())?;
        armada_power::parse_busctl_string(std::str::from_utf8(&output.stdout).ok()?).ok()
    };
    let id = read(&["GetId"])?;
    let unique = read(&["GetNameOwner", "s", service])?;
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit())
        || !unique.strip_prefix(':').is_some_and(|name| {
            name.contains('.') && name.split('.').all(|part|
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
    {
        return None;
    }
    Some(ArmadaProvider { bus: id, unique })
}

#[cfg(any(test, target_os = "linux"))]
fn charge_threshold_for_wake(
    issued_wake: u64,
    mut wake: impl FnMut() -> u64,
    read: impl FnOnce() -> Option<u8>,
) -> Option<u8> {
    if wake() != issued_wake {
        return None;
    }
    let pct = read()?;
    (wake() == issued_wake).then_some(pct)
}

#[cfg(target_os = "linux")]
fn probe_armada_telemetry_blocking(ticket: ArmadaReadTicket) -> Option<ArmadaSample> {
    use armada_power::{ArmadaBusctlRawOutputs, ArmadaProperty};

    fn read_prop(prop: ArmadaProperty) -> Option<String> {
        let cmd = armada_power::cmd_get_armada_property(prop);
        let mut std_cmd = cmd.to_std_command().ok()?;
        let out = std_cmd.output().ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8(out.stdout).ok()
    }

    if !ticket.view.in_wake(super::current_wake_epoch())
        || ticket.view.ac != armada_power::observed_profile_ac_source()
    {
        return None;
    }
    let read_at = Instant::now();
    let power_before = armada_provider("--system", armada_power::ARMADA_SERVICE);
    let cpu_before = armada_provider("--user", armada_power::STEAMOS_MANAGER_SERVICE);
    let profile = read_prop(ArmadaProperty::Profile);
    let temperature = read_prop(ArmadaProperty::Temperature);
    let fan_rpm = read_prop(ArmadaProperty::FanRpm);
    let governor = read_prop(ArmadaProperty::CpuScalingGovernor);
    let raw = ArmadaBusctlRawOutputs {
        profile: profile.as_deref(),
        temperature: temperature.as_deref(),
        fan_rpm: fan_rpm.as_deref(),
        governor: governor.as_deref(),
        ..Default::default()
    };
    let mut telemetry = validated_panel_telemetry(&raw);
    armada_power::read_tuning(&mut telemetry);
    let power = power_before.filter(|owner| armada_provider("--system", armada_power::ARMADA_SERVICE).as_ref() == Some(owner));
    let cpu = cpu_before.filter(|owner| armada_provider("--user", armada_power::STEAMOS_MANAGER_SERVICE).as_ref() == Some(owner));
    if power.is_none() {
        telemetry.profile = None;
        telemetry.temperature_c = None;
        telemetry.fan_rpm = None;
        telemetry.governor = None;
    }
    if cpu.is_none() {
        telemetry.cpu_lavd = None;
        telemetry.download_leases = None;
    }
    // Stay on this worker and use the original ticket's wake generation;
    // an old request cannot acquire a new wake merely by starting late.
    telemetry.charge_threshold_pct = charge_threshold_for_wake(
        ticket.charge_wake,
        super::current_wake_epoch,
        armada_power::probe_verified_charge_threshold_pct,
    );
    let finished_at = Instant::now();
    (ticket.view.in_wake(super::current_wake_epoch())
        && ticket.view.ac == armada_power::observed_profile_ac_source()
        && telemetry != ArmadaPowerTelemetry::default())
        .then_some(ArmadaSample { ticket, read_at, finished_at, power, cpu, telemetry })
}

// ---- Independent managed Wayland/Vulkan admission and receipt presentation ----

pub(crate) const NATIVE_RENDER_FRESH: Duration = Duration::from_millis(1500);
const NATIVE_PERF_UI_KEY: &str = "aurora_native_perf_ui_v1";

#[derive(Clone, Copy, Debug)]
struct NativePerfLane<T> {
    feedback: Option<NativePerfFeedback<T>>,
    proof_observed_at: Option<Instant>,
    retired: Option<NativePerfTicket>,
    ready_after_edit: bool,
}

impl<T> Default for NativePerfLane<T> {
    fn default() -> Self {
        Self { feedback: None, proof_observed_at: None, retired: None, ready_after_edit: false }
    }
}

fn ticket_order(t: NativePerfTicket) -> (u64, u64, u64, u64) {
    (t.connection_generation, t.output_generation, t.resource_generation, t.request_id)
}

fn evidence_sequence(phase: NativePerfPhase) -> Option<u64> {
    match phase {
        NativePerfPhase::Applied { sequence } | NativePerfPhase::Partial { sequence } => Some(sequence),
        _ => None,
    }
}

fn native_phase_uses_receipt_clock(phase: NativePerfPhase, clock_release: bool) -> bool {
    evidence_sequence(phase).is_some() || (clock_release && phase == NativePerfPhase::Restored)
}

fn ticket_can_report(phase: NativePerfPhase, request_id: u64) -> bool {
    phase != NativePerfPhase::Selected && evidence_sequence(phase) != Some(0)
        && (request_id != 0 || matches!(phase, NativePerfPhase::Ready | NativePerfPhase::NextLaunch
            | NativePerfPhase::Unavailable | NativePerfPhase::Delegated))
}

fn transition_allowed(old: NativePerfPhase, next: NativePerfPhase) -> bool {
    use NativePerfPhase::*;
    let ordered_evidence = evidence_sequence(old).zip(evidence_sequence(next))
        .is_none_or(|(old, new)| new >= old);
    ordered_evidence && (old == next || matches!((old, next),
        (Ready | NextLaunch, Pending | Applied { .. } | Partial { .. } | Rejected | TimedOut)
        | (Pending, Applied { .. } | Partial { .. } | Rejected | TimedOut | Restored)
        | (Partial { .. }, Applied { .. } | Partial { .. } | Rejected | TimedOut | Restored)
        | (Applied { .. }, Applied { .. } | Partial { .. } | Rejected | TimedOut | Restored)
        | (_, Unavailable | Delegated)))
}

fn phase_can_edit(phase: NativePerfPhase) -> bool {
    use NativePerfPhase::*;
    matches!(phase, Ready | NextLaunch | Applied { .. } | Partial { .. } | Rejected | TimedOut | Restored)
}

impl<T: Copy + Eq> NativePerfLane<T> {
    fn retire(&mut self, retain_readiness: bool) {
        let fresh = self.proof_observed_at.take().is_none_or(|at| at.elapsed() < NATIVE_RENDER_FRESH);
        if let Some(old) = self.feedback.take() {
            self.retired = Some(old.ticket);
            self.ready_after_edit = retain_readiness && fresh && phase_can_edit(old.phase);
        } else if !retain_readiness {
            self.ready_after_edit = false;
        }
    }

    /// None rejects, Some(false) accepts without changing this view, and
    /// Some(true) advances the accepted watermark or withdraws it.
    fn publish_at(
        &mut self,
        context: NativePerfContext,
        selected: T,
        incoming: Option<NativePerfFeedback<T>>,
        observed_at: Option<Instant>,
    ) -> Option<bool> {
        self.publish_with_receipt_clock(context, selected, incoming, observed_at, false)
    }

    fn publish_with_receipt_clock(
        &mut self,
        context: NativePerfContext,
        selected: T,
        incoming: Option<NativePerfFeedback<T>>,
        observed_at: Option<Instant>,
        clock_release: bool,
    ) -> Option<bool> {
        let Some(incoming) = incoming else {
            let changed = self.feedback.is_some() || self.ready_after_edit;
            self.retire(false);
            return Some(changed);
        };
        let ticket = incoming.ticket;
        let proof_at = native_phase_uses_receipt_clock(incoming.phase, clock_release)
            .then_some(observed_at).flatten();
        if ticket.context != context || ticket.connection_generation == 0
            || ticket.output_generation == 0 || ticket.resource_generation == 0
            || !ticket_can_report(incoming.phase, ticket.request_id)
            || (incoming.desired != selected && !matches!(incoming.phase,
                NativePerfPhase::Unavailable | NativePerfPhase::Delegated))
            || self.retired.is_some_and(|old| ticket_order(ticket) <= ticket_order(old))
            || proof_at.is_some_and(|at| at.elapsed() >= NATIVE_RENDER_FRESH)
        {
            return None;
        }
        if let Some(old) = self.feedback {
            if ticket_order(ticket) < ticket_order(old.ticket)
                || (ticket == old.ticket
                    && (incoming.desired != old.desired || !transition_allowed(old.phase, incoming.phase)))
            {
                return None;
            }
            if ticket == old.ticket && incoming.desired == old.desired && incoming.phase == old.phase {
                return Some(false);
            }
        }
        self.feedback = Some(incoming);
        self.proof_observed_at = proof_at;
        self.ready_after_edit = false;
        Some(true)
    }

    #[cfg(test)]
    fn publish(&mut self, context: NativePerfContext, selected: T, incoming: Option<NativePerfFeedback<T>>) -> bool {
        self.publish_at(context, selected, incoming, None).is_some()
    }

    fn view(self, desired: T) -> (bool, NativePerfPhase) {
        self.view_at(desired, Instant::now())
    }

    fn view_at(self, desired: T, now: Instant) -> (bool, NativePerfPhase) {
        if self.proof_observed_at.is_some_and(|at| now.saturating_duration_since(at) >= NATIVE_RENDER_FRESH) {
            return (false, NativePerfPhase::Unavailable);
        }
        match self.feedback {
            Some(f) if f.desired == desired || matches!(f.phase,
                NativePerfPhase::Unavailable | NativePerfPhase::Delegated) =>
                (phase_can_edit(f.phase), f.phase),
            Some(f) if phase_can_edit(f.phase) => (true, NativePerfPhase::Selected),
            None if self.ready_after_edit => (true, NativePerfPhase::Selected),
            _ => (false, NativePerfPhase::Unavailable),
        }
    }
}

// Separate retry authorization from displayed outcome. A reopened panel or
// a newly Ready compositor never creates a user action. The failed/previous
// attempt and current trusted resource generation identify this offer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NativeScaleRetry {
    pub(crate) ready: NativePerfTicket,
    pub(crate) attempt: NativePerfTicket,
    pub(crate) desired: ScalingMode,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct NativeScalingView {
    pub(crate) retry: Option<NativeScaleRetry>,
    pub(crate) previous_success: Option<ScalingMode>,
    pub(crate) unconfirmed: bool,
    pub(crate) awaiting_application: bool,
    pub(crate) sampled_filter: Option<NativeFilterCommit>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NativeFilterCommit {
    ticket: NativePerfTicket,
    mode: ScalingMode,
    filter: ScalingFilter,
    commit: u32,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn texture_route_available(version: u32, permission: Option<bool>) -> bool {
    version >= 3 && permission == Some(true)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn confirmed_texture_selection(
    requested: client::perf_profile::NativeTextureFilter,
    configured: Option<client::perf_profile::NativeTextureFilter>,
    sampled: Option<client::perf_profile::NativeTextureFilter>,
) -> Option<ScalingFilter> {
    use client::perf_profile::NativeTextureFilter as Filter;
    if configured != Some(requested) || sampled != Some(requested) { return None; }
    match requested {
        Filter::Linear => Some(ScalingFilter::Linear),
        Filter::Nearest => Some(ScalingFilter::Nearest),
        Filter::Native => None,
    }
}

impl NativeFilterCommit {
    fn is_current(self, context: NativePerfContext, mode: ScalingMode, filter: ScalingFilter) -> bool {
        self.ticket.context == context && self.mode == mode && self.filter == filter
            && self.ticket.connection_generation != 0 && self.ticket.output_generation != 0
            && self.ticket.resource_generation != 0 && self.ticket.request_id != 0 && self.commit != 0
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn from_applied(context: NativePerfContext, receipt: crate::odin_sway::game_scaling::Receipt) -> Option<Self> {
        use crate::odin_sway::game_scaling::Mode;
        let filter = receipt.filter?;
        let filter = confirmed_texture_selection(filter.requested, filter.configured, filter.sampled)?;
        let mode = match receipt.mode {
            Mode::Auto => ScalingMode::Auto,
            Mode::Integer => ScalingMode::Integer,
            Mode::Fit => ScalingMode::Fit,
            Mode::Stretch => ScalingMode::Stretch,
            Mode::Fill => ScalingMode::Fill,
        };
        let proof = Self { ticket: filter_ticket(context, receipt.ticket), mode, filter, commit: receipt.commit };
        proof.is_current(context, mode, filter).then_some(proof)
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn filter_ticket(context: NativePerfContext, ticket: crate::odin_sway::game_scaling::Ticket) -> NativePerfTicket {
    NativePerfTicket {
        context, connection_generation: ticket.connection_generation,
        output_generation: u64::from(ticket.output_generation),
        resource_generation: u64::from(ticket.resource_generation),
        request_id: u64::from(ticket.seq),
    }
}

#[derive(Default)]
struct QamNativeFilter {
    lease: Option<NativePerfTicket>,
    live: Option<NativeFilterCommit>,
}

impl QamNativeFilter {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn read(context: NativePerfContext, login: u64, ui: NativePerfUi) -> Self {
        use crate::odin_sway::game_scaling::{self, Status};
        if ui.context != Some(context) || ui.login != Some(login) || ui.drawer_visit.is_none() {
            return Self::default();
        }
        let Some(scope) = game_scaling::Scope::new(context.owner, login, context.app, context.playing_revision)
            else { return Self::default() };
        let ((version, allowed), status) = game_scaling::filter_readback(scope);
        if !texture_route_available(version, allowed) { return Self::default(); }
        let ticket = match status {
            Status::Ready(ticket) | Status::Pending { ticket, .. } => ticket,
            Status::Applied(receipt) => receipt.ticket,
            Status::Failed { retry_ready: Some(ticket), .. } => ticket,
            _ => return Self::default(),
        };
        let mut lease = filter_ticket(context, ticket);
        if lease.connection_generation == 0 || lease.output_generation == 0 || lease.resource_generation == 0 {
            return Self::default();
        }
        lease.request_id = 0; // The capability belongs to the lease; the sample does not.
        Self {
            lease: Some(lease),
            live: match status {
                Status::Applied(receipt) => NativeFilterCommit::from_applied(context, receipt),
                _ => None,
            },
        }
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    fn read(_context: NativePerfContext, _login: u64, _ui: NativePerfUi) -> Self { Self::default() }

    fn confirmed_commit(&self, reported: Option<NativeFilterCommit>, context: NativePerfContext,
        mode: ScalingMode, filter: ScalingFilter) -> Option<u64> {
        // Both the latest locally issued attempt and the current compositor
        // readback must agree in full. Keep the lease and accepted commit
        // distinct from the user's selected (persistable) preference.
        reported.zip(self.live).filter(|(attempt, current)|
            self.lease == Some(NativePerfTicket { request_id: 0, ..current.ticket })
                && attempt == current && current.is_current(context, mode, filter))
            .map(|(_, sample)| u64::from(sample.commit))
    }
}

#[test]
fn w52_native_qam_accepts_only_the_current_positive_filter_commit() {
    use client::perf_profile::NativeTextureFilter as Filter;
    let context = NativePerfContext { owner: 7, app: 11, playing_revision: 13 };
    let ticket = NativePerfTicket { context, connection_generation: 17, output_generation: 19,
        resource_generation: 23, request_id: 29 };
    let mut live = NativeFilterCommit { ticket, mode: ScalingMode::Fit, filter: ScalingFilter::Nearest, commit: 31 };
    let key = NativePerfTicket { request_id: 0, ..ticket };
    let qam = QamNativeFilter { lease: Some(key), live: Some(live) };
    let sample = Some(live);
    assert_eq!(qam.confirmed_commit(sample, context, ScalingMode::Fit, ScalingFilter::Nearest), Some(31));
    for mismatch in [
        NativePerfTicket { context: NativePerfContext { app: 47, ..context }, ..ticket },
        NativePerfTicket { context: NativePerfContext { owner: 47, ..context }, ..ticket },
        NativePerfTicket { context: NativePerfContext { playing_revision: 47, ..context }, ..ticket },
        NativePerfTicket { connection_generation: 41, ..ticket },
        NativePerfTicket { output_generation: 41, ..ticket },
        NativePerfTicket { resource_generation: 41, ..ticket },
        NativePerfTicket { request_id: 0, ..ticket },
        NativePerfTicket { request_id: 37, ..ticket },
    ] {
        live.ticket = mismatch;
        assert_eq!(qam.confirmed_commit(Some(live), context, ScalingMode::Fit, ScalingFilter::Nearest), None);
    }
    assert_eq!(qam.confirmed_commit(sample, context, ScalingMode::Fill, ScalingFilter::Nearest), None);
    assert_eq!(qam.confirmed_commit(sample, context, ScalingMode::Fit, ScalingFilter::Linear), None);
    assert_eq!(qam.confirmed_commit(sample.map(|a| NativeFilterCommit { commit: 0, ..a }),
        context, ScalingMode::Fit, ScalingFilter::Nearest), None);
    assert_eq!(QamNativeFilter { lease: Some(key), live: None }
        .confirmed_commit(sample, context, ScalingMode::Fit, ScalingFilter::Nearest), None);
    assert_eq!(QamNativeFilter { lease: None, live: sample }
        .confirmed_commit(sample, context, ScalingMode::Fit, ScalingFilter::Nearest), None);
    for (version, permitted, allowed) in [(0, Some(true), false), (2, Some(true), false),
        (3, None, false), (3, Some(false), false), (3, Some(true), true)]
    {
        assert_eq!(texture_route_available(version, permitted), allowed);
        assert_eq!(qam_filter_mask(&ScalingFilter::PRIMARY_FILTERS, None, allowed) & 0b010 != 0, allowed);
    }
    for filter in [Filter::Linear, Filter::Nearest] {
        assert!(confirmed_texture_selection(filter, Some(filter), Some(filter)).is_some());
        assert_eq!(confirmed_texture_selection(filter, Some(filter), None), None);
        assert_eq!(confirmed_texture_selection(filter, None, Some(filter)), None);
        assert_eq!(confirmed_texture_selection(filter, Some(filter), Some(Filter::Native)), None);
    }
    assert_eq!(confirmed_texture_selection(Filter::Native, Some(Filter::Native), Some(Filter::Native)), None);
}

#[derive(Clone, Copy, Debug)]
struct NativeFrameLimitSample {
    scope: crate::overlay::ManagedRenderScope,
    lease: Option<(u64, u32)>,
    source: Option<LaunchFrameLimitSource>,
    checked_at: Instant,
    published_at: Instant,
    receipt_at: Option<Instant>,
}

/// Readiness and actual shading coverage have different meanings, but both
/// require a current producer observation. A proof receipt may never be
/// refreshed by redelivery; a current Ready poll may renew its own readiness.
#[derive(Clone, Copy, Debug)]
struct HalfRateReadback {
    feedback: NativePerfFeedback<bool>,
    at: Instant,
}

fn half_rate_readback_fresh(at: Instant, now: Instant) -> bool {
    now.checked_duration_since(at).is_some_and(|age| age < NATIVE_RENDER_FRESH)
}

#[derive(Clone, Copy, Debug, Default)]
struct NativePerfUi {
    context: Option<NativePerfContext>,
    login: Option<u64>,
    drawer_visit: Option<u64>,
    selected: Option<PerformanceProfile>,
    half_rate: NativePerfLane<bool>,
    half_rate_readback: Option<HalfRateReadback>,
    half_rate_reason: Option<(NativePerfFeedback<bool>, client::ingame::wire::HalfRateReason, Instant)>,
    half_rate_epoch: u64,
    half_rate_wake_epoch: Option<u64>,
    half_rate_wake_floor: Option<Instant>,
    half_rate_wake_ticket_floor: Option<NativePerfTicket>,
    scaling: NativePerfLane<ScalingMode>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    scaling_edit_owner: Option<crate::odin_sway::game_scaling::NativeForegroundProof>,
    scaling_view: NativeScalingView,
    filter_revision: u64,
    scaling_retry_requested: Option<NativeScaleRetry>,
    frame_pacing: NativePerfLane<FpsLimit>,
    frame_limit_launch: Option<NativeFrameLimitSample>,
}

impl NativePerfUi {
    fn select(&mut self, context: Option<NativePerfContext>, login: Option<u64>, selected: Option<PerformanceProfile>) {
        if self.context != context || self.login != login || selected.is_none() {
            *self = Self { context, login, selected, drawer_visit: self.drawer_visit,
                half_rate_wake_epoch: self.half_rate_wake_epoch,
                half_rate_wake_floor: self.half_rate_wake_floor,
                half_rate_wake_ticket_floor: self.half_rate_wake_ticket_floor
                    .filter(|ticket| Some(ticket.context) == context && self.login == login),
                ..Default::default() };
        } else if let (Some(old), Some(new)) = (self.selected, selected) {
            if old.half_rate_shading != new.half_rate_shading {
                self.half_rate.retire(true);
                self.half_rate_reason = None;
                // Preserve the original observation only for the pending
                // Selection caption, never as a new edit ticket.
                self.half_rate_epoch = self.half_rate_epoch.wrapping_add(1);
            }
            if old.scaling_filter != new.scaling_filter {
                self.filter_revision = self.filter_revision.wrapping_add(1).max(1);
                self.scaling_view.sampled_filter = None;
            }
            if old.scaling_mode != new.scaling_mode {
                self.scaling_view.sampled_filter = None;
                self.scaling.retire(true);
                self.scaling_view.retry = None;
                self.scaling_view.unconfirmed = false;
                self.scaling_retry_requested = None;
            }
            if old.fps_limit != new.fps_limit {
                self.frame_pacing.retire(true);
                if let Some(sample) = &mut self.frame_limit_launch {
                    sample.receipt_at = None;
                }
            }
        }
        self.selected = selected;
    }

    fn observe_half_rate_wake(&mut self, wake: u64, now: Instant) -> bool {
        let previous = self.half_rate_wake_epoch.replace(wake);
        // A new independent view has no prior wake witness. Preserve the
        // producer's original fresh receipt on first subscription, instead
        // of pretending that opening QAM was itself a system wake.
        if previous.is_none_or(|epoch| epoch == wake) { return false; }
        self.half_rate_wake_floor = Some(now);
        self.half_rate_epoch = self.half_rate_epoch.wrapping_add(1);
        self.half_rate_readback = None;
        self.half_rate_reason = None;
        if let Some(feedback) = self.half_rate.feedback {
            self.half_rate_wake_ticket_floor = Some(feedback.ticket);
        }
        // A suspend observation gap cannot itself deny a still-authorized
        // lease. Preserve prior retired tickets and require a genuine
        // post-wake producer timestamp before this same lease can reappear.
        self.half_rate.feedback = None;
        self.half_rate.proof_observed_at = None;
        self.half_rate.ready_after_edit = false;
        true
    }

    fn publish_half_rate(
        &mut self, context: NativePerfContext, selected: bool,
        incoming: Option<(NativePerfFeedback<bool>, Instant)>, now: Instant,
    ) -> Option<bool> {
        let old = self.half_rate_readback;
        if incoming.is_some_and(|(feedback, at)| !half_rate_readback_fresh(at, now)
            || self.half_rate_wake_floor.is_some_and(|floor| at < floor)
            || self.half_rate_wake_ticket_floor.is_some_and(|floor|
                floor.context == context && ticket_order(feedback.ticket) < ticket_order(floor))) {
            return None;
        }
        let changed = self.half_rate.publish_with_receipt_clock(context, selected,
            incoming.map(|v| v.0), incoming.map(|v| v.1), true)?;
        // Receipt sequence/restore expiry uses the original timestamp, not
        // the time of redelivery. Do not wake every frame after expiration.
        if !changed && incoming.is_some_and(|(f, _)| native_phase_uses_receipt_clock(f.phase, true)) {
            return Some(false);
        }
        let next = incoming.map(|(feedback, at)| {
            let at = if !changed {
                old.map_or(at, |old| old.at.max(at))
            } else { at };
            HalfRateReadback { feedback, at }
        });
        let continuous = old.zip(next).is_some_and(|(old, next)| {
            old.feedback.ticket == next.feedback.ticket
                && std::mem::discriminant(&old.feedback.phase) == std::mem::discriminant(&next.feedback.phase)
                && half_rate_readback_fresh(old.at, now)
        });
        let epoch_changed = !continuous && (old.is_some() || next.is_some());
        if epoch_changed {
            self.half_rate_epoch = self.half_rate_epoch.wrapping_add(1);
        }
        let updated = old.zip(next).is_some_and(|(a, b)| a.at != b.at);
        self.half_rate_readback = next;
        Some(changed || epoch_changed || updated)
    }

    /// Separate a valid current preference edit from the observed effect.
    /// A retired receipt can explain a just-selected value but cannot arm
    /// another gesture before the actual producer admits the new choice.
    fn half_rate_reason_at(self, desired: bool, now: Instant) -> Option<client::ingame::wire::HalfRateReason> {
        let (feedback, reason, at) = self.half_rate_reason?;
        let readback = self.half_rate_readback?;
        (self.selected.is_some_and(|p| p.half_rate_shading == desired)
            && feedback.desired == desired && readback.feedback == feedback
            && self.half_rate.feedback == Some(feedback)
            && half_rate_readback_fresh(readback.at, now) && half_rate_readback_fresh(at, now)
            && self.half_rate_wake_floor.is_none_or(|floor| at >= floor)
            && !matches!(feedback.phase, NativePerfPhase::Applied { .. } | NativePerfPhase::Partial { .. }
                | NativePerfPhase::Restored | NativePerfPhase::NextLaunch)).then_some(reason)
    }

    fn half_rate_view_at(self, desired: bool, now: Instant) -> (Option<egui::Id>, NativePerfPhase) {
        let Some(readback) = self.half_rate_readback.filter(|r| half_rate_readback_fresh(r.at, now)) else {
            return (None, NativePerfPhase::Unavailable);
        };
        if self.selected.is_none_or(|p| p.half_rate_shading != desired) {
            return (None, NativePerfPhase::Unavailable);
        }
        let (editable, phase) = self.half_rate.view_at(desired, now);
        let Some(feedback) = self.half_rate.feedback else {
            return (None, phase);
        };
        if feedback.ticket != readback.feedback.ticket || feedback.phase != readback.feedback.phase {
            return (None, NativePerfPhase::Unavailable);
        }
        let ticket = feedback.ticket;
        let proof = editable.then(|| egui::Id::new((
            "half-rate-live", (ticket.context.owner, ticket.context.app, ticket.context.playing_revision),
            (ticket.connection_generation, ticket.output_generation, ticket.resource_generation, ticket.request_id),
            self.login, self.drawer_visit, self.half_rate_epoch, desired,
        )));
        (proof, phase)
    }
}

fn native_perf_state(ctx: &egui::Context) -> NativePerfUi {
    ctx.data(|d| d.get_temp(egui::Id::unique(NATIVE_PERF_UI_KEY))).unwrap_or_default()
}

fn select_native_perf_scoped(
    ctx: &egui::Context,
    context: Option<NativePerfContext>,
    login: Option<u64>,
    selected: Option<PerformanceProfile>,
) {
    let wake = super::current_wake_epoch();
    let now = Instant::now();
    ctx.data_mut(|d| {
        let id = egui::Id::unique(NATIVE_PERF_UI_KEY);
        let mut state = d.get_temp::<NativePerfUi>(id).unwrap_or_default();
        state.observe_half_rate_wake(wake, now);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let scale_changed = state.context == context && state.login == login
            && state.selected.zip(selected).is_some_and(|(old, new)|
                (old.scaling_mode, old.scaling_filter) != (new.scaling_mode, new.scaling_filter));
        state.select(context, login, selected);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if scale_changed {
            use crate::odin_sway::game_scaling::{Scope, foreground_readback};
            state.scaling_edit_owner = context.zip(login)
                .and_then(|(c, l)| Scope::new(c.owner, l, c.app, c.playing_revision))
                .and_then(|scope| foreground_readback(scope, now));
        }
        d.insert_temp(id, state);
    });
}

#[cfg(test)]
fn select_native_perf(ctx: &egui::Context, context: Option<NativePerfContext>, selected: Option<PerformanceProfile>) {
    select_native_perf_scoped(ctx, context, None, selected);
}

#[cfg(test)]
fn native_perf_selection(ctx: &egui::Context, context: NativePerfContext) -> Option<PerformanceProfile> {
    native_perf_selection_for_login(ctx, context, None, None)
}

/// A warm egui Context may be reused, but not its retired visit's UI data.
/// A valid late subscriber instead gets new delivery of the original live ticket.
pub(crate) fn begin_native_perf_drawer(ctx: &egui::Context, visit: u64) {
    retire_native_refresh_retry(ctx);
    let wake = super::current_wake_epoch();
    let now = Instant::now();
    ctx.data_mut(|d| {
        let id = egui::Id::unique(NATIVE_PERF_UI_KEY);
        let old = d.get_temp::<NativePerfUi>(id).unwrap_or_default();
        let mut state = NativePerfUi { drawer_visit: Some(visit),
            half_rate_wake_epoch: old.half_rate_wake_epoch,
            half_rate_wake_floor: old.half_rate_wake_floor,
            half_rate_wake_ticket_floor: old.half_rate_wake_ticket_floor, ..Default::default() };
        state.observe_half_rate_wake(wake, now);
        d.insert_temp(id, state);
    });
}

pub(crate) fn retire_native_perf_drawer(ctx: &egui::Context, context: NativePerfContext, visit: u64) {
    if native_perf_state(ctx).drawer_visit == Some(visit) {
        let _ = publish_native_half_rate_at(ctx, context, None);
        let _ = publish_native_frame_pacing_at(ctx, context, None);
        retire_native_frame_limit_scope(ctx, context);
    }
}

/// Selection only, not a receipt: bind both login generation and native view.
pub(crate) fn native_perf_selection_for_login(
    ctx: &egui::Context,
    context: NativePerfContext,
    login: Option<u64>,
    visit: Option<u64>,
) -> Option<PerformanceProfile> {
    let state = native_perf_state(ctx);
    (state.context == Some(context) && state.login == login && state.drawer_visit == visit)
        .then_some(state.selected)
        .flatten()
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn native_scale_edit_owner(ctx: &egui::Context, context: NativePerfContext,
    login: u64, visit: Option<u64>) -> Option<crate::odin_sway::game_scaling::NativeForegroundProof> {
    let state = native_perf_state(ctx);
    (state.context == Some(context) && state.login == Some(login) && state.drawer_visit == visit)
        .then_some(state.scaling_edit_owner).flatten()
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn native_drawer_filter_revision(
    ctx: &egui::Context, context: NativePerfContext, login: u64, visit: u64,
) -> Option<u64> {
    let state = native_perf_state(ctx);
    (state.context == Some(context) && state.login == Some(login) && state.drawer_visit == Some(visit))
        .then_some(state.filter_revision)
}

fn publish_native_perf<T: Copy + Eq>(
    ctx: &egui::Context,
    context: NativePerfContext,
    incoming: Option<NativePerfFeedback<T>>,
    observed_at: Option<Instant>,
    field: fn(&PerformanceProfile) -> T,
    lane: fn(&mut NativePerfUi) -> &mut NativePerfLane<T>,
    clock_release: bool,
) -> bool {
    let Some(changed) = ctx.data_mut(|d| {
        let id = egui::Id::unique(NATIVE_PERF_UI_KEY);
        let mut state = d.get_temp::<NativePerfUi>(id)?;
        if state.context != Some(context) { return None; }
        let selection = state.selected?;
        let changed = lane(&mut state).publish_with_receipt_clock(
            context, field(&selection), incoming, observed_at, clock_release,
        )?;
        if changed { d.insert_temp(id, state); }
        Some(changed)
    }) else { return false };
    if changed {
        ctx.request_repaint();
        if let Some(at) = observed_at.filter(|_| incoming.is_some_and(|f|
            native_phase_uses_receipt_clock(f.phase, clock_release))) {
            // One wake for each accepted new proof. A duplicate or replay into
            // another context can never extend that original deadline.
            ctx.request_repaint_after(NATIVE_RENDER_FRESH.saturating_sub(at.elapsed()));
        }
    }
    true
}

/// Authenticated Vulkan chain and independent shading evidence. No FPS input.
pub(crate) fn publish_native_half_rate_at(
    ctx: &egui::Context,
    context: NativePerfContext,
    incoming: Option<(NativePerfFeedback<bool>, Instant)>,
) -> bool {
    publish_native_half_rate_observation_at(ctx, context, incoming, None)
}

pub(crate) fn publish_native_half_rate_observation_at(
    ctx: &egui::Context,
    context: NativePerfContext,
    incoming: Option<(NativePerfFeedback<bool>, Instant)>,
    reason: Option<(client::ingame::wire::HalfRateReason, Instant)>,
) -> bool {
    let now = Instant::now();
    let wake = super::current_wake_epoch();
    let Some((accepted, changed, readback, reason)) = ctx.data_mut(|d| {
        let id = egui::Id::unique(NATIVE_PERF_UI_KEY);
        let mut state = d.get_temp::<NativePerfUi>(id)?;
        let woke = state.observe_half_rate_wake(wake, now);
        let accepted = if state.context == Some(context) {
            state.selected.and_then(|p| state.publish_half_rate(context, p.half_rate_shading, incoming, now))
        } else { None };
        let mut changed = woke || accepted == Some(true);
        if accepted.is_some() {
            let next = incoming.zip(reason).and_then(|((feedback, _), (why, at))|
                (state.half_rate.feedback == Some(feedback) && half_rate_readback_fresh(at, now)
                    && state.half_rate_wake_floor.is_none_or(|floor| at >= floor)
                    && !matches!(feedback.phase, NativePerfPhase::Partial { .. } | NativePerfPhase::Applied { .. }
                        | NativePerfPhase::Restored | NativePerfPhase::NextLaunch))
                    .then_some((feedback, why, at)));
            if state.half_rate_reason != next {
                changed = true;
                state.half_rate_reason = next;
            }
        }
        let readback = state.half_rate_readback;
        if changed { d.insert_temp(id, state); }
        Some((accepted.is_some(), changed, readback, state.half_rate_reason))
    }) else { return false };
    if changed {
        ctx.request_repaint();
        if let Some(readback) = readback {
            ctx.request_repaint_after(NATIVE_RENDER_FRESH.saturating_sub(now.saturating_duration_since(readback.at)));
        }
        if let Some((_, _, at)) = reason {
            ctx.request_repaint_after(NATIVE_RENDER_FRESH.saturating_sub(now.saturating_duration_since(at)));
        }
    }
    accepted
}

#[cfg(test)]
fn publish_native_half_rate(
    ctx: &egui::Context, context: NativePerfContext, incoming: Option<NativePerfFeedback<bool>>,
) -> bool {
    publish_native_half_rate_at(ctx, context, incoming.map(|f| (f, Instant::now())))
}

/// Called only by the authenticated Wayland geometry owner after matching the
/// actual surface/configure/output receipt, never from a scaling env variable.
pub(crate) fn publish_native_scaling(
    ctx: &egui::Context,
    context: NativePerfContext,
    incoming: Option<NativePerfFeedback<ScalingMode>>,
) -> bool {
    let accepted = publish_native_perf(ctx, context, incoming, None, |p| p.scaling_mode, |s| &mut s.scaling, false);
    if accepted && incoming.is_none() {
        ctx.data_mut(|d| {
            let id = egui::Id::unique(NATIVE_PERF_UI_KEY);
            if let Some(mut state) = d.get_temp::<NativePerfUi>(id) {
                if state.context == Some(context) {
                    state.scaling_view = NativeScalingView::default();
                    state.scaling_retry_requested = None;
                    d.insert_temp(id, state);
                }
            }
        });
    }
    accepted
}

fn scaling_ui_matches(state: &NativePerfUi, context: NativePerfContext, login: u64,
    visit: Option<u64>, desired: ScalingMode) -> bool {
    login != 0 && state.context == Some(context) && state.login == Some(login)
        && state.drawer_visit == visit && state.selected.is_some_and(|p| p.scaling_mode == desired)
}

/// Only the actual current native owner publishes this associated outcome,
/// readiness and history. Rejection remains visible when a new lease becomes
/// ready, until the user explicitly requests a new ticket.
pub(crate) fn publish_native_scaling_view(
    ctx: &egui::Context, context: NativePerfContext, login: u64, visit: Option<u64>,
    desired: ScalingMode, feedback: Option<NativePerfFeedback<ScalingMode>>, mut view: NativeScalingView,
) -> bool {
    let accepted = ctx.data_mut(|d| {
        let id = egui::Id::unique(NATIVE_PERF_UI_KEY);
        let mut state = d.get_temp::<NativePerfUi>(id)?;
        if !scaling_ui_matches(&state, context, login, visit, desired) { return None; }
        let changed = state.scaling.publish_at(context, desired, feedback, None)?;
        if let Some(offer) = view.retry {
            if offer.ready.context != context || offer.attempt.context != context
                || offer.desired != desired || offer.ready.request_id != 0 || offer.attempt.request_id == 0
                || offer.ready.connection_generation == 0 || offer.ready.output_generation == 0
                || offer.ready.resource_generation == 0 {
                return None;
            }
        }
        view.sampled_filter = view.sampled_filter.filter(|p|
            state.selected.is_some_and(|s| p.is_current(context, desired, s.scaling_filter))
                && feedback.is_some_and(|f| f.ticket == p.ticket
                    && f.phase == (NativePerfPhase::Applied { sequence: u64::from(p.commit) })));
        let view_changed = state.scaling_view != view;
        if state.scaling_view.retry != view.retry {
            state.scaling_retry_requested = None;
        }
        state.scaling_view = view;
        if changed || view_changed { d.insert_temp(id, state); }
        Some(changed || view_changed)
    });
    if accepted == Some(true) { ctx.request_repaint(); }
    accepted.is_some()
}

fn queue_native_scaling_retry(ctx: &egui::Context, context: NativePerfContext,
    login: u64, visit: Option<u64>, offer: NativeScaleRetry) -> bool {
    ctx.data_mut(|d| {
        let id = egui::Id::unique(NATIVE_PERF_UI_KEY);
        let Some(mut state) = d.get_temp::<NativePerfUi>(id) else { return false; };
        if !scaling_ui_matches(&state, context, login, visit, offer.desired)
            || state.scaling_view.retry != Some(offer) || state.scaling_retry_requested.is_some() {
            return false;
        }
        state.scaling_retry_requested = Some(offer);
        d.insert_temp(id, state);
        true
    })
}

pub(crate) fn take_native_scaling_retry(ctx: &egui::Context, context: NativePerfContext,
    login: u64, visit: Option<u64>, expected: Option<NativeScaleRetry>) -> bool {
    ctx.data_mut(|d| {
        let id = egui::Id::unique(NATIVE_PERF_UI_KEY);
        let Some(mut state) = d.get_temp::<NativePerfUi>(id) else { return false; };
        let Some(offer) = state.scaling_retry_requested.take() else { return false; };
        let accepted = expected == Some(offer) && state.scaling_view.retry == Some(offer)
            && scaling_ui_matches(&state, context, login, visit, offer.desired);
        d.insert_temp(id, state);
        accepted
    })
}

/// Only the pacing executor can acknowledge the independent limiter request.
pub(crate) fn publish_native_frame_pacing_at(
    ctx: &egui::Context,
    context: NativePerfContext,
    incoming: Option<(NativePerfFeedback<FpsLimit>, Instant)>,
) -> bool {
    publish_native_perf(ctx, context, incoming.map(|v| v.0), incoming.map(|v| v.1),
        |p| p.fps_limit, |s| &mut s.frame_pacing, false)
}

/// The current authoritative foreground disappeared, independently of
/// whether it ever had a native pacing lane. Do not retain launch provenance.
pub(crate) fn retire_native_frame_limit_scope(ctx: &egui::Context, context: NativePerfContext) {
    let changed = ctx.data_mut(|d| {
        let id = egui::Id::unique(NATIVE_PERF_UI_KEY);
        let Some(mut state) = d.get_temp::<NativePerfUi>(id) else { return false };
        if state.context != Some(context) || state.frame_limit_launch.take().is_none() {
            return false;
        }
        state.frame_pacing.retire(false);
        d.insert_temp(id, state);
        true
    });
    if changed { ctx.request_repaint(); }
}

/// Called from ROOT's existing authenticated render publication. The sealed
/// foreground is required even when there is no Vulkan hook or its reply is
/// absent. The lookup and pacing reply are not interchangeable evidence.
pub(crate) fn publish_native_frame_limit_scope(
    ctx: &egui::Context,
    source: crate::overlay::ManagedRenderIntent,
    login: u64,
    visit: Option<u64>,
    pacing: Option<(NativePerfFeedback<FpsLimit>, Instant)>,
) {
    let scope = source.scope;
    publish_native_frame_limit_from(ctx, scope, Some(source.foreground_lease), login, visit, pacing, Instant::now(), || {
        client::perf_profile::managed_launch_frame_limit_source(
            scope.owner, login, scope.app_id, scope.playing_revision,
            scope.peer_pid, scope.peer_start_ticks,
        )
    });
}

#[cfg(test)]
fn publish_native_frame_limit_with(
    ctx: &egui::Context,
    scope: crate::overlay::ManagedRenderScope,
    login: u64,
    visit: Option<u64>,
    pacing: Option<(NativePerfFeedback<FpsLimit>, Instant)>,
    now: Instant,
    lookup: impl FnOnce() -> Option<LaunchFrameLimitSource>,
) {
    publish_native_frame_limit_from(ctx, scope, None, login, visit, pacing, now, lookup);
}

fn publish_native_frame_limit_from(
    ctx: &egui::Context,
    scope: crate::overlay::ManagedRenderScope,
    lease: Option<(u64, u32)>,
    login: u64,
    visit: Option<u64>,
    pacing: Option<(NativePerfFeedback<FpsLimit>, Instant)>,
    now: Instant,
    lookup: impl FnOnce() -> Option<LaunchFrameLimitSource>,
) {
    let context = NativePerfContext {
        owner: scope.owner, app: scope.app_id, playing_revision: scope.playing_revision,
    };
    let matches_view = |s: NativePerfUi| {
        s.context == Some(context) && s.login == Some(login) && s.drawer_visit == visit
    };
    if login == 0 || scope.owner == 0 || scope.app_id == 0 || scope.playing_revision == 0
        || scope.output_generation == 0 || scope.peer_pid <= 1 || scope.peer_start_ticks == 0
    {
        return;
    }
    let view = native_perf_state(ctx);
    if !matches_view(view) || view.selected.is_none() { return; }
    // Use the same bound as the native report; an immutable spawn snapshot
    // need not repeat an authenticated process-tree lookup on every ROOT tick.
    // Never reuse it when the owner/visit/peer/output changes.
    let cached = view.frame_limit_launch.filter(|s| s.scope == scope && s.lease == lease
        && now.saturating_duration_since(s.checked_at) < NATIVE_RENDER_FRESH);
    let (source, checked_at) = cached.map_or_else(|| (lookup(), now), |s| (s.source, s.checked_at));
    let changed = ctx.data_mut(|d| {
        let id = egui::Id::unique(NATIVE_PERF_UI_KEY);
        let Some(mut state) = d.get_temp::<NativePerfUi>(id) else { return false };
        if !matches_view(state) { return false; }
        let Some(selection) = state.selected else { return false };
        let old = state.frame_limit_launch;
        if old.is_some_and(|s| s.published_at > now) { return false; }
        let same_authority = old.is_some_and(|s| s.scope == scope && s.lease == lease && s.source == source);
        let source_was_stale = old.is_some_and(|s|
            now.saturating_duration_since(s.published_at) >= NATIVE_RENDER_FRESH);
        if !same_authority {
            state.frame_pacing.retire(false);
        }
        let mut receipt_at = old.filter(|_| same_authority).and_then(|s| s.receipt_at);
        let pacing_changed = match pacing {
            Some((feedback, at)) if feedback.ticket.output_generation == scope.output_generation
                && feedback.ticket.context == context
                && feedback.desired == selection.fps_limit
                && now.checked_duration_since(at).is_some_and(|age| age < NATIVE_RENDER_FRESH) =>
            {
                let accepted = state.frame_pacing.publish_at(
                    context, selection.fps_limit, Some(feedback), Some(at),
                );
                if accepted == Some(true) || accepted == Some(false)
                    && !matches!(feedback.phase, NativePerfPhase::Applied { .. } | NativePerfPhase::Restored)
                {
                    receipt_at = Some(at);
                }
                accepted == Some(true)
            }
            // A late or mismatching reply cannot replace newer evidence.
            Some(_) => false,
            // An explicit absent current lane does withdraw the old receipt,
            // not the independently verified static launch source.
            None => {
                let changed = receipt_at.take().is_some();
                state.frame_pacing.retire(false);
                changed
            }
        };
        state.frame_limit_launch = Some(NativeFrameLimitSample {
            scope, lease, source, checked_at, published_at: now, receipt_at,
        });
        d.insert_temp(id, state);
        !same_authority || source_was_stale || pacing_changed
    });
    if changed { ctx.request_repaint(); }
}

impl NativePerfUi {
    fn scaling_for_paint(self, desired: ScalingMode) -> (bool, NativePerfPhase, NativeScalingView) {
        let view = self.scaling_view;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let current = self.context.zip(self.login).and_then(|(c, l)| {
                let scope = crate::odin_sway::game_scaling::Scope::new(c.owner, l, c.app, c.playing_revision)?;
                Some((c, crate::odin_sway::game_scaling::current_readback(scope)))
            });
            if let Some((context, current)) = current {
                return scale_readback_for_paint(desired, context, current, self.scaling.feedback, view);
            }
            return (false, NativePerfPhase::Unavailable, NativeScalingView::default());
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            let (can_edit, phase) = self.scaling.view(desired);
            (can_edit, phase, view)
        }
    }

    fn frame_limit_for_paint(self, target: FpsLimit, now: Instant) -> (
        Option<LaunchFrameLimitSource>, NativePerfPhase, Option<Duration>,
    ) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !self.frame_limit_launch.zip(self.login).is_some_and(|(sample, login)|
            sample.lease.is_some_and(|lease| crate::odin_sway::game_scaling::render_scope_is_live(
                login, sample.scope, lease, now)))
        {
            return (None, NativePerfPhase::Unavailable, None);
        }
        self.frame_limit_at(target, now)
    }

    fn frame_limit_at(self, target: FpsLimit, now: Instant) -> (
        Option<LaunchFrameLimitSource>, NativePerfPhase, Option<Duration>,
    ) {
        let expiry = |at| now.checked_duration_since(at)
            .and_then(|age| NATIVE_RENDER_FRESH.checked_sub(age))
            .filter(|remaining| !remaining.is_zero());
        let Some((sample, until)) = self.frame_limit_launch
            .and_then(|sample| expiry(sample.published_at).map(|until| (sample, until)))
        else { return (None, NativePerfPhase::Unavailable, None) };
        let Some(receipt_until) = sample.receipt_at.and_then(expiry)
        else { return (sample.source, NativePerfPhase::Unavailable, Some(until)) };
        (sample.source, self.frame_pacing.view_at(target, now).1, Some(until.min(receipt_until)))
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn scale_readback_for_paint(desired: ScalingMode, context: NativePerfContext,
    current: crate::odin_sway::game_scaling::Status, cached: Option<NativePerfFeedback<ScalingMode>>,
    mut view: NativeScalingView) -> (bool, NativePerfPhase, NativeScalingView) {
    use crate::odin_sway::game_scaling::{FailureKind, Mode, Status};
    use NativePerfPhase as P;
    let mode = match desired {
        ScalingMode::Auto => Mode::Auto, ScalingMode::Integer => Mode::Integer, ScalingMode::Fit => Mode::Fit,
        ScalingMode::Stretch => Mode::Stretch, ScalingMode::Fill => Mode::Fill,
    };
    let matches = |ticket, phase| cached.is_some_and(|received|
        received.ticket == filter_ticket(context, ticket) && received.desired == desired && received.phase == phase);
    let retry_ready = match current {
        Status::Ready(t) => Some(t),
        Status::Failed { failure, retry_ready } if failure.mode == mode => retry_ready,
        _ => None,
    };
    view.retry = view.retry.filter(|offer| offer.desired == desired
        && retry_ready.is_some_and(|ticket| offer.ready == filter_ticket(context, ticket)));
    let (editable, phase) = match current {
        Status::Ready(_) => (true, if view.awaiting_application { P::Selected } else { P::Ready }),
        Status::Applied(receipt) => {
            let applied = P::Applied { sequence: u64::from(receipt.commit) };
            (true, if receipt.mode == mode && receipt.commit != 0 && matches(receipt.ticket, applied) {
                applied
            } else { P::Selected })
        }
        Status::Pending { ticket, mode: active } if active == mode && matches(ticket, P::Pending) =>
            (false, P::Pending),
        Status::Failed { failure, .. } if failure.mode == mode => {
            let phase = match failure.kind {
                FailureKind::Rejected => P::Rejected, FailureKind::TimedOut => P::TimedOut,
                FailureKind::Unconfirmed => P::Unavailable,
            };
            (view.retry.is_some(), if matches(failure.ticket, phase) { phase } else { P::Unavailable })
        }
        _ => (false, P::Unavailable),
    };
    (editable, phase, view)
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn w52_qam_scaling_paint_requires_the_current_receipt_and_keeps_saved_intent_separate() {
    use crate::odin_sway::game_scaling::{Failure, FailureKind, Mode, Receipt, Rect, Status, Ticket};
    use NativePerfPhase as P;
    let c = NativePerfContext { owner: 7, app: 11, playing_revision: 13 };
    let t = Ticket { connection_generation: 17, output_generation: 19, resource_generation: 23, seq: 29 };
    let rect = Rect { x: 0, y: 0, width: 640, height: 480 };
    let r = Receipt { ticket: t, mode: Mode::Fit, filter: None, source: rect, destination: rect, commit: 31 };
    let applied = P::Applied { sequence: 31 };
    let cached = Some(NativePerfFeedback { ticket: filter_ticket(c, t), desired: ScalingMode::Fit, phase: applied });
    let restored = NativeScalingView { awaiting_application: true, ..Default::default() };
    assert_eq!(scale_readback_for_paint(ScalingMode::Fit, c, Status::Applied(r), cached, restored).1, applied);
    assert_eq!(scale_readback_for_paint(ScalingMode::Fill, c, Status::Applied(r), cached, restored).1, P::Selected);
    for retired in [
        Status::NoManagedForeground,
        Status::ProviderUnavailable,
        Status::Checking,
        Status::ResolutionPending,
    ] {
        let (editable, phase, view) = scale_readback_for_paint(ScalingMode::Fit, c, retired, cached, restored);
        assert!(!editable);
        assert_eq!(phase, P::Unavailable);
        assert!(view.awaiting_application, "closing/reopening must not turn saved into applied");
    }
    let replacement = Ticket { resource_generation: 37, seq: 0, ..t };
    let status = Status::Ready(replacement);
    assert_eq!(scale_readback_for_paint(ScalingMode::Fit, c, status, cached, restored).1, P::Selected);
    let replaced = Receipt { ticket: Ticket { seq: 1, ..replacement }, ..r };
    for receipt in [replaced, Receipt { commit: 32, ..r }, Receipt { commit: 0, ..r }] {
        let status = Status::Applied(receipt);
        assert_eq!(scale_readback_for_paint(ScalingMode::Fit, c, status, cached, restored).1, P::Selected);
    }
    let old_offer = NativeScaleRetry { ready: filter_ticket(c, Ticket { seq: 0, ..t }),
        attempt: filter_ticket(c, t), desired: ScalingMode::Fit };
    let status = Status::Failed { failure: Failure { ticket: t, mode: Mode::Fit, kind: FailureKind::TimedOut },
        retry_ready: Some(replacement) };
    let (_, phase, view) = scale_readback_for_paint(ScalingMode::Fit, c, status, cached,
        NativeScalingView { retry: Some(old_offer), ..restored });
    assert!(view.retry.is_none());
    assert_ne!(phase, applied);
}

#[cfg(test)]
fn publish_native_frame_pacing(
    ctx: &egui::Context, context: NativePerfContext, incoming: Option<NativePerfFeedback<FpsLimit>>,
) -> bool {
    publish_native_frame_pacing_at(ctx, context, incoming.map(|f| (f, Instant::now())))
}

pub(super) fn native_phase_caption(phase: NativePerfPhase) -> &'static str {
    match phase {
        NativePerfPhase::Selected => t!("Selected; awaiting a matching request"),
        NativePerfPhase::Ready => t!("Available for this game"),
        NativePerfPhase::NextLaunch => t!("Can apply on the next game start"),
        NativePerfPhase::Pending => t!("Waiting for a runtime receipt"),
        NativePerfPhase::Applied { .. } => t!("Applied to this game"),
        NativePerfPhase::Partial { .. } => t!("Only partly applied to this game"),
        NativePerfPhase::Rejected => t!("The current request was rejected"),
        NativePerfPhase::TimedOut => t!("The runtime response timed out"),
        NativePerfPhase::Unavailable => t!("Not available for this game"),
        NativePerfPhase::Delegated => t!("Managed by another renderer or launch option"),
        NativePerfPhase::Restored => t!("Original game settings restored"),
    }
}

// Paint a disabled, pending/paused, or unread Steam performance slider with an
// unfilled rail only (no selected thumb, blue active fill, or focus/edit target).
fn disabled_steam_perf_slider(
    rows: &mut DrawerRows<'_>,
    label: &str,
    ticks: &[&str],
    reason: super::PerfUnavailableReason,
) {
    use super::super::steam_ui::qam::performance::{
        disabled_performance_slider_height, paint_disabled_performance_slider,
    };
    let s = rows.s;
    let width = rows.span.span() + 2.0 * QAM_CONTENT_PAD_X * s;
    let stops = if ticks.len() == 2 {
        ticks
    } else {
        super::steam_perf_tick_labels(rows, (!ticks.is_empty()).then_some(ticks)).unwrap_or(&[])
    };
    let height = disabled_performance_slider_height(
        rows.ui.painter(), width, s, label, reason.label(), (2..=8).contains(&stops.len()),
    );
    let rect = super::steam_qam_field_rect(rows, height);
    let clip = rows.clip.intersect(rows.ui.clip_rect()).intersect(rows.ui.painter().clip_rect());
    if !rect.intersect(clip).is_positive() {
        return;
    }
    let painter = rows.ui.painter().with_clip_rect(clip);
    paint_disabled_performance_slider(&painter, rect, label, reason.label(), stops, s, rows.ui.opacity());
}

// Paint the normal configuration shapes without claiming a stored value,
// registering a mutation target, or talking to the runtime while loading.
fn unread_steam_profile(rows: &mut DrawerRows<'_>, has_app: bool, basic: bool,
    native_system_power: bool, reason: super::PerfUnavailableReason) -> bool {
    use super::{qa_disabled_perf_choice, qa_unread_perf_toggle};
    disabled_steam_perf_slider(rows, t!("Performance overlay level"),
        &[t!("Off"), "1", "2", "3", "4"], reason);
    if !basic && has_app {
        qa_unread_perf_toggle(rows, qa_id("perf-profile-per-game"), icons::TAG, t!("Use per-game profile"), reason);
    }
    qa_steam_perf_preset(rows, Step { item: None, delta: 0 }, t!("Performance profile"), reason.label(), false);
    let next = basic ^ (view_mode_button(rows, if basic { t!("Advanced View") } else { t!("Basic View") })
        && super::fence_qam_perf_boundary(rows, super::QamPerfBoundary::View { old_basic: basic }));
    if basic {
        return next;
    }

    performance_settings_title(rows);
    disabled_steam_perf_slider(rows, t!("FPS limit"), &["24", "120"], reason);
    for (icon, label) in [
        (FPS_TOGGLE_ICON, t!("Disable Frame Limit")),
        (TEARING_ICON, t!("Allow tearing")),
        (HALF_RATE_ICON, t!("Half-rate shading")),
        (GPU_CLOCK_ICON, t!("Manual GPU clock")),
    ] {
        disabled_native_toggle(rows, icon, label, None, reason.label());
    }
    if native_system_power {
        native_tdp_controls(rows, None);
    }
    qa_disabled_perf_choice(rows, icons::MONITOR, t!("Refresh rate"), reason);
    let modes = QAM_SCALING_MODES.map(scaling_mode_label);
    disabled_steam_perf_slider(rows, t!("Scaling mode"), &modes, reason);
    disabled_steam_perf_slider(rows, t!("Scaling filter"),
        &ScalingFilter::PRIMARY_FILTERS.map(primary_filter_label), reason);
    qa_unread_perf_toggle(rows, qa_id("perf-profile-integer-filter"), icons::MONITOR,
        t!("Integer scaling filter"), reason);
    disabled_steam_perf_slider(rows, t!("Sharpness"), &[], reason);
    qa_unread_perf_toggle(rows, qa_id("perf-launcher-hud"), icons::EYE, t!("Show Perf Overlay in Steam"), reason);
    qa_perf_reset(rows, false);
    next
}

fn disabled_native_toggle(rows: &mut DrawerRows<'_>, icon: &str, label: &str,
    selected: Option<bool>, reason: &str) {
    let width = rows.span.span() + 2.0 * QAM_CONTENT_PAD_X * rows.s;
    let body = DisabledToggleRow::measure(rows.ui.painter(), width, rows.s, icon, label, reason);
    let rect = super::steam_qam_field_rect(rows, body.height());
    let painter = rows.ui.painter().with_clip_rect(rows.ui.painter().clip_rect()
        .intersect(rows.ui.clip_rect()).intersect(rows.clip));
    body.paint(&painter, rect, icon, selected, rows.ui.opacity());
}

// Scope is part of the proof: opening a different game that inherits the
// same Global preset must not display another game's receipt.
fn rate_receipt_context(
    context: Option<NativePerfContext>, active_app: Option<AppId>, current_view: bool, live_scope: bool,
) -> Option<NativePerfContext> {
    context.filter(|scope| current_view && live_scope && Some(scope.app) == active_app)
}

/// The disabled runtime row remains read-only. This separate one-way action
/// reuses the existing half-rate row identity and settled QAM gesture fence
/// with a *different*, preference-only proof; neither old live toggles nor
/// directional/held edits are accepted.
fn half_rate_clear_action(rows: &mut DrawerRows<'_>, proof: egui::Id) -> bool {
    let item = qa_id("perf-profile-half-rate-shading");
    super::qam_perf_half_rate_proof(rows.ui.ctx(), Some(proof));
    let rect = super::steam_qam_field_rect(rows, 48.0);
    let clip = if rows.active { rows.clip } else { egui::Rect::NOTHING };
    let hit = rows.focus.item(rows.ui, item, rect, clip, rows.place);
    let label = t!("Turn off saved half-rate shading");
    super::steam_skin_panels::paint_qam_action_row(rows.ui.painter(), rect,
        HALF_RATE_ICON, label, "", hit.focused, false, rows.s,
        &super::steam_skin_panels::SteamSkinPalette::steam_deck_dark());
    if hit.focused { super::offer_qam_reader(rows, item, label); }
    super::qam_perf_row_edit(rows, Step { item: None, delta: 0 }, item, rect, &hit)
        .is_some_and(|direction| direction > 1)
}

fn tearing_control_caption(
    edited: bool, future_only: bool, selected: bool, launch_opt_in: Option<bool>,
    observation: Option<crate::overlay::TearingView>,
) -> &'static str {
    use crate::overlay::TearingView;
    // The launch authorization is frozen: turning on now cannot mint it.
    // Turning off may instead restore an already owned hint without restarting.
    if selected && launch_opt_in == Some(false) {
        return t!("Restart the game to apply launch preferences.");
    }
    if edited && !future_only {
        return native_phase_caption(NativePerfPhase::Selected);
    }
    match observation {
        // The renderer authenticated sending a hint, not the resulting scanout.
        Some(TearingView::EnableSent) => t!("Enable hint sent to game surface"),
        Some(TearingView::RestoreSent) => t!("Restore hint sent to game surface"),
        Some(TearingView::Pending) => t!("Waiting for a runtime receipt"),
        Some(TearingView::Rejected) => t!("The current request was rejected"),
        // No ticket isn't evidence that the running process was authorized
        // for this feature, or that a restart would solve an arbitrary failure.
        Some(TearingView::Unconfirmed) => t!("Not confirmed"),
        None if future_only => t!("Can apply on the next game start"),
        None => t!("Not confirmed"),
    }
}

fn half_rate_observation_caption(reason: client::ingame::wire::HalfRateReason, phase: NativePerfPhase) -> &'static str {
    use client::ingame::wire::HalfRateReason::*;
    match reason {
        Unknown => t!("Shading opportunity not confirmed"),
        FeatureNotEnabled => t!("Fragment shading feature not verified as enabled"),
        RateUnavailable => t!("Required shading rate is unavailable"),
        TargetUnknown => t!("No verified rendering target"),
        ApplicationOwned => t!("Game controls its own shading rate"),
        NoObservedOpportunity => t!("No compatible pipeline creation observed"),
        PrebuiltWithoutGrant => t!("Compatible pipelines lack a current authorized variant"),
        VariantFailed => t!("Private pipeline creation failed"),
        WaitingForDraw if phase == NativePerfPhase::TimedOut => t!("No matching draw observed before the deadline"),
        WaitingForDraw => t!("Waiting for a matching draw"),
        WaitingForSubmit if phase == NativePerfPhase::TimedOut => t!("No verified shaded submission before the deadline"),
        WaitingForSubmit => t!("Waiting for verified shaded submission"),
    }
}

fn half_rate_control_caption(phase: NativePerfPhase) -> &'static str {
    if phase == NativePerfPhase::NextLaunch {
        // This is a renderer admission receipt for this exact choice, not an
        // inference from the environment or advertised Vulkan capabilities.
        t!("Restart the game to apply launch preferences.")
    } else if phase == NativePerfPhase::TimedOut {
        // No proof before the deadline is not a driver rejection. Older peers
        // report no diagnostic; preserve that uncertainty instead of guessing.
        t!("Shading effect not confirmed")
    } else {
        native_phase_caption(phase)
    }
}

fn can_prepare_rate_preferences(native_host: bool, authenticated: bool, running_inherits: bool) -> bool {
    native_host && authenticated && !running_inherits
}

fn unavailable_half_rate_reason(native_build: bool, running: Option<AppId>,
    selected: Option<AppId>, phase: NativePerfPhase) -> &'static str {
    if !native_build {
        t!("Unavailable on this platform")
    } else if running.is_none() {
        t!("Start a game first")
    } else if running != selected {
        t!("Return to game")
    } else {
        half_rate_control_caption(phase)
    }
}

// This native Odin advanced group follows the stock Manual GPU row.
// An unverified System limit has no value
// or set/release authority: paint the real switch outline and an empty rail,
// not an Off toggle, invented watt range, or a thumb at the minimum.
fn native_tdp_controls(rows: &mut DrawerRows<'_>, observed_profile: Option<ArmadaPowerProfile>) {
    use super::super::steam_skin::{SpMetrics, SpPalette};
    use super::super::steam_ui::primitives::compute_sp_slider_geometry;

    disabled_native_toggle(rows, TDP_ICON, "TDP", None, native_tdp_note());
    if let Some(profile) = observed_profile {
        // This is the actual fresh Power1.Profile readback, not the picked
        // preset, a successful write acknowledgement, or an inferred wattage.
        rows.note(&t!("Active power profile: {profile}", profile = profile.label(i18n::language())));
        rows.note(t!("Use a performance profile for policy, not watts."));
    }

    // Match a standard no-tick QAM slider's field and rail geometry. The
    // ordinary value painter always adds a thumb, even at fraction 0; here
    // only its value-independent track is appropriate. No input target,
    // retained selection, or action survives a missing readback/provider.
    let rect = super::steam_qam_field_rect(rows, 64.0);
    let clip = rect.intersect(rows.clip).intersect(rows.ui.clip_rect());
    if !clip.is_positive() { return; }
    let s = rows.s;
    let pad = (16.0 * s).min(rect.width() * 0.16);
    let slider_s = s.max((rect.width() / 300.0).min(s * 1.3).min(4.0));
    let h = (SpMetrics::SLIDER_TRACK_HEIGHT * slider_s).max(4.0);
    let extent = (SpMetrics::SLIDER_HANDLE_DIAMETER * 0.5 + SpMetrics::SLIDER_FOCUS_HALO_PX) * slider_s;
    let y = rect.bottom() - (18.0 * s).max(extent);
    let bar = egui::Rect::from_min_size(pos2(rect.left() + pad, y - h * 0.5),
        vec2((rect.width() - 2.0 * pad).max(1.0), h));
    let geometry = compute_sp_slider_geometry(bar, 0.0, slider_s);
    let mut painter = rows.ui.painter().with_clip_rect(clip.intersect(rows.ui.painter().clip_rect()));
    painter.set_opacity(rows.ui.opacity() * 0.55);
    paint::line(&painter, pos2(rect.left() + pad, rect.top() + 20.0 * s),
        Align2::LEFT_CENTER, t!("Power limit"), w::font_semibold(16.0 * s),
        SteamSkinPalette::steam_deck_dark().text_primary, bar.width());
    if geometry.track.is_positive() {
        painter.rect_filled(geometry.track, paint::radius(geometry.track_radius), SpPalette::SLIDER_TRACK_UNFILLED);
    }
}

fn native_tdp_note() -> &'static str {
    use armada_power::managed_limit::{power_limit_readout, PowerDomain, PowerLimitAvailability};
    // A setter name, GPU frequency, battery draw, or an observed profile
    // supplies neither the legal mW range nor the current limit for any domain.
    match (
        power_limit_readout(PowerDomain::Cpu).availability,
        power_limit_readout(PowerDomain::Gpu).availability,
        power_limit_readout(PowerDomain::System).availability,
    ) {
        (PowerLimitAvailability::NoVerifiedProvider, PowerLimitAvailability::NoVerifiedProvider,
         PowerLimitAvailability::NoVerifiedProvider) =>
            t!("No verified CPU, GPU or system power-limit range or readback."),
    }
}

// ---- QAM Performance tab controller ----

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ConflictProbeScope {
    app: Option<AppId>,
    playing_revision: u64,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ConflictProbeTag {
    scope: ConflictProbeScope,
    request: u64,
}

#[cfg(target_os = "linux")]
#[derive(Debug)]
struct ConflictProbeReply {
    tag: ConflictProbeTag,
    plugins: Vec<String>,
    tweaks_active: bool,
}

#[cfg(target_os = "linux")]
struct PendingConflictProbe {
    tag: ConflictProbeTag,
    rx: oneshot::Receiver<ConflictProbeReply>,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ReceiptTag {
    owner: u64,
    login: u64,
    running: Option<AppId>,
    revision: u64,
    expected: ProfileScope,
}

#[cfg(target_os = "linux")]
#[derive(Default)]
struct ScopeReceiptProbe {
    tag: Option<ReceiptTag>,
    pending: Option<oneshot::Receiver<(ReceiptTag, Result<Option<client::armada_session::ArmadaPerfState>, String>)>>,
    tracker: client::perf_profile::ArmadaScopeReadback,
    last: Option<client::perf_profile::ArmadaScopeReceipt>,
    attempts: u8,
    next: Option<Instant>,
}

#[cfg(target_os = "linux")]
impl ScopeReceiptProbe {
    fn bind(&mut self, tag: ReceiptTag) {
        if self.tag != Some(tag) {
            self.pending = None;
            self.last = None;
            self.attempts = 0;
            self.next = None;
            self.tag = Some(tag);
        }
    }

    fn accept(&mut self, tag: ReceiptTag,
        sample: Result<Option<client::armada_session::ArmadaPerfState>, String>) {
        if self.tag != Some(tag) { return; }
        use client::perf_profile::ArmadaScopeReceipt as R;
        let receipt = match sample {
            Ok(state) => self.tracker.observe(tag.expected, state.as_ref()),
            Err(_) => R::Unconfirmed,
        };
        if self.last != Some(receipt) {
            tracing::info!(target: "aurora-perf", running = ?tag.running, revision = tag.revision,
                expected = ?tag.expected, ?receipt, "Armada scope readback");
            self.last = Some(receipt);
        }
    }

    fn poll(&mut self, tag: ReceiptTag, frame: &Frame<'_>, ctx: &egui::Context) {
        use client::perf_profile::ArmadaScopeReceipt as R;
        self.bind(tag);
        if let Some(mut rx) = self.pending.take() {
            match rx.try_recv() {
                Ok((issued, sample)) => self.accept(issued, sample),
                Err(oneshot::error::TryRecvError::Closed) => self.accept(tag, Err(String::new())),
                Err(oneshot::error::TryRecvError::Empty) => { self.pending = Some(rx); return; }
            }
        }
        // Bounded retries accommodate pidfd cleanup lag without turning missing
        // or malformed service data into success. Never send a privileged request.
        if self.attempts >= 5 || matches!(self.last, Some(R::OverrideFor(_) | R::GlobalObserved | R::GlobalRestored)) { return; }
        let now = Instant::now();
        if let Some(next) = self.next && next > now { ctx.request_repaint_after(next - now); return; }
        self.attempts += 1;
        self.next = Some(now + Duration::from_millis(500));
        let (tx, rx) = oneshot::channel();
        self.pending = Some(rx);
        let ctx = ctx.clone();
        frame.app._rt.spawn_blocking(move || {
            let sample = client::armada_session::read_default_perf_state();
            if tx.send((tag, sample)).is_ok() { ctx.request_repaint(); }
        });
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PresetOwner {
    user: u64,
    active_app: Option<AppId>,
    running: Option<AppId>,
    revision: u64,
    scope: ProfileScope,
}

/// One actual final, fully visible registration from the preset picker.
#[derive(Clone)]
pub(super) struct PresetPresented {
    pub(super) id: egui::Id,
    pub(super) rect: Rect,
    index: usize,
    checked: usize,
    context: egui::Context,
    viewport: egui::ViewportId,
    frame: u64,
    pass: u64,
    owner: PresetOwner,
    deadline: Instant,
    wake: u64,
}

impl PresetPresented {
    pub(super) fn for_context(&self,ctx:&egui::Context)->bool {
        let frame=ctx.cumulative_frame_nr();
        let pass=ctx.cumulative_pass_nr();
        // egui increments both after the final pass. This admits that
        // completed paint for QA/footer pickup, not a later unpainted pass.
        self.context == *ctx && self.viewport == ctx.viewport_id()
            && ((frame==self.frame && pass==self.pass)
                || (frame==self.frame.saturating_add(1) && pass==self.pass.saturating_add(1)))
            && !ctx.will_discard() && super::super::handoff::focused(ctx)
            && Instant::now()<self.deadline && self.wake==super::current_wake_epoch()
    }

    pub(super) fn matches_parent(&self,user:u64,running:Option<AppId>,revision:u64)->bool {
        user!=0 && self.owner.user==user && self.owner.running==running.filter(|&id|id!=0)
            && self.owner.revision==revision
    }

    pub(super) fn reader_label(&self)->String {
        if self.index==3 { return t!("Cancel").to_owned(); }
        let label=ArmadaPowerProfile::ALL[self.index].label(i18n::language());
        if self.index==self.checked { format!("{label}, {}",t!("Selected")) }
        else { label.to_owned() }
    }
}

/// A concrete pass, not merely a logical focus or an accessibility offer.
#[derive(Clone)]
struct PresetPaintPass {
    context: egui::Context,
    viewport: egui::ViewportId,
    frame: u64,
    pass: u64,
}

impl PresetPaintPass {
    fn current(ctx: &egui::Context) -> Self {
        Self {
            context: ctx.clone(),
            viewport: ctx.viewport_id(),
            frame: ctx.cumulative_frame_nr(),
            pass: ctx.cumulative_pass_nr(),
        }
    }

    fn immediately_before(&self, ctx: &egui::Context) -> bool {
        self.context == *ctx
            && self.viewport == ctx.viewport_id()
            && self.frame.checked_add(1) == Some(ctx.cumulative_frame_nr())
            && self.pass.checked_add(1) == Some(ctx.cumulative_pass_nr())
            && !ctx.will_discard()
    }
}

#[derive(Clone, Copy, PartialEq)]
struct PresetConfirmLayout {
    parent_generation: u64,
    owner: Option<PresetOwner>,
    ui: egui::Id,
    layer: egui::LayerId,
    screen: Rect,
    clip: Rect,
    scale: u32,
    pixels_per_point: u32,
    text_pct: u8,
    labels: egui::Id,
}

struct PresetConfirmPaint {
    pass: PresetPaintPass,
    layout: PresetConfirmLayout,
    row: egui::Id,
}

#[derive(Default)]
struct PresetPointerGate {
    painted: Option<(PresetPaintPass, PresetConfirmLayout)>,
    contact: Option<PresetConfirmLayout>,
}

impl PresetPointerGate {
    fn release(
        &mut self, ctx: &egui::Context, layout: Option<PresetConfirmLayout>,
        (pressed, released, down): (bool, bool, bool),
    ) -> bool {
        let adjacent = self.painted.as_ref().is_some_and(|(pass, before)|
            Some(*before) == layout && pass.immediately_before(ctx));
        if !adjacent || self.contact != layout {
            self.contact = None;
        }
        if pressed {
            self.contact = if adjacent { layout } else { None };
        }
        let admitted = released && self.contact.is_some();
        if released || !down {
            self.contact = None;
        }
        admitted
    }

    fn remember(&mut self, ctx: &egui::Context, layout: Option<PresetConfirmLayout>) {
        self.painted = layout.map(|layout| (PresetPaintPass::current(ctx), layout));
    }
}

#[derive(Default)]
pub(super) struct PresetDropdown {
    checked: Option<usize>,
    owner: Option<PresetOwner>,
    selection: Option<(PresetOwner, usize)>,
    expires_at: Option<Instant>,
    wake: Option<u64>,
    focus: Focus,
    unpresented_focus: Focus,
    presented: Option<PresetPresented>,
    // Only the actual picker output can authorize controller confirmation.
    // The reader witness is deliberately independent and may settle later.
    confirm_paint: Option<PresetConfirmPaint>,
    selection_pass: Option<PresetPaintPass>,
    pointer_gate: PresetPointerGate,
    last_confirm_layout: Option<PresetConfirmLayout>,
    reveal_after_refit: bool,
    // The unscrolled row origin from actual registered geometry. A changed
    // origin (wheel/drag/reveal/enter motion) must settle before offering it.
    last_layout: Option<(Rect, f64)>,
    dir: Option<Dir>,
    confirm: bool,
}

impl PresetDropdown {
    pub(super) fn open(&mut self, checked: usize) {
        *self = Self { checked: Some(checked), ..Default::default() };
    }

    fn open_for(&mut self, owner: PresetOwner, checked: usize) {
        self.open(checked);
        self.owner = Some(owner);
    }

    fn open_fresh(&mut self, owner: PresetOwner, checked: usize, expires_at: Instant, wake: u64) {
        self.open_for(owner, checked);
        self.expires_at = Some(expires_at);
        self.wake = Some(wake);
    }

    // A modal can own complete frames that do not draw Panel::show.
    fn retire_if_woke(&mut self, current_wake: u64) -> bool {
        if self.wake.is_some_and(|issued| issued != current_wake) {
            self.dismiss();
            return true;
        }
        false
    }

    fn owned_pending(&self) -> bool {
        self.owner.is_some() || self.selection.is_some()
    }

    pub(super) fn is_open(&self) -> bool {
        self.checked.is_some()
    }

    pub(super) fn dismiss(&mut self) {
        *self = Self::default();
    }

    pub(super) fn input(&mut self, press: Press) {
        self.presented = None;
        match press {
            Press::Move(dir @ (Dir::Up | Dir::Down)) => {
                self.dir = Some(dir);
                self.confirm = false;
            }
            Press::A => self.confirm = self.dir.is_none(),
            _ => {}
        }
    }

    pub(super) fn clear_presentation(&mut self) {
        self.presented = None;
        self.confirm_paint = None;
        self.pointer_gate = PresetPointerGate::default();
    }

    pub(super) fn presented(&self)->Option<&PresetPresented> {
        let proof=self.presented.as_ref()?;
        (self.checked==Some(proof.checked) && self.owner==Some(proof.owner)
            && self.expires_at==Some(proof.deadline) && self.wake==Some(proof.wake)
            && self.focus.current==Some(proof.id) && proof.for_context(&proof.context))
            .then_some(proof)
    }

    /// Never expose the covered parent's focus to the root reader while this
    /// child is open. The navigation owner's separate Focus stays unchanged.
    pub(super) fn presented_focus(&self,admitted:bool)->&Focus {
        if admitted && self.presented().is_some() {&self.focus}
        else {&self.unpresented_focus}
    }

    #[cfg(test)]
    pub(super) fn open_presentation_fixture(&mut self,checked:usize,deadline:Instant,wake:u64) {
        self.open_fresh(PresetOwner{user:7,active_app:None,running:None,revision:1,
            scope:ProfileScope::Global},checked,deadline,wake);
    }

    #[cfg(test)]
    pub(super) fn selected_index_for_confirm_fixture(&self) -> Option<usize> {
        self.selection.map(|(_, index)| index)
    }

    #[cfg(test)]
    pub(super) fn draw(&mut self, ui: &egui::Ui, screen: egui::Rect, scale: f32, presets: [&str; 3]) -> bool {
        self.draw_with_backdrop(ui, screen, scale, presets, false, Some(0))
    }

    pub(super) fn draw_with_backdrop(&mut self, ui: &egui::Ui, screen: egui::Rect, scale: f32,
        presets: [&str; 3], backdrop_painted: bool, parent_generation: Option<u64>) -> bool {
        self.presented=None;
        let Some(checked) = self.checked else { return false; };
        if self.retire_if_woke(super::current_wake_epoch()) { return true; }
        if let Some(deadline) = self.expires_at {
            let now = Instant::now();
            if now >= deadline {
                self.dismiss();
                return true;
            }
            // Normal performance rows are not drawn behind the modal.
            ui.ctx().request_repaint_after(deadline - now);
        }
        // Fit the actual visible viewport, not the stale root size. If the
        // parent temporarily covers the popup, retain it but retire its input.
        let ctx = ui.ctx();
        let screen = screen.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
        if !ui.is_visible() || ui.is_sizing_pass() || ctx.will_discard()
            || !screen.is_finite() || !screen.is_positive()
        {
            self.dir = None;
            self.confirm = false;
            self.clear_presentation();
            return false;
        }
        let Some(scale) = super::super::steam_ui::qam::performance::preset_dropdown_scale(screen, scale) else {
            self.dismiss();
            return true;
        };
        let [eco, balanced, performance] = presets;
        let options = [eco, balanced, performance, t!("Cancel")];
        // The picker may consume these events; snapshot the actual gesture
        // before it does. They do not change its established action policy.
        let scrolling=ui.input(|input|input.raw.events.iter().any(|event|matches!(event,
            egui::Event::MouseWheel{delta,phase:egui::TouchPhase::Move,modifiers,..}
                if !modifiers.command && delta.y.is_finite() && delta.y!=0.0)));
        let painter = ui.painter();
        let clip = screen;
        let layout = parent_generation.filter(|_| {
            super::super::handoff::focused(ctx) && !ctx.will_discard()
                && !ui.is_sizing_pass() && ui.is_visible() && ui.is_enabled()
                && ui.opacity() >= 0.99 && clip.is_finite() && clip.is_positive()
        }).map(|parent_generation| PresetConfirmLayout {
            parent_generation,
            owner: self.owner,
            ui: ui.id(),
            layer: painter.layer_id(),
            screen,
            clip,
            scale: scale.to_bits(),
            pixels_per_point: ctx.pixels_per_point().to_bits(),
            text_pct: super::super::steam_ui::settings_paint::native_text_scale_pct(ctx),
            labels: egui::Id::new(options),
        });
        let direction = self.dir.take();
        let repeated_key = ui.input(|input| input.raw.events.iter().any(|event| matches!(event,
            egui::Event::Key { key: egui::Key::Enter | egui::Key::Space, pressed: true, repeat: true, .. })));
        let pressed = std::mem::take(&mut self.confirm) && !repeated_key;
        let previous = self.confirm_paint.take();
        // Consume a premature A now; drawing a row in this pass can only
        // admit a different, fresh A in the next eligible frame.
        let confirm = pressed && direction.is_none()
            && previous.is_some_and(|proof| {
                layout == Some(proof.layout) && self.focus.current == Some(proof.row)
                    && proof.pass.immediately_before(ctx)
            });
        let pointer_edges = ui.input(|input| (
            input.pointer.primary_pressed(), input.pointer.primary_released(), input.pointer.primary_down(),
        ));
        let pointer_release = self.pointer_gate.release(ctx, layout, pointer_edges);
        let controller_confirm = confirm && !(pointer_edges.0 || pointer_edges.1 || pointer_edges.2);
        if let Some(layout) = layout
            && self.last_confirm_layout.replace(layout).is_some_and(|before| before != layout)
        {
            self.reveal_after_refit = true;
        }
        let reveal = self.reveal_after_refit && layout.is_some() && !scrolling
            && !pointer_edges.0 && !pointer_edges.2;
        let painter_start = layout.map(|layout| {
            ctx.graphics(|graphics| graphics.get(layout.layer).map_or(0, |list| list.next_idx().0))
        });
        let previous_focus = (self.focus.current, self.focus.by_pointer);
        self.focus.begin(ui, direction, controller_confirm && !reveal);
        if reveal {
            // Use the existing picker scroll path for the same logical option.
            // Reflow can reveal it; only a later fresh press can choose it.
            self.focus.moved = true;
            self.reveal_after_refit = false;
        }
        let outcome = sp_dropdown_overlay_with_backdrop(
            ui, &mut self.focus, screen, "", &options, checked, scale, backdrop_painted,
        );
        if self.retire_if_woke(super::current_wake_epoch()) { return true; }
        match outcome {
            SpDropdownOutcome::Open => {
                self.pointer_gate.remember(ctx, layout);
                if !scrolling && let Some((layout, start)) = layout.zip(painter_start) {
                    self.capture_confirm_paint(ui, layout, start, &options);
                }
                self.capture_presentation(ui,screen,checked,scrolling);
                false
            }
            // The legacy picker owns hit-testing, but a geometric hit alone
            // cannot carry a touch/click across parent, scope or reflow.
            SpDropdownOutcome::Selected(_) if !controller_confirm && !pointer_release => {
                (self.focus.current, self.focus.by_pointer) = previous_focus;
                self.pointer_gate.remember(ctx, None);
                ctx.request_repaint();
                false
            }
            outcome => {
                let selection = match outcome {
                    SpDropdownOutcome::Selected(i) if i < presets.len() => self.owner.map(|owner| (owner, i)),
                    _ => None,
                };
                let deadline = self.expires_at;
                let wake = self.wake;
                self.dismiss();
                self.selection = selection;
                // A future replay must not turn a subsequently discarded
                // acceptance pass into a persisted performance intent.
                self.selection_pass = selection.is_some()
                    .then(|| PresetPaintPass::current(ctx));
                self.expires_at = selection.and(deadline);
                self.wake = selection.and(wake);
                true
            }
        }
    }

    fn capture_confirm_paint(&mut self, ui: &egui::Ui, layout: PresetConfirmLayout,
        start: usize, options: &[&str; 4]) {
        let ctx = ui.ctx();
        let Some(id) = self.focus.current else { return; };
        let Some(index) = (0..options.len()).find(|&i| id == egui::Id::unique(("sp-dropdown-opt", "", i)))
        else { return; };
        let Some((row, super::super::focus::Place::Page)) = self.focus.focused()
        else { return; };
        if ctx.will_discard() || !row.is_finite() || !row.is_positive() || !layout.clip.contains_rect(row) {
            return;
        }
        // The legacy picker emits its real focus fill and label via this
        // painter. Inspect only its own new commands, not previous passes,
        // the shell, the parent, or a logical option rectangle alone.
        let painted = ctx.graphics(|graphics| {
            let Some(list) = graphics.get(layout.layer) else { return false; };
            let mut focus_fill = false;
            let mut label = false;
            for entry in list.all_entries().skip(start) {
                if entry.clip_rect.contains_rect(row) {
                    match &entry.shape {
                        egui::Shape::Rect(fill) => {
                            let rect = fill.rect;
                            focus_fill |= fill.fill.a() > 0 && rect.is_positive()
                                && row.contains_rect(rect) && rect.top() == row.top()
                                && rect.bottom() == row.bottom()
                                && (rect.center().x - row.center().x).abs() <= 0.01;
                        }
                        egui::Shape::Text(text) => {
                            let ink = text.override_text_color.unwrap_or(text.fallback_color);
                            label |= ink.a() > 0 && text.opacity_factor > 0.0
                                && text.galley.num_vertices > 0
                                && text.galley.job.text == options[index]
                                && row.contains(text.pos + text.galley.size() * 0.5);
                        }
                        _ => {}
                    }
                }
                if focus_fill && label { return true; }
            }
            false
        });
        if painted {
            self.confirm_paint = Some(PresetConfirmPaint { pass: PresetPaintPass::current(ctx), layout, row: id });
        }
    }

    fn capture_presentation(&mut self,ui:&egui::Ui,screen:Rect,checked:usize,scrolling:bool) {
        let ctx=ui.ctx();
        // These are the exact existing legacy picker IDs (empty title), not
        // a separately invented QA/reader target.
        let Some(id)=self.focus.current else {self.last_layout=None;return;};
        let Some(index)=(0..4).find(|&i|id==egui::Id::unique(("sp-dropdown-opt","",i)))
            else {self.last_layout=None;return;};
        let Some((rect,super::super::focus::Place::Page))=self.focus.focused()
            else {self.last_layout=None;return;};
        if !rect.is_positive() || !rect.is_finite() {self.last_layout=None;return;}
        let layout=rect.translate(vec2(0.0,-(index as f32)*rect.height()));
        let now=ui.input(|input|input.time);
        // A repeat layout pass at the same animation time does not prove
        // that the entering/scrolling geometry has settled.
        let settled=self.last_layout.replace((layout,now))
            .is_some_and(|(before,time)|before==layout && now.is_finite() && now>time);
        if !settled || scrolling {ctx.request_repaint();return;}
        let (Some(owner),Some(deadline),Some(wake))=(self.owner,self.expires_at,self.wake) else {return;};
        if checked>=3 || Instant::now()>=deadline || wake!=super::current_wake_epoch()
            || ctx.viewport_id()!=egui::ViewportId::ROOT || !super::super::handoff::focused(ctx)
            || ctx.will_discard() || ui.is_sizing_pass() || !ui.is_visible() || !ui.is_enabled()
            || ui.opacity()<0.99 || !ui.is_rect_visible(rect)
            || self.focus.reader_visible_focus(ctx)!=Some(id)
            || !screen.intersect(ui.clip_rect()).contains_rect(rect)
            || !ctx.read_response(id).is_some_and(|response|response.enabled() && response.interact_rect.contains_rect(rect)) {
            return;
        }
        self.presented=Some(PresetPresented{id,rect,index,checked,context:ctx.clone(),
            viewport:ctx.viewport_id(),frame:ctx.cumulative_frame_nr(),pass:ctx.cumulative_pass_nr(),
            owner,deadline,wake});
    }

    fn take_selection_after_paint(&mut self, owner: PresetOwner, ctx: &egui::Context) -> Option<ArmadaPowerProfile> {
        if let Some(pass) = self.selection_pass.take()
            && !pass.immediately_before(ctx)
        {
            self.dismiss();
            return None;
        }
        self.take_selection_at(owner, Instant::now(), super::current_wake_epoch())
    }

    #[cfg(test)]
    fn take_selection(&mut self, owner: PresetOwner) -> Option<ArmadaPowerProfile> {
        self.take_selection_at(owner, Instant::now(), super::current_wake_epoch())
    }

    fn take_selection_at(&mut self, owner: PresetOwner, now: Instant, wake: u64) -> Option<ArmadaPowerProfile> {
        if self.retire_if_woke(wake) { return None; }
        let (origin, index) = self.selection.take()?;
        self.selection_pass = None;
        let fresh = self.expires_at.take().is_none_or(|deadline| now < deadline);
        self.wake = None;
        (origin == owner && fresh).then(|| ArmadaPowerProfile::ALL.get(index).copied()).flatten()
    }
}

const PANEL_MODE_REOPEN: Duration = Duration::from_millis(1200);
#[cfg(test)]
const PANEL_MODE_REFRESH: Duration = Duration::from_millis(700);
const PANEL_MODE_VALID: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Eq, PartialEq)]
struct PanelModeScope {
    owner: u64,
    running: Option<AppId>,
    revision: u64,
    profile: ProfileScope,
}

#[derive(Clone, Copy)]
struct PanelModeObservation {
    began: Instant,
    observed_at: Instant,
    mhz: Option<u32>,
}

#[derive(Default)]
struct PanelModeReadback {
    scope: Option<PanelModeScope>,
    last_draw: Option<Instant>,
    refresh_observation_floor: Option<Instant>,
    // The production read is now the single watched compositor broker. Keep
    // the old receiver lifetime regressions available as synthetic fixtures.
    #[cfg(test)]
    pending: Option<oneshot::Receiver<PanelModeObservation>>,
    sample: Option<PanelModeObservation>,
}

impl PanelModeReadback {
    fn invalidate(&mut self, now: Instant) {
        self.refresh_observation_floor = Some(now);
        #[cfg(test)]
        { self.pending = None; }
        self.sample = None;
    }

    fn begin_draw(&mut self, scope: Option<PanelModeScope>, now: Instant) {
        if self.scope != scope || self.last_draw.is_none_or(|at|
            now.saturating_duration_since(at) > PANEL_MODE_REOPEN)
        {
            // The old receiver cannot deliver into a newly opened view/scope.
            self.invalidate(now);
            self.scope = scope;
        }
        self.last_draw = Some(now);
    }

    #[cfg(test)]
    fn poll(&mut self, clock: impl FnOnce() -> Instant) -> Instant {
        let reply = self.pending.as_mut().map(|rx| rx.try_recv());
        // Polling and the producer can race. Read the clock after try_recv so
        // a just-completed observation is not mistaken for a future stamp.
        let now = clock();
        match reply {
            Some(Ok(observation)) => {
                self.pending = None;
                self.accept(observation, now);
            }
            Some(Err(oneshot::error::TryRecvError::Closed)) => {
                self.pending = None;
                self.sample = None;
            }
            Some(Err(oneshot::error::TryRecvError::Empty)) | None => {}
        }
        now
    }

    fn accept(&mut self, observation: PanelModeObservation, now: Instant) {
        if self.scope.is_some()
            && observation.began <= observation.observed_at
            && now.checked_duration_since(observation.observed_at).is_some_and(|age| age < PANEL_MODE_VALID)
            && self.refresh_observation_floor.is_none_or(|floor| observation.began >= floor)
            && self.sample.is_none_or(|previous|
                observation.began >= previous.began && observation.observed_at > previous.observed_at)
        {
            self.sample = Some(observation);
        }
    }

    #[cfg(test)]
    fn begin_probe(&mut self, now: Instant) -> Option<oneshot::Sender<PanelModeObservation>> {
        if self.scope.is_none() || self.pending.is_some() || self.sample.is_some_and(|sample|
            now.saturating_duration_since(sample.observed_at) < PANEL_MODE_REFRESH)
        {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        self.pending = Some(rx);
        Some(tx)
    }

    fn observed_mhz(&self, now: Instant) -> Option<u32> {
        self.sample.filter(|sample|
            now.checked_duration_since(sample.observed_at).is_some_and(|age| age < PANEL_MODE_VALID))
            .and_then(|sample| sample.mhz)
    }

    #[cfg(test)]
    fn repaint_after(&self, now: Instant) -> Duration {
        let interval = Duration::from_millis(if self.pending.is_some() { 100 } else { 650 });
        // Wake at expiry even if the next worker is still running. While idle,
        // also honor the refresh deadline without waiting another polling tick.
        self.sample.and_then(|sample| {
            let timeout = if self.pending.is_some() { PANEL_MODE_VALID } else { PANEL_MODE_REFRESH };
            let remaining = timeout.saturating_sub(now.saturating_duration_since(sample.observed_at));
            (!remaining.is_zero()).then_some(remaining)
        }).map_or(interval, |remaining| interval.min(remaining))
    }
}

/// Only the current unique physical display, never a game's rendered frame
/// rate or the game-scaling protocol's differently scoped output generation.
#[derive(Clone, Debug, PartialEq, Eq)]
struct QamNominalOutputMode {
    connector: String,
    mhz: u32,
    observed_generation: u64,
}

fn nominal_output_caption(mode: Option<&QamNominalOutputMode>) -> String {
    let label = t!("Display refresh rate");
    mode.filter(|m| m.observed_generation != 0 && valid_refresh_mhz(m.mhz))
        .and_then(|m| super::perf_status::format_refresh_hz(m.mhz)
            .map(|hz| format!("{label} · {}: {hz}", m.connector)))
        .unwrap_or_else(|| format!("{label}: {}", t!("Unknown")))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum QamNominalMissing {
    #[default]
    Unknown,
    Waiting,
    NoManagedChannel,
    NoUniqueOutput,
    MissingMode,
    Unavailable,
}

impl QamNominalMissing {
    fn label(self) -> String {
        match self {
            Self::Unknown => t!("Unknown").into(),
            Self::Waiting => t!("Checking…").into(),
            Self::NoManagedChannel => t!("Unavailable").into(),
            Self::NoUniqueOutput => format!("{} · {}", t!("Display"), t!("Not confirmed")),
            Self::MissingMode => format!("{} · {}", t!("Display mode"), t!("Unknown")),
            Self::Unavailable => t!("Not confirmed").into(),
        }
    }
}

#[derive(Default)]
struct QamNominalReadback {
    mode: Option<QamNominalOutputMode>,
    missing: QamNominalMissing,
}

impl QamNominalReadback {
    fn missing(reason: QamNominalMissing) -> Self { Self { mode: None, missing: reason } }
    fn caption(&self) -> String {
        if self.mode.is_some() || self.missing == QamNominalMissing::Unknown {
            return nominal_output_caption(self.mode.as_ref());
        }
        format!("{}: {}", t!("Display refresh rate"), self.missing.label())
    }
}

// Only an idle native profile may pair a physical mode with its cap. An
// unavailable/pending rate is not a frequency; do not append an invented Hz.
fn fps_and_nominal_status(limit: FpsLimit, enabled: bool, refresh_mhz: Option<u32>,
    idle_missing: Option<QamNominalMissing>) -> String {
    if refresh_mhz.is_none() && let Some(reason) = idle_missing
        && reason != QamNominalMissing::Unknown
    {
        let fps = if enabled { fps_limit_label(limit) } else { t!("Off").to_owned() };
        return format!("{fps} ({})", reason.label());
    }
    fps_and_observed_refresh(limit, enabled, refresh_mhz)
}

// The completion time is a validity check, not the sample's age. The first
// read in the worker is the conservative clock for this multi-property sample.
const ARMADA_VALID: Duration = Duration::from_secs(15);
const ARMADA_REFRESH: Duration = Duration::from_secs(10);
const ARMADA_WORK_TIMEOUT: Duration = Duration::from_secs(12);
const ARMADA_RETRY: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq, Eq)]
struct ArmadaProvider {
    bus: String,
    unique: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ArmadaView {
    owner: PresetOwner,
    login: u64,
    visit: Option<u64>,
    wake: u64,
    ac: Option<bool>,
}

impl ArmadaView {
    fn in_wake(self, current_wake: u64) -> bool {
        self.wake == current_wake
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ArmadaReadTicket {
    view: ArmadaView,
    request: u64,
    issued: Instant,
    // Charge display only: other Armada observations and writes keep their
    // existing independent issue/owner/provider gates.
    charge_wake: u64,
}

#[derive(Debug)]
struct ArmadaSample {
    ticket: ArmadaReadTicket,
    read_at: Instant,
    finished_at: Instant,
    power: Option<ArmadaProvider>,
    cpu: Option<ArmadaProvider>,
    // gpu_capability already carries the provider, physical device and devfreq
    // identity validated on both sides of the worker's exact GPU read.
    telemetry: ArmadaPowerTelemetry,
}

impl ArmadaSample {
    fn fresh_at(&self, now: Instant) -> bool {
        self.ticket.issued <= self.read_at && self.read_at <= self.finished_at
            && self.finished_at <= now
            && now.checked_duration_since(self.read_at).is_some_and(|age| age < ARMADA_VALID)
    }

    fn observed_charge_threshold_at(&self, now: Instant, wake: u64) -> Option<u8> {
        if self.ticket.charge_wake != wake || !self.fresh_at(now) {
            return None;
        }
        self.telemetry.charge_threshold_pct
    }

    fn preset(&self) -> Option<ArmadaPowerProfile> {
        self.power.as_ref()?;
        self.telemetry.profile
    }

    fn cpu(&self) -> Option<bool> {
        self.cpu.as_ref()?;
        self.telemetry.cpu_lavd
    }

    fn gpu_admits(&self, mhz: u16) -> bool {
        self.telemetry.gpu_capability.as_ref().is_some_and(|cap| cap.permits(mhz))
    }

    fn gpu_admits_generation(&self, generation: &armada_power::GpuGeneration, target: u16) -> bool {
        self.telemetry.gpu_capability.as_ref().is_some_and(|cap|
            &cap.generation == generation && cap.permits(target))
    }

    fn gpu_target_echo(&self, generation: &armada_power::GpuGeneration, target: u16) -> bool {
        self.gpu_admits_generation(generation, target)
            && gpu_observed_matches(target, gpu_sample(Some(&self.telemetry)))
    }
}

#[derive(Debug)]
struct ArmadaApplyReply {
    ack: bool,
    sample: Option<ArmadaSample>,
}

struct ArmadaPending<T> {
    ticket: ArmadaReadTicket,
    rx: oneshot::Receiver<T>,
}

struct ArmadaApply {
    target: ArmadaPowerProfile,
    provider: ArmadaProvider,
    pending: ArmadaPending<ArmadaApplyReply>,
}

// A timed-out receiver is not a killed blocking worker. Keep one worker per
// role even across drawer/scope retirement; never pile up or silently re-send.
struct ArmadaWorkerGuard(Arc<std::sync::atomic::AtomicBool>);

impl ArmadaWorkerGuard {
    #[cfg(any(test, target_os = "linux"))]
    fn acquire(busy: &Arc<std::sync::atomic::AtomicBool>) -> Option<Self> {
        busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).ok()?;
        Some(Self(Arc::clone(busy)))
    }
}

impl Drop for ArmadaWorkerGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cfg(any(test, target_os = "linux"))]
struct ArmadaWriteFence {
    wake: u64,
    sequence: u64,
    expires_at: Instant,
}

#[cfg(any(test, target_os = "linux"))]
impl ArmadaWriteFence {
    fn permits(&self, receiver_open: bool, sequence: u64, now: Instant, wake: u64) -> bool {
        receiver_open && sequence == self.sequence && now < self.expires_at && wake == self.wake
    }
}

#[cfg(any(test, target_os = "linux"))]
fn send_armada_preset_if_fresh<C>(
    current: impl Fn() -> bool, provider_matches: impl FnOnce() -> bool,
    prepare: impl FnOnce() -> Option<C>, submit: impl FnOnce(C) -> bool,
) -> bool {
    if !current() || !provider_matches() || !current() { return false; }
    // Recheck immediately before starting the unchanged setter, even if
    // validation or preparing the command crossed a wake or expiry.
    prepare().is_some_and(|command| current() && submit(command))
}

#[derive(Default)]
struct ArmadaReadback {
    view: Option<ArmadaView>,
    last_draw_frame: Option<u64>,
    request: u64,
    sample: Option<ArmadaSample>,
    last_accepted_read: Option<Instant>,
    probe: Option<ArmadaPending<Option<ArmadaSample>>>,
    apply: Option<ArmadaApply>,
    next_probe: Option<Instant>,
    probe_busy: Arc<std::sync::atomic::AtomicBool>,
    apply_busy: Arc<std::sync::atomic::AtomicBool>,
}

impl ArmadaReadback {
    fn invalidate_probe(&mut self) {
        self.probe = None;
        self.sample = None;
        self.next_probe = None;
    }

    fn retire(&mut self) {
        self.invalidate_probe();
        self.apply = None;
        self.last_accepted_read = None;
        self.last_draw_frame = None;
        self.view = None;
    }

    fn bind_view(&mut self, view: Option<ArmadaView>, frame: u64, preset_owns_view: bool) -> bool {
        // A gap in time alone does not mean a drawer closed; a static
        // drawer may be asleep waiting for the sample-expiry repaint.
        let skipped_draw = self.last_draw_frame.is_some_and(|last| frame.saturating_sub(last) > 1);
        let retire = self.view != view || (!preset_owns_view && skipped_draw);
        if retire {
            self.retire();
            self.view = view;
        }
        self.last_draw_frame = view.map(|_| frame);
        retire
    }

    #[cfg(any(test, target_os = "linux"))]
    fn ticket(&mut self, now: Instant) -> Option<ArmadaReadTicket> {
        let view = self.view?;
        self.request = self.request.wrapping_add(1);
        Some(ArmadaReadTicket {
            view,
            request: self.request,
            issued: now,
            charge_wake: view.wake,
        })
    }

    fn current(&self, now: Instant) -> Option<&ArmadaSample> {
        self.current_in_wake(now, super::current_wake_epoch())
    }

    fn current_in_wake(&self, now: Instant, wake: u64) -> Option<&ArmadaSample> {
        self.sample.as_ref().filter(|sample| self.view == Some(sample.ticket.view)
            && sample.ticket.view.in_wake(wake) && sample.fresh_at(now))
    }

    fn current_for(&self, owner: PresetOwner, now: Instant) -> Option<&ArmadaSample> {
        self.current(now).filter(|sample| sample.ticket.view.owner == owner)
    }

    // A passive policy readout beside the unavailable mW control must not
    // reuse a stale selection while an apply is outstanding, even if a
    // previous sample is still within the normal readback TTL.
    fn observed_power_policy_at(&self, owner: PresetOwner, now: Instant, wake: u64)
        -> Option<ArmadaPowerProfile> {
        if self.apply.is_some() || self.apply_busy.load(Ordering::Acquire) {
            return None;
        }
        self.current_in_wake(now, wake)
            .filter(|sample| sample.ticket.view.owner == owner)?.preset()
    }

    #[cfg(any(test, target_os = "linux"))]
    fn begin_probe(&mut self, now: Instant) -> Option<(ArmadaReadTicket, oneshot::Sender<Option<ArmadaSample>>)> {
        if self.probe.is_some() || self.apply.is_some() || self.apply_busy.load(Ordering::Acquire)
            || self.next_probe.is_some_and(|next| next > now)
            || self.current(now).is_some_and(|sample| now.saturating_duration_since(sample.read_at) < ARMADA_REFRESH)
        {
            return None;
        }
        let ticket = self.ticket(now)?;
        let (tx, rx) = oneshot::channel();
        self.probe = Some(ArmadaPending { ticket, rx });
        Some((ticket, tx))
    }

    #[cfg(any(test, target_os = "linux"))]
    fn begin_apply(&mut self, target: ArmadaPowerProfile, provider: ArmadaProvider, now: Instant)
        -> Option<(ArmadaReadTicket, oneshot::Sender<ArmadaApplyReply>)>
    {
        if self.apply.is_some() {
            return None;
        }
        let ticket = self.ticket(now)?;
        self.invalidate_probe();
        let (tx, rx) = oneshot::channel();
        self.apply = Some(ArmadaApply { target, provider, pending: ArmadaPending { ticket, rx } });
        Some((ticket, tx))
    }

    fn accept(&mut self, ticket: ArmadaReadTicket, sample: Option<ArmadaSample>, now: Instant) -> bool {
        self.sample = sample.filter(|sample| self.view == Some(ticket.view)
            && sample.ticket == ticket && sample.fresh_at(now)
            && self.last_accepted_read.is_none_or(|previous| sample.read_at > previous));
        if let Some(sample) = &self.sample {
            self.last_accepted_read = Some(sample.read_at);
            self.next_probe = None;
            true
        } else {
            self.next_probe = Some(now + ARMADA_RETRY);
            false
        }
    }

    fn retire_if_woke(&mut self, wake: u64) -> bool {
        if self.view.is_some_and(|view| !view.in_wake(wake)) {
            self.retire();
            return true;
        }
        false
    }

    fn poll(&mut self, clock: impl FnOnce() -> Instant) -> Option<(ArmadaPowerProfile, bool)> {
        self.poll_with_wake(clock, super::current_wake_epoch)
    }

    fn poll_with_wake(
        &mut self, clock: impl FnOnce() -> Instant, read_wake: impl Fn() -> u64,
    ) -> Option<(ArmadaPowerProfile, bool)> {
        let probe_reply = self.probe.as_mut().map(|pending| pending.rx.try_recv());
        let apply_reply = self.apply.as_mut().map(|apply| apply.pending.rx.try_recv());
        // Sample after try_recv: a worker may finish or the device may wake
        // between binding the panel and receiving an otherwise valid reply.
        let now = clock();
        let wake = read_wake();
        if self.retire_if_woke(wake) { return None; }
        if let Some(result) = probe_reply {
            let pending = self.probe.take().expect("polled probe");
            let timed_out = now.saturating_duration_since(pending.ticket.issued) >= ARMADA_WORK_TIMEOUT;
            match result {
                Ok(sample) if !timed_out => { self.accept(pending.ticket, sample, now); }
                Err(oneshot::error::TryRecvError::Empty) if !timed_out => self.probe = Some(pending),
                _ => { self.accept(pending.ticket, None, now); }
            }
        }
        if self.current_in_wake(now, wake).is_none() {
            self.sample = None;
        }
        if let Some(result) = apply_reply {
            let apply = self.apply.take().expect("polled write readback");
            let ticket = apply.pending.ticket;
            let timed_out = now.saturating_duration_since(ticket.issued) >= ARMADA_WORK_TIMEOUT;
            match result {
                Ok(reply) if !timed_out => {
                    // This read was initiated by a write against one exact
                    // provider. A replacement requires its own passive probe;
                    // the old operation must not reopen editing on its behalf.
                    let sample = reply.sample.filter(|sample| sample.power.as_ref() == Some(&apply.provider));
                    let accepted = self.accept(ticket, sample, now);
                    let matched = accepted && reply.ack && self.current_in_wake(now, wake).is_some_and(|sample|
                        sample.preset() == Some(apply.target));
                    return (!self.retire_if_woke(read_wake())).then_some((apply.target, matched));
                }
                Err(oneshot::error::TryRecvError::Empty) if !timed_out => self.apply = Some(apply),
                _ => {
                    self.accept(ticket, None, now);
                    return (!self.retire_if_woke(read_wake())).then_some((apply.target, false));
                }
            }
        }
        None
    }

    #[cfg(target_os = "linux")]
    fn repaint_after(&self, now: Instant) -> Duration {
        let elapsed = |past| now.saturating_duration_since(past);
        let mut delay = ARMADA_RETRY;
        if let Some(sample) = self.current(now) {
            let until_expiry = ARMADA_VALID.saturating_sub(elapsed(sample.read_at));
            delay = delay.min(until_expiry);
            if self.probe.is_none() {
                let until_refresh = ARMADA_REFRESH.saturating_sub(elapsed(sample.read_at));
                if !until_refresh.is_zero() { delay = delay.min(until_refresh); }
            }
        }
        for issued in self.probe.as_ref().map(|p| p.ticket.issued)
            .into_iter().chain(self.apply.as_ref().map(|p| p.pending.ticket.issued))
        {
            delay = delay.min(ARMADA_WORK_TIMEOUT.saturating_sub(elapsed(issued)));
        }
        if let Some(next) = self.next_probe {
            if next > now { delay = delay.min(next - now); }
        }
        delay
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LiveProfileContext {
    owner: u64,
    login: u64,
    running: Option<AppId>,
    revision: u64,
}

impl LiveProfileContext {
    fn new(owner: u64, login: u64, running: Option<AppId>, revision: u64) -> Self {
        Self { owner, login, running: running.filter(|&id| id != 0), revision }
    }

    fn from_state(state: &client::State) -> Self {
        Self::new(state.steam_id, state.launch_epoch, state.playing, state.playing_revision)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct ProfileSaveSession {
    owner: u64,
    login: u64,
    transport: u64,
    authenticated: bool,
    isolated: bool,
}

impl ProfileSaveSession {
    fn current(f: &Frame<'_>, isolated: bool) -> Self {
        Self {
            owner: f.app.state.steam_id,
            login: f.app.qam_identity_epochs().0,
            transport: f.app.state.launch_epoch,
            authenticated: f.app.state.phase == client::state::Phase::LoggedIn
                && !f.app.login.cancelling && f.app.login.signing_in.is_none(),
            isolated,
        }
    }

    fn allows_retry(self) -> bool {
        self.authenticated && self.owner != 0 && self.login != 0
            && self.transport != 0 && !self.isolated
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RefreshEditView {
    app: Option<AppId>,
    scope: ProfileScope,
    visit: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RefreshRetryKey {
    ui: RefreshEditView,
    live: LiveProfileContext,
    identity_epochs: (u64, u64),
    configure: u64,
    selected: RefreshTarget,
}

#[derive(Clone, Copy)]
struct RefreshRetryOffer {
    key: RefreshRetryKey,
    plan: PanelRefreshSyncPlan,
    attempt: u64,
}

impl RefreshRetryOffer {
    fn matches(self, key: RefreshRetryKey, running_has_override: bool) -> bool {
        if self.key != key || !self.plan.apply_hardware || !self.key.live.running.is_some_and(|app| app != 0)
            || self.key.ui.app != self.key.live.running || self.attempt == 0 {
            return false;
        }
        let same_request = self.plan.request == panel_refresh_request_from_target(key.selected);
        match (self.plan.scope, key.ui.scope) {
            (PanelRefreshScope::Global, ProfileScope::Global) => same_request && !running_has_override,
            (PanelRefreshScope::PerGame(target), ProfileScope::PerGame(shown)) =>
                Some(target) == key.live.running && target == shown && same_request,
            // A genuine same-game Reset/disable can remove the override and
            // leave an inherited Global profile visible. Retry that precise
            // clear, never substitute the currently visible global target.
            (PanelRefreshScope::PerGame(target), ProfileScope::Global) =>
                Some(target) == key.live.running && !running_has_override && self.plan.request == PanelRefreshRequest::Auto,
            _ => false,
        }
    }
}

fn retryable_panel_failure(err: &PanelRefreshError) -> bool {
    matches!(err, PanelRefreshError::ReadbackMismatch { .. } | PanelRefreshError::PersistFailed(_))
        || matches!(err, PanelRefreshError::ApplyFailed(detail) if !matches!(*detail,
            "panel refresh worker cancelled" | "panel refresh worker panicked" |
            "superseded by newer refresh selection" | "refresh selection superseded" |
            "refresh superseded; previous mode could not be verified"))
}

const REFRESH_RETRY_INPUT: &str = "native-panel-refresh-retry-input";
const REFRESH_RETRY_FRAME: &str = "native-panel-refresh-retry-frame";

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn finish_native_refresh_retry_frame(ctx: &egui::Context, current: bool) {
    if ctx.will_discard() { return; }
    let frame = ctx.cumulative_frame_nr();
    if !current || ctx.data(|d| d.get_temp::<u64>(egui::Id::unique(REFRESH_RETRY_FRAME))) != Some(frame) {
        retire_native_refresh_retry(ctx);
    }
}

#[derive(Default)]
struct RefreshRetryFence(Option<Arc<AtomicBool>>);

impl Drop for RefreshRetryFence {
    fn drop(&mut self) {
        if let Some(current) = self.0.take() { current.store(false, Ordering::SeqCst); }
    }
}

pub(crate) fn retire_native_refresh_retry(ctx: &egui::Context) {
    let id = egui::Id::unique(REFRESH_RETRY_INPUT);
    ctx.data_mut(|data| {
        if let Some(current) = data.get_temp::<Arc<AtomicBool>>(id) {
            current.store(false, Ordering::SeqCst);
            data.remove::<Arc<AtomicBool>>(id);
        }
    });
}

#[test]
fn w52_refresh_retry_keeps_the_original_reset_target_and_consumes_one_live_attempt() {
    let app = Some(42);
    let view = RefreshEditView { app, scope: ProfileScope::Global, visit: Some(7) };
    let live = LiveProfileContext::new(11, 13, app, 17);
    let key = RefreshRetryKey { ui: view, live, identity_epochs: (19, 23), configure: 29,
        selected: RefreshTarget::Hz120 };
    let offer = RefreshRetryOffer { key, plan: PanelRefreshSyncPlan {
        scope: PanelRefreshScope::PerGame(42), request: PanelRefreshRequest::Auto, apply_hardware: true,
    }, attempt: 31 };
    assert!(offer.matches(key, false));
    assert!(!offer.matches(key, true));
    assert!(!RefreshRetryOffer { plan: PanelRefreshSyncPlan { apply_hardware: false, ..offer.plan }, ..offer }.matches(key, false));
    assert!(!RefreshRetryOffer { plan: PanelRefreshSyncPlan { scope: PanelRefreshScope::PerGame(43), ..offer.plan },
        ..offer }.matches(key, false));
    for mismatch in [
        RefreshRetryKey { ui: RefreshEditView { visit: Some(8), ..view }, ..key },
        RefreshRetryKey { ui: RefreshEditView { scope: ProfileScope::PerGame(42), ..view }, ..key },
        RefreshRetryKey { ui: RefreshEditView { app: Some(43), ..view }, ..key },
        RefreshRetryKey { live: LiveProfileContext { owner: 47, ..live }, ..key },
        RefreshRetryKey { live: LiveProfileContext { login: 47, ..live }, ..key },
        RefreshRetryKey { live: LiveProfileContext { revision: 47, ..live }, ..key },
        RefreshRetryKey { identity_epochs: (47, 23), ..key },
        RefreshRetryKey { configure: 47, ..key },
        RefreshRetryKey { selected: RefreshTarget::Hz60, ..key },
    ] { assert!(!offer.matches(mismatch, false)); }
    let mut panel = Panel::default();
    panel.observe_refresh_edit_view(view);
    panel.refresh_reply_view = Some(view);
    panel.refresh_retry = Some(offer);
    let gate = Arc::new(AtomicBool::new(true));
    panel.refresh_retry_fence.0 = Some(Arc::clone(&gate));
    panel.accept_refresh_reply(Err(PanelRefreshError::ReadbackMismatch {
        requested: OdinRefreshRate::Hz120, observed: Some(OdinRefreshRate::Hz60),
    }));
    assert_eq!(panel.current_refresh_retry(Some(key)).map(|o| o.plan.request), Some(PanelRefreshRequest::Auto));
    let (send, receive) = oneshot::channel();
    panel.refresh_apply_pending = Some(receive);
    assert!(panel.current_refresh_retry(Some(key)).is_none());
    drop(send);
    panel.refresh_apply_pending = None;
    let ctx = egui::Context::default();
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(REFRESH_RETRY_INPUT), Arc::clone(&gate)));
    retire_native_refresh_retry(&ctx);
    assert!(panel.current_refresh_retry(Some(key)).is_none());
    assert!(!gate.load(Ordering::SeqCst));
    assert!(!retryable_panel_failure(&PanelRefreshError::ApplyFailed("refresh selection superseded")));
    assert!(retryable_panel_failure(&PanelRefreshError::PersistFailed(String::new())));
}

fn refresh_retry_row(rows: &mut DrawerRows<'_>, offer: RefreshRetryOffer) -> bool {
    let id = qa_id("perf-profile-refresh-retry").with(offer.attempt);
    let rect = super::steam_qam_field_rect(rows, 48.0);
    let hit = rows.focus.item(rows.ui, id, rect, rows.clip, rows.place);
    let target = match offer.plan.request {
        PanelRefreshRequest::Auto => RefreshTarget::Auto,
        PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60) => RefreshTarget::Hz60,
        PanelRefreshRequest::Explicit(OdinRefreshRate::Hz120) => RefreshTarget::Hz120,
    };
    super::super::steam_skin_panels::paint_qam_action_row(rows.ui.painter(), rect, icons::REFRESH,
        t!("Retry"), refresh_target_label(target), hit.focused, false, rows.s,
        &SteamSkinPalette::steam_deck_dark());
    // Reuse the native row's full-visible previous frame, owner/profile/focus
    // check and held pointer witness. A reveal/Back/hidden row cannot retry.
    super::qam_perf_row_edit(rows, Step { item: None, delta: 0 }, id, rect, &hit)
        .is_some_and(|edge| edge > 1)
}

type ArmadaTuning = (Option<u16>, Option<bool>);

// A verified toggle for the *running* title switches between saved policy
// sources. It is not a new device setting picked from the previous scope.
#[cfg(any(test, target_os = "linux"))]
fn changes_live_profile_scope(
    context: LiveProfileContext, editing: Option<AppId>, before: ProfileScope, store: &ProfileStore,
) -> bool {
    context.owner != 0 && context.revision != 0
        && context.running.is_some_and(|app| {
            let per_game = ProfileScope::PerGame(app);
            let after = store.active_scope(Some(app));
            editing == Some(app)
                && ((before == per_game && after == ProfileScope::Global)
                    || (before == ProfileScope::Global && after == per_game))
        })
}

fn armada_tuning_choice(profile: &PerformanceProfile) -> ArmadaTuning {
    (profile.manual_gpu_clock_mhz, profile.cpu_lavd)
}

#[cfg(any(test, target_os = "linux"))]
fn should_submit_game_power(
    reconcile_scope: bool, configured: Option<PowerProfilePreset>, fresh_preset: bool,
) -> bool {
    // Selecting a saved policy via the transition reconciler isn't a direct
    // setter based on the old UI sample. Ordinary live edits keep that gate.
    reconcile_scope || configured.is_none() || fresh_preset
}

// A new scope cannot borrow the old scope's authority. While staying on one
// scope, merely receiving fresher telemetry must not submit a deferred choice.
fn armada_next_tuning<T: Copy + Eq>(
    previous_wish: Option<T>, next_wish: Option<T>, published: Option<T>, scope_changed: bool, admitted: bool,
) -> Option<T> {
    if !scope_changed && previous_wish == next_wish {
        return published;
    }
    if next_wish.is_none() || admitted {
        next_wish
    } else if scope_changed {
        None
    } else {
        published
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone)]
struct ArmadaPublishedTuning {
    owner: u64,
    login: u64,
    running: Option<AppId>,
    revision: u64,
    wake: u64,
    selected: ArmadaTuning,
    cpu_proof: Option<ArmadaCpuProof>,
}

#[cfg(target_os = "linux")]
#[derive(Clone)]
struct ArmadaCpuProof {
    view: ArmadaView,
    provider: ArmadaProvider,
    target: bool,
    issued: Instant,
}

#[cfg(target_os = "linux")]
const ARMADA_PUBLISHED_TUNING_KEY: &str = "aurora_armada_published_qam_tuning";

fn fps_scope_key(scope: ProfileScope) -> Option<AppId> {
    match scope {
        ProfileScope::Global => None,
        ProfileScope::PerGame(id) => Some(id),
    }
}

struct QamProfileReset {
    saved_changed: bool,
    cache_cleared: bool,
    power_request: Option<ArmadaPowerProfile>,
}

fn profile_save_notice(
    scope: ProfilePersistenceStatus,
    session: Option<ProfilePersistenceStatus>,
) -> ProfilePersistenceStatus {
    use ProfilePersistenceStatus::*;
    match (scope, session) {
        (Failed, _) | (_, Some(Failed)) => Failed,
        (Pending, _) | (_, Some(Pending)) => Pending,
        _ => scope,
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct HudReopenProjection {
    app: AppId,
    edit: HudEdit,
    before: ProfileStore,
}

#[derive(Default)]
pub(super) struct Panel {
    pub(super) preset_preview: PresetDropdown,
    steam_basic_view: bool,
    steam_diagnostics_open: bool,
    launch_help: PerfLaunchHelp,
    last_limited_fps: BTreeMap<Option<AppId>, FpsLimit>,
    gpu_target_picker: GpuTargetPicker<(ArmadaView, armada_power::GpuGeneration, Option<u16>, Option<(bool, u16)>)>,
    panel_mode: PanelModeReadback,
    live_context: Option<LiveProfileContext>,
    live_context_since: Option<Instant>,
    loaded: bool,
    pending_load: Option<oneshot::Receiver<Result<(ProfileStore, LoadStatus), std::io::ErrorKind>>>,
    load_retry: Option<Instant>,
    store: ProfileStore,
    hud_profile_read: Option<oneshot::Receiver<(ProfileStore, LoadStatus)>>,
    hud_profile_cache: Option<(Instant, ProfileStore)>,
    hud_profile_last_read: Option<Instant>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    hud_edit: Option<HudEdit>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    resume_hud_edit: Option<HudEdit>,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    hud_reopen_projection: Option<HudReopenProjection>,
    last_app: Option<AppId>,
    #[cfg(test)]
    active_override_app: Option<AppId>,
    corrupt_fallback: bool,
    persistence: ProfilePersistenceTracker,
    save_session: Option<ProfileSaveSession>,
    saver: AsyncSaver,
    armada: ArmadaReadback,
    armada_unconfirmed: Option<ArmadaPowerProfile>,
    refresh_write_seq: Arc<AtomicU64>,
    refresh_apply_pending: Option<oneshot::Receiver<Result<PanelRefreshReceipt, PanelRefreshError>>>,
    #[cfg(test)]
    refresh_receipt: Option<PanelRefreshReceipt>,
    refresh_error: Option<PanelRefreshError>,
    refresh_retry: Option<RefreshRetryOffer>,
    refresh_retry_fence: RefreshRetryFence,
    refresh_retry_inflight: bool,
    refresh_view: Option<RefreshEditView>,
    refresh_reply_view: Option<RefreshEditView>,
    stopped_refresh: Option<StoppedRefreshEdit>,
    #[cfg(target_os = "linux")]
    armada_write_lock: Arc<Mutex<()>>,
    #[cfg(target_os = "linux")]
    armada_write_seq: Arc<AtomicU64>,
    #[cfg(target_os = "linux")]
    conflict_probe_scope: Option<ConflictProbeScope>,
    #[cfg(target_os = "linux")]
    conflict_probe_requested: bool,
    #[cfg(target_os = "linux")]
    conflict_probe_request: u64,
    #[cfg(target_os = "linux")]
    conflict_probe_pending: Option<PendingConflictProbe>,
    #[cfg(target_os = "linux")]
    cached_plugins: Vec<String>,
    #[cfg(target_os = "linux")]
    armada_tweaks_active: bool,
    #[cfg(target_os = "linux")]
    scope_receipt: ScopeReceiptProbe,
}

impl Panel {
    pub(super) fn stock_body_child(&self) -> bool {
        self.launch_help.open || self.gpu_target_picker.armed() || self.preset_preview.is_open()
    }

    pub(super) fn cancel_gpu_preview(&mut self) -> bool {
        let armed = self.gpu_target_picker.armed();
        self.gpu_target_picker.clear();
        armed
    }

    fn can_reset_profile(&self, app: Option<AppId>) -> bool {
        self.store.active_can_reset(app)
            || self.last_limited_fps.contains_key(&fps_scope_key(self.store.active_scope(app)))
    }

    fn reset_profile_from_row(
        &mut self, rows: &mut DrawerRows<'_>, app: Option<AppId>, running: Option<AppId>,
    ) -> Option<(ProfileScope, QamProfileReset)> {
        if !reset_profile_row(rows, self.can_reset_profile(app)) || !rows.active {
            return None;
        }
        let scope = self.store.active_scope(app);
        if super::is_steam_skin(rows.ui.ctx()) {
            // Recheck the store target at consumption: a still-visible footer
            // painted for Global must never reset a newly selected game.
            let ctx = rows.ui.ctx();
            let now = ctx.cumulative_frame_nr();
            let matches = ctx.data(|d| d.get_temp::<super::QamPerfEditGate>(super::qam_perf_edit_key())
                .is_some_and(|gate| gate.used_frame == Some(now) && gate.current.is_some_and(|f|
                    f.number == now && f.profile.is_some_and(|(app, basic, _)| !basic && app == fps_scope_key(scope)))));
            if !matches { return None; }
        }
        Some((scope, self.reset_profile(app, running)))
    }

    fn reset_profile(&mut self, app: Option<AppId>, running: Option<AppId>) -> QamProfileReset {
        self.gpu_target_picker.clear();
        let key = fps_scope_key(self.store.active_scope(app));
        let (saved_changed, power_request) = edit_scope(&mut self.store, app, running, ScopeEdit::Reset);
        QamProfileReset {
            saved_changed,
            cache_cleared: self.last_limited_fps.remove(&key).is_some(),
            power_request,
        }
    }

    /// Current QAM editor value only. No read/worker, no persisted receipt or
    /// renderer grant: the caller independently owns this exact game visit.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn current_qam_hud_level(&self, scope: super::ManagedHudSession) -> Option<PerfOverlayLevel> {
        let session = self.save_session?;
        let live = self.live_context?;
        if !self.store_ready() || self.corrupt_fallback || self.last_app != Some(scope.app)
            || scope.app == 0 || scope.playing_revision == 0 || scope.game_instance == 0
            || !session.allows_retry()
            || (session.owner, session.login, session.transport)
                != (scope.owner, scope.login, scope.launch_epoch)
            || (live.owner, live.login, live.running, live.revision)
                != (scope.owner, scope.launch_epoch, Some(scope.app), scope.playing_revision)
        {
            return None;
        }
        Some(PerfOverlayLevel::from_profile_level(self.store.active_profile(Some(scope.app)).overlay_level))
    }

    /// Read the same active profile as QAM, including its live edits. Opening an
    /// overlay before QAM was visited must not create or edit the profile store.
    pub(super) fn managed_game_hud_level(
        &mut self,
        rt: &tokio::runtime::Runtime,
        ctx: &egui::Context,
        app_id: AppId,
    ) -> Option<PerfOverlayLevel> {
        if app_id == 0 {
            return None;
        }
        if self.store_ready() && !self.corrupt_fallback {
            self.hud_profile_read = None;
            self.hud_profile_cache = None;
            return Some(PerfOverlayLevel::from_profile_level(
                self.store.active_profile(Some(app_id)).overlay_level,
            ));
        }
        let now = Instant::now();
        if let Some(receiver) = &mut self.hud_profile_read {
            match receiver.try_recv() {
                Ok((store, status)) => {
                    self.hud_profile_read = None;
                    self.hud_profile_cache =
                        (status != LoadStatus::CorruptFallback).then_some((now, store));
                }
                Err(oneshot::error::TryRecvError::Closed) => {
                    self.hud_profile_read = None;
                    self.hud_profile_cache = None;
                }
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
        }
        const CHECK: Duration = Duration::from_secs(2);
        if self.hud_profile_read.is_none()
            && self.hud_profile_last_read.is_none_or(|at| now.saturating_duration_since(at) >= CHECK)
        {
            let ctx = ctx.clone();
            let (sender, receiver) = oneshot::channel();
            self.hud_profile_read = Some(receiver);
            self.hud_profile_last_read = Some(now);
            rt.spawn_blocking(move || {
                if sender.send(client::perf_profile::read_local_profiles()).is_ok() {
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                }
            });
        }
        self.hud_profile_cache.as_ref()
            .filter(|(at, _)| now.saturating_duration_since(*at) <= CHECK * 2)
            .map(|(_, store)| PerfOverlayLevel::from_profile_level(
                store.active_profile(Some(app_id)).overlay_level,
            ))
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn install_verified_hud_store(&mut self, store: ProfileStore) {
        // A read queued before this precise save may still return older data.
        // Keep the existing refresh cadence; only retire that old receiver.
        self.hud_profile_read = None;
        self.hud_profile_cache = Some((Instant::now(), store));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn offer_hud_edit(&mut self, resume: Option<HudEdit>) {
        self.hud_edit = None;
        self.resume_hud_edit = resume;
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn reconcile_inherited_hud(
        &mut self, app: Option<AppId>, offered: Option<HudEdit>,
    ) -> Option<HudEdit> {
        if !self.store_ready() || self.corrupt_fallback {
            return None;
        }
        // ManagedHudProfile admitted this offer for the exact game session.
        // Never replay the old store or the hardware side of a scope click.
        let candidate = app.filter(|&app| app != 0).zip(offered).filter(|(app, edit)| {
            !Arc::ptr_eq(&edit.saver, &self.saver.shared)
                && (edit.value.scope == ProfileScope::Global || edit.value.scope == ProfileScope::PerGame(*app))
        });
        if self.hud_reopen_projection.as_ref().zip(candidate.as_ref()).is_some_and(|(old, (app, edit))|
            old.app == *app && old.edit.sequence() == edit.sequence())
        {
            return candidate.map(|(_, edit)| edit);
        }
        if let Some(old) = self.hud_reopen_projection.take()
            && old.edit.verified_store(old.app).is_none()
        {
            // End of this exact offer (including session loss). A pure
            // projection must not leave a stale global level or scope behind.
            self.store = old.before;
        }
        let (app, edit) = candidate?;
        let per_game = edit.value.scope == ProfileScope::PerGame(app);
        let before = self.store.clone();
        // If this was the first enable, the normal scope fork uses the
        // currently loaded defaults, not any other unsaved fields of the old editor.
        self.store.set_use_per_game_profile(app, per_game);
        self.store.update_active(Some(app), |profile| profile.overlay_level = edit.value.level);
        self.hud_reopen_projection = Some(HudReopenProjection { app, edit: edit.clone(), before });
        Some(edit)
    }

    fn qam_native_launch_profile(
        &self, app: AppId, display_scaling: Option<ScalingMode>,
    ) -> Option<PerformanceProfile> {
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        if self.hud_reopen_projection.as_ref().is_some_and(|choice| {
            choice.app == app
                && choice.before.active_scope(Some(app)) != self.store.active_scope(Some(app))
        }) {
            // The QAM editor now shows the accepted HUD scope, but this is
            // not a fresh native-render selection of its other fields.
            return None;
        }
        Some(self.store.launch_profile(Some(app), display_scaling))
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn inherited_hud_save_failed(
        inherited: Option<&HudEdit>, changed: bool, session: Option<ProfilePersistenceStatus>,
    ) -> bool {
        !changed && session.is_none() && inherited.is_some_and(HudEdit::failed)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn hud_retry_revision(
        &self, session: ProfileSaveSession, changed: bool, inherited_failed: bool,
    ) -> Option<u64> {
        self.profile_retry_revision(session, changed).or_else(|| {
            // Prior-editor failure is retryable only through the settled
            // current editor; its explicit retry saves a fresh store.
            (inherited_failed && self.saver.drained() && self.can_retry_save(session, changed))
                .then_some(self.saver.next_gen)
        })
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn take_hud_edit(&mut self) -> Option<HudEdit> {
        self.hud_edit.take()
    }

    fn active_extra(&self, active_app: Option<AppId>) -> ExtraPerfOptions {
        let p = self.store.active_profile(active_app);
        ExtraPerfOptions {
            scaling_mode: p.scaling_mode,
            half_rate_shading: p.half_rate_shading,
        }
    }

    fn update_active_extra(
        &mut self,
        active_app: Option<AppId>,
        f: impl FnOnce(&mut ExtraPerfOptions),
    ) -> bool {
        let mut extra = self.active_extra(active_app);
        f(&mut extra);
        self.store.update_active(active_app, |p| {
            p.scaling_mode = extra.scaling_mode;
            p.half_rate_shading = extra.half_rate_shading;
        })
    }

    fn saved_half_rate_clear_proof(&self, active_app: Option<AppId>, scope: ProfileScope,
        session: ProfileSaveSession, context: Option<NativePerfContext>, native: NativePerfUi,
        wake: u64, current_view: bool, now: Instant) -> Option<egui::Id> {
        let context = context?;
        let app = active_app?;
        if !current_view || !session.allows_retry() || self.save_session != Some(session)
            || !self.store_ready() || self.corrupt_fallback || context.app != app
            || context.owner != session.owner || context.playing_revision == 0
            || self.live_context != Some(LiveProfileContext::new(session.owner, session.transport,
                Some(app), context.playing_revision))
            || self.store.active_scope(Some(app)) != scope
            || !self.store.scope_applies_live(scope, Some(app))
            || self.persistence.status(&self.store, Some(app)) != ProfilePersistenceStatus::Verified
            || !self.store.active_profile(Some(app)).half_rate_shading
            || native.context != Some(context) || native.login != Some(session.transport)
            || native.half_rate_wake_epoch != Some(wake)
            || native.selected.is_none_or(|p| !p.half_rate_shading)
            || native.half_rate_view_at(true, now) != (None, NativePerfPhase::Unavailable)
        { return None; }
        Some(egui::Id::new(("half-rate-clear-saved-only", session, app, fps_scope_key(scope),
            context.playing_revision, native.drawer_visit, wake, native.half_rate_epoch,
            self.persistence.verified_revision(), self.saver.next_gen)))
    }

    fn clear_saved_half_rate(&mut self, active_app: Option<AppId>, scope: ProfileScope,
        session: ProfileSaveSession, context: Option<NativePerfContext>, native: NativePerfUi,
        wake: u64, current_view: bool, now: Instant, proof: egui::Id) -> bool {
        if self.saved_half_rate_clear_proof(active_app, scope, session, context, native,
            wake, current_view, now) != Some(proof) { return false; }
        // No native live receipt, device write or render authorization here.
        // The existing persistence and managed launch policy paths own those.
        self.store.update_active(active_app, |profile| profile.half_rate_shading = false)
    }

    #[cfg(test)]
    fn reset_active_extra(&mut self, active_app: Option<AppId>) {
        self.store.update_active(active_app, |p| {
            p.scaling_mode = ScalingMode::default();
            p.half_rate_shading = false;
        });
    }
    pub(super) fn invalidate(&mut self) {
        self.preset_preview.dismiss();
        self.saver.flush();
        self.steam_diagnostics_open = false;
        self.launch_help = PerfLaunchHelp::default();
        self.last_limited_fps.clear();
        self.gpu_target_picker.clear();
        self.panel_mode = PanelModeReadback::default();
        self.panel_mode.invalidate(Instant::now());
        self.live_context = None;
        self.live_context_since = None;
        self.loaded = false;
        self.pending_load = None;
        self.load_retry = None;
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        { self.hud_reopen_projection = None; }
        self.hud_profile_read = None;
        self.hud_profile_cache = None;
        self.hud_profile_last_read = None;
        self.last_app = None;
        #[cfg(test)]
        {
            self.active_override_app = None;
        }
        self.persistence = ProfilePersistenceTracker::default();
        self.armada.retire();
        self.armada_unconfirmed = None;
        self.refresh_write_seq.fetch_add(1, Ordering::SeqCst);
        self.refresh_apply_pending = None;
        self.retire_refresh_retry();
        self.refresh_view = None;
        self.refresh_reply_view = None;
        self.stopped_refresh = None;
        #[cfg(test)]
        {
            self.refresh_receipt = None;
        }
        self.refresh_error = None;
        #[cfg(target_os = "linux")]
        {
            self.armada_write_seq.fetch_add(1, Ordering::SeqCst);
            self.conflict_probe_scope = None;
            self.conflict_probe_requested = false;
            self.conflict_probe_pending = None;
            self.cached_plugins.clear();
            self.armada_tweaks_active = false;
            self.scope_receipt = ScopeReceiptProbe::default();
        }
    }

    #[cfg(test)]
    fn sync_active_override(&mut self, active_app: Option<AppId>) {
        self.active_override_app = match self.store.active_scope(active_app) {
            ProfileScope::PerGame(id) => Some(id),
            ProfileScope::Global => None,
        };
    }

    /// Track active game transitions so switching games or exiting to the launcher
    /// immediately resets transient status, clears the previous game's active
    /// override, and rebinds strictly to `active_app`.
    pub(super) fn observe_app(&mut self, active_app: Option<AppId>) -> bool {
        let normalized = active_app.filter(|&id| id != 0);
        if self.last_app != normalized {
            self.retire_profile_controls();
            self.saver.request_flush_async();
            self.last_app = normalized;
            self.panel_mode.invalidate(Instant::now());
            if self.store_ready() { trace_scope(&self.store, normalized, "observe_app", true, None); }
            self.armada.retire(); // A's readback must not be displayed for B or Home.
            self.armada_unconfirmed = None;
            #[cfg(target_os = "linux")]
            {
                self.armada_write_seq.fetch_add(1, Ordering::SeqCst);
                // Inventory is global, but tweak receipts belong to one game.
                // Withdraw the previous receipt even before the next poll.
                self.armada_tweaks_active = false;
            }
            // Persistence receipts belong to the edited scope, not the visible game.
            // Do not erase a pending or failed save on a view/game transition.
            self.refresh_error = None;
            #[cfg(test)]
            self.sync_active_override(normalized);
            true
        } else {
            #[cfg(test)]
            self.sync_active_override(normalized);
            false
        }
    }

    fn observe_live_context(&mut self, context: LiveProfileContext) {
        if self.live_context != Some(context) {
            self.gpu_target_picker.clear();
            self.launch_help = PerfLaunchHelp::default();
            if self.live_context.is_some() {
                self.live_context_since = Some(Instant::now());
                self.stopped_refresh = None;
                self.retire_profile_controls();
                self.armada.retire();
                self.armada_unconfirmed = None;
                self.refresh_write_seq.fetch_add(1, Ordering::SeqCst);
                self.refresh_apply_pending = None;
                self.retire_refresh_retry();
                self.refresh_error = None;
                self.refresh_reply_view = None;
                #[cfg(test)]
                { self.refresh_receipt = None; }
                #[cfg(target_os = "linux")]
                self.armada_write_seq.fetch_add(1, Ordering::SeqCst);
            }
            if self.live_context.is_some_and(|previous|
                (previous.owner, previous.login) != (context.owner, context.login))
            {
                self.last_limited_fps.clear();
                #[cfg(target_os = "linux")]
                { self.scope_receipt = ScopeReceiptProbe::default(); }
            }
            self.live_context = Some(context);
            self.panel_mode.invalidate(Instant::now());
        }
    }

    fn armada_owner(&self, state: &client::State, active_app: Option<AppId>) -> PresetOwner {
        PresetOwner {
            user: state.steam_id, active_app, running: state.playing.filter(|&id| id != 0),
            revision: state.playing_revision, scope: self.store.active_scope(active_app),
        }
    }

    fn displayed_armada(
        &self, configured: Option<PowerProfilePreset>, scope: ProfileScope, running: Option<AppId>,
    ) -> ArmadaPowerProfile {
        // The bus describes this device *now*, not a stopped game's saved settings.
        let live = match scope {
            ProfileScope::Global => self.store.scope_applies_live(scope, running),
            ProfileScope::PerGame(id) => running == Some(id),
        };
        if live {
            if let Some(apply) = self.armada.apply.as_ref() {
                return apply.target;
            }
            if let Some(active) = self.armada.current(Instant::now()).and_then(ArmadaSample::preset) {
                return active;
            }
        }
        configured.map(armada_from_preset).unwrap_or_default()
    }

    fn store_ready(&self) -> bool { self.loaded && self.pending_load.is_none() }

    fn observe_save_session(&mut self, session: ProfileSaveSession) {
        if self.save_session.is_some_and(|old| old != session) {
            self.stopped_refresh = None;
            self.saver.retire_unstarted();
            self.loaded = false;
            self.pending_load = None;
            self.load_retry = None;
            self.store = ProfileStore::default();
            self.persistence = ProfilePersistenceTracker::default();
            self.corrupt_fallback = false;
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            { self.hud_reopen_projection = None; }
            self.hud_profile_read = None;
            self.hud_profile_cache = None;
            self.hud_profile_last_read = None;
            self.last_limited_fps.clear();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                self.hud_edit = None;
                self.resume_hud_edit = None;
            }
        }
        self.save_session = Some(session);
    }

    fn can_retry_save(&self, session: ProfileSaveSession, changed: bool) -> bool {
        !changed && session.allows_retry() && self.save_session == Some(session) && self.store_ready()
    }

    fn profile_retry_revision(&self, session: ProfileSaveSession, changed: bool) -> Option<u64> {
        self.can_retry_save(session, changed).then(|| self.persistence.retry_revision(&self.store)).flatten()
    }

    fn poll_store_load(&mut self) {
        if let Some(rx) = self.pending_load.as_mut() {
            let reply = match rx.try_recv() {
                Ok(result) => Some(result),
                Err(oneshot::error::TryRecvError::Empty) => None,
                Err(oneshot::error::TryRecvError::Closed) => Some(Err(std::io::ErrorKind::Interrupted)),
            };
            if let Some(reply) = reply {
                self.pending_load = None;
                match reply {
                    Ok((store, status)) => {
                        #[cfg(all(target_os = "linux", not(test)))]
                        if status != LoadStatus::CorruptFallback
                            && self.save_session.is_some_and(ProfileSaveSession::allows_retry) {
                            armada_power::sync_hardware_profiles(&store);
                        }
                        self.persistence.load(&store, status, self.saver.next_gen);
                        self.store = store;
                        self.corrupt_fallback = status == LoadStatus::CorruptFallback;
                        self.loaded = true;
                        self.load_retry = None;
                        trace_scope(&self.store, self.last_app, "observe_app", true, None);
                    }
                    Err(kind) => {
                        self.loaded = false;
                        self.load_retry = Some(Instant::now() + Duration::from_secs(2));
                        tracing::warn!(?kind, "performance profile editor could not initialize");
                    }
                }
            }
        }
    }

    fn retire_refresh_retry(&mut self) {
        self.refresh_retry = None;
        self.refresh_retry_fence = RefreshRetryFence::default();
    }

    fn current_refresh_retry_key(
        &self, rows: &DrawerRows<'_>, frame: &Frame<'_>, native: bool, active: Option<AppId>,
    ) -> Option<RefreshRetryKey> {
        let ctx = rows.ui.ctx();
        let app = &*frame.app;
        let live = LiveProfileContext::from_state(&app.state);
        let ui = self.refresh_view?;
        let identity_epochs = app.qam_identity_epochs();
        let configure = super::super::qam_visible_configure_generation(ctx, true)?;
        (native && !app.exiting
            && app.state.phase == client::state::Phase::LoggedIn && app.state.online() && app.state.launching.is_none()
            && live.owner != 0 && live.login != 0 && live.revision != 0
            && active.is_some() && active == live.running && ui.app == active && ui.visit.is_some_and(|v| v != 0)
            && identity_epochs.0 != 0 && identity_epochs.1 != 0 && configure != 0)
            .then(|| RefreshRetryKey { ui, live, identity_epochs, configure,
                selected: self.store.active_profile(active).refresh_target })
    }

    fn current_refresh_retry(&self, key: Option<RefreshRetryKey>) -> Option<RefreshRetryOffer> {
        let key = key?;
        self.refresh_retry.filter(|offer|
            self.refresh_apply_pending.is_none()
                && self.visible_refresh_error().is_some_and(retryable_panel_failure)
                && self.refresh_retry_fence.0.as_ref().is_some_and(|p| p.load(Ordering::SeqCst))
                && offer.matches(key, running_game_has_refresh_override(&self.store, key.live.running)))
    }

    fn observe_refresh_edit_view(&mut self, view: RefreshEditView) {
        if self.refresh_view != Some(view) {
            // The worker retains its captured storage scope. Only its right
            // to report into this editor is retired; A -> B -> A cannot resurrect it.
            // A rapid reopen can beat the inactivity timeout. Do not let the
            // previous drawer's sample or in-flight probe populate this rail.
            self.panel_mode.begin_draw(None, Instant::now());
            // A normal accepted edit retains its storage scope. A retry,
            // however, belongs only to the exact failed editor visit.
            if self.stopped_refresh.take().is_some_and(|edit| edit.retry) {
                self.refresh_write_seq.fetch_add(1, Ordering::SeqCst);
            }
            self.refresh_view = Some(view);
            self.refresh_reply_view = None;
            self.refresh_error = None;
            self.retire_refresh_retry();
        }
    }

    fn visible_refresh_error(&self) -> Option<&PanelRefreshError> {
        self.refresh_reply_view.zip(self.refresh_view)
            .filter(|(issued, shown)| issued == shown)
            .and(self.refresh_error.as_ref())
    }

    fn accept_refresh_reply(&mut self, reply: Result<PanelRefreshReceipt, PanelRefreshError>) {
        // The apply receipt is not a panel-mode observation. Demand a new probe.
        self.panel_mode.invalidate(Instant::now());
        match reply {
            Ok(receipt) => {
                self.retire_refresh_retry();
                tracing::info!(
                    target: "aurora-perf",
                    target_hz = receipt.target.as_hz(),
                    observed_hz = ?receipt.observed_live.map(OdinRefreshRate::as_hz),
                    persisted = receipt.persisted,
                    "panel refresh scoped write readback"
                );
                #[cfg(test)]
                {
                    self.refresh_receipt = Some(receipt);
                }
                self.refresh_error = None;
            }
            Err(err) => {
                if !retryable_panel_failure(&err) { self.retire_refresh_retry(); }
                tracing::warn!(target: "aurora-perf", error = %err, "panel refresh change failed");
                self.refresh_error = Some(err);
            }
        }
    }

    #[cfg(test)]
    fn poll_background(&mut self) {
        self.poll_store_load();
        self.poll_background_after_store_load();
    }

    fn poll_background_after_store_load(&mut self) {
        if let Some((target, confirmed)) = self.armada.poll(Instant::now) {
            self.armada_unconfirmed = (!confirmed).then_some(target);
        }
        if self.armada.view.is_none_or(|view| !view.in_wake(super::current_wake_epoch())) {
            self.armada_unconfirmed = None;
        }
        if let Some(rx) = self.refresh_apply_pending.as_mut() {
            let receipt = match rx.try_recv() {
                Ok(reply) => Some(reply),
                Err(oneshot::error::TryRecvError::Closed) => Some(Err(
                    PanelRefreshError::ApplyFailed("panel refresh worker cancelled"),
                )),
                Err(oneshot::error::TryRecvError::Empty) => None,
            };
            if let Some(reply) = receipt {
                self.refresh_apply_pending = None;
                let retry_inflight = std::mem::take(&mut self.refresh_retry_inflight);
                if retry_inflight && !self.refresh_retry_fence.0.as_ref().is_some_and(|p| p.load(Ordering::SeqCst)) {
                    self.refresh_reply_view = None;
                    self.refresh_error = None;
                    self.retire_refresh_retry();
                    self.panel_mode.invalidate(Instant::now());
                } else {
                    self.accept_refresh_reply(reply);
                }
            }
        }
        self.poll_save_receipts();
    }

    fn poll_save_receipts(&mut self) {
        // After account turnover, await a new load which sets the revision
        // floor past all old in-flight receipts.
        if !self.store_ready() { return; }
        let (verified, failed) = self.saver.scoped_receipts_after(
            self.persistence.verified_revision(), self.persistence.failed_revision());
        // A successful earlier whole-store write may cover its own scope, while
        // a newer failure remains applicable to unsettled newer scope edits.
        if let Some((revision, readback, owned)) = verified
            && self.persistence.reconcile_verified(revision, readback, &owned, &mut self.store)
        {
            self.corrupt_fallback = false;
        }
        if let Some((revision, kind)) = failed {
            self.persistence.accept_failure(revision, kind);
        }
    }

    fn ensure_loaded(&mut self, isolated: bool, frame: &Frame<'_>, ctx: egui::Context) {
        if self.loaded || self.pending_load.is_some() { return; }
        if isolated {
            self.store = ProfileStore::default();
            self.persistence.load(&self.store, LoadStatus::Missing, self.saver.next_gen);
            self.corrupt_fallback = false;
            self.loaded = true;
            self.load_retry = None;
            return;
        }
        // If invalidate's bounded flush timed out, do not race a stale writer
        // with a new editor load. The worker remains single-owner and drains.
        if !self.saver.drained() {
            ctx.request_repaint_after(Duration::from_millis(50));
            return;
        }
        if let Some(next) = self.load_retry && next > Instant::now() {
            ctx.request_repaint_after(next.saturating_duration_since(Instant::now()));
            return;
        }
        let (tx, rx) = oneshot::channel();
        self.pending_load = Some(rx);
        frame.app._rt.spawn(async move {
            let path = default_profiles_path();
            let loaded = tokio::task::spawn_blocking(move || open_for_edit(&path).map_err(|e| e.kind()))
                .await.unwrap_or(Err(std::io::ErrorKind::Interrupted));
            if tx.send(loaded).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    fn persist(&mut self, isolated: bool, ctx: Option<egui::Context>, immediate: bool, retry: bool) {
        if isolated { return; }
        let hardware = self.save_session.is_some_and(ProfileSaveSession::allows_retry);
        self.persist_to_inner(default_profiles_path(), ctx, immediate, retry, hardware);
    }

    fn persist_to(&mut self, path: PathBuf, ctx: Option<egui::Context>, immediate: bool, retry: bool) {
        self.persist_to_inner(path, ctx, immediate, retry, false);
    }

    fn persist_to_inner(&mut self, path: PathBuf, ctx: Option<egui::Context>, immediate: bool, retry: bool, hardware: bool) {
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        { self.hud_reopen_projection = None; }
        let intent = self.persistence.capture_save(&self.store, self.last_app, self.saver.next_gen.saturating_add(1));
        let result = self.saver.enqueue_profile(path.clone(), intent, ctx, hardware);
        // The enqueue allocates the sequence even for a synchronous failure.
        self.persistence.record_selection(self.saver.next_gen, &self.store, retry);
        match result {
            Ok(_) => { if immediate { self.saver.flush(); } }
            Err(err) => tracing::warn!("could not save performance profiles to {}: {err}", path.display()),
        }
        // A bounded flush timing out is still pending, not a disk failure or success.
        self.poll_save_receipts();
    }

    #[cfg(target_os = "linux")]
    fn poll_conflict_probe(
        &mut self,
        active_app: Option<AppId>,
        state: &client::State,
    ) -> Option<(ConflictProbeTag, bool)> {
        let scope = ConflictProbeScope { app: active_app, playing_revision: state.playing_revision };
        if self.conflict_probe_scope != Some(scope) {
            self.conflict_probe_scope = Some(scope);
            self.conflict_probe_requested = false;
            self.armada_tweaks_active = false;
        }

        let mut pending = self.conflict_probe_pending.take()?;
        match pending.rx.try_recv() {
            Ok(reply) => {
                let same_request = reply.tag == pending.tag;
                // Plugin inventory is process-wide. A ready response for an old
                // game can still carry it, but cannot set the per-scope flag.
                if same_request && !reply.plugins.is_empty() {
                    self.cached_plugins = reply.plugins;
                }
                let accepted = same_request && reply.tag.scope == scope;
                if accepted {
                    self.armada_tweaks_active = reply.tweaks_active;
                }
                Some((reply.tag, accepted))
            }
            Err(oneshot::error::TryRecvError::Empty) => {
                if pending.tag.scope == scope {
                    self.conflict_probe_pending = Some(pending);
                }
                None
            }
            Err(oneshot::error::TryRecvError::Closed) => None,
        }
    }

    #[cfg(target_os = "linux")]
    fn begin_conflict_probe(&mut self) -> Option<(ConflictProbeTag, oneshot::Sender<ConflictProbeReply>)> {
        let scope = self.conflict_probe_scope?;
        if self.conflict_probe_requested {
            return None;
        }
        self.conflict_probe_requested = true;
        self.conflict_probe_request = self.conflict_probe_request.wrapping_add(1);
        let tag = ConflictProbeTag { scope, request: self.conflict_probe_request };
        let (tx, rx) = oneshot::channel();
        self.conflict_probe_pending = Some(PendingConflictProbe { tag, rx });
        Some((tag, tx))
    }

    #[cfg(target_os = "linux")]
    fn ensure_conflict_probe(&mut self, isolated: bool, frame: &Frame<'_>, ctx: egui::Context) {
        if isolated {
            return;
        }
        let Some((tag, tx)) = self.begin_conflict_probe() else {
            return;
        };
        frame.app._rt.spawn(async move {
            let (plugins, tweaks_active) = tokio::task::spawn_blocking(move || {
                // The Decky cache may already contain a cold directory scan.
                // Neither that nor names from the loader prove live generation.
                let mut candidates = super::decky::cached_active_plugin_names();
                if candidates.is_empty() {
                    candidates = super::decky::scan_local_plugin_names();
                }
                let tweaks_active = read_armada_tweaks_active(tag.scope.app);
                (candidates, tweaks_active)
            })
            .await
            .unwrap_or_else(|_| (Vec::new(), false));
            if tx.send(ConflictProbeReply { tag, plugins, tweaks_active }).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    #[cfg(target_os = "linux")]
    fn conflict_notices(
        &self,
        profile: PerformanceProfile,
        launch_options: Option<&str>,
        decky_names: &[String],
    ) -> Vec<PluginConflictNotice> {
        let candidates = if decky_names.is_empty() { &self.cached_plugins } else { decky_names };
        evaluate_plugin_overlaps(&PluginOverlapInput {
            active_plugins: candidates,
            launch_options,
            env: None,
            profile,
            armada_tweaks_active: self.armada_tweaks_active,
        })
    }

    fn ensure_armada_telemetry(&mut self, isolated: bool, frame: &Frame<'_>, ctx: egui::Context) {
        if isolated { return; }
        #[cfg(target_os = "linux")]
        {
            let now = Instant::now();
            if let Some(worker) = ArmadaWorkerGuard::acquire(&self.armada.probe_busy)
                && let Some((ticket, tx)) = self.armada.begin_probe(now)
            {
                let wake = ctx.clone();
                frame.app._rt.spawn_blocking(move || {
                    let sample = (!tx.is_closed()
                        && Instant::now().saturating_duration_since(ticket.issued) < ARMADA_WORK_TIMEOUT)
                        .then(|| probe_armada_telemetry_blocking(ticket)).flatten();
                    drop(worker);
                    if tx.send(sample).is_ok() { wake.request_repaint(); }
                });
            }
            ctx.request_repaint_after(self.armada.repaint_after(now));
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (frame, ctx);
    }

    fn apply_armada_profile(
        &mut self, profile: ArmadaPowerProfile, isolated: bool, frame: &Frame<'_>, ctx: egui::Context,
    ) {
        if isolated { return; }
        #[cfg(target_os = "linux")]
        {
            let now = Instant::now();
            let Some(sample) = self.armada.current(now) else { return; };
            let Some(provider) = sample.power.clone() else { return; };
            if sample.preset().is_none() { return; }
            let consent_deadline = sample.read_at + ARMADA_VALID;
            let Some(worker) = ArmadaWorkerGuard::acquire(&self.armada.apply_busy) else { return; };
            let Some((request, tx)) = self.armada.begin_apply(profile, provider.clone(), now) else { return; };
            let seq = Arc::clone(&self.armada_write_seq);
            let fence = ArmadaWriteFence {
                wake: request.view.wake,
                sequence: seq.fetch_add(1, Ordering::SeqCst).wrapping_add(1),
                expires_at: consent_deadline,
            };
            let lock = Arc::clone(&self.armada_write_lock);
            self.armada_unconfirmed = None;
            frame.app._rt.spawn_blocking(move || {
                let ok = {
                    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    send_armada_preset_if_fresh(
                        || fence.permits(!tx.is_closed(), seq.load(Ordering::SeqCst), Instant::now(), super::current_wake_epoch()),
                        || armada_provider("--system", armada_power::ARMADA_SERVICE).as_ref() == Some(&provider),
                        || build_armada_profile_command(profile).ok().and_then(|cmd| cmd.to_std_command().ok()),
                        |mut command| command.status().ok().is_some_and(|status| status.success()),
                    )
                };
                // The setter result and same-provider measured target are
                // independent evidence. Even on failure, measure for readout.
                let sample = (!tx.is_closed()).then(|| probe_armada_telemetry_blocking(request)).flatten();
                drop(worker);
                if tx.send(ArmadaApplyReply { ack: ok, sample }).is_ok() { ctx.request_repaint(); }
            });
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (profile, frame, ctx);
    }

    #[cfg(target_os = "linux")]
    fn publish_armada_tuning(
        &mut self, state: &client::State, active: Option<AppId>, ctx: &egui::Context,
        before: ArmadaTuning, prior_scope: ProfileScope, before_saved: ArmadaTuning, reconcile_scope: bool,
    ) {
        let running = state.playing.filter(|&id| id != 0);
        // A detail editor for a stopped/different title may save a future
        // policy, but cannot target the running worker at all. The verified
        // saver publishes that policy independently on successful readback.
        let Some(app) = running.filter(|_| active == running) else { return; };
        if state.phase != client::state::Phase::LoggedIn
            || !self.save_session.is_some_and(|session| session.allows_retry()
                && session.owner == state.steam_id && session.transport == state.launch_epoch) { return; }
        let Some(live) = armada_power::live_hardware_selection(state.steam_id, state.launch_epoch,
            app, state.playing_revision) else { return; };
        let current_scope = self.store.active_scope(running);
        let scope_changed = prior_scope != current_scope;
        if scope_changed && current_scope == ProfileScope::Global && !reconcile_scope {
            // No current running owner authorized a restoration. Never copy a
            // withdrawn per-title setting into the worker's global slot.
            return;
        }
        let current = armada_tuning_choice(&self.store.active_profile(running));
        let saved = armada_tuning_choice(&self.store.active_profile(active));
        if before == current && !scope_changed && before_saved == saved {
            return; // Unrelated FPS/render edits do not resubmit hardware.
        }

        let id = egui::Id::unique(ARMADA_PUBLISHED_TUNING_KEY);
        let wake = super::current_wake_epoch();
        let published = live.selected;
        let previous = ctx.data(|d| d.get_temp::<ArmadaPublishedTuning>(id))
            .filter(|p| p.owner == state.steam_id && p.login == state.launch_epoch
                && p.running == running && p.revision == state.playing_revision && p.wake == wake
                && p.selected == published);
        let fresh = self.armada.current_for(self.armada_owner(state, active), Instant::now());
        let gpu = current.0.is_some_and(|target| fresh.is_some_and(|sample| sample.gpu_admits(target)));
        let cpu = fresh.and_then(ArmadaSample::cpu).is_some();
        let selected = if reconcile_scope {
            current
        } else {
            (
                armada_next_tuning(before.0, current.0, published.0, scope_changed, gpu),
                armada_next_tuning(before.1, current.1, published.1, scope_changed, cpu),
            )
        };
        // Only this exact currently running selection is admitted. The
        // future store is never reconstructed from the active projection.
        if (reconcile_scope || selected != published)
            && !armada_power::admit_hardware_selection(live, selected, reconcile_scope) {
            return;
        }
        let cpu_proof = if selected.1 != published.1 || scope_changed {
            selected.1.zip(fresh).and_then(|(target, sample)| Some(ArmadaCpuProof {
                view: sample.ticket.view, provider: sample.cpu.clone()?, target, issued: Instant::now(),
            }))
        } else {
            previous.and_then(|previous| previous.cpu_proof)
        };
        ctx.data_mut(|d| d.insert_temp(id, ArmadaPublishedTuning {
            owner: state.steam_id, login: state.launch_epoch, running, revision: state.playing_revision, wake, selected, cpu_proof,
        }));
        if selected != published { self.armada.invalidate_probe(); }
    }

    fn current_panel_mode(&mut self, isolated: bool, scope: ProfileScope, active: Option<AppId>,
        frame: &Frame<'_>, ctx: egui::Context) -> QamNominalReadback {
        let now = Instant::now();
        let live = !isolated && self.refresh_apply_pending.is_none() && self.store.scope_applies_live(scope, active);
        let observation_scope = live.then_some(PanelModeScope {
            owner: frame.app.state.steam_id,
            running: active,
            revision: frame.app.state.playing_revision,
            profile: scope,
        });
        self.panel_mode.begin_draw(observation_scope, now);
        // Never display a local cached DSI frequency after the shared broker
        // has withdrawn its watched physical-output proof.
        self.panel_mode.sample = None;
        if !live {
            return QamNominalReadback::default();
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use crate::odin_sway::feedback::{self, NominalOutputReadback};
            let wake = super::current_wake_epoch();
            let floor = self.panel_mode.refresh_observation_floor.unwrap_or(now);
            // Reuse the existing bounded, authenticated output worker and
            // event watch; do not start a parallel DSI-only GET_OUTPUTS.
            feedback::schedule_nominal_output_feedback(&ctx, wake, floor);
            // The shared query may be scheduled two seconds apart. Maintain
            // the existing shorter QAM repaint cadence so a continuously open
            // drawer is not mistaken for a reopened view between samples.
            ctx.request_repaint_after(Duration::from_millis(650));
            let readback = feedback::live_current_output_mode(wake, floor);
            if wake != super::current_wake_epoch() {
                return QamNominalReadback::missing(QamNominalMissing::Waiting);
            }
            let current = match readback {
                NominalOutputReadback::Current(current) if current.observed_generation != 0 => current,
                NominalOutputReadback::Waiting | NominalOutputReadback::Current(_) =>
                    return QamNominalReadback::missing(QamNominalMissing::Waiting),
                NominalOutputReadback::NoManagedChannel =>
                    return QamNominalReadback::missing(QamNominalMissing::NoManagedChannel),
                NominalOutputReadback::NoUniqueOutput =>
                    return QamNominalReadback::missing(QamNominalMissing::NoUniqueOutput),
                NominalOutputReadback::MissingMode =>
                    return QamNominalReadback::missing(QamNominalMissing::MissingMode),
                NominalOutputReadback::Unavailable =>
                    return QamNominalReadback::missing(QamNominalMissing::Unavailable),
            };
            let now = Instant::now();
            // Preserve both exact broker query start and completion stamps,
            // never this paint/receive time. Keep the original view/floor gate.
            self.panel_mode.accept(PanelModeObservation {
                began: current.began, observed_at: current.observed_at,
                mhz: Some(current.mode.refresh_mhz),
            }, now);
            let Some(mhz) = self.observed_panel_refresh(scope, LiveProfileContext::from_state(&frame.app.state), now) else {
                return QamNominalReadback::missing(QamNominalMissing::Waiting);
            };
            QamNominalReadback { mode: Some(QamNominalOutputMode {
                connector: current.mode.connector, mhz, observed_generation: current.observed_generation,
            }), missing: QamNominalMissing::Unknown }
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            let _ = ctx;
            QamNominalReadback::missing(QamNominalMissing::NoManagedChannel)
        }
    }

    // Keep W11's independent scope / launch epoch / validity / floor check
    // on the W20 worker observation. A successful write receipt is not a sample.
    fn observed_panel_refresh(&self, scope: ProfileScope, context: LiveProfileContext, now: Instant) -> Option<u32> {
        let LiveProfileContext { owner, running, revision, .. } = context;
        let expected = PanelModeScope { owner, running, revision, profile: scope };
        if self.live_context != Some(context)
            || self.panel_mode.scope != Some(expected) || self.refresh_apply_pending.is_some()
        {
            return None;
        }
        let observation = self.panel_mode.sample?;
        let mhz = self.panel_mode.observed_mhz(now)?;
        let floor = self.panel_mode.refresh_observation_floor;
        // The acquisition began under the current floor and its age is bounded
        // even if the receiver arrives late. The completion stamp, never delivery
        // time or desired refresh, is the actual observation timestamp.
        if floor.is_some_and(|lower| observation.began < lower)
            || now.checked_duration_since(observation.began).is_none_or(|age| age > PANEL_MODE_VALID)
        {
            return None;
        }
        let sample = super::framegen_status::TimingSample {
            app: running, revision, direct: false, refresh_mhz: Some(mhz),
            sampled_at: Some(observation.observed_at),
        };
        observed_refresh_for_scope(&self.store, scope, running, revision, Some(sample), floor, now)
    }

    fn edit_refresh_choice(&mut self, active: Option<AppId>, running: Option<AppId>,
        scope: ProfileScope, shown: RefreshTarget, delta: i32) -> Option<PanelRefreshSyncPlan> {
        if delta == 0 { return None; }
        let next = stepped(&RefreshTarget::ALL, shown, delta);
        self.store.update_active(active, |p| p.refresh_target = next).then(||
            plan_refresh_target_sync_for_running(scope, next, running,
                running_game_has_refresh_override(&self.store, running)))
    }

    fn stopped_refresh_readback(&mut self, plan: PanelRefreshSyncPlan, previous_save: u64, retry: bool)
        -> Option<RefreshReadback> {
        let view = self.refresh_view?;
        let session = self.save_session?;
        let live = self.live_context?;
        let revision = previous_save.checked_add(1)?;
        if self.saver.next_gen != revision || !plan.stopped_game(live.running)
            || !matches!(plan.scope, PanelRefreshScope::PerGame(id) if view.app == Some(id))
            || !plan.matches_saved_override(&self.store) { return None; }
        self.stopped_refresh = Some(StoppedRefreshEdit { session, view, live, revision, plan, retry });
        Some(self.saver.refresh_readback(plan, retry))
    }

    fn stopped_retry_plan(&self, failed: u64) -> Option<PanelRefreshSyncPlan> {
        let edit = self.stopped_refresh?;
        (edit.revision == failed && self.saver.next_gen == failed && self.profile_retry_revision(edit.session, false) == Some(failed)
            && self.refresh_view == Some(edit.view) && self.live_context == Some(edit.live)
            && edit.plan.matches_saved_override(&self.store)).then_some(edit.plan)
    }

    fn apply_panel_refresh(
        &mut self,
        plan: PanelRefreshSyncPlan,
        isolated: bool,
        frame: &Frame<'_>,
        ctx: egui::Context,
        retry_key: Option<RefreshRetryKey>,
        explicit_retry: bool,
        saved: Option<RefreshReadback>,
    ) {
        if isolated || client::store::preview_root().is_some() {
            return;
        }
        let retry_permit = if explicit_retry {
            let Some(permit) = self.refresh_retry_fence.0.as_ref().filter(|p| p.load(Ordering::SeqCst)) else { return };
            Some(Arc::clone(permit))
        } else {
            self.retire_refresh_retry();
            None
        };
        self.refresh_error = None;
        self.panel_mode.invalidate(Instant::now());
        let seq = Arc::clone(&self.refresh_write_seq);
        let ticket = seq.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        self.refresh_retry = retry_key.map(|key| RefreshRetryOffer { key, plan, attempt: ticket })
            .filter(|offer| offer.matches(offer.key, running_game_has_refresh_override(&self.store, offer.key.live.running)));
        if !explicit_retry && self.refresh_retry.is_some() {
            retire_native_refresh_retry(&ctx);
            let permit = Arc::new(AtomicBool::new(true));
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique(REFRESH_RETRY_INPUT), Arc::clone(&permit)));
            self.refresh_retry_fence = RefreshRetryFence(Some(permit));
        }
        let (tx, rx) = oneshot::channel();
        self.refresh_retry_inflight = explicit_retry;
        self.refresh_apply_pending = Some(rx);
        self.refresh_reply_view = self.refresh_view;
        let apply_hardware = plan.apply_hardware && cfg!(target_os = "linux");
        frame.app._rt.spawn(async move {
            let reply = dispatch_refresh_after_save(saved,
                move || seq.load(Ordering::SeqCst) == ticket
                    && retry_permit.as_ref().is_none_or(|p| p.load(Ordering::SeqCst)),
                move |current| panel_refresh::apply_and_persist_refresh_global_checked(
                    plan.scope, plan.request, apply_hardware, current),
            ).await;
            if tx.send(reply).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    // The switches edit preferences. Only an independent, post-request readback
    // from this owner and provider can confirm their live effect.
    fn cpu_profile_controls(
        &mut self, rows: &mut DrawerRows<'_>, step: Step, active_app: Option<AppId>,
        state: &client::State, scope_transition: bool, isolated: bool,
    ) -> bool {
        if self.steam_basic_view { return false; }
        let scope = self.store.active_scope(active_app);
        let owner = self.armada_owner(state, active_app);
        let wake = super::current_wake_epoch();
        let sample = self.armada.current_for(owner, Instant::now());
        let observed = sample.and_then(ArmadaSample::cpu);
        let before = self.store.active_profile(active_app).cpu_lavd;
        let proof = cpu_row_proof(sample, before);
        super::qam_perf_cpu_proof(rows.ui.ctx(), proof);
        let (key, label) = cpu_override_row(scope);
        let item = qa_id(key);
        qa_caption(rows, t!("CPU scheduling"));
        let toggle = if observed.is_some() || before.is_some() {
            let action = qa_toggle(rows, step, item, icons::SLIDERS, label, before.is_some());
            // The shared switch whitelist already speaks the per-game label.
            // A global switch must never reuse that game's visible or spoken ID.
            if scope == ProfileScope::Global && rows.focus.current == Some(item) {
                super::offer_qam_reader(rows, item, &super::reader_switch(label, before.is_some()));
            }
            action
        } else {
            super::qa_disabled_perf_toggle(rows, item, icons::SLIDERS, label);
            None
        };
        let lavd = match (before, observed) {
            (Some(want), Some(_)) => qa_toggle(rows, step, qa_id("perf-cpu-lavd"),
                icons::SLIDERS, t!("LAVD CPU scheduler"), want),
            (Some(_), None) => {
                rows.note(t!("CPU scheduler readback unavailable. You can remove the saved override."));
                None
            }
            _ => None,
        };
        let requested = if (toggle.is_some() || lavd.is_some()) && !scope_transition
            && super::current_wake_epoch() == wake && cpu_edit_frame_is_current(rows, scope) {
            let fresh = self.armada.current_for(owner, Instant::now());
            if proof.is_some() && cpu_row_proof(fresh, before) == proof {
                cpu_override_after_input(before, toggle, lavd, fresh.and_then(ArmadaSample::cpu))
            } else { before }
        } else { before };
        let changed = before != requested
            && self.store.update_active(active_app, |p| p.cpu_lavd = requested);
        let running = state.playing.filter(|&id| id != 0);
        let live_app = running.filter(|&id| !isolated && Some(id) == active_app);
        #[cfg(target_os = "linux")]
        let cpu_ack = live_app.and_then(|app| {
            let proof = rows.ui.ctx().data(|d| d.get_temp::<ArmadaPublishedTuning>(
                egui::Id::unique(ARMADA_PUBLISHED_TUNING_KEY)))?.cpu_proof?;
            let sample = self.armada.current_for(owner, Instant::now())?;
            (sample.ticket.view == proof.view && sample.cpu.as_ref() == Some(&proof.provider)
                && sample.read_at >= proof.issued && requested == Some(proof.target))
                .then_some(())?;
            armada_power::tuning_results(state.steam_id, state.launch_epoch, app, state.playing_revision)
                .map(|(_, cpu)| cpu)
        });
        #[cfg(not(target_os = "linux"))]
        let cpu_ack = None;
        #[cfg(target_os = "linux")]
        let live_cpu_choice = live_app.and_then(|app|
            armada_power::live_hardware_selection(state.steam_id, state.launch_epoch,
                app, state.playing_revision).map(|selection| selection.selected.1));
        #[cfg(not(target_os = "linux"))]
        let live_cpu_choice: Option<Option<bool>> = None;
        let live_owner = live_app.is_some() && self.store.scope_applies_live(scope, running);
        let cpu_confirmed = cpu_ack == Some(true)
            && self.armada.current_for(owner, Instant::now()).and_then(ArmadaSample::cpu) == requested;
        if let Some(note) = cpu_status_note(
            scope,
            live_owner,
            scope_transition,
            changed,
            requested,
            live_cpu_choice,
            cpu_confirmed,
        ) {
            rows.note(note);
        }
        changed
    }

    // Keep profile edits on the real store while leaving hardware I/O to the host.
    fn profile_header(
        &mut self, rows: &mut DrawerRows<'_>, mut step: Step, active_app: Option<AppId>,
        state: &client::State, steam_skin: bool, demo: bool,
    ) -> ProfileHeaderEdit {
        let scope = self.store.active_scope(active_app);
        let mut changed = if steam_skin {
            steam_overlay_choice(rows, step, &mut self.store, active_app)
        } else {
            profile_heading(rows, scope, active_app.is_none(), state);
            false
        };
        let mut scope_changed = false;
        let mut live_edit = false;
        let mut apply = None;
        let mut refresh_sync = None;

        if let Some(app_id) = active_app.filter(|_| !steam_skin || !self.steam_basic_view) {
            if !steam_skin && pre_launch_target(active_app, state.playing).is_some() {
                let game = game_name(state, app_id);
                rows.note(&t!("Editing pre-launch profile for {game}", game = game));
            }
            let per_game_on = self.store.is_per_game_enabled(Some(app_id));
            if let Some(next) = performance_scope_toggle(
                rows,
                step,
                qa_id("perf-profile-per-game"),
                icons::TAG,
                t!("Use per-game profile"),
                per_game_on,
            ) {
                let before_scope = self.store.active_scope(Some(app_id));
                let before_refresh = self.store.active_profile(Some(app_id)).refresh_target;
                let (edited, request) = edit_scope(&mut self.store, Some(app_id), state.playing, ScopeEdit::PerGame(next));
                changed |= edited;
                scope_changed |= edited;
                live_edit |= edited && state.playing == active_app;
                if edited {
                    let after_scope = self.store.active_scope(Some(app_id));
                    if steam_skin && before_scope != after_scope {
                        // Rebind before the next row can observe or act on the
                        // changed per-game store. The accepted scope edit alone
                        // may still schedule its existing refresh reconciliation.
                        self.retire_profile_controls();
                        super::qam_perf_edit_profile(rows.ui.ctx(), after_scope,
                            self.steam_basic_view, self.diagnostics_open());
                        let _ = super::fence_qam_perf_boundary(rows, super::QamPerfBoundary::Scope);
                        step = Step { item: None, delta: 0 };
                    }
                    let after_refresh = self.store.active_profile(Some(app_id)).refresh_target;
                    let running_has_override =
                        running_game_has_refresh_override(&self.store, state.playing);
                    refresh_sync = plan_scope_refresh_sync_for_running(
                        before_scope,
                        before_refresh,
                        after_scope,
                        after_refresh,
                        state.playing,
                        running_has_override,
                        ScopeEdit::PerGame(next),
                    );
                    trace_scope(&self.store, active_app, if next { "enable_per_game" } else { "disable_per_game" },
                                self.loaded && self.pending_load.is_none(), request);
                }
                if !live_edit && let Some(next_armada) = request {
                    apply = Some(next_armada);
                }
            }
        }

        let profile = self.store.active_profile(active_app);
        // Re-resolve after the per-game checkbox; a scope switch takes effect this frame.
        let scope = self.store.active_scope(active_app);
        let configured_armada = profile.armada_power_profile.or(self.store.global.armada_power_profile);
        let projected_armada = if scope_changed || pre_launch_target(active_app, state.playing).is_some() {
            configured_armada.map(armada_from_preset).unwrap_or_default()
        } else {
            self.displayed_armada(configured_armada, scope, state.playing)
        };
        // Both Basic and Advanced edit the active scope's saved preset when
        // configured, not the daemon's current mode. A fresh but different
        // readback belongs in telemetry, not under the dropdown cursor or as
        // the origin of the next step across a Basic/Advanced view switch.
        let displayed_armada = if steam_skin {
            configured_armada.map(armada_from_preset).unwrap_or(projected_armada)
        } else {
            projected_armada
        };
        let owner = self.armada_owner(state, active_app);
        let pending = self.preset_preview.take_selection_after_paint(owner, rows.ui.ctx());
        let usable = self.armada.current_for(owner, Instant::now())
            .filter(|sample| sample.preset().is_some())
            .map(|sample| (sample.ticket.view, sample.read_at + ARMADA_VALID));
        let applying = self.armada.apply.is_some() || self.armada.apply_busy.load(Ordering::Acquire);
        let armada_capable = usable.is_some() && !demo && !applying;
        let still_usable = || usable.is_some_and(|(view, deadline)|
            Instant::now() < deadline && view.in_wake(super::current_wake_epoch()));
        let (armada_delta, open_dropdown) = if steam_skin && !armada_capable {
            let reason = if applying {
                t!("Applying…")
            } else if demo {
                t!("Unavailable")
            } else {
                super::steam_perf_unavailable_reason()
            };
            // A stored value is not a hardware receipt. Show only this
            // scope's explicit preset here, never the presentation fallback.
            if let Some(saved) = profile.armada_power_profile.map(armada_from_preset) {
                let passive = qa_steam_perf_preset(
                    rows, step, t!("Performance profile"), saved.label(i18n::language()), false,
                );
                rows.note(reason);
                passive
            } else {
                qa_steam_perf_preset(rows, step, t!("Performance profile"), reason, false)
            }
        } else {
            armada_power_choice(rows, step, displayed_armada.label(i18n::language()))
        };
        if open_dropdown && armada_capable && still_usable()
            && let Some((view, deadline)) = usable
            && let Some(index) = ArmadaPowerProfile::ALL.iter().position(|p| *p == displayed_armada)
        {
            self.preset_preview.open_fresh(owner, index, deadline, view.wake);
            rows.ui.ctx().request_repaint();
        }
        let next = if steam_skin && armada_capable && rows.active && !scope_changed && still_usable() {
            pending.or_else(|| (armada_delta != 0).then(|| {
                stepped(&ArmadaPowerProfile::ALL, displayed_armada, armada_delta)
            }))
        } else if !steam_skin && armada_delta != 0 {
            Some(stepped(&ArmadaPowerProfile::ALL, displayed_armada, armada_delta))
        } else {
            None
        };
        if let Some(next) = next && (!steam_skin || still_usable()) {
            // Explicit selection of the currently observed preset may still
            // be a new persisted intent (for example previously inherited).
            let edited = store_armada_choice(&mut self.store, active_app, next);
            changed |= edited;
            scope_changed |= edited;
            let owns_live = self.store.scope_applies_live(scope, state.playing)
                && pre_launch_target(active_app, state.playing).is_none();
            // A deliberate selection may retry a saved setting the device
            // has not applied. Merely painting or switching scope is no retry.
            let request_live = edited || next != projected_armada;
            live_edit |= request_live && owns_live && state.playing.is_some();
            if request_live && owns_live && state.playing.is_none() {
                apply = Some(next);
            }
            rows.ui.ctx().request_repaint();
        }

        ProfileHeaderEdit { changed, scope_changed, live_edit, apply, refresh_sync, displayed_armada }
    }

    pub(super) fn retire_profile_controls(&mut self) {
        self.gpu_target_picker.clear();
        self.preset_preview.dismiss();
        self.launch_help = PerfLaunchHelp::default();
        self.steam_diagnostics_open = false;
    }

    pub(super) fn diagnostics_open(&self) -> bool {
        self.steam_diagnostics_open && !self.steam_basic_view
    }

    pub(super) fn steam_basic_view(&self) -> bool {
        self.steam_basic_view
    }

    // Loading/unavailable rows use different measured geometry; never hand
    // a ready header's mode anchor across that transition.
    pub(super) fn view_anchor_scope(&self, app: AppId) -> Option<client::perf_profile::ProfileScope> {
        self.store_ready().then(|| self.store.active_scope(Some(app)))
    }

    pub(super) fn dismiss_launch_help(&mut self) -> bool {
        std::mem::take(&mut self.launch_help.open)
    }

    fn draw_view_mode_toggle(&mut self, rows: &mut DrawerRows<'_>) {
        if view_mode_button(rows, if self.steam_basic_view { t!("Advanced View") } else { t!("Basic View") }) {
            let _ = super::fence_qam_perf_boundary(rows, super::QamPerfBoundary::View {
                old_basic: self.steam_basic_view,
            });
        }
    }

    // Called only after the parent has painted the entire old mode and
    // checked the retained frame's account, game, viewport and visit.
    pub(super) fn commit_view_mode(&mut self, old_basic: bool) {
        if self.steam_basic_view != old_basic { return; }
        self.steam_basic_view = !old_basic;
        self.retire_profile_controls();
        self.panel_mode.begin_draw(None, Instant::now());
    }

    pub(super) fn show(
        &mut self,
        rows: &mut DrawerRows<'_>,
        f: &Frame<'_>,
        playing: Option<AppId>,
        step: Step,
        shortcut_hud: Option<super::super::ShortcutHudObservation>,
        launch: &LaunchPreference,
    ) {
        let steam_skin = super::is_steam_skin(rows.ui.ctx());
        let isolated = f.app.demo || std::env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1");
        let active_app = playing.filter(|&id| id != 0);
        let isolated = isolated || client::store::preview_root().is_some();
        let save_session = ProfileSaveSession::current(f, isolated);
        // Retire the old editor before observe_app can flush an accepted
        // request, and before polling either store loads or write receipts.
        self.observe_save_session(save_session);
        self.observe_app(active_app);
        let live_context = LiveProfileContext::from_state(&f.app.state);
        self.observe_live_context(live_context);
        // observe_live_context already invalidates the typed panel-mode receiver
        // and sample for this exact account/app/launch, including a same-AppID restart.
        self.poll_store_load();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let hud_app = active_app.filter(|&app| !isolated && steam_skin && f.app.state.playing == Some(app));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let inherited_hud = {
            let offered = self.resume_hud_edit.take();
            self.reconcile_inherited_hud(hud_app, offered)
        };
        let armada_view = (!isolated).then(|| ArmadaView {
            owner: self.armada_owner(&f.app.state, active_app),
            login: f.app.state.launch_epoch,
            visit: native_perf_state(rows.ui.ctx()).drawer_visit,
            wake: super::current_wake_epoch(),
            ac: armada_power::observed_profile_ac_source(),
        });
        if self.armada.bind_view(armada_view, rows.ui.ctx().cumulative_frame_nr(), self.preset_preview.owned_pending()) {
            self.gpu_target_picker.clear();
            self.preset_preview.dismiss();
            self.armada_unconfirmed = None;
            #[cfg(target_os = "linux")]
            self.armada_write_seq.fetch_add(1, Ordering::SeqCst);
        }
        #[cfg(target_os = "linux")]
        if !isolated {
            armada_power::observe_tuning_context(f.app.state.steam_id,
                if save_session.authenticated { save_session.transport } else { 0 },
                f.app.state.playing, f.app.state.playing_revision);
        }
        let drawer_visit = native_perf_state(rows.ui.ctx()).drawer_visit;
        self.observe_refresh_edit_view(RefreshEditView {
            app: active_app, scope: self.store.active_scope(active_app), visit: drawer_visit,
        });
        self.poll_background_after_store_load();
        self.ensure_loaded(isolated, f, rows.ui.ctx().clone());
        // Only the native Odin Sway panel retains the device-specific system
        // limit extension. This identifies the panel, not a writable mW provider.
        let native_system_power = cfg!(all(target_os = "linux", target_arch = "aarch64"))
            && client::odin_sway_direct_resolution();
        let native_context = (!isolated && cfg!(target_os = "linux") && f.app.state.steam_id != 0)
            .then(|| f.app.state.playing.filter(|&app| app != 0).map(|app| NativePerfContext {
                owner: f.app.state.steam_id,
                app,
                playing_revision: f.app.state.playing_revision,
            }))
            .flatten();
        if !self.store_ready() {
            self.launch_help = PerfLaunchHelp::default();
            select_native_perf_scoped(rows.ui.ctx(), native_context, Some(f.app.state.launch_epoch), None);
            rows.ui.ctx().data_mut(|d| {
                d.remove::<PerformanceProfile>(egui::Id::unique(ACTIVE_PERF_PROFILE_CTX_KEY));
            });
            self.gpu_target_picker.clear();
            // The ordinary retry next tick remains the only path to a readable
            // store. While waiting, the rows are presentation only.
            let reason = if self.pending_load.is_none() && self.load_retry.is_some() {
                super::PerfUnavailableReason::Unknown
            } else {
                super::PerfUnavailableReason::ProfileLoading
            };
            if steam_skin {
                let _ = unread_steam_profile(
                    rows, active_app.is_some(), self.steam_basic_view, native_system_power, reason,
                );
            }
            rows.note(reason.label());
            return;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let hud_before = hud_app.map(|app| HudProfileValue::for_app(&self.store, app));

        self.ensure_armada_telemetry(isolated, f, rows.ui.ctx().clone());
        #[cfg(target_os = "linux")]
        let before_tuning = armada_tuning_choice(&self.store.active_profile(f.app.state.playing.filter(|&id| id != 0)));
        #[cfg(target_os = "linux")]
        let before_saved_tuning = armada_tuning_choice(&self.store.active_profile(active_app));
        #[cfg(target_os = "linux")]
        let before_tuning_scope = self.store.active_scope(f.app.state.playing.filter(|&id| id != 0));

        #[cfg(target_os = "linux")]
        {
            let _ = self.poll_conflict_probe(active_app, &f.app.state);
            self.ensure_conflict_probe(isolated, f, rows.ui.ctx().clone());
        }

        if steam_skin {
            super::qam_perf_edit_profile(rows.ui.ctx(), self.store.active_scope(active_app),
                self.steam_basic_view, self.diagnostics_open());
        }
        let before_edit_scope = self.store.active_scope(active_app);
        let ProfileHeaderEdit {
            mut changed,
            mut scope_changed,
            mut live_edit,
            apply,
            refresh_sync,
            displayed_armada,
        } = self.profile_header(rows, step, active_app, &f.app.state, steam_skin, isolated);
        let scope_transition = before_edit_scope != self.store.active_scope(active_app);
        if scope_transition {
            // The scope toggle itself otherwise leaves the previous scope's
            // in-flight power reply current until the next draw.
            let view = armada_view.map(|mut view| {
                view.owner = self.armada_owner(&f.app.state, active_app);
                view
            });
            self.armada.bind_view(view, rows.ui.ctx().cumulative_frame_nr(), false);
            rows.ui.ctx().data_mut(|d| {
                let id = egui::Id::unique(NATIVE_PERF_UI_KEY);
                if let Some(mut ui) = d.get_temp::<NativePerfUi>(id) {
                    ui.scaling_retry_requested = None;
                    d.insert_temp(id, ui);
                }
            });
            self.gpu_target_picker.clear();
            self.preset_preview.dismiss();
            self.launch_help = PerfLaunchHelp::default();
            self.armada_unconfirmed = None;
            #[cfg(target_os = "linux")]
            self.armada_write_seq.fetch_add(1, Ordering::SeqCst);
        }
        #[cfg(target_os = "linux")]
        let reconcile_scope = live_edit && changes_live_profile_scope(
            live_context, active_app, before_tuning_scope, &self.store,
        );
        let mut pending_refresh_sync = refresh_sync;
        if let Some(next) = apply
            && self.armada.current_for(self.armada_owner(&f.app.state, active_app), Instant::now())
                .and_then(ArmadaSample::preset).is_some()
        {
            self.apply_armada_profile(next, isolated, f, rows.ui.ctx().clone());
        }
        let profile = self.store.active_profile(active_app);
        // Use the same canonical precedence as the final child launch. In
        // particular, opening QAM must not replace a saved per-title display
        // choice with a global preference. The live policy stays game-scoped.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let display_scaling = native_context.and_then(|context| {
            client::odin_display::saved_scaling_for_managed_launch(context.app)
        });
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let display_scaling = None;
        select_native_perf_scoped(rows.ui.ctx(), native_context, Some(f.app.state.launch_epoch),
            native_context.and_then(|context| self.qam_native_launch_profile(context.app, display_scaling)));
        let native = native_perf_state(rows.ui.ctx());

        #[cfg(target_os = "linux")]
        if !isolated {
            // Rebind to the real running profile *after* the scope toggle,
            // before projecting the daemon readback or any warning from it.
            let tag = ReceiptTag {
                owner: live_context.owner, login: live_context.login, running: live_context.running,
                revision: live_context.revision, expected: self.store.active_scope(live_context.running),
            };
            self.scope_receipt.poll(tag, f, rows.ui.ctx());
            if self.armada_unconfirmed.is_some() || (self.scope_receipt.attempts >= 2 && matches!(self.scope_receipt.last, Some(
                client::perf_profile::ArmadaScopeReceipt::OtherOverride(_) | client::perf_profile::ArmadaScopeReceipt::BaselineChanged))) {
                rows.note(t!("Hardware did not confirm the requested performance settings."));
            }
            if steam_skin && let Some(app) = f.app.state.playing.filter(|&id| id != 0
                && self.store.scope_applies_live(self.store.active_scope(active_app), Some(id))
                && pre_launch_target(active_app, Some(id)).is_none())
                && self.armada.current_for(self.armada_owner(&f.app.state, active_app), Instant::now())
                    .and_then(ArmadaSample::cpu).is_some()
                && let Some((gpu, cpu)) = armada_power::tuning_results(f.app.state.steam_id, f.app.state.launch_epoch, app, f.app.state.playing_revision) {
                let _ = gpu; // GPU target receipts are shown separately beside the control.
                if !cpu { rows.note(t!("CPU scheduler setting not confirmed")); }
            }
        }

        if steam_skin {
            self.draw_view_mode_toggle(rows);
            super::qam_perf_edit_profile(rows.ui.ctx(), self.store.active_scope(active_app),
                self.steam_basic_view, self.diagnostics_open());
        }
        let step = if rows.active { step } else { Step { item: None, delta: 0 } };
        let show_advanced = !steam_skin || !self.steam_basic_view;
        if !steam_skin || !show_advanced {
            self.launch_help = PerfLaunchHelp::default();
            self.panel_mode.begin_draw(None, Instant::now());
        }
        #[cfg(target_os = "linux")]
        let mut memory_only_reset = false;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let mut tearing_off = None;
        if show_advanced {
            let scope = self.store.active_scope(active_app);
            let mut fps_receipt = None;
            let mut output_mode_note = None;
            let mut half_rate_receipt = None;
            let running = f.app.state.playing.filter(|&id| id != 0);
            let live_scope = running.is_some() && self.store.scope_applies_live(scope, running);
            if steam_skin {
                let help_scope = PerfLaunchHelpScope {
                    owner: f.app.state.steam_id, login: f.app.state.launch_epoch,
                    app: active_app, running, revision: f.app.state.playing_revision,
                    visit: native_perf_state(rows.ui.ctx()).drawer_visit, profile: scope,
                };
                performance_settings_info(rows, &mut self.launch_help, help_scope, live_scope);
                performance_scope_caption(rows, match scope {
                    ProfileScope::Global => t!("Using the default profile"),
                    ProfileScope::PerGame(_) => t!("Using the per-game profile"),
                });
                if self.launch_help.open {
                    performance_launch_help_body(rows, live_scope);
                }
                let output_mode = self.current_panel_mode(
                    isolated || !rows.active || pending_refresh_sync.is_some(), scope, running, f, rows.ui.ctx().clone(),
                );
                // The native game-scaling output generation has no connector
                // or common identity with the watched display broker. Even
                // equal Hz or numeric generations do not prove game pairing.
                // Idle may pair the sole physical display with the saved cap.
                // Running: explicitly report nominal display Hz separately.
                let refresh = if running.is_none() {
                    output_mode.mode.as_ref().map(|mode| mode.mhz)
                } else { None };
                let idle_missing = running.is_none().then_some(output_mode.missing);
                output_mode_note = Some(output_mode.caption());
                let limits = finite_fps_limits();
                let scope_key = fps_scope_key(scope);
                // The persisted store is the sole restore authority, including
                // a reset/reloaded profile whose remembered value is absent.
                let remembered = self.store.remembered_fps(active_app);
                if let Some(selection) = FpsSelection::new(profile.fps_limit, remembered, &limits) {
                    let switch_current = fps_toggle_choice_current(rows, active_app, scope, selection);
                    let rail = paired_fps_slider(rows, step, &limits, selection.resume,
                        selection.enabled(), refresh, idle_missing);
                    let toggle = performance_scope_toggle(rows, step, qa_id("perf-profile-fps-disabled"),
                        FPS_TOGGLE_ICON, t!("Disable Frame Limit"), !selection.enabled());
                    if !scope_transition && let Some(next) = selection.edit(
                        rail, toggle.filter(|_| switch_current), &limits)
                        && self.store.active_scope(active_app) == scope
                        && self.store.active_profile(active_app).fps_limit == selection.selected
                        && self.store.remembered_fps(active_app) == remembered
                        && self.store.update_active(active_app, |p| p.fps_limit = next)
                    {
                        // Mirror only the accepted store preference; never a
                        // projected output ceiling or earlier UI scope.
                        if let Some(cap) = self.store.remembered_fps(active_app) {
                            self.last_limited_fps.insert(scope_key, cap);
                        }
                        changed = true;
                        if rail == Some(next) { remember_fps_rail_edit(rows.ui.ctx(), next); }
                        rows.ui.ctx().request_repaint();
                    }
                    if !scope_changed && !scope_transition && live_scope
                        && native_context.is_some_and(|context| Some(context.app) == active_app)
                    {
                        // The rail and switch above were drawn from selection.
                        // An edit can already have advanced the store, while
                        // native was sampled before the edit. Do not pair that
                        // old presentation with the new target's receipt.
                        let current = FpsSelection::new(self.store.active_profile(active_app).fps_limit,
                            self.store.remembered_fps(active_app), &limits);
                        let (source, phase, refresh) = match selection.receipt_target(current) {
                            Some(target) => native.frame_limit_for_paint(target, Instant::now()),
                            None => (None, NativePerfPhase::Unavailable, None),
                        };
                        if let Some(delay) = refresh { rows.ui.ctx().request_repaint_after(delay); }
                        fps_receipt = Some(super::perf_status::frame_limit_caption(selection.selected, source, phase));
                    }
                }
            } else {
                let fps_delta = qa_choice(rows, step, qa_id("perf-profile-fps-limit"), icons::CHART_BAR,
                    t!("FPS limit"), &fps_limit_label(profile.fps_limit));
                if fps_delta != 0 {
                    let next = stepped(&FpsLimit::ALL, profile.fps_limit, fps_delta);
                    changed |= self.store.update_active(active_app, |p| p.fps_limit = next);
                }
            }

            let login = f.app.state.launch_epoch;
            let authenticated = !isolated && !f.app.exiting && login != 0 && f.app.state.steam_id != 0
                && f.app.state.phase == client::state::Phase::LoggedIn
                && !matches!(f.app.state.link, client::Link::Reconnecting { .. });
            let rate_context = rate_receipt_context(native_context, active_app,
                authenticated && rows.active && !rows.ui.ctx().will_discard() && f.app.state.launching.is_none(),
                live_scope);
            // Preselection writes the normal profile only; do not use it to
            // bypass current-runtime admission (including another game's
            // running profile which inherits this same default).
            let prepare_rate = can_prepare_rate_preferences(native_system_power, authenticated, live_scope);
            let next_tearing = tearing_with_help(rows, step, profile.allow_tearing);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if steam_skin && native_system_power && next_tearing == Some(false)
                && self.store.active_profile(active_app).allow_tearing
                && let Some(context) = rate_context
                && let Some(original) = context.capture_managed_tearing_off(login)
            {
                // Capture before the edit and before async save: the
                // verified write must not acquire whatever ticket is current later.
                tearing_off = Some((context, login, scope, original));
            }
            let tearing_edited = next_tearing
                .is_some_and(|next| self.store.update_active(active_app, |p| p.allow_tearing = next));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !tearing_edited { tearing_off = None; }
            changed |= tearing_edited;
            let tearing_receipt = if steam_skin && native_system_power && authenticated {
                let selected = self.store.active_profile(active_app).allow_tearing;
                let launch_opt_in = rate_context.and_then(|context|
                    client::perf_profile::managed_launch_tearing_preference(context, login));
                let observation = rate_context.filter(|_| !tearing_edited)
                    .map(|context| crate::overlay::wayland_tearing_view(rows.ui.ctx(), context, login));
                // Profile selection, a launch authorization and hint submission
                // are distinct even in the very frame a switch is edited.
                Some((selected, tearing_control_caption(tearing_edited, prepare_rate, selected, launch_opt_in, observation)))
            } else { None };

            let extra = self.active_extra(active_app);
            let owns_native = native_context.is_some_and(|context| Some(context.app) == active_app);
            let half_wake = super::current_wake_epoch();
            let (half_live_proof, half_phase) = if rate_context.is_some() && native.half_rate_wake_epoch == Some(half_wake) {
                native.half_rate_view_at(extra.half_rate_shading, Instant::now())
            } else { (None, NativePerfPhase::Unavailable) };
            let half_reason = rate_context.filter(|_| native.half_rate_wake_epoch == Some(half_wake))
                .and_then(|_| native.half_rate_reason_at(extra.half_rate_shading, Instant::now()));
            // Future-only profile preparation is not a renderer receipt.
            // Bind it separately, including the selected game even if its
            // profile is Global, and keep the original permission predicate.
            let half_preference_proof = prepare_rate.then(|| egui::Id::new((
                "half-rate-preference", f.app.state.steam_id, login, active_app,
                running, f.app.state.playing_revision, half_wake, extra.half_rate_shading,
            )));
            let half_proof = half_live_proof.or(half_preference_proof);
            if steam_skin {
                super::qam_perf_half_rate_proof(rows.ui.ctx(), half_proof);
            }
            let half_rate_capable = if steam_skin { half_proof.is_some() }
                else { !client::odin_sway_direct_resolution() && is_gamescope_session() };
            if half_rate_capable {
                let edited = qa_toggle(rows, step, qa_id("perf-profile-half-rate-shading"),
                    HALF_RATE_ICON, t!("Half-rate shading"), extra.half_rate_shading)
                    .filter(|_| !steam_skin || (half_wake == super::current_wake_epoch() && half_proof.is_some()
                        && half_proof == rate_context.and_then(|_| {
                            let current = native_perf_state(rows.ui.ctx());
                            (current.half_rate_wake_epoch == Some(half_wake)).then(||
                                current.half_rate_view_at(extra.half_rate_shading, Instant::now()).0).flatten()
                        }).or(half_preference_proof)))
                    .is_some_and(|next| self.update_active_extra(active_app, |e| e.half_rate_shading = next));
                changed |= edited;
                if steam_skin {
                    half_rate_receipt = Some(if prepare_rate {
                        native_phase_caption(NativePerfPhase::NextLaunch)
                    } else {
                        if edited { half_rate_control_caption(NativePerfPhase::Selected) }
                        else { half_reason.map_or_else(|| half_rate_control_caption(half_phase),
                            |why| half_rate_observation_caption(why, half_phase)) }
                    });
                }
            } else if steam_skin {
                let reason = unavailable_half_rate_reason(
                    cfg!(target_os = "linux"), f.app.state.playing.filter(|&app| app != 0),
                    active_app, half_phase,
                );
                let reason = half_reason.map_or(reason, |why| half_rate_observation_caption(why, half_phase));
                // This is the saved choice, not a claim of active shading.
                disabled_native_toggle(rows, HALF_RATE_ICON, t!("Half-rate shading"),
                    Some(extra.half_rate_shading), reason);
                // No capability/Ready receipt is granted by this action.
                // Only a verified saved On for the exact currently edited
                // live profile can be explicitly turned off while unavailable.
                let clear = self.saved_half_rate_clear_proof(active_app, scope, save_session,
                    rate_context, native, half_wake, rows.active && rows.ui.is_enabled()
                        && !rows.ui.ctx().will_discard(), Instant::now());
                if let Some(proof) = clear
                    && half_rate_clear_action(rows, proof)
                {
                    let latest_session = ProfileSaveSession::current(f, isolated);
                    let latest_wake = super::current_wake_epoch();
                    let latest = native_perf_state(rows.ui.ctx());
                    let edited = self.clear_saved_half_rate(active_app, scope, latest_session,
                        rate_context, latest, latest_wake,
                        authenticated && rows.active && rows.ui.is_enabled()
                            && !rows.ui.ctx().will_discard() && f.app.state.launching.is_none(),
                        Instant::now(), proof);
                    if edited {
                        changed = true;
                        // Saving Off cannot establish that already-issued
                        // renderer work was undone; retain an unknown effect.
                        half_rate_receipt = Some(t!("Not confirmed"));
                        super::qam_perf_half_rate_proof(rows.ui.ctx(), None);
                        rows.ui.ctx().request_repaint();
                    }
                }
            } else {
                rows.note(t!("Half-rate shading and scaling mode are unavailable in this session."));
            }

            if steam_skin {
                use super::super::steam_ui::qam::performance::{gpu_clock_readback_notes, gpu_exact_notch, gpu_notch_target};
                let view_owner = self.armada_owner(&f.app.state, active_app);
                let gpu_wake = super::current_wake_epoch();
                let sample = self.armada.current_for(view_owner, Instant::now())
                    .filter(|sample| sample.ticket.view.in_wake(gpu_wake));
                let observed_gpu = gpu_sample(sample.map(|sample| &sample.telemetry));
                let capability = sample.and_then(|sample| sample.telemetry.gpu_capability.clone());
                // A live read-only capability is still useful, but is not a
                // write authorization. Never infer legal steps from a target.
                let targets = capability.as_ref().and_then(|cap| cap.writable_targets());
                let can_write = cfg!(target_os = "linux") && targets.is_some();
                let mut configured = profile.manual_gpu_clock_mhz;
                let original = configured;
                let running = f.app.state.playing.filter(|&id| id != 0);
                let effective_owner = running.is_some_and(|id| Some(id) == active_app
                    && self.store.scope_applies_live(self.store.active_scope(active_app), Some(id)));
                #[cfg(target_os = "linux")]
                let live_gpu_choice = effective_owner.then(|| running.and_then(|app|
                    armada_power::live_hardware_selection(f.app.state.steam_id, f.app.state.launch_epoch,
                        app, f.app.state.playing_revision).map(|selection| selection.selected.0))).flatten();
                #[cfg(not(target_os = "linux"))]
                let live_gpu_choice: Option<Option<u16>> = None;
                #[cfg(target_os = "linux")]
                let policy_state = if effective_owner {
                    capability.as_ref().and_then(|cap| running.and_then(|app|
                        armada_power::tuning_gpu_state(f.app.state.steam_id, f.app.state.launch_epoch, app, f.app.state.playing_revision, &cap.generation)))
                } else { None };
                #[cfg(not(target_os = "linux"))]
                let policy_state: Option<GpuPolicyState> = None;
                // While pending no next choice may overtake a still-unknown
                // write. Explicit removal only releases the preference; it
                // cannot force the daemon to Auto or assume a rollback.
                let pending_gpu = policy_state == Some(GpuPolicyState::Pending);
                let needs_target = configured.is_none_or(|v| !targets.is_some_and(|t| t.contains(&v)));
                let picker_key = if can_write && !pending_gpu && needs_target {
                    sample.zip(capability.as_ref()).map(|(sample, cap)| (sample.ticket.view, cap.generation.clone(),
                        original, observed_gpu.filter(|(manual, _)| *manual)))
                } else {
                    None
                };
                self.gpu_target_picker.retain(picker_key.as_ref(), targets.unwrap_or_default());
                if can_write && !pending_gpu {
                    let targets = targets.expect("writable requires explicit exact set");
                    let proof = sample.zip(capability.as_ref()).map(|(sample, cap)|
                        (sample.ticket.view, cap.generation.clone(), targets.to_vec()));
                    super::qam_perf_gpu_proof(rows.ui.ctx(), GpuEditProof {
                        capability: proof, configured, observed_manual: observed_gpu.filter(|(manual, _)| *manual),
                        pending: false, preview: self.gpu_target_picker.preview, wake: gpu_wake,
                    });
                    let toggled = qa_toggle(rows, step, qa_id("perf-manual-gpu"), GPU_CLOCK_ICON,
                        t!("Manual GPU clock"), configured.is_some() || self.gpu_target_picker.armed());
                    if let Some(on) = toggled {
                        if !on {
                            configured = None;
                            self.gpu_target_picker.clear();
                        } else if let Some(key) = &picker_key {
                            // A real manual echo may seed the preview, never the saved profile.
                            // Auto echoes and measured Hz are not selected targets.
                            let preferred = observed_gpu.and_then(|(manual, mhz)| manual.then_some(mhz));
                            self.gpu_target_picker.arm(key, targets, preferred);
                        }
                        rows.ui.ctx().request_repaint();
                    }
                    match configured.and_then(|mhz| gpu_exact_notch(targets, mhz)) {
                        Some(index) if targets.len() > 1 => {
                            let labels: Vec<String> = targets.iter().map(|v| telemetry_quantity(v, "MHz")).collect();
                            let ticks: Vec<&str> = labels.iter().map(String::as_str).collect();
                            let value = telemetry_quantity(targets[index], "MHz");
                            if let Some(i) = profile_notch_slider(rows, step, ProfileNotch::GpuClock,
                                t!("GPU clock target"), &value, targets.len(), index,
                                (targets.len() <= 8).then_some(ticks.as_slice()))
                                && toggled.is_none()
                                && let Some(next) = gpu_notch_target(targets, i)
                            { configured = Some(next); }
                        }
                        Some(index) => rows.note(&t!("Only one supported target: {value}", value = telemetry_quantity(targets[index], "MHz"))),
                        None => {
                            if let Some(old) = configured {
                                rows.note(&t!("Selected target {value} is not a currently authorized GPU step.", value = telemetry_quantity(old, "MHz")));
                            }
                            // The off screen never exposes the write-capable
                            // choice row. A newly armed toggle is not a choice.
                            if configured.is_some() || self.gpu_target_picker.armed() {
                                let display = self.gpu_target_picker.preview.map(|v| telemetry_quantity(v, "MHz"))
                                    .unwrap_or_else(|| t!("Not selected").to_owned());
                                let delta = qa_choice(rows, step, qa_id("perf-gpu-select-supported"), icons::SLIDERS,
                                    t!("Select supported GPU clock"), &display);
                                if toggled.is_none() && delta != 0 {
                                    if !self.gpu_target_picker.armed() {
                                        if let Some(key) = &picker_key { self.gpu_target_picker.arm(key, targets, None); }
                                    } else {
                                        self.gpu_target_picker.browse(delta);
                                    }
                                    rows.ui.ctx().request_repaint();
                                }
                                if let Some(candidate) = self.gpu_target_picker.preview {
                                    let value = telemetry_quantity(candidate, "MHz");
                                    if qa_button(rows, qa_id("perf-gpu-confirm-supported"), icons::SLIDERS,
                                        t!("Confirm"), &value, false) && toggled.is_none() && delta == 0
                                    {
                                        configured = self.gpu_target_picker.confirm(picker_key.as_ref(), targets).or(original);
                                    }
                                }
                                rows.note(t!("Choose a supported GPU clock explicitly."));
                            } else {
                                super::qa_disabled_perf_choice(rows, icons::SLIDERS, t!("Select supported GPU clock"),
                                    super::PerfUnavailableReason::ManualGpuOff);
                            }
                        }
                    }
                    #[cfg(target_os = "linux")]
                    if !isolated && effective_owner
                        && let (Some(capability), Some((true, current)), Some(want), Some(app)) =
                            (capability.as_ref(), observed_gpu, configured, running)
                        && original == configured && want != current && live_gpu_choice == Some(configured)
                        && qa_button(rows, qa_id("perf-manual-gpu-takeover"), icons::SLIDERS,
                            t!("Take over existing manual GPU clock"), "", false)
                        && rows.active && self.armada.current_for(view_owner, Instant::now())
                            .is_some_and(|sample| sample.gpu_admits(want)
                                && sample.telemetry.gpu_capability.as_ref().is_some_and(|cap| cap.generation == capability.generation))
                        && armada_power::authorize_manual_takeover(f.app.state.steam_id, f.app.state.launch_epoch, app, f.app.state.playing_revision, current, want, capability)
                    {
                        self.armada.invalidate_probe();
                    }
                    #[cfg(target_os = "linux")]
                    if !isolated && effective_owner && original == configured && live_gpu_choice == Some(configured)
                        && policy_state == Some(GpuPolicyState::Failed)
                        && let (Some(capability), Some(app)) = (capability.as_ref(), running)
                        && qa_button(rows, qa_id("perf-manual-gpu-retry"), icons::REFRESH, t!("Retry GPU clock"), "", false)
                        && rows.active && self.armada.current_for(view_owner, Instant::now())
                            .is_some_and(|sample| sample.telemetry.gpu_capability.as_ref().is_some_and(
                                |cap| cap.generation == capability.generation && cap.writable_targets().is_some()))
                        && armada_power::retry_gpu_target(f.app.state.steam_id, f.app.state.launch_epoch, app, f.app.state.playing_revision, capability)
                    { self.armada.invalidate_probe(); }
                } else if pending_gpu || configured.is_some() {
                    release_only_gpu_rows(rows, step, &mut configured, pending_gpu, gpu_wake);
                } else {
                    let reason = if capability.is_none() { t!("GPU settings unavailable") }
                        else { t!("GPU write access unavailable") };
                    // No observed target or write path does not mean
                    // the GPU is in Auto; don't draw a selected Off end.
                    disabled_native_toggle(rows, GPU_CLOCK_ICON, t!("Manual GPU clock"),
                        None, reason);
                }
                // Exact OPPs, current Hz and service targets remain available
                // as distinct diagnostic facts without displacing normal rows.
                if self.diagnostics_open() {
                    // Report exact available kernel OPPs as read-only facts,
                    // not a promise the managed service can set every value.
                    if let Some(capability) = &capability {
                        if let Some(legal_mhz) = capability.manual_targets_mhz() {
                            rows.note(t!("Supported manual GPU targets"));
                            for chunk in legal_mhz.chunks(6) {
                                rows.note(&chunk.iter().map(|mhz| telemetry_quantity(mhz, "MHz"))
                                    .collect::<Vec<_>>().join(" · "));
                            }
                        }
                        if !can_write { rows.note(t!("Managed GPU clock write authorization unavailable")); }
                    } else {
                        rows.note(t!("GPU device frequencies not confirmed"));
                    }
                }
                if gpu_wake != super::current_wake_epoch() {
                    // Even a clear must be an explicit gesture of this wake;
                    // a fresh clear remains possible without provider proof.
                    self.gpu_target_picker.clear();
                    configured = original;
                }
                if original != configured {
                    // An explicit clear may release the old preference. A
                    // target still requires fresh exact same-generation admission.
                    if configured.is_some_and(|target| !capability.as_ref().is_some_and(|before|
                        self.armada.current_for(view_owner, Instant::now())
                            .is_some_and(|fresh| fresh.gpu_admits_generation(&before.generation, target))))
                    {
                        configured = original;
                    } else {
                        self.gpu_target_picker.clear();
                        changed |= self.store.update_active(active_app, |p| p.manual_gpu_clock_mhz = configured);
                        rows.ui.ctx().request_repaint();
                    }
                }
                if let Some(mhz) = configured {
                    rows.note(&t!("Selected GPU target: {value}", value = telemetry_quantity(mhz, "MHz")));
                }
                let confirmed_echo = configured.zip(capability.as_ref()).is_some_and(|(want, cap)|
                    self.armada.current_for(view_owner, Instant::now())
                        .is_some_and(|sample| sample.gpu_target_echo(&cap.generation, want)));
                if let Some(note) = gpu_status_note(
                    pending_gpu,
                    effective_owner,
                    scope_transition,
                    original != configured,
                    configured,
                    live_gpu_choice,
                    self.diagnostics_open(),
                    self.gpu_target_picker.armed(),
                    policy_state,
                    confirmed_echo,
                ) {
                    rows.note(note);
                }
                // Keep live driver facts below all controls: they never change an
                // editable notch or replay the action that selected it. While the
                // managed request is unresolved, only the physical sample is shown;
                // a cached mode/target is not proof of the result.
                if let Some(fresh) = self.armada.current_for(view_owner, Instant::now())
                    .filter(|fresh| fresh.ticket.view.in_wake(gpu_wake))
                {
                    let telemetry = &fresh.telemetry;
                    let [mode, provider, measured] = gpu_clock_readback_notes(
                        telemetry.gpu_manual.filter(|_| !pending_gpu),
                        telemetry.gpu_clock_mhz,
                        telemetry.gpu_capability.as_ref().and_then(|cap| cap.current_hz),
                    );
                    let diagnostics = self.diagnostics_open();
                    if diagnostics && telemetry.gpu_capability.is_some() && measured.is_none() {
                        rows.note(t!("Measured GPU frequency unavailable"));
                    }
                    for fact in [mode, provider.filter(|_| diagnostics), measured].into_iter().flatten() {
                        rows.note(&fact);
                    }
                }
                // Retain the actual feedback and Odin extension, but do not
                // interleave their extra height before the four stock controls.
                if let Some(receipt) = fps_receipt { compact_perf_note(rows, &receipt); }
                if let Some(note) = output_mode_note { compact_perf_note(rows, &note); }
                if let Some((selected, receipt)) = tearing_receipt {
                    // The checkbox is the preference, not the current observation.
                    let setting = if selected { t!("On") } else { t!("Off") };
                    compact_perf_note(rows, &format!("{} · {}: {setting} · {receipt}",
                        t!("Allow tearing"), t!("Launch preference")));
                }
                if let Some(receipt) = half_rate_receipt {
                    compact_perf_note(rows, &format!("{}: {receipt}", t!("Half-rate shading")));
                }
                if native_system_power {
                    // Recheck at this actual paint, independently of the
                    // earlier GPU editing sample and without any extra I/O.
                    let policy = (!isolated).then(|| self.armada.observed_power_policy_at(
                        view_owner, Instant::now(), super::current_wake_epoch())).flatten();
                    native_tdp_controls(rows, policy);
                }
            }

            let refresh_delta = qa_choice(
                rows, step, qa_id("perf-profile-refresh"), icons::MONITOR,
                t!("Refresh rate"), refresh_target_label(profile.refresh_target),
            );
            if let Some(plan) = self.edit_refresh_choice(active_app, f.app.state.playing,
                scope, profile.refresh_target, refresh_delta) {
                changed = true;
                pending_refresh_sync = Some(plan);
            }

            let game_display_override = if owns_native && scope == ProfileScope::Global {
                display_scaling
            } else { None };
            let scale_desired = game_display_override.unwrap_or(extra.scaling_mode);
            let (scaling_edit, scaling_phase, scaling_view) = if owns_native {
                native.scaling_for_paint(scale_desired)
            } else { (false, NativePerfPhase::Unavailable, NativeScalingView::default()) };
            let scale_failed = scaling_view.unconfirmed
                || matches!(scaling_phase, NativePerfPhase::Rejected | NativePerfPhase::TimedOut);
            let retry_offer = scaling_view.retry.filter(|offer| offer.desired == scale_desired);
            let scaling_edit = (scaling_edit || retry_offer.is_some()) && (!scale_failed || retry_offer.is_some());
            let mut scaling_edited = false;
            let scaling_mode_capable = if steam_skin { scaling_edit && !scope_transition }
                else { !client::odin_sway_direct_resolution() && is_gamescope_session() };
            if scaling_mode_capable {
                let next = if steam_skin {
                    profile_rail(rows, step, "perf-profile-scaling-mode", icons::MONITOR, t!("Scaling mode"),
                        QAM_SCALING_MODES, extra.scaling_mode, scaling_mode_label, 0b1_1111)
                } else {
                    let delta = qa_choice(rows, step, qa_id("perf-profile-scaling-mode"), icons::MONITOR,
                        t!("Scaling mode"), scaling_mode_label(extra.scaling_mode));
                    (delta != 0).then(|| scaling_mode_step(extra.scaling_mode, delta))
                };
                let edited = next.is_some_and(|mode| self.update_active_extra(active_app, |e| e.scaling_mode = mode));
                changed |= edited;
                scaling_edited = edited && game_display_override.is_none();
                if steam_skin {
                    if scaling_edited || !scaling_view.unconfirmed {
                        rows.note(native_phase_caption(if scaling_edited { NativePerfPhase::Selected } else { scaling_phase }));
                    }
                }
            } else if steam_skin {
                let ticks = QAM_SCALING_MODES.map(scaling_mode_label);
                disabled_steam_perf_slider(rows, t!("Scaling mode"), &ticks,
                    super::PerfUnavailableReason::Native(scaling_phase));
                if owns_native {
                    rows.note(&t!("Selected scaling mode: {mode}", mode = scaling_mode_label(extra.scaling_mode)));
                }
            }

            if steam_skin && owns_native && !scaling_edited {
                if scaling_view.unconfirmed || scaling_view.awaiting_application
                    && !matches!(scaling_phase, NativePerfPhase::Pending | NativePerfPhase::Applied { .. }) {
                    rows.note(t!("Hardware did not confirm the requested performance settings."));
                }
                if !matches!(scaling_phase, NativePerfPhase::Applied { .. })
                    && let Some(mode) = scaling_view.previous_success {
                    let label = if i18n::language() == i18n::Lang::SimplifiedChinese {
                        "上次确认的缩放模式（历史记录，非当前生效）"
                    } else {
                        "Previously confirmed scaling mode (not current readback)"
                    };
                    rows.note(&format!("{}: {}", label, scaling_mode_label(mode)));
                }
                if let Some(offer) = retry_offer
                    && let Some(context) = native_context
                    && rows.active && !scope_transition
                    && qa_button(rows, qa_id("perf-profile-scaling-retry"), icons::REFRESH, t!("Retry"), "", false)
                    && !rows.ui.ctx().will_discard()
                    && queue_native_scaling_retry(rows.ui.ctx(), context, f.app.state.launch_epoch, native.drawer_visit, offer)
                {
                    rows.ui.ctx().request_repaint();
                }
            }

            if steam_skin && let Some(mode) = game_display_override {
                rows.note(&t!("This game's display preference overrides the global scaling mode: {mode}",
                    mode = scaling_mode_label(mode)));
            }

            if !steam_skin {
                let overlay_delta = qa_choice(
                    rows,
                    step,
                    qa_id("perf-profile-overlay"),
                    icons::EYE,
                    t!("Performance overlay level"),
                    overlay_level_label(profile.overlay_level),
                );
                if overlay_delta != 0 {
                    let next = stepped(&OverlayLevel::ALL, profile.overlay_level, overlay_delta);
                    changed |= self.store.update_active(active_app, |p| p.overlay_level = next);
                }
            }
            publish_hud(rows, self.store.active_profile(active_app).overlay_level, shortcut_hud);

            // Only the active Steam native drawer may edit Pixel against a
            // live texture lease. The launcher/non-native paths stay launch-only.
            let filter_context = (steam_skin && native_system_power && !scope_changed)
                .then_some(rate_context).flatten();
            let live_filter = filter_context.map_or_else(QamNativeFilter::default,
                |context| QamNativeFilter::read(context, login, native));
            let next_filter = if steam_skin {
                let filters = ScalingFilter::PRIMARY_FILTERS;
                let integer = profile.scaling_filter == ScalingFilter::Integer;
                let allowed = qam_filter_mask(&filters, launch.options.as_deref(), live_filter.lease.is_some());
                let primary = if filters.contains(&profile.scaling_filter) {
                    primary_filter_rail(rows, step, profile.scaling_filter, allowed, live_filter.lease)
                } else {
                    // Do not falsely place an existing Integer filter on a
                    // Linear/Pixel/FSR notch.
                    disabled_steam_perf_slider(rows, t!("Scaling filter"),
                        &filters.map(primary_filter_label), super::PerfUnavailableReason::ReadOnly);
                    None
                };
                // Keep the official Pixel stop. Name precisely the unavailable route and
                // never rewrite an existing value merely by drawing the panel.
                if profile.scaling_filter != ScalingFilter::Nearest
                    && filters.iter().position(|&v| v == ScalingFilter::Nearest)
                        .is_some_and(|i| allowed & (1 << i) == 0) {
                    rows.note(&format!("{} · {}: {}", t!("Scaling filter"),
                        primary_filter_label(ScalingFilter::Nearest), t!("Unavailable")));
                }
                let extension = qa_toggle(rows, step, qa_id("perf-profile-integer-filter"), icons::MONITOR,
                    t!("Integer scaling filter"), integer)
                    .map(|on| if on { ScalingFilter::Integer } else { ScalingFilter::Linear });
                extension.or(primary)
            } else {
                let filters = ScalingFilter::ALL;
                let delta = qa_choice(rows, step, qa_id("perf-profile-scaling"), icons::SPARKLE,
                    t!("Scaling filter"), scaling_filter_label(profile.scaling_filter));
                (delta != 0).then(|| stepped(&filters, profile.scaling_filter, delta))
            };
            // A genuine row event alone is not a write authority. The lease
            // must still match when the Pixel notch action is consumed.
            let next_filter = next_filter.filter(|&filter| {
                !steam_skin || filter != ScalingFilter::Nearest
                    || (rows.active && !rows.ui.ctx().will_discard() && filter_context.is_some_and(|context| {
                        live_filter.lease.is_some() && live_filter.lease
                            == QamNativeFilter::read(context, login, native_perf_state(rows.ui.ctx())).lease
                    }))
            });
            let filter_edited = next_filter.is_some_and(|filter|
                self.store.update_active(active_app, |p| p.scaling_filter = filter));
            changed |= filter_edited;
            let sharpness = clamp_sharpness(profile.sharpness);
            let sharpness_delta = sharpness_step(rows, step, sharpness);
            if sharpness_delta != 0 {
                let next = stepped(&SHARPNESS_LEVELS, sharpness, sharpness_delta);
                changed |= self.store.update_active(active_app, |p| p.sharpness = next);
            }
            let selected_filter = self.store.active_profile(active_app).scaling_filter;
            for note in scaling_launch_notes(selected_filter, launch, live_filter.lease.is_some()) {
                rows.note(&note);
            }
            if let Some(context) = filter_context
                && matches!(selected_filter, ScalingFilter::Linear | ScalingFilter::Nearest)
                && live_filter.lease.is_some()
            {
                let confirmed = (!filter_edited && !scaling_edited).then(|| {
                    let now = QamNativeFilter::read(context, login, native_perf_state(rows.ui.ctx()));
                    now.confirmed_commit(scaling_view.sampled_filter, context, scale_desired, selected_filter)
                }).flatten();
                let phase = if let Some(sequence) = confirmed {
                    native_phase_caption(NativePerfPhase::Applied { sequence })
                } else if filter_edited {
                    native_phase_caption(NativePerfPhase::Selected)
                } else {
                    t!("Not confirmed")
                };
                rows.note(&format!("{} · {}: {phase}", t!("Scaling filter"), primary_filter_label(selected_filter)));
            }

            if steam_skin {
                changed |= self.cpu_profile_controls(rows, step, active_app, &f.app.state, scope_transition, isolated);
                launcher_hud_row(rows, step, f, isolated);
            }
            let current_profile = self.store.active_profile(active_app);
            if let Some((before_scope, QamProfileReset { saved_changed: edited, cache_cleared, power_request: request })) =
                self.reset_profile_from_row(rows, active_app, f.app.state.playing)
            {
                let before_refresh = current_profile.refresh_target;
                #[cfg(target_os = "linux")]
                {
                    // A disk-only clear must not re-publish GPU/CPU tuning.
                    memory_only_reset = edited && !changed && current_profile == PerformanceProfile::default();
                }
                if cache_cleared {
                    rows.ui.ctx().request_repaint();
                }
                changed |= edited;
                scope_changed |= edited;
                if edited {
                    let after_scope = self.store.active_scope(active_app);
                    let after_refresh = self.store.active_profile(active_app).refresh_target;
                    let running_has_override =
                        running_game_has_refresh_override(&self.store, f.app.state.playing);
                    if let Some(plan) = plan_scope_refresh_sync_for_running(
                        before_scope,
                        before_refresh,
                        after_scope,
                        after_refresh,
                        f.app.state.playing,
                        running_has_override,
                        ScopeEdit::Reset,
                    ) {
                        pending_refresh_sync = Some(plan);
                    }
                    trace_scope(&self.store, active_app, "reset", self.loaded && self.pending_load.is_none(), request);
                }
                let owns_live = self.store.scope_applies_live(self.store.active_scope(active_app), f.app.state.playing)
                    && pre_launch_target(active_app, f.app.state.playing).is_none();
                live_edit |= request.is_some() && owns_live && f.app.state.playing.is_some();
                if !live_edit && owns_live && f.app.state.playing.is_none() && let Some(next_armada) = request
                    && self.armada.current_for(self.armada_owner(&f.app.state, active_app), Instant::now())
                        .and_then(ArmadaSample::preset).is_some()
                {
                    self.apply_armada_profile(next_armada, isolated, f, rows.ui.ctx().clone());
                }
            }
        } else {
            self.gpu_target_picker.clear();
            publish_hud(rows, self.store.active_profile(active_app).overlay_level, shortcut_hud);
        }

        if steam_skin && show_advanced && qa_button(rows, qa_id("perf-diagnostics"), icons::SLIDERS,
            t!("Diagnostics"), if self.steam_diagnostics_open { t!("On") } else { t!("Off") }, false)
            && rows.active
        {
            self.steam_diagnostics_open = !self.steam_diagnostics_open;
            rows.ui.ctx().request_repaint();
        }
        if !steam_skin || self.diagnostics_open() {
            if steam_skin {
                profile_heading(rows, self.store.active_scope(active_app), active_app.is_none(), &f.app.state);
            }
            #[cfg(target_os = "linux")]
            if !isolated && !live_edit && active_app == live_context.running
                && let Some(r) = armada_power::game_power_readout(active_app, f.app.state.playing_revision)
            {
                let label = |p: Option<ArmadaPowerProfile>| p.map_or_else(|| t!("Unknown"), |v| v.label(i18n::language()));
                let mut readings = Vec::new();
                if let Some(requested) = r.requested_profile {
                    readings.push(format!("{}: {}", t!("Requested"), label(Some(requested))));
                    if r.active_profile != Some(requested) {
                        // A mismatch is not proof of a thermal clamp, a watt
                        // limit, or a successfully applied request.
                        readings.push(t!("Hardware did not confirm the requested performance settings.").to_owned());
                    }
                }
                readings.push(t!("Active power profile: {profile}", profile = label(r.active_profile)));
                readings.push(t!("Baseline power profile: {profile}", profile = label(r.baseline_profile)));
                telemetry_note(rows, &readings);
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
            if !isolated && let Some(draw) = super::super::system::SystemStatus::latest_pack_readout().and_then(system_draw_readout) {
                telemetry_note(rows, &[draw]);
            }
            let telemetry_now = Instant::now();
            if let Some(sample) = self.armada.current_for(self.armada_owner(&f.app.state, active_app), telemetry_now) {
                let tel = &sample.telemetry;
                let mut parts = Vec::new();
                if let Some(temp) = tel.temperature_c {
                    parts.push(format!("{temp:.1}°C"));
                }
                if let Some(pct) = sample.observed_charge_threshold_at(telemetry_now, super::current_wake_epoch()) {
                    parts.push(t!("Observed charge limit: {pct}%", pct = pct));
                }
                if let Some(rpm) = tel.fan_rpm {
                    parts.push(telemetry_quantity(rpm, "RPM"));
                }
                if let Some(gov) = tel.governor {
                    let value = gov.label(i18n::language()).replace(' ', "\u{00A0}");
                    parts.push(t!("Governor: {gov}", gov = value));
                }
                // Native Advanced already shows these facts in the GPU block.
                // Legacy diagnostics share the same Auto-vs-manual labels.
                if !steam_skin || !show_advanced {
                    parts.extend(super::super::steam_ui::qam::performance::gpu_clock_readback_notes(
                        tel.gpu_manual, tel.gpu_clock_mhz,
                        tel.gpu_capability.as_ref().and_then(|cap| cap.current_hz),
                    ).into_iter().flatten());
                }
                if let Some(lavd) = tel.cpu_lavd {
                    parts.push(scheduler_readout(lavd));
                }
                if let Some(actual) = tel.profile
                    && actual != displayed_armada
                {
                    parts.push(t!("Active power profile: {profile}", profile = actual.label(i18n::language())));
                }
                if let Some(n) = tel.download_leases { parts.push(t!("Download mode leases: {n}", n = n)); }
                telemetry_note(rows, &parts);
            }

        }

        #[cfg(test)]
        self.sync_active_override(active_app);

        let previous_save = self.saver.next_gen;
        if changed {
            self.stopped_refresh = None;
            #[cfg(target_os = "linux")]
            if !isolated && (!memory_only_reset || self.store.active_profile(active_app) != profile) {
                self.publish_armada_tuning(&f.app.state, active_app, rows.ui.ctx(), before_tuning,
                    before_tuning_scope, before_saved_tuning, reconcile_scope);
            }
            self.persist(
                isolated,
                Some(rows.ui.ctx().clone()),
                scope_changed || pending_refresh_sync.is_some() || self.store.is_per_game_enabled(active_app),
                false,
            );
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if let Some((context, login, scope, original)) = tearing_off
                && previous_save.checked_add(1) == Some(self.saver.next_gen)
                && self.store.active_scope(Some(context.app)) == scope
                && !self.store.active_profile(Some(context.app)).allow_tearing
            {
                let proof = TearingOffReadback { app: context.app, scope, write_revision: self.saver.next_gen };
                let saver = Arc::clone(&self.saver.shared);
                let _ = f.app._rt.spawn_blocking(move || {
                    if proof.wait(&saver) && original(context, login) {
                        tracing::debug!("requested withdrawal of the original TEAR1 after verified Off");
                    }
                });
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if let Some((before, app)) = hud_before.zip(hud_app) {
                let selected = HudProfileValue::for_app(&self.store, app);
                if self.saver.next_gen > previous_save && (selected != before || inherited_hud.is_some()) {
                    self.hud_edit = HudEdit::new(selected, &self.saver);
                }
            }
            rows.ui.ctx().request_repaint();
        }
        // The click may have changed the scope of the very frame that polled
        // a reply. Rebind before issuing or displaying any current result.
        self.observe_refresh_edit_view(RefreshEditView {
            app: active_app, scope: self.store.active_scope(active_app), visit: drawer_visit,
        });
        let native_refresh_ui = steam_skin && native_system_power && !isolated;
        let refresh_key = self.current_refresh_retry_key(rows, f, native_refresh_ui, active_app);
        let retry_input = rows.active && rows.ui.is_enabled() && !rows.ui.ctx().will_discard();
        // An accepted per-game switch may reconcile its own refresh plan
        // after fencing the rest of the frame. It does not activate Retry.
        let scope_sync_input = steam_skin && scope_transition && pending_refresh_sync.is_some()
            && rows.ui.is_enabled() && !rows.ui.ctx().will_discard();
        if (retry_input || scope_sync_input) && refresh_key.is_some() {
            let frame = rows.ui.ctx().cumulative_frame_nr();
            rows.ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(REFRESH_RETRY_FRAME), frame));
        }
        if self.refresh_retry.is_some_and(|offer| Some(offer.key) != refresh_key) {
            self.retire_refresh_retry();
        }
        if let Some(plan) = pending_refresh_sync {
            let stopped = plan.stopped_game(f.app.state.playing);
            let saved = stopped.then(|| self.stopped_refresh_readback(plan, previous_save, false)).flatten();
            if !stopped || saved.is_some() {
                self.apply_panel_refresh(plan, isolated, f, rows.ui.ctx().clone(),
                    refresh_key.filter(|_| retry_input || scope_sync_input), false, saved);
            }
        }

        #[cfg(target_os = "linux")]
        if !isolated && live_edit && let Some(game) = f.app.state.playing.filter(|&id| id != 0) {
            let requested = self.store.active_profile(Some(game)).armada_power_profile
                .or(self.store.global.armada_power_profile);
            let can_submit = self.armada.current_for(self.armada_owner(&f.app.state, active_app), Instant::now())
                .and_then(ArmadaSample::preset).is_some();
            if should_submit_game_power(reconcile_scope, requested, can_submit) {
                self.armada_write_seq.fetch_add(1, Ordering::SeqCst);
                self.armada.apply = None;
                self.armada.invalidate_probe();
                self.armada_unconfirmed = None;
                armada_power::queue_game_power_edit(game, &self.store, f.app.state.playing_revision);
            } else {
                self.armada_unconfirmed = requested.map(armada_from_preset);
            }
        }
        let final_profile = self.store.active_profile(active_app);
        select_native_perf_scoped(rows.ui.ctx(), native_context, Some(f.app.state.launch_epoch),
            native_context.and_then(|context| self.qam_native_launch_profile(context.app, display_scaling)));
        rows.ui.ctx().data_mut(|d| {
            d.insert_temp(egui::Id::unique(ACTIVE_PERF_PROFILE_CTX_KEY), final_profile);
        });
        #[cfg(target_os = "linux")]
        if !isolated {
            let decky_names = super::decky::cached_active_plugin_names();
            let options = launch.options.as_deref();
            let notices = performance_notices(
                self.conflict_notices(final_profile, options, &decky_names), show_advanced, active_app,
            );
            render_conflict_banners(rows, &notices);
        }
        if !isolated && let Some(app) = f.app.state.playing.filter(|id| Some(*id) == active_app)
            && let Some(intent) = launch.saved {
            let effect = intent.configured();
            if effect != super::framegen_status::ConfiguredPipeline::None {
                if !show_advanced {
                    rows.note(&pipeline_request_note(intent));
                }
                if let Some(sample) = rows.ui.ctx().data(|d| {
                    d.get_temp::<super::framegen_status::TimingSample>(egui::Id::unique(
                        super::framegen_status::TIMING_SAMPLE_KEY,
                    ))
                }) {
                    render_timing_notices(rows, timing_notices(
                        Some(app), f.app.state.playing_revision, effect, final_profile, sample,
                    ));
                }
            }
        }
        // This is a next-launch preview, not a write to the Home environment.
        let env_overrides = client::perf_profile::export_env(&self.store.active_profile(active_app), &Default::default());
        let scope_persisted = if isolated { ProfilePersistenceStatus::Selected }
            else { self.persistence.status(&self.store, active_app) };
        let session_persisted = (!isolated)
            .then(|| self.persistence.session_status(&self.store)).flatten();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let inherited_failed = Self::inherited_hud_save_failed(inherited_hud.as_ref(), changed, session_persisted);
        let persisted = profile_save_notice(scope_persisted, session_persisted);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let persisted = if inherited_failed {
            ProfilePersistenceStatus::Failed
        } else {
            persisted
        };
        if steam_skin && let Some(label) = current_hud_reader_label(
            rows, &self.store, active_app,
            save_session.allows_retry() && self.save_session == Some(save_session)
                && !self.corrupt_fallback && !scope_transition,
            &persisted,
        ) {
            // Metadata only: the existing reader owns opt-in, focus and actual
            // effect dispatch. Never announce runtime application here.
            super::offer_qam_reader(rows, qa_id("perf-profile-overlay"), &label);
        }
        match persisted {
            ProfilePersistenceStatus::Selected => {
                if show_advanced {
                    rows.note(t!("Performance profile selected; not verified on disk."));
                }
                if self.corrupt_fallback {
                    rows.note(t!("Saved performance profiles could not be read. Defaults were restored."));
                }
            }
            ProfilePersistenceStatus::Pending => rows.note(t!("Saving performance profile")),
            ProfilePersistenceStatus::Verified => {
                if show_advanced {
                    rows.note(t!("Performance profile saved and verified"));
                }
            }
            ProfilePersistenceStatus::Failed => {
                rows.note(t!("Could not save performance profile. Changes remain active for this session."));
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let retry_revision = self.profile_retry_revision(save_session, changed);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let retry_revision = self.hud_retry_revision(save_session, changed, inherited_failed);
                if let Some((revision, review)) = retry_revision.map(|rev| (rev, self.saver.needs_conflict_review(rev)))
                    && rows.active && !rows.ui.ctx().will_discard()
                    && qa_button(rows, qa_id(if review { "perf-profile-save-reload" } else { "perf-profile-save-retry" }).with((save_session, active_app, revision)),
                        icons::REFRESH, if review { t!("Reload") } else { t!("Retry save") }, "", false)
                {
                    // A changed edit target needs a fresh, read-only review. This
                    // click cannot stage another write or authorize hardware.
                    if review {
                        self.invalidate();
                        rows.ui.ctx().request_repaint();
                        return;
                    }
                    // Retry current scoped edits (not the old whole-store snapshot).
                    let previous_save = self.saver.next_gen;
                    let stopped = self.stopped_retry_plan(revision);
                    self.persist(false, Some(rows.ui.ctx().clone()), false, true);
                    if let Some(plan) = stopped
                        && let Some(saved) = self.stopped_refresh_readback(plan, previous_save, true) {
                        self.apply_panel_refresh(plan, false, f, rows.ui.ctx().clone(), None, false, Some(saved));
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if inherited_hud.is_some() && self.saver.next_gen > previous_save && let Some(app) = hud_app {
                        self.hud_edit = HudEdit::new(HudProfileValue::for_app(&self.store, app), &self.saver);
                    }
                    rows.ui.ctx().request_repaint();
                }
            }
        }
        if let Some(err) = self.visible_refresh_error() {
            rows.note(&format_refresh_error_note(err));
            if retry_input && let Some(offer) = self.current_refresh_retry(refresh_key)
                && refresh_retry_row(rows, offer)
                && self.current_refresh_retry(self.current_refresh_retry_key(rows, f, native_refresh_ui, active_app))
                    .is_some_and(|now| now.attempt == offer.attempt)
            {
                // The other profile-save path is above this row. This is
                // only the explicit same-plan checked panel transaction.
                self.apply_panel_refresh(offer.plan, isolated, f, rows.ui.ctx().clone(), Some(offer.key), true, None);
            }
        }
        if !steam_skin || self.diagnostics_open() {
            if !env_overrides.is_empty() {
                // This count includes Aurora intention markers and is
                // not evidence that a native runtime actually uses them.
                rows.note(&format!("{} ({})", t!("Launch options"), env_overrides.len()));
            } else {
                rows.note(t!(
                    "Default profile active. Auto-HDR, frame generation, and NPU power settings stay untouched."
                ));
            }
        }
        if show_advanced {
            rows.separator();
            mark_steam_advanced_tail(rows);
        }
    }
}

#[cfg(test)]
pub(super) fn fixture_hud_choice(level: OverlayLevel) -> HudEdit {
    let mut saver = AsyncSaver::default();
    saver.next_gen = 1;
    HudEdit::new(HudProfileValue { scope: ProfileScope::Global, level }, &saver).unwrap()
}

#[test]
fn w38_hud_save_requires_the_current_writer_revision_and_exact_profile() {
    let mut saver = AsyncSaver::default();
    saver.next_gen = 2;
    let mut selected = ProfileStore::default();
    selected.update_active(Some(42), |p| p.overlay_level = OverlayLevel::Detailed);
    let edit = HudEdit::new(HudProfileValue::for_app(&selected, 42), &saver).unwrap();
    { // Same contents from an older save cannot settle the newer selection.
        let mut st = saver.shared.0.lock().unwrap();
        st.last_verified = Some((1, selected.clone()));
        st.last_error = Some((2, std::io::ErrorKind::PermissionDenied));
    }
    assert!(edit.failed());
    assert!(edit.verified_store(42).is_none());
    {
        let mut st = saver.shared.0.lock().unwrap();
        st.last_verified = Some((3, ProfileStore::default()));
    }
    assert!(edit.verified_store(42).is_none());
    saver.shared.0.lock().unwrap().last_verified = Some((4, selected.clone()));
    assert_eq!(edit.verified_store(42), Some(selected));
    assert!(!edit.failed());
}


#[test]
fn w53_qam_hud_reopen_reconciles_per_game_to_global_and_retry_save() {
    use super::{ManagedHudProfile, ManagedHudSession, NativeQamPaintScope, SteamRailTab, hud_state};

    let game = ManagedHudSession { owner: 7, launch_epoch: 8, login: 9, app: 42,
        playing_revision: 10, game_instance: 11, wake: 12 };
    let session = ProfileSaveSession { owner: game.owner, login: game.login,
        transport: game.launch_epoch, authenticated: true, isolated: false };
    let mut persisted = ProfileStore::default();
    persisted.global.fps_limit = FpsLimit::Fps30;
    persisted.global.overlay_level = OverlayLevel::Off;
    persisted.set_use_per_game_profile(game.app, true);
    persisted.update_active(Some(game.app), |p| {
        p.fps_limit = FpsLimit::Fps60;
        p.overlay_level = OverlayLevel::Detailed;
    });
    persisted.set_use_per_game_profile(77, true);

    let preview = hud_state::CoveredHudVisit::new(game, NativeQamPaintScope {
        viewport: egui::ViewportId::ROOT, pass: 1, instance: 1, visit: 2, page: 1,
        tab: SteamRailTab::Performance,
    }, Some(1), 2).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let ctx = egui::Context::default();
    let open = |store: ProfileStore| {
        let mut panel = Panel::default();
        panel.observe_save_session(session);
        panel.loaded = true;
        panel.last_app = Some(game.app);
        panel.live_context = Some(LiveProfileContext::new(game.owner, game.launch_epoch,
            Some(game.app), game.playing_revision));
        panel.persistence.load(&store, LoadStatus::Loaded, 0);
        panel.store = store;
        panel
    };

    for per_game in [false, true] {
        for failed in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("perf.json");
            let mut disk = persisted.clone();
            disk.set_use_per_game_profile(game.app, !per_game);
            save_to_path_verified(&path, &disk).unwrap();
            let expected_scope = if per_game { ProfileScope::PerGame(game.app) } else { ProfileScope::Global };
            let expected_level = if per_game { OverlayLevel::Detailed } else { OverlayLevel::Off };
            let mut previous = open(disk.clone());
            assert!(edit_scope(&mut previous.store, Some(game.app), Some(game.app),
                ScopeEdit::PerGame(per_game)).0);
            // Include an unrelated unsaved change that must not cross the HUD handoff.
            previous.store.global.fps_limit = FpsLimit::Fps120;
            if failed {
                previous.persist_to(path.join("not-a-directory"), None, true, false);
            } else {
                // Stop before the worker's debounce/write without relying on timing.
                previous.saver.next_gen = 1;
                previous.saver.shared.0.lock().unwrap().pending =
                    Some((path.clone(), previous.persistence.save_intent(&previous.store), 1));
            }
            let edit = HudEdit::new(HudProfileValue::for_app(&previous.store, game.app), &previous.saver).unwrap();
            assert_eq!(edit.failed(), failed);
            assert!(edit.verified_store(game.app).is_none());

            let mut root = ManagedHudProfile::default();
            root.disk.loaded = true;
            root.disk.store = disk.clone(); // No live profile read is allowed in this fixture.
            root.begin_pass(Some(game));
            root.accept(game, edit.clone());
            let mut sheet = ManagedHudProfile::default();
            sheet.begin_sheet(&root, true);
            let mut reopened = open(load_from_path(&path).0);
            let inherited = reopened.reconcile_inherited_hud(Some(game.app), sheet.edit_for(Some(game)));
            assert!(inherited.is_some(), "a valid other-writer offer survives reopening");
            assert_eq!(reopened.store.active_scope(Some(game.app)), expected_scope);
            assert_eq!(reopened.store.use_per_game_profile(Some(game.app)), per_game);
            let selection = reopened.current_qam_hud_level(game);
            let level = PerfOverlayLevel::from_profile_level(expected_level);
            assert_eq!(selection, Some(level));
            assert_eq!(root.level(&rt, &ctx, game.app), selection);
            assert_eq!(hud_state::preview_level(Some(preview), Some(preview), selection),
                level.is_visible().then_some(level));
            assert_eq!(reopened.saver.next_gen, 0, "reopening does not enqueue a write");
            assert!(reopened.qam_native_launch_profile(game.app, None).is_none(),
                "a passive HUD scope projection cannot select other native lanes");
            let mut expected_store = disk.clone();
            expected_store.set_use_per_game_profile(game.app, per_game);
            assert_eq!(reopened.store, expected_store, "the old unsaved fields are not restored");
            assert_eq!(load_from_path(&path), (disk.clone(), LoadStatus::Loaded));

            let inherited_failed = Panel::inherited_hud_save_failed(inherited.as_ref(), false,
                reopened.persistence.session_status(&reopened.store));
            assert_eq!(inherited_failed, failed);
            assert_eq!(reopened.hud_retry_revision(session, false, inherited_failed), failed.then_some(0));
            assert_eq!(reopened.hud_retry_revision(session, true, inherited_failed), None);
            assert_eq!(reopened.hud_retry_revision(ProfileSaveSession { login: 99, ..session },
                false, inherited_failed), None);

            for wrong in [None, Some(ManagedHudSession { app: 43, ..game }),
                Some(ManagedHudSession { owner: 17, ..game }), Some(ManagedHudSession { login: 19, ..game }),
                Some(ManagedHudSession { launch_epoch: 18, ..game }),
                Some(ManagedHudSession { playing_revision: 20, game_instance: 21, ..game }),
                Some(ManagedHudSession { wake: 22, ..game })]
            {
                let mut other = open(disk.clone());
                let app = wrong.map(|scope| scope.app);
                let carried = other.reconcile_inherited_hud(app, sheet.edit_for(wrong));
                assert!(carried.is_none(), "the other session never adopts this offer: {wrong:?}");
                assert_eq!(other.store, disk);
                assert!(!Panel::inherited_hud_save_failed(carried.as_ref(), false, None));
            }
            let mut retired = open(disk.clone());
            assert!(retired.reconcile_inherited_hud(Some(game.app), Some(edit.clone())).is_some());
            assert!(retired.reconcile_inherited_hud(None, None).is_none());
            assert_eq!(retired.store, disk, "ending the offer retires unverified projection");
            let mut invalid = open(disk.clone());
            assert!(invalid.reconcile_inherited_hud(None, Some(edit.clone())).is_none());
            if per_game {
                assert!(invalid.reconcile_inherited_hud(Some(43), Some(edit.clone())).is_none());
            }
            assert_eq!(invalid.store, disk);

            if failed {
                reopened.persist_to(path.clone(), None, true, true);
                assert!(reopened.saver.committed(reopened.saver.next_gen));
                assert!(reopened.qam_native_launch_profile(game.app, None).is_some());
                let retry = HudEdit::new(HudProfileValue::for_app(&reopened.store, game.app), &reopened.saver).unwrap();
                assert_eq!(retry.verified_store(game.app), Some(expected_store.clone()));
                assert!(edit.verified_store(game.app).is_none(), "the previous writer cannot authorize retry success");
                assert_eq!(load_from_path(&path), (expected_store, LoadStatus::Loaded));
            }
        }
    }
}

fn pipeline_request_note(intent: PipelineIntent) -> String {
    format!("{}: {}", t!("Per-game pipeline request"), intent.saved_label())
}

fn qam_filter_mask(filters: &[ScalingFilter], launch_options: Option<&str>, native_pixel: bool) -> u8 {
    use client::perf_profile::{ScalingLaunchRoute, scaling_launch_route_for_options};
    let pixel_available = native_pixel || scaling_launch_route_for_options(ScalingFilter::Nearest, launch_options)
        != ScalingLaunchRoute::NearestUnavailable;
    filters.iter().enumerate().take(8).fold(0u8, |mask, (i, &f)| {
        if f == ScalingFilter::Nearest && !pixel_available { mask } else { mask | (1 << i) }
    })
}

fn scaling_launch_notes(filter: ScalingFilter, launch: &LaunchPreference, native_pixel: bool) -> Vec<String> {
    use client::perf_profile::{ScalingLaunchRoute as Route, scaling_launch_route_for_options};
    let route = scaling_launch_route_for_options(filter, launch.options.as_deref());
    let mut notes = Vec::new();
    match route {
        Route::NearestUnavailable if native_pixel => {}
        Route::NearestUnavailable => notes.push(format!("{} · {}: {}",
            t!("Scaling filter"), primary_filter_label(filter), t!("Unavailable"))),
        Route::FrameGeneration => {
            if let Some(intent) = launch.saved {
                notes.push(pipeline_request_note(intent));
            }
        }
        Route::ExternalScaler => notes.push(format!("{} · {}: {}",
            t!("Launch options"), t!("Scaling filter"), t!("Unavailable"))),
        Route::IntegerRequest => notes.push(format!("{} · {}", t!("Integer scaling filter"), t!("Launch options"))),
        Route::FsrRequest => notes.push(t!("FSR is a launch filter; native sharpening is unavailable.").into()),
        Route::Default => {}
    }
    if route != Route::FsrRequest {
        // Sharpness remains editable/persistable; execution is unavailable
        // unless the selected FSR route is actually admitted at launch.
        notes.push(format!("{} (FSR) · {}", t!("Sharpness"), t!("Unavailable")));
    }
    notes
}

fn sharpness_step(rows: &mut DrawerRows<'_>, step: Step, sharpness: u8) -> i32 {
    let item = qa_id("perf-profile-sharpness");
    let value = format!("{sharpness}/{MAX_SHARPNESS}");
    if super::is_steam_skin(rows.ui.ctx()) {
        // Same discrete Step contract as the legacy choice. Do not turn
        // this profile setting into a drag-to-write hardware slider.
        let fraction = f32::from(sharpness) / f32::from(MAX_SHARPNESS);
        qa_steam_perf_notches(rows, step, item, t!("Sharpness"), &value, fraction, None)
    } else {
        qa_choice(rows, step, item, icons::SLIDERS, t!("Sharpness"), &value)
    }
}

fn mark_steam_advanced_tail(rows: &mut DrawerRows<'_>) {
    // Scroll the final read-only notes with the last real advanced control;
    // never register the disabled reset or a status note as a new target.
    let reset = qa_id("perf-profile-reset");
    let diagnostics = qa_id("perf-diagnostics");
    let anchor = if rows.focus.exists(diagnostics) {
        diagnostics
    } else if rows.focus.exists(reset) {
        reset
    } else if rows.focus.exists(qa_id("perf-launcher-hud")) {
        qa_id("perf-launcher-hud")
    } else {
        qa_id("perf-profile-sharpness")
    };
    if rows.focus.exists(anchor) {
        super::steam_footer_extent(rows, anchor);
    }
}


// Launcher visibility is a separate preference, not a ProfileStore field:
// selecting/switching/resetting a game must never publish a launcher change.
const LAUNCHER_HUD_FILE: &str = "launcher_perf_hud.json";
const LAUNCHER_HUD_CTX_KEY: &str = "aurora_launcher_perf_hud_readback";
const LAUNCHER_HUD_PREVIEW_KEY: &str = "aurora_launcher_perf_hud_preview";
const HUD_IO_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LauncherHudFile {
    version: u8,
    enabled: bool,
}
impl LauncherHudFile {
    const fn new(enabled: bool) -> Self { Self { version: 1, enabled } }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LauncherHudReadback {
    pub(crate) enabled: Option<bool>,
    pub(crate) pending: bool,
    pub(crate) failed: bool,
}

// One owner across both launcher and game QAM frames, including QAM teardown.
// A blocked filesystem operation never starts a second, competing writer.
// The renderer reads only the last *confirmed* preference, not requested input.
#[derive(Default)]
struct LauncherHudPolicy {
    enabled: Option<bool>,
    in_flight: Option<Instant>,
    failed_at: Option<Instant>,
}
impl LauncherHudPolicy {
    fn readback_at(&self, now: Instant) -> LauncherHudReadback {
        LauncherHudReadback {
            enabled: self.enabled,
            pending: self.in_flight.is_some(),
            failed: self.failed_at.is_some() ||
                self.in_flight.is_some_and(|t| now.saturating_duration_since(t) >= HUD_IO_TIMEOUT),
        }
    }

    fn begin(&mut self, request: Option<(bool, bool)>, now: Instant) -> bool {
        if self.in_flight.is_some() { return false; }
        match request {
            Some((expected, next)) if self.enabled == Some(expected) && expected != next => {}
            None if self.enabled.is_none() && self.failed_at.is_none_or(|t| now.saturating_duration_since(t) >= HUD_IO_TIMEOUT) => {}
            _ => return false,
        }
        self.in_flight = Some(now);
        self.failed_at = None;
        true
    }

    fn finish(&mut self, value: std::io::Result<bool>, now: Instant) {
        debug_assert!(self.in_flight.is_some());
        self.in_flight = None;
        match value {
            Ok(observed) => { self.enabled = Some(observed); self.failed_at = None; }
            Err(_) => {
                // The write may have failed before OR after rename. Re-read the
                // actual file on the next load rather than inventing rollback.
                self.enabled = None;
                self.failed_at = Some(now);
            }
        }
    }
}
static LAUNCHER_HUD_POLICY: Mutex<LauncherHudPolicy> = Mutex::new(LauncherHudPolicy {
    enabled: None, in_flight: None, failed_at: None,
});

fn launcher_hud_path_ok(path: &std::path::Path) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    let Some(parent) = path.parent() else {
        return Err(Error::new(ErrorKind::InvalidInput, "launcher HUD parent"));
    };
    let info = std::fs::symlink_metadata(parent)?;
    if !info.is_dir() || info.file_type().is_symlink() {
        return Err(Error::new(ErrorKind::InvalidInput, "unsafe launcher HUD parent"));
    }
    // Reject Windows reparse points too (the new production route is native Linux).
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if info.file_attributes() & 0x400 != 0 {
            return Err(Error::new(ErrorKind::InvalidInput, "unsafe launcher HUD parent"));
        }
    }
    Ok(())
}

fn read_launcher_hud(path: &std::path::Path) -> std::io::Result<bool> {
    use std::io::{Error, ErrorKind, Read};
    launcher_hud_path_ok(path)?;
    let info = match std::fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if !info.is_file() || info.file_type().is_symlink() || info.len() > 256 {
        return Err(Error::new(ErrorKind::InvalidData, "invalid launcher HUD file"));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if info.file_attributes() & 0x400 != 0 {
            return Err(Error::new(ErrorKind::InvalidInput, "unsafe launcher HUD file"));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if info.nlink() != 1 {
            return Err(Error::new(ErrorKind::InvalidInput, "linked launcher HUD file"));
        }
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(257).read_to_end(&mut bytes)?;
    if bytes.len() > 256 { return Err(Error::new(ErrorKind::InvalidData, "launcher HUD file too large")); }
    let value = serde_json::from_slice::<LauncherHudFile>(&bytes).map_err(Error::other)?;
    if value.version != 1 {
        return Err(Error::new(ErrorKind::InvalidData, "launcher HUD version"));
    }
    Ok(value.enabled)
}

fn update_launcher_hud(path: &std::path::Path, expected: bool, next: bool) -> std::io::Result<bool> {
    use std::io::{Error, ErrorKind};
    if read_launcher_hud(path)? != expected {
        return Err(Error::new(ErrorKind::InvalidData, "launcher HUD changed since readback"));
    }
    let json = serde_json::to_string(&LauncherHudFile::new(next)).map_err(Error::other)?;
    super::super::system::display_ergonomics::save_json_atomic_private(path, &json)?;
    let observed = read_launcher_hud(path)?;
    if observed != next {
        return Err(Error::new(ErrorKind::InvalidData, "launcher HUD readback mismatch"));
    }
    Ok(observed)
}

fn launcher_hud_request(
    ctx: &egui::Context, rt: &tokio::runtime::Runtime, request: Option<(bool, bool)>,
) {
    if !LAUNCHER_HUD_POLICY.lock().unwrap_or_else(|p| p.into_inner()).begin(request, Instant::now()) {
        return;
    }
    let ctx = ctx.clone();
    rt.spawn(async move {
        let result = tokio::task::spawn_blocking(move || {
            let path = default_profiles_path().with_file_name(LAUNCHER_HUD_FILE);
            match request {
                Some((expected, next)) => update_launcher_hud(&path, expected, next),
                None => read_launcher_hud(&path),
            }
        }).await.unwrap_or_else(|_| Err(std::io::Error::other("launcher HUD worker cancelled")));
        LAUNCHER_HUD_POLICY.lock().unwrap_or_else(|p| p.into_inner()).finish(result, Instant::now());
        ctx.request_repaint_of(egui::ViewportId::ROOT);
        ctx.request_repaint();
    });
}

/// Live policy readback for a launcher-root render consumer. No game-profile
/// mutation; no new worker or file read per frame. Preview is context-local.
pub(crate) fn launcher_hud_readback(
    ctx: &egui::Context, rt: &tokio::runtime::Runtime, isolated: bool,
) -> LauncherHudReadback {
    let isolated = isolated || client::store::preview_root().is_some()
        || std::env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1");
    let rb = if isolated {
        LauncherHudReadback {
            enabled: Some(ctx.data(|d| d.get_temp::<bool>(egui::Id::unique(LAUNCHER_HUD_PREVIEW_KEY))).unwrap_or(false)),
            ..Default::default()
        }
    } else {
        launcher_hud_request(ctx, rt, None);
        LAUNCHER_HUD_POLICY.lock().unwrap_or_else(|p| p.into_inner()).readback_at(Instant::now())
    };
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(LAUNCHER_HUD_CTX_KEY), rb));
    if rb.pending { ctx.request_repaint_after(Duration::from_millis(200)); }
    rb
}

fn effective_launcher_hud(
    rb: LauncherHudReadback, launcher_visible: bool, running: Option<AppId>, level: OverlayLevel,
) -> PerfOverlayLevel {
    if rb.enabled != Some(true) || !launcher_visible || running.is_some_and(|id| id != 0) {
        PerfOverlayLevel::Off
    } else {
        PerfOverlayLevel::from_profile_level(level)
    }
}

/// Explicit renderer adapter: called on the real launcher ROOT after the
/// navigation pass, never from an in-game drawer/capture context. Supply the
/// existing global overlay level and a genuine launcher-native snapshot only.
/// The caller owns launcher visibility/focus and telemetry cadence; never infer
/// FPS from panel Hz or the game HUD. Until that call site lands, render is OPEN.
pub(crate) fn paint_launcher_hud(
    ctx: &egui::Context, rt: &tokio::runtime::Runtime, isolated: bool,
    launcher_visible: bool, running: Option<AppId>, global_level: OverlayLevel,
    snapshot: &super::super::perf_hud_layout::PerfHudSnapshot,
    corner: super::super::perf_hud_layout::HudCorner,
) -> bool {
    if ctx.viewport_id() != egui::ViewportId::ROOT || !launcher_visible
        || running.is_some_and(|id| id != 0) || client::pads::active_game_app_id() != 0 {
        return false;
    }
    let rb = launcher_hud_readback(ctx, rt, isolated);
    let level = effective_launcher_hud(rb, launcher_visible, running, global_level);
    if !level.is_visible() { return false; }
    // A launcher consumer cannot inherit a game's generated frame counter,
    // upscale state, or direct-scanout receipt after returning from a game.
    let mut native = snapshot.clone();
    native.framegen_output_fps = None;
    native.generated_frames = None;
    native.upscale = Default::default();
    native.direct_scanout = None;
    super::super::perf_hud_layout::paint_perf_hud_current_locale(ctx, level, &native, corner).is_some()
}


// A passive reader of the existing *global* profile only. It never opens an
// editor, creates a config directory or resolves a running game's override.
// One worker at a time; an unreadable/stale store withdraws the overlay.
#[derive(Default)]
struct LauncherHudLevel {
    confirmed: Option<OverlayLevel>,
    checked: Option<Instant>,
    in_flight: bool,
    superseded: bool,
}
impl LauncherHudLevel {
    fn effective(&self, now: Instant) -> OverlayLevel {
        let fresh = self.checked.and_then(|t| now.checked_duration_since(t))
            .is_some_and(|age| age < Duration::from_secs(3));
        if fresh { self.confirmed.unwrap_or(OverlayLevel::Off) } else { OverlayLevel::Off }
    }

    fn begin(&mut self, now: Instant) -> bool {
        if self.in_flight || self.checked.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1)) {
            return false;
        }
        self.in_flight = true;
        self.superseded = false;
        true
    }

    fn save_settled(&mut self, verified: Option<OverlayLevel>, now: Instant) -> bool {
        let seen = self.checked.is_some() || self.in_flight;
        if !seen { return false; }
        // Save readback was already verified by the existing persistence
        // worker. Do not flash an active HUD Off on an unrelated valid edit.
        self.confirmed = verified;
        self.checked = verified.map(|_| now);
        self.superseded = self.in_flight;
        true
    }

    // Off-to-Off is passive: an unchanged readback is not another frame
    // source. A superseded read must release the single slot and permit one
    // fresh post-save check; visible results and active-to-Off still redraw.
    fn finish(&mut self, before: OverlayLevel, level: Option<OverlayLevel>, now: Instant) -> bool {
        self.in_flight = false;
        if std::mem::take(&mut self.superseded) {
            // Never let an older read replace a newer verified save. A failed
            // save, on the other hand, needs one fresh disk read.
            return self.checked.is_none();
        }
        self.confirmed = level;
        self.checked = Some(now);
        let effective = self.effective(now);
        effective != before || effective != OverlayLevel::Off
    }
}
static LAUNCHER_HUD_LEVEL: Mutex<LauncherHudLevel> = Mutex::new(LauncherHudLevel {
    confirmed: None, checked: None, in_flight: false, superseded: false,
});

fn settle_launcher_level_for_save(path: &std::path::Path, verified: Option<OverlayLevel>) -> bool {
    // Tests/isolated profiles must not invalidate the actual launcher policy.
    #[cfg(test)]
    { let _ = (path, verified); false }
    #[cfg(not(test))]
    {
        if client::store::preview_root().is_some()
            || std::env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1")
            || path != default_profiles_path().as_path() {
            return false;
        }
        LAUNCHER_HUD_LEVEL.lock().unwrap_or_else(|p| p.into_inner())
            .save_settled(verified, Instant::now())
    }
}

fn launcher_global_overlay_level(
    ctx: &egui::Context, rt: &tokio::runtime::Runtime, isolated: bool,
) -> OverlayLevel {
    if isolated || client::store::preview_root().is_some()
        || std::env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1") {
        return OverlayLevel::Off;
    }
    let now = Instant::now();
    let mut state = LAUNCHER_HUD_LEVEL.lock().unwrap_or_else(|p| p.into_inner());
    let level = state.effective(now);
    if state.begin(now) {
        let before = level;
        let ctx = ctx.clone();
        rt.spawn(async move {
            let level = tokio::task::spawn_blocking(|| {
                let (store, status) = client::perf_profile::read_local_profiles();
                (status != LoadStatus::CorruptFallback).then_some(store.global.overlay_level)
            }).await.ok().flatten();
            let repaint = LAUNCHER_HUD_LEVEL.lock().unwrap_or_else(|p| p.into_inner())
                .finish(before, level, Instant::now());
            if repaint { ctx.request_repaint_of(egui::ViewportId::ROOT); }
        });
    }
    level
}

#[derive(Clone, Default)]
struct LauncherHudCadence {
    last: Option<(u64, Instant)>,
    history: super::super::perf_hud_layout::FrametimeRing,
}
impl LauncherHudCadence {
    const MAX_GAP: Duration = Duration::from_millis(250);
    fn retained(&mut self, frame: u64, now: Instant) {
        if let Some((previous, before)) = self.last {
            if frame == previous { return; }
            if previous.checked_add(1) == Some(frame)
                && let Some(dt) = now.checked_duration_since(before)
                && !dt.is_zero() && dt <= Self::MAX_GAP {
                self.history.push(dt.as_secs_f32() * 1000.0);
            } else {
                self.history.clear();
            }
        }
        self.last = Some((frame, now));
    }
    fn snapshot(&self, frame: u64, now: Instant) -> super::super::perf_hud_layout::PerfHudSnapshot {
        let admitted = self.last.is_some_and(|(last, time)| {
            last.checked_add(1) == Some(frame)
                && now.checked_duration_since(time).is_some_and(|gap| gap <= Self::MAX_GAP)
        });
        let mut snap = super::super::perf_hud_layout::PerfHudSnapshot::default();
        if admitted {
            snap.frametime_history = self.history.clone();
            snap.frametime_ms = self.history.latest();
            snap.native_fps = self.history.stats().map(|stats| 1000.0 / stats.avg_ms);
        }
        snap
    }
}

/// Real ROOT launcher consumer. Cadence is consecutive retained launcher UI
/// frames only (not physical presentation, panel Hz, or game/framegen data).
/// The idle readback timer is slower than the admitted cadence gap, so it
/// cannot manufacture a rendered FPS sample on an otherwise idle launcher.
pub(crate) fn paint_root_launcher_hud(
    ctx: &egui::Context, rt: &tokio::runtime::Runtime, isolated: bool,
    visible: bool, running: Option<AppId>, battery: Option<u8>,
) {
    let cadence = egui::Id::unique("w07-launcher-hud-retained-cadence");
    let pending = cadence.with("pending");
    let installed = cadence.with("installed");
    let retire = || ctx.data_mut(|d| {
        d.remove::<LauncherHudCadence>(cadence);
        d.remove::<(u64, u64, usize)>(pending);
    });
    if ctx.viewport_id() != egui::ViewportId::ROOT || !visible
        || running.is_some_and(|id| id != 0) || client::pads::active_game_app_id() != 0 {
        retire();
        return;
    }
    let rb = launcher_hud_readback(ctx, rt, isolated);
    if rb.enabled != Some(true) {
        retire();
        return;
    }
    let level = launcher_global_overlay_level(ctx, rt, isolated);
    // Off retires retained cadence immediately. Only a real profile save,
    // a changed policy readback, or ordinary ROOT activity should wake it.
    if !effective_launcher_hud(rb, visible, running, level).is_visible() {
        retire();
        return;
    }
    let frame = ctx.cumulative_frame_nr();
    let mut snap = ctx.data(|d| d.get_temp::<LauncherHudCadence>(cadence)).unwrap_or_default()
        .snapshot(frame, Instant::now());
    snap.battery_percent = battery.map(f32::from);
    if !paint_launcher_hud(ctx, rt, isolated, visible, running, level, &snap,
        super::super::perf_hud_layout::HudCorner::TopLeft) {
        retire();
        return;
    }
    // A successfully painted active HUD retains the existing slow refresh.
    // Never arm this recurring wake for Off or an unavailable paint.
    ctx.request_repaint_after(Duration::from_millis(500));
    let pass = ctx.cumulative_pass_nr();
    let index = ctx.current_pass_index();
    let install = ctx.data_mut(|d| {
        d.insert_temp(pending, (pass, frame, index));
        if d.get_temp::<bool>(installed).unwrap_or(false) { false }
        else { d.insert_temp(installed, true); true }
    });
    if install {
        ctx.on_end_pass("w07-launcher-hud-retained", Arc::new(move |ui| {
            let ctx = ui.ctx();
            let stamp = ctx.data_mut(|d| d.remove_temp::<(u64, u64, usize)>(pending));
            if ctx.viewport_id() != egui::ViewportId::ROOT || ctx.will_discard()
                || client::pads::active_game_app_id() != 0
                || stamp != Some((ctx.cumulative_pass_nr(), ctx.cumulative_frame_nr(), ctx.current_pass_index())) {
                return;
            }
            let frame = ctx.cumulative_frame_nr();
            let now = Instant::now();
            ctx.data_mut(|d| {
                let mut clock = d.get_temp::<LauncherHudCadence>(cadence).unwrap_or_default();
                clock.retained(frame, now);
                d.insert_temp(cadence, clock);
            });
        }));
    }
}

#[test]
fn w47_launcher_level_off_readback_is_passive_and_save_rechecks_current_policy() {
    let t = Instant::now();
    let mut level = LauncherHudLevel::default();
    assert_eq!(level.effective(t), OverlayLevel::Off);
    assert!(level.begin(t));
    assert!(!level.begin(t));
    assert!(!level.finish(OverlayLevel::Off, Some(OverlayLevel::Off), t));
    assert!(!level.begin(t + Duration::from_millis(500)));

    // A later real ROOT activity may read again, but identical Off must
    // not create another activity by itself.
    let later = t + Duration::from_secs(2);
    assert!(level.begin(later));
    assert!(level.save_settled(Some(OverlayLevel::Detailed), later));
    assert_eq!(level.effective(later), OverlayLevel::Detailed);
    assert!(!level.begin(later)); // only one outstanding read
    assert!(!level.finish(OverlayLevel::Off, Some(OverlayLevel::Off), later));
    assert_eq!(level.effective(later), OverlayLevel::Detailed); // old read cannot overwrite save
    let next = later + Duration::from_secs(1);
    assert!(level.begin(next));
    assert!(level.finish(OverlayLevel::Detailed, Some(OverlayLevel::Off), next));
    assert_eq!(level.effective(next), OverlayLevel::Off);
    assert!(!level.begin(next));
    let failed = next + Duration::from_secs(1);
    assert!(level.begin(failed));
    assert!(level.save_settled(None, failed)); // possibly partial save failure
    assert!(level.finish(OverlayLevel::Off, Some(OverlayLevel::Detailed), failed));
    assert!(level.begin(failed)); // exact post-failure read, not old speculative state
    assert!(!level.finish(OverlayLevel::Off, None, failed));
    assert_eq!(level.effective(failed), OverlayLevel::Off);
}

#[test]
fn uiw07_launcher_hud_cadence_rejects_duplicate_idle_and_nonconsecutive_frames() {
    let t = Instant::now();
    let mut clock = LauncherHudCadence::default();
    clock.retained(1, t);
    assert_eq!(clock.snapshot(2, t).native_fps, None);
    clock.retained(2, t + Duration::from_millis(20));
    let live = clock.snapshot(3, t + Duration::from_millis(30));
    assert_eq!(live.frametime_ms, Some(20.0));
    assert!((live.native_fps.unwrap() - 50.0).abs() < 0.01);
    clock.retained(2, t + Duration::from_millis(30));
    assert_eq!(clock.history.len(), 1);
    assert_eq!(clock.snapshot(3, t + Duration::from_secs(1)).native_fps, None);
    assert_eq!(clock.snapshot(4, t + Duration::from_millis(31)).native_fps, None);
    clock.retained(4, t + Duration::from_millis(32));
    assert!(clock.history.is_empty());
    clock.retained(5, t + Duration::from_secs(1));
    assert!(clock.history.is_empty());
}

fn launcher_hud_row(rows: &mut DrawerRows<'_>, step: Step, f: &Frame<'_>, isolated: bool) {
    let ctx = rows.ui.ctx().clone();
    let rb = launcher_hud_readback(&ctx, &f.app._rt, isolated);
    let id = qa_id("perf-launcher-hud");
    let label = t!("Show Perf Overlay in Steam");
    if let Some(enabled) = rb.enabled.filter(|_| !rb.pending) {
        if let Some(next) = qa_toggle(rows, step, id, icons::EYE, label, enabled) {
            if isolated || client::store::preview_root().is_some() {
                ctx.data_mut(|d| d.insert_temp(egui::Id::unique(LAUNCHER_HUD_PREVIEW_KEY), next));
                ctx.request_repaint();
            } else {
                launcher_hud_request(&ctx, &f.app._rt, Some((enabled, next)));
            }
        }
    } else {
        let rect = super::steam_qam_field_rect(rows, 48.0);
        // Retain focus through a pending write whose prior value was confirmed,
        // but reject every activation/delta until disk readback returns.
        let focused = rb.pending && rb.enabled.is_some()
            && rows.focus.item(rows.ui, id, rect,
                if rows.active { rows.clip } else { egui::Rect::NOTHING }, rows.place).focused;
        super::paint_steam_sp_toggle_row_with_reason(
            &rows.ui.painter().with_clip_rect(rows.ui.painter().clip_rect().intersect(rows.clip)),
            rect, id, icons::EYE, label, rb.enabled.unwrap_or(false), focused, rows.s,
            &SteamSkinPalette::steam_deck_dark(),
            Some(if rb.failed { t!("Unavailable") } else if rb.enabled.is_some() {
                t!("Saving…")
            } else { t!("Loading…") }), rows.ui.opacity());
    }
}

// Explicit On without a legal current target arms only this visit, owner,
// scope and provider generation. Arming is never a persisted clock request.
struct GpuTargetPicker<K> {
    scope: Option<K>,
    targets: Vec<u16>,
    preview: Option<u16>,
}

impl<K> Default for GpuTargetPicker<K> {
    fn default() -> Self {
        Self { scope: None, targets: Vec::new(), preview: None }
    }
}

impl<K: Clone + Eq> GpuTargetPicker<K> {
    fn clear(&mut self) {
        self.scope = None;
        self.targets.clear();
        self.preview = None;
    }

    fn retain(&mut self, current: Option<&K>, targets: &[u16]) {
        if self.scope.as_ref() != current || self.targets != targets {
            self.clear();
        }
    }

    fn arm(&mut self, current: &K, targets: &[u16], preferred: Option<u16>) {
        self.clear();
        if targets.is_empty() { return; }
        self.scope = Some(current.clone());
        self.targets.extend_from_slice(targets);
        self.preview = preferred.filter(|t| targets.contains(t)).or_else(|| targets.first().copied());
    }

    fn armed(&self) -> bool { self.scope.is_some() }

    fn browse(&mut self, delta: i32) {
        if delta == 0 { return; }
        if let Some(i) = self.preview.and_then(|v| self.targets.iter().position(|&t| t == v)) {
            let next = (i as i32 + delta.signum()).clamp(0, self.targets.len() as i32 - 1) as usize;
            self.preview = self.targets.get(next).copied();
        }
    }

    fn confirm(&self, current: Option<&K>, targets: &[u16]) -> Option<u16> {
        self.preview.filter(|value| self.armed() && self.scope.as_ref() == current
            && self.targets == targets && targets.contains(value))
    }
}

// Exact previous-paint evidence for this UI surface. This is not a hardware
// permit: the existing live readback and backend checks remain authoritative.
#[derive(Clone, PartialEq)]
pub(super) struct GpuEditProof {
    wake: u64,
    capability: Option<(ArmadaView, armada_power::GpuGeneration, Vec<u16>)>,
    configured: Option<u16>,
    observed_manual: Option<(bool, u16)>,
    pending: bool,
    preview: Option<u16>,
}

impl GpuEditProof {
    pub(super) fn writable(&self) -> bool { self.capability.is_some() && !self.pending }

    // A local accepted rail step may update the configured value on the next
    // paint. Retain the exact other readback/proof fields; a different owner,
    // capability, pending state or external target may not borrow that hold.
    pub(super) fn after_rail_target(&self, index: usize) -> Option<Self> {
        if !self.writable() { return None; }
        let (_, _, targets) = self.capability.as_ref()?;
        let next = super::super::steam_ui::qam::performance::gpu_notch_target(targets, index)?;
        let mut proof = self.clone();
        proof.configured = Some(next);
        Some(proof)
    }
}

// These capabilities have different owners. A telemetry getter, an Odin power
// preset, or a launch-env hint does not establish a live writable native path.
// An unresolved Set forbids a new hardware target, not removal of a saved
// game preference. Only the lease worker may restore its original pair after
// observing the outstanding write; this row never issues a hardware command.
fn release_only_gpu_rows(
    rows: &mut DrawerRows<'_>, step: Step, configured: &mut Option<u16>, pending: bool, wake: u64,
) {
    super::qam_perf_gpu_proof(rows.ui.ctx(), GpuEditProof {
        capability: None, configured: *configured, observed_manual: None, pending, preview: None, wake,
    });
    if configured.is_some() {
        if qa_toggle(rows, step, qa_id("perf-manual-gpu"), GPU_CLOCK_ICON,
            t!("Manual GPU clock"), true) == Some(false) {
            *configured = None;
        }
        rows.note(t!("You can remove the saved GPU override; removal does not claim a hardware change."));
    } else {
        disabled_native_toggle(rows, GPU_CLOCK_ICON, t!("Manual GPU clock"), None,
            t!("Waiting for hardware confirmation"));
    }
    if pending {
        super::qa_disabled_perf_choice(rows, icons::SLIDERS, t!("GPU clock target"),
            super::PerfUnavailableReason::Busy);
    }
}

fn gpu_sample(tel: Option<&ArmadaPowerTelemetry>) -> Option<(bool, u16)> {
    tel.and_then(|t| t.gpu_manual.zip(t.gpu_clock_mhz)).filter(|(_, mhz)| *mhz != 0)
}
fn gpu_observed_matches(desired: u16, observed: Option<(bool, u16)>) -> bool {
    // Only an explicit target has a comparable provider readback. Absence of
    // the game override has no assumed system mode or target.
    observed == Some((true, desired))
}

#[allow(clippy::too_many_arguments)]
fn gpu_status_note(
    pending_gpu: bool,
    effective_owner: bool,
    scope_transition: bool,
    edited: bool,
    configured: Option<u16>,
    live_gpu_choice: Option<Option<u16>>,
    diagnostics_open: bool,
    picker_armed: bool,
    policy_state: Option<GpuPolicyState>,
    confirmed_echo: bool,
) -> Option<&'static str> {
    if pending_gpu {
        // Pending is a service state, not permission to write. Losing
        // the writable set or clearing the preference cannot resolve it.
        Some(t!("GPU clock request unresolved; no repeat write until confirmed."))
    } else if !effective_owner && configured.is_some() {
        Some(t!("Applies the next time this game starts, if authorized."))
    } else if edited || (scope_transition && (configured.is_some() || live_gpu_choice.flatten().is_some())) {
        Some(t!("GPU profile selection changed; hardware effect not confirmed."))
    } else if configured.is_some() && live_gpu_choice.is_some_and(|active| active != configured) {
        Some(t!("Applies the next time this game starts, if authorized."))
    } else if configured.is_none() {
        (diagnostics_open && !picker_armed)
            .then(|| t!("No game GPU clock override; system mode is independent."))
    } else if policy_state == Some(GpuPolicyState::ConfirmedTarget) && confirmed_echo {
        Some(t!("GPU target confirmed; actual frequency may differ."))
    } else {
        Some(match policy_state {
            Some(GpuPolicyState::NotLegal) => t!("Selected clock is not an authorized device step."),
            Some(GpuPolicyState::DeviceChanged) => t!("GPU device changed; old request retired."),
            Some(GpuPolicyState::ExternalChange) => t!("Existing GPU mode or target changed; review before taking over."),
            Some(GpuPolicyState::Failed) => t!("GPU request not sent or failed; retry explicitly."),
            Some(GpuPolicyState::AuthorizationUnknown) => t!("GPU write access unavailable"),
            _ => t!("GPU target not confirmed"),
        })
    }
}

// Only the CPU provider and its readback witness the scheduler rows. Repeated
// polls from that same provider do not change the input identity. With no
// getter a saved override can still be withdrawn, never created or retargeted.
fn cpu_row_proof(sample: Option<&ArmadaSample>, saved: Option<bool>) -> Option<egui::Id> {
    let read = sample.and_then(|s| {
        let provider = s.cpu.as_ref()?;
        Some((&provider.bus, &provider.unique, s.ticket.view.login, s.ticket.view.visit,
            s.ticket.view.wake, s.cpu()?))
    });
    (read.is_some() || saved.is_some()).then(|| egui::Id::unique(("cpu-scheduler-row", read, saved)))
}

fn cpu_override_row(scope: ProfileScope) -> (&'static str, &'static str) {
    match scope {
        ProfileScope::Global => ("perf-cpu-global-override", t!("Global CPU scheduler override")),
        ProfileScope::PerGame(_) => ("perf-cpu-scheduler-override", t!("Game CPU scheduler override")),
    }
}

// qa_toggle validates the previous painted owner, scope, field and press.
// Its legacy fallback is not an input witness on the native scheduler rows.
fn cpu_edit_frame_is_current(rows: &DrawerRows<'_>, scope: ProfileScope) -> bool {
    let ctx = rows.ui.ctx();
    let number = ctx.cumulative_frame_nr();
    let key = super::qam_perf_edit_key();
    rows.active && rows.ui.is_enabled() && rows.ui.is_visible() && !ctx.will_discard()
        && ctx.data(|d| d.get_temp::<super::QamPerfEditGate>(key).is_some_and(|gate|
            gate.used_frame == Some(number) && gate.current.is_some_and(|frame|
                frame.number == number && frame.boundary.is_none()
                    && frame.profile.is_some_and(|(app, basic, _)| !basic && app == fps_scope_key(scope)))))
}

fn cpu_override_after_input(
    saved: Option<bool>, toggle: Option<bool>, lavd: Option<bool>, fresh: Option<bool>,
) -> Option<bool> {
    match toggle {
        Some(false) => None, // withdrawing the stored override does not require a provider
        Some(true) if saved.is_none() => fresh, // seed from the getter, never from a default
        None if saved.is_some() && fresh.is_some() => lavd.or(saved),
        _ => saved,
    }
}

fn cpu_status_note(
    scope: ProfileScope,
    live_owner: bool,
    scope_transition: bool,
    edited: bool,
    requested: Option<bool>,
    live_cpu_choice: Option<Option<bool>>,
    confirmed: bool,
) -> Option<&'static str> {
    let deferred = || match scope {
        ProfileScope::Global => t!("Global profile preference; hardware effect not confirmed."),
        ProfileScope::PerGame(_) => t!("Applies the next time this game starts."),
    };
    let no_override = || match scope {
        ProfileScope::Global => t!("No global CPU scheduler override; system setting is independent."),
        ProfileScope::PerGame(_) => t!("No game CPU scheduler override; system setting is independent."),
    };
    if !live_owner && requested.is_none() {
        Some(no_override())
    } else if !live_owner {
        Some(deferred())
    } else if edited || (scope_transition && (requested.is_some() || live_cpu_choice.flatten().is_some())) {
        // A readable CPU value is not proof that a write was accepted.
        Some(t!("CPU profile selection changed; hardware effect not confirmed."))
    } else if live_cpu_choice.is_some_and(|live| live != requested) {
        Some(deferred())
    } else if requested.is_some() && !confirmed {
        Some(t!("Hardware did not confirm the requested performance settings."))
    } else if requested.is_none() {
        Some(no_override())
    } else {
        None
    }
}


#[cfg(test)]
mod m42q_cpu_tests {
    use super::*;

    #[test]
    fn m42q_cpu_override_uses_actual_store_scope_and_fresh_readback() {
        let mut store = ProfileStore::default();
        let (a, b) = (41, 42);
        assert!(store.set_per_game_enabled(b, true));
        assert!(store.update_active(Some(b), |p| p.cpu_lavd = Some(true)));
        let edit = |s: &mut ProfileStore, app, enable, select, fresh| {
            let next = cpu_override_after_input(s.active_profile(app).cpu_lavd, enable, select, fresh);
            s.update_active(app, |p| p.cpu_lavd = next)
        };
        assert_eq!(cpu_override_row(store.active_scope(None)).1, t!("Global CPU scheduler override"));
        assert!(!edit(&mut store, None, Some(true), None, None));
        assert!(edit(&mut store, None, Some(true), Some(true), Some(false))); // seed, don't also take the LAVD edge
        assert_eq!(store.active_profile(None).cpu_lavd, Some(false));
        assert_eq!(cpu_override_row(store.active_scope(Some(a))), cpu_override_row(ProfileScope::Global));
        assert!(edit(&mut store, Some(a), None, Some(true), Some(false)));
        assert_eq!(store.global.cpu_lavd, Some(true));
        assert!(store.set_per_game_enabled(a, true));
        assert_eq!(cpu_override_row(store.active_scope(Some(a))).1, t!("Game CPU scheduler override"));
        assert!(!edit(&mut store, Some(a), None, Some(false), None)); // expired between paint and edit
        assert!(edit(&mut store, Some(a), None, Some(false), Some(true)));
        assert_eq!(store.active_profile(Some(a)).cpu_lavd, Some(false));
        assert!(edit(&mut store, Some(a), Some(false), None, None));
        assert!(!edit(&mut store, Some(a), Some(true), None, None));
        assert_eq!(store.active_profile(Some(a)).cpu_lavd, None);
        assert_eq!(store.global.cpu_lavd, Some(true));
        assert_eq!(store.active_profile(Some(b)).cpu_lavd, Some(true));
    }

    #[test]
    fn m42q_cpu_saved_value_is_not_a_live_receipt_or_a_game_claim() {
        let global = ProfileScope::Global;
        assert_eq!(cpu_status_note(global, false, false, false, None, None, false),
            Some(t!("No global CPU scheduler override; system setting is independent.")));
        assert_eq!(cpu_status_note(global, false, false, true, Some(true), None, false),
            Some(t!("Global profile preference; hardware effect not confirmed.")));
        assert_eq!(cpu_status_note(global, true, false, false, Some(true), Some(Some(false)), false),
            Some(t!("Global profile preference; hardware effect not confirmed.")));
        assert_eq!(cpu_status_note(global, true, false, false, Some(true), Some(Some(true)), false),
            Some(t!("Hardware did not confirm the requested performance settings.")));
        assert_eq!(cpu_status_note(global, true, false, false, Some(true), Some(Some(true)), true), None);
        assert_eq!(cpu_status_note(ProfileScope::PerGame(41), false, false, false, Some(true), None, false),
            Some(t!("Applies the next time this game starts.")));
    }

    #[test]
    fn m42q_advanced_cpu_rows_follow_settled_scope_visit_and_provider() {
        use crate::bigpicture::{quick_access as qa, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let mut textures = crate::test_textures::FrameTextures::default();
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(540.0, 900.0));
        let mut focus = Focus::default();
        let mut panel = Panel::default();
        let mut state = client::State::default();
        state.steam_id = 7;
        let a = 41;
        let b = 42;
        assert!(panel.store.set_per_game_enabled(b, true));
        assert!(panel.store.update_active(Some(b), |p| p.cpu_lavd = Some(true)));
        let global = qa_id("perf-cpu-global-override");
        let game = qa_id("perf-cpu-scheduler-override");
        let lavd = qa_id("perf-cpu-lavd");
        let mut frame = |panel: &mut Panel, state: &client::State, visit: u64, target: Id, delta: i32| {
            let theme = ui::Theme::daylight();
            let mut changed = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                focus.current = Some(target);
                let pending = qa::PendingInput {
                    dir: match delta { -1 => Some(Dir::Left), 1 => Some(Dir::Right), _ => None },
                    block_activate: delta != 0, ..Default::default()
                };
                qa::begin_qam_perf_edits(ui.ctx(), Id::new((state.playing, visit)), bounds,
                    qa::QamPerfEditInput::from_pending(&pending, true, Some(target), false));
                qa::qam_perf_edit_profile(ui.ctx(), panel.store.active_scope(state.playing),
                    panel.steam_basic_view, panel.diagnostics_open());
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus,
                    clip: bounds, span: egui::Rangef::new(50.0, 475.0), y: 35.0, s: 1.25,
                    active: true, place: Place::Page, open_style: true };
                changed |= panel.cpu_profile_controls(&mut rows, Step { item: Some(target), delta },
                    state.playing, state, false, true);
                let _ = qa::end_qam_perf_edits(ui.ctx());
            });
            textures.finish(&mut out);
            if !panel.steam_basic_view && !focus.exists(global) && !focus.exists(game) {
                let shown: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) => Some(t.galley.text()), _ => None,
                }).collect();
                assert!(shown.contains(&t!("Readback unavailable")), "missing CPU getter is not an implementation gap");
                assert!(!shown.contains(&t!("Not implemented")));
            }
            (changed, [global, game, lavd].map(|id| focus.exists(id)))
        };
        let sample = |panel: &mut Panel, state: &client::State| {
            let owner = panel.armada_owner(state, state.playing);
            armada_fixture_panel_sample(panel, owner, ArmadaPowerTelemetry { cpu_lavd: Some(false), ..Default::default() });
        };
        sample(&mut panel, &state);
        panel.steam_basic_view = true;
        assert_eq!(frame(&mut panel, &state, 1, global, 1), (false, [false; 3]));
        panel.steam_basic_view = false;
        assert!(!panel.diagnostics_open());
        assert_eq!(frame(&mut panel, &state, 1, global, 1), (false, [true, false, false]));
        assert!(frame(&mut panel, &state, 1, global, 1).0);
        assert_eq!(panel.store.global.cpu_lavd, Some(false));
        state.playing = Some(a);
        sample(&mut panel, &state);
        assert_eq!(frame(&mut panel, &state, 2, lavd, 1), (false, [true, false, true]));
        assert!(frame(&mut panel, &state, 2, lavd, 1).0);
        assert_eq!(panel.store.global.cpu_lavd, Some(true));
        assert!(panel.store.set_per_game_enabled(a, true));
        sample(&mut panel, &state);
        assert_eq!(frame(&mut panel, &state, 2, lavd, -1), (false, [false, true, true]));
        assert!(!frame(&mut panel, &state, 3, lavd, -1).0, "reopened visit cannot consume the old action");
        assert!(frame(&mut panel, &state, 3, lavd, -1).0);
        assert_eq!(panel.store.active_profile(Some(a)).cpu_lavd, Some(false));
        // A sample can still hold a value but no longer have a CPU provider.
        panel.armada.sample.as_mut().unwrap().cpu = None;
        assert_eq!(frame(&mut panel, &state, 3, lavd, 1), (false, [false, true, false]));
        assert!(frame(&mut panel, &state, 3, game, -1).0, "an old saved override remains removable");
        assert_eq!(frame(&mut panel, &state, 3, game, 1), (false, [false; 3]));
        assert_eq!(panel.store.active_profile(Some(a)).cpu_lavd, None);
        assert_eq!(panel.store.global.cpu_lavd, Some(true));
        assert_eq!(panel.store.active_profile(Some(b)).cpu_lavd, Some(true));

        // A fresh getter from another provider can have exactly the same
        // value, row ID, app and bounds. Only new input on that paint may seed
        // this game's override. Do not invalidate every same-provider poll.
        sample(&mut panel, &state);
        assert!(!frame(&mut panel, &state, 3, game, 0).0);
        panel.armada.sample.as_mut().unwrap().cpu = Some(armada_fixture_provider(37));
        assert!(!frame(&mut panel, &state, 3, game, 1).0, "new CPU provider is not the previous painted row");
        assert_eq!(panel.store.active_profile(Some(a)).cpu_lavd, None);
        assert!(frame(&mut panel, &state, 3, game, 1).0);
        assert_eq!(panel.store.active_profile(Some(a)).cpu_lavd, Some(false));
        assert_eq!(panel.store.active_profile(Some(b)).cpu_lavd, Some(true));
        assert_eq!(panel.store.global.cpu_lavd, Some(true));
    }
}

#[cfg(test)]
fn armada_fixture_provider(id: u32) -> ArmadaProvider {
    ArmadaProvider { bus: format!("{id:032x}"), unique: format!(":1.{id}") }
}

#[cfg(test)]
fn armada_fixture_sample(
    ticket: ArmadaReadTicket, read_at: Instant, finished_at: Instant, telemetry: ArmadaPowerTelemetry,
) -> ArmadaSample {
    ArmadaSample {
        ticket, read_at, finished_at,
        power: Some(armada_fixture_provider(1)), cpu: Some(armada_fixture_provider(2)), telemetry,
    }
}

#[cfg(test)]
fn armada_fixture_view(owner: PresetOwner) -> ArmadaView {
    ArmadaView { owner, login: 1, visit: Some(1), wake: super::current_wake_epoch(), ac: None }
}

#[cfg(test)]
fn armada_fixture_panel_sample(panel: &mut Panel, owner: PresetOwner, telem: ArmadaPowerTelemetry) {
    panel.armada.bind_view(Some(armada_fixture_view(owner)), 1, false);
    let at = Instant::now();
    let ticket = panel.armada.ticket(at).unwrap();
    assert!(panel.armada.accept(ticket, Some(armada_fixture_sample(ticket, at, at, telem)), at));
}

// Isolate the profile header's real input and in-memory save intent from
// Panel::show's device/daemon dispatch and disk persistence.
#[cfg(test)]
pub(super) fn seed_preset_confirm_header(panel: &mut Panel, state: &client::State) {
    let game = state.playing;
    panel.steam_basic_view = false;
    panel.store.global.armada_power_profile = Some(PowerProfilePreset::Balanced);
    panel.store.set_per_game_enabled(game.unwrap(), true);
    panel.store.update_active(game, |profile| profile.armada_power_profile = None);
    let owner = panel.armada_owner(state, game);
    armada_fixture_panel_sample(panel, owner, ArmadaPowerTelemetry {
        profile: Some(ArmadaPowerProfile::Balanced), ..Default::default()
    });
}

#[cfg(test)]
pub(super) fn paint_preset_confirm_header(panel: &mut Panel, rows: &mut DrawerRows<'_>,
    state: &client::State) -> (Option<PowerProfilePreset>, bool, bool, bool) {
    let edit = panel.profile_header(rows, Step { item: None, delta: 0 }, state.playing, state, true, false);
    (panel.store.active_profile(state.playing).armada_power_profile,
        edit.changed, edit.live_edit, edit.apply.is_some())
}

#[cfg(test)]
mod w22_armada_freshness_tests {
    use super::*;

    fn view(app: AppId) -> ArmadaView {
        armada_fixture_view(PresetOwner {
            user: 100, active_app: Some(app), running: Some(app), revision: 1, scope: ProfileScope::PerGame(app)
        })
    }

    fn observed(profile: ArmadaPowerProfile, gpu_generation: u64) -> ArmadaPowerTelemetry {
        ArmadaPowerTelemetry {
            profile: Some(profile), gpu_manual: Some(true), gpu_clock_mhz: Some(501),
            gpu_capability: Some(armada_power::GpuCapability::fixture(&[501, 616], gpu_generation, true)),
            cpu_lavd: Some(true), ..Default::default()
        }
    }

    #[test]
    fn w25_manual_gpu_clock_off_cannot_step_and_arming_expires_with_owner_or_generation() {
        let mut picker = GpuTargetPicker::default();
        let a = view(42);
        let cap = armada_power::GpuCapability::fixture(&[501, 616], 11, true);
        let fresh = (a, cap.generation.clone());
        let targets = cap.writable_targets().unwrap();
        for delta in [-1, 1, 2] {
            picker.browse(delta);
            assert_eq!(picker.confirm(Some(&fresh), targets), None);
        }
        picker.arm(&fresh, targets, None);
        assert_eq!(picker.preview, Some(501));
        picker.browse(-1);
        assert_eq!(picker.preview, Some(501), "first Left cannot jump to max");
        picker.browse(1);
        assert_eq!(picker.preview, Some(616));
        assert_eq!(picker.confirm(Some(&fresh), &[501, 750]), None);
        assert_eq!(picker.confirm(Some(&fresh), targets), Some(616));
        picker.clear(); // Back or toggle-off: a later confirm cannot replay the preview
        assert_eq!(picker.confirm(Some(&fresh), targets), None);
        picker.arm(&fresh, targets, Some(616));
        picker.retain(Some(&fresh), targets);
        assert!(picker.armed());

        let b = view(43);
        let relaunched = ArmadaView { owner: PresetOwner { revision: a.owner.revision + 1, ..a.owner }, ..a };
        let revisited = ArmadaView { visit: Some(27), ..a };
        let new_cap = armada_power::GpuCapability::fixture(&[501, 616], 12, true);
        for changed in [(b, cap.generation.clone()), (relaunched, cap.generation.clone()),
            (revisited, cap.generation.clone()), (a, new_cap.generation.clone())] {
            picker.arm(&fresh, targets, None);
            picker.retain(Some(&changed), targets);
            assert!(!picker.armed());
            assert_eq!(picker.confirm(Some(&fresh), targets), None);
        }
        picker.arm(&fresh, targets, None);
        picker.retain(None, targets); // lost freshness, authority, or unresolved pending write
        assert_eq!(picker.confirm(Some(&fresh), targets), None);

        let t0 = Instant::now();
        let ticket = ArmadaReadTicket { view: a, request: 1, issued: t0, charge_wake: 0 };
        let sample = armada_fixture_sample(ticket, t0, t0, observed(ArmadaPowerProfile::Eco, 11));
        assert!(sample.gpu_admits_generation(&cap.generation, 501));
        assert!(!sample.gpu_admits_generation(&cap.generation, 502));
        assert!(!sample.gpu_admits_generation(&new_cap.generation, 501));
    }

    #[test]
    fn qam_armada_power_source_change_retires_same_owner_readback_and_old_ticket() {
        let now = Instant::now();
        for before in [None, Some(false), Some(true)] {
            for after in [None, Some(false), Some(true)] {
                let mut readback = ArmadaReadback::default();
                let first = ArmadaView { ac: before, ..view(42) };
                readback.bind_view(Some(first), 1, false);
                let ticket = readback.ticket(now).unwrap();
                let sample = || armada_fixture_sample(ticket, now, now, observed(ArmadaPowerProfile::Eco, 11));
                assert!(readback.accept(ticket, Some(sample()), now));
                let next = ArmadaView { ac: after, ..first };
                assert_eq!(readback.bind_view(Some(next), 2, false), before != after);
                let policy = readback.observed_power_policy_at(first.owner, now, first.wake);
                assert_eq!(policy, (before == after).then_some(ArmadaPowerProfile::Eco));
                assert!(!readback.accept(ticket, Some(sample()), now));
                if before != after {
                    assert!(readback.bind_view(Some(first), 3, false));
                    assert!(readback.observed_power_policy_at(first.owner, now, first.wake).is_none());
                }
            }
        }
    }

    #[test]
    fn w52_qam_charge_worker_requires_its_original_wake_on_both_sides() {
        use std::cell::Cell;
        let awake = Cell::new(7);
        let reads = Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            Some(80)
        };
        assert_eq!(charge_threshold_for_wake(6, || awake.get(), read), None);
        assert_eq!(reads.get(), 0, "a queued old request must not probe under a new wake");
        assert_eq!(charge_threshold_for_wake(7, || awake.get(), read), Some(80));
        assert_eq!(charge_threshold_for_wake(7, || awake.get(), || {
            let pct = read();
            awake.set(8);
            pct
        }), None, "a resume during either scan retires the observation");
        assert_eq!(charge_threshold_for_wake(8, || awake.get(), || None), None);
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn w52_qam_power_policy_fallback_requires_fresh_idle_same_view() {
        let now = Instant::now();
        let a = view(42);
        let mut read = ArmadaReadback::default();
        read.bind_view(Some(a), 1, false);
        let ticket = read.ticket(now).unwrap();
        assert_eq!(read.observed_power_policy_at(a.owner, now, a.wake), None);
        let sample = armada_fixture_sample(ticket, now, now,
            observed(ArmadaPowerProfile::Eco, 11));
        assert!(read.accept(ticket, Some(sample), now));
        assert_eq!(read.observed_power_policy_at(a.owner, now, a.wake), Some(ArmadaPowerProfile::Eco));
        assert_eq!(read.observed_power_policy_at(view(99).owner, now, a.wake), None);
        assert_eq!(read.observed_power_policy_at(a.owner, now, a.wake.wrapping_add(1)), None);
        assert_eq!(read.observed_power_policy_at(a.owner, now + ARMADA_VALID, a.wake), None);
        let busy = ArmadaWorkerGuard::acquire(&read.apply_busy).unwrap();
        assert_eq!(read.observed_power_policy_at(a.owner, now, a.wake), None);
        drop(busy);
        assert_eq!(read.observed_power_policy_at(a.owner, now, a.wake), Some(ArmadaPowerProfile::Eco));

        // A failed preset apply never reports the chosen target. The same
        // existing bounded read path can later recover the actually observed
        // profile without submitting another write.
        let failed_at = now + Duration::from_millis(1);
        let (_, tx) = read.begin_apply(ArmadaPowerProfile::Performance,
            armada_fixture_provider(1), failed_at).unwrap();
        assert_eq!(read.observed_power_policy_at(a.owner, failed_at, a.wake), None);
        tx.send(ArmadaApplyReply { ack: false, sample: None }).unwrap();
        assert_eq!(read.poll_with_wake(|| failed_at, || a.wake),
            Some((ArmadaPowerProfile::Performance, false)));
        assert_eq!(read.observed_power_policy_at(a.owner, failed_at, a.wake), None);
        assert!(read.begin_probe(failed_at).is_none());
        let retry_at = failed_at + ARMADA_RETRY;
        let (ticket, tx) = read.begin_probe(retry_at).unwrap();
        tx.send(Some(armada_fixture_sample(ticket, retry_at, retry_at,
            observed(ArmadaPowerProfile::Balanced, 12)))).unwrap();
        assert_eq!(read.poll_with_wake(|| retry_at, || a.wake), None);
        assert_eq!(read.observed_power_policy_at(a.owner, retry_at, a.wake), Some(ArmadaPowerProfile::Balanced));
        assert!(read.apply.is_none());
        read.bind_view(Some(ArmadaView { visit: Some(2), ..a }), 2, false);
        assert_eq!(read.observed_power_policy_at(a.owner, retry_at, a.wake), None);
        assert!(read.apply.is_none());
    }

    #[test]
    fn w52_qam_charge_projection_never_reuses_an_old_wake_or_view() {
        let t0 = Instant::now();
        let a = view(42);
        let mut read = ArmadaReadback::default();
        read.bind_view(Some(a), 1, false);
        let at = |ms| t0 + Duration::from_millis(ms);
        let ticket = ArmadaReadTicket { charge_wake: 7, ..read.ticket(at(0)).unwrap() };
        let mut measured = observed(ArmadaPowerProfile::Eco, 11);
        measured.charge_threshold_pct = Some(80);
        let sample = armada_fixture_sample(ticket, at(1), at(2), measured.clone());
        assert_eq!(sample.observed_charge_threshold_at(at(1), 7), None, "future finish");
        assert!(read.accept(ticket, Some(sample), at(2)));
        let inspect = |read: &ArmadaReadback, owner, now, wake| {
            read.current_for(owner, now)?
                .observed_charge_threshold_at(now, wake)
        };
        assert_eq!(inspect(&read, a.owner, at(2), 7), Some(80));
        assert_eq!(inspect(&read, a.owner, at(2), 8), None, "same Instant after wake");
        assert_eq!(inspect(&read, view(99).owner, at(2), 7), None);
        assert_eq!(inspect(&read, a.owner, at(1) + ARMADA_VALID, 7), None);
        assert_eq!(read.current(at(2)).and_then(ArmadaSample::preset), Some(ArmadaPowerProfile::Eco));

        let new_ticket = ArmadaReadTicket { charge_wake: 8, ..read.ticket(at(3)).unwrap() };
        measured.charge_threshold_pct = None;
        let unknown = armada_fixture_sample(new_ticket, at(3), at(3), measured.clone());
        assert!(read.accept(new_ticket, Some(unknown), at(3)));
        assert_eq!(inspect(&read, a.owner, at(3), 8), None, "no old number on an unknown read");
        let new_ticket = ArmadaReadTicket { charge_wake: 8, ..read.ticket(at(4)).unwrap() };
        measured.charge_threshold_pct = Some(100);
        let awake = armada_fixture_sample(new_ticket, at(4), at(4), measured);
        assert!(read.accept(new_ticket, Some(awake), at(4)));
        assert_eq!(inspect(&read, a.owner, at(4), 8), Some(100));
        read.bind_view(Some(ArmadaView { visit: Some(2), ..a }), 2, false);
        assert_eq!(inspect(&read, a.owner, at(4), 8), None);
        assert!(read.apply.is_none(), "readback cannot request a write");
    }

    #[test]
    fn w22_armada_expiry_revokes_all_new_choices_while_refresh_hangs_then_bounded_reprobes() {
        let t0 = Instant::now();
        let mut read = ArmadaReadback::default();
        let a = view(42);
        read.bind_view(Some(a), 1, false);
        let (first, tx) = read.begin_probe(t0).unwrap();
        let read_at = t0 + Duration::from_millis(100);
        tx.send(Some(armada_fixture_sample(first, read_at, t0 + Duration::from_secs(1),
            observed(ArmadaPowerProfile::Eco, 11)))).unwrap();
        read.poll(|| t0 + Duration::from_secs(4));
        let expiry = read_at + ARMADA_VALID;
        let refresh_at = read_at + ARMADA_REFRESH;
        assert!(read.begin_probe(refresh_at - Duration::from_millis(1)).is_none());
        let (_, late_tx) = read.begin_probe(refresh_at).unwrap();
        let prior = read.current(expiry - Duration::from_millis(1)).unwrap();
        assert_eq!(prior.preset(), Some(ArmadaPowerProfile::Eco));
        assert!(prior.gpu_admits(501));
        assert_eq!(prior.cpu(), Some(true));
        read.poll(|| expiry);
        assert!(read.current(expiry).is_none());
        assert!(read.begin_probe(expiry).is_none(), "only one active probe before its separate deadline");
        let timeout = refresh_at + ARMADA_WORK_TIMEOUT;
        read.poll(|| timeout);
        assert!(late_tx.is_closed());
        assert!(read.begin_probe(timeout + ARMADA_RETRY - Duration::from_millis(1)).is_none());
        let next = timeout + ARMADA_RETRY;
        let (recovery, ready) = read.begin_probe(next).unwrap();
        ready.send(Some(armada_fixture_sample(recovery, next, next,
            observed(ArmadaPowerProfile::Balanced, 11)))).unwrap();
        assert_eq!(read.poll(|| next), None, "a recovered observation never submits a write");
        assert_eq!(read.current(next).and_then(ArmadaSample::preset), Some(ArmadaPowerProfile::Balanced));
        assert!(read.apply.is_none());
    }

    #[test]
    fn w22_armada_closed_failure_future_and_wrong_request_clear_evidence_without_replay() {
        let t0 = Instant::now();
        let mut read = ArmadaReadback::default();
        read.bind_view(Some(view(42)), 1, false);
        let (first, tx) = read.begin_probe(t0).unwrap();
        tx.send(Some(armada_fixture_sample(first, t0, t0,
            observed(ArmadaPowerProfile::Eco, 11)))).unwrap();
        read.poll(|| t0);
        let retry_time = t0 + ARMADA_REFRESH;
        let (_, tx) = read.begin_probe(retry_time).unwrap();
        drop(tx);
        read.poll(|| retry_time);
        assert!(read.current(retry_time).is_none());
        let later = retry_time + ARMADA_RETRY;
        let (second, tx) = read.begin_probe(later).unwrap();
        tx.send(Some(armada_fixture_sample(second, later, later + Duration::from_millis(1),
            observed(ArmadaPowerProfile::Eco, 11)))).unwrap();
        read.poll(|| later);
        assert!(read.current(later).is_none(), "future timestamps are not evidence");
        let later = later + ARMADA_RETRY;
        let (third, tx) = read.begin_probe(later).unwrap();
        let wrong = ArmadaReadTicket { request: third.request - 1, ..third };
        tx.send(Some(armada_fixture_sample(wrong, later, later,
            observed(ArmadaPowerProfile::Eco, 11)))).unwrap();
        read.poll(|| later);
        assert!(read.current(later).is_none(), "old generation is never accepted");
        assert!(!read.accept(third, Some(armada_fixture_sample(third, later - Duration::from_millis(1),
            later, observed(ArmadaPowerProfile::Eco, 11))), later), "read cannot precede its issue");
        assert!(read.apply.is_none());
    }

    #[test]
    fn w22_armada_scope_reopen_and_device_replacement_cannot_borrow_same_frequency_or_old_request() {
        let t0 = Instant::now();
        let a = view(42);
        let b = view(73);
        let mut read = ArmadaReadback::default();
        assert!(read.bind_view(Some(a), 1, false));
        let (old, old_tx) = read.begin_probe(t0).unwrap();
        assert!(read.bind_view(Some(b), 2, false));
        assert!(old_tx.is_closed());
        assert!(read.bind_view(Some(a), 3, false));
        let (new, tx) = read.begin_probe(t0 + Duration::from_millis(5)).unwrap();
        assert!(new.request > old.request);
        let at = new.issued;
        tx.send(Some(armada_fixture_sample(new, at, at, observed(ArmadaPowerProfile::Eco, 12)))).unwrap();
        read.poll(|| at);
        let sample = read.current(at).unwrap();
        let old_device = armada_power::GpuCapability::fixture(&[501, 616], 11, true);
        let new_device = armada_power::GpuCapability::fixture(&[501, 616], 12, true);
        assert!(!sample.gpu_target_echo(&old_device.generation, 501));
        assert!(sample.gpu_target_echo(&new_device.generation, 501));
        assert!(!sample.gpu_target_echo(&new_device.generation, 616));
        assert!(!read.bind_view(Some(a), 4, false), "one next draw can follow a long idle");
        assert!(read.bind_view(Some(a), 7, false), "intervening frames excluded the drawer");
        assert!(read.current(at).is_none());
        let changed_login = ArmadaView { login: a.login + 1, ..a };
        assert!(read.bind_view(Some(changed_login), 8, false));
        let changed_scope = ArmadaView { owner: PresetOwner { scope: ProfileScope::Global, ..a.owner }, ..changed_login };
        assert!(read.bind_view(Some(changed_scope), 9, false));
    }

    #[test]
    fn w22_armada_apply_needs_receipt_and_fresh_same_provider_same_target() {
        let t0 = Instant::now();
        let mut read = ArmadaReadback::default();
        read.bind_view(Some(view(42)), 1, false);
        let target = ArmadaPowerProfile::Eco;
        for (index, (ack, profile, owner, expected)) in [
            (false, target, 1, false),
            (true, ArmadaPowerProfile::Balanced, 1, false),
            (true, target, 3, false),
            (true, target, 1, true),
        ].into_iter().enumerate() {
            let now = t0 + Duration::from_secs(index as u64);
            let (ticket, tx) = read.begin_apply(target, armada_fixture_provider(1), now).unwrap();
            let mut sample = armada_fixture_sample(ticket, now, now, observed(profile, 11));
            sample.power = Some(armada_fixture_provider(owner));
            tx.send(ArmadaApplyReply { ack, sample: Some(sample) }).unwrap();
            assert_eq!(read.poll(|| now), Some((target, expected)));
        }
        let at = t0 + Duration::from_secs(5);
        let (_, tx) = read.begin_apply(target, armada_fixture_provider(1), at).unwrap();
        read.poll(|| at + ARMADA_WORK_TIMEOUT - Duration::from_millis(1));
        assert!(read.apply.is_some());
        assert_eq!(read.poll(|| at + ARMADA_WORK_TIMEOUT), Some((target, false)));
        assert!(tx.is_closed());
        assert!(read.apply.is_none());
    }

    #[test]
    fn m48h_failed_preset_reply_cannot_arm_reconnected_provider() {
        let t0 = Instant::now();
        let a = view(42);
        for replacement in [
            None,
            Some(ArmadaProvider { unique: ":1.9".into(), ..armada_fixture_provider(1) }),
            Some(ArmadaProvider { bus: "reconnected-bus".into(), ..armada_fixture_provider(1) }),
        ] {
            let mut read = ArmadaReadback::default();
            assert!(read.bind_view(Some(a), 1, false));
            let (old, tx) = read.begin_apply(ArmadaPowerProfile::Eco, armada_fixture_provider(1), t0).unwrap();
            let mut wrong = armada_fixture_sample(old, t0, t0, observed(ArmadaPowerProfile::Eco, 11));
            wrong.power = replacement;
            tx.send(ArmadaApplyReply { ack: true, sample: Some(wrong) }).unwrap();
            assert_eq!(read.poll_with_wake(|| t0, || a.wake), Some((ArmadaPowerProfile::Eco, false)));
            assert!(read.current_for(a.owner, t0).is_none(),
                "the old apply must not seed the new provider's controls");
            assert!(read.begin_probe(t0).is_none());
            assert!(read.apply.is_none(), "failure is read-only and must not schedule a write");

            let next = t0 + ARMADA_RETRY;
            let (fresh, tx) = read.begin_probe(next).unwrap();
            let mut sample = armada_fixture_sample(fresh, next, next, observed(ArmadaPowerProfile::Balanced, 12));
            sample.power = Some(armada_fixture_provider(3));
            tx.send(Some(sample)).unwrap();
            assert_eq!(read.poll_with_wake(|| next, || a.wake), None);
            assert_eq!(read.observed_power_policy_at(a.owner, next, a.wake), Some(ArmadaPowerProfile::Balanced));
            assert!(read.apply.is_none(), "passive recovery alone does not retry");
            // A fresh selection on the newly observed provider may take the existing path.
            let explicit = next + Duration::from_millis(1);
            let (ticket, tx) = read.begin_apply(ArmadaPowerProfile::Eco, armada_fixture_provider(3), explicit).unwrap();
            let mut sample = armada_fixture_sample(ticket, explicit, explicit, observed(ArmadaPowerProfile::Eco, 12));
            sample.power = Some(armada_fixture_provider(3));
            tx.send(ArmadaApplyReply { ack: true, sample: Some(sample) }).unwrap();
            assert_eq!(read.poll_with_wake(|| explicit, || a.wake), Some((ArmadaPowerProfile::Eco, true)));
        }
    }

    #[test]
    fn m48h_old_preset_apply_receipt_retires_on_scope_and_wake() {
        let now = Instant::now();
        let a = view(42);
        let newer_a = ArmadaView { owner: PresetOwner { revision: a.owner.revision + 1, ..a.owner }, ..a };
        let new_wake = ArmadaView { wake: a.wake + 1, ..a };
        for after in [view(73), newer_a, new_wake,
            ArmadaView { owner: PresetOwner { scope: ProfileScope::Global, ..a.owner }, ..a }] {
            let mut read = ArmadaReadback::default();
            read.bind_view(Some(a), 1, false);
            let (old, tx) = read.begin_apply(ArmadaPowerProfile::Eco, armada_fixture_provider(1), now).unwrap();
            tx.send(ArmadaApplyReply { ack: false, sample: Some(armada_fixture_sample(
                old, now, now, observed(ArmadaPowerProfile::Eco, 11))) }).unwrap();
            if after == new_wake {
                assert_eq!(read.poll_with_wake(|| now, || after.wake), None);
            }
            assert!(read.bind_view(Some(after), 2, false));
            assert_eq!(read.poll_with_wake(|| now, || after.wake), None);
            assert!(read.current_in_wake(now, after.wake).is_none());
            assert!(read.apply.is_none());
        }
    }

    #[test]
    fn w22_armada_preset_consume_is_one_shot_and_disallows_expiry_cancel_and_other_scope() {
        let now = Instant::now();
        let owner = view(42).owner;
        let deadline = now + ARMADA_VALID;
        let mut menu = PresetDropdown::default();
        menu.open_fresh(owner, 1, deadline, 4);
        menu.selection = Some((owner, 2));
        assert_eq!(menu.take_selection_at(owner, deadline, 4), None);
        menu.open_fresh(owner, 1, deadline, 4);
        menu.selection = Some((owner, 2));
        assert_eq!(menu.take_selection_at(view(73).owner, now, 4), None);
        assert_eq!(menu.take_selection_at(owner, now, 4), None);
        menu.open_fresh(owner, 1, deadline, 4);
        menu.selection = Some((owner, 0));
        menu.dismiss();
        assert_eq!(menu.take_selection_at(owner, now, 4), None);
        menu.open_fresh(owner, 1, deadline, 4);
        menu.selection = Some((owner, 0));
        assert_eq!(menu.take_selection_at(owner, deadline - Duration::from_millis(1), 4),
            Some(ArmadaPowerProfile::Eco));
        assert_eq!(menu.take_selection_at(owner, now, 4), None);
    }

    #[test]
    fn w52_qam_wake_retires_received_sample_late_probe_and_gpu_draft_without_new_identity() {
        let now = Instant::now();
        let before = ArmadaView { wake: 17, ..view(42) };
        let after = ArmadaView { wake: 18, ..before };
        let mut read = ArmadaReadback::default();
        read.bind_view(Some(before), 1, false);
        let (issued, tx) = read.begin_probe(now).unwrap();
        tx.send(Some(armada_fixture_sample(issued, now, now,
            observed(ArmadaPowerProfile::Balanced, 11)))).unwrap();
        assert_eq!(read.poll_with_wake(|| now, || 17), None);
        assert!(read.current_in_wake(now, 17).is_some_and(|sample| sample.gpu_admits(616)));
        assert!(read.current_in_wake(now, 18).is_none(), "no repaint needed to deny an old sample");

        let cap = armada_power::GpuCapability::fixture(&[501, 616], 11, true);
        let targets = cap.writable_targets().unwrap();
        let old_proof = (before, cap.generation.clone());
        let new_proof = (after, cap.generation.clone());
        let mut draft = GpuTargetPicker::default();
        draft.arm(&old_proof, targets, None);
        draft.browse(1);
        draft.retain(Some(&new_proof), targets);
        assert!(!draft.armed());
        assert_eq!(draft.confirm(Some(&new_proof), targets), None);
        draft.arm(&new_proof, targets, None);
        draft.browse(1);
        assert_eq!(draft.confirm(Some(&new_proof), targets), Some(616));

        let refresh = now + ARMADA_REFRESH;
        let (old_probe, tx) = read.begin_probe(refresh).unwrap();
        let woke_during_read = refresh + Duration::from_millis(2);
        tx.send(Some(armada_fixture_sample(old_probe, refresh, woke_during_read,
            observed(ArmadaPowerProfile::Performance, 11)))).unwrap();
        // Same account, visit, provider, device, and all dates under TTL.
        assert_eq!(read.poll_with_wake(|| woke_during_read, || 18), None);
        assert!(read.current_in_wake(woke_during_read, 18).is_none());
        assert!(read.bind_view(Some(after), 2, true), "modal ownership cannot retain old wake");
        let (post_wake_probe, tx) = read.begin_probe(woke_during_read).unwrap();
        tx.send(Some(armada_fixture_sample(post_wake_probe, woke_during_read, woke_during_read,
            observed(ArmadaPowerProfile::Eco, 11)))).unwrap();
        assert_eq!(read.poll_with_wake(|| woke_during_read, || 18), None);
        assert_eq!(read.current_in_wake(woke_during_read, 18).and_then(ArmadaSample::preset),
            Some(ArmadaPowerProfile::Eco));
    }

    #[test]
    fn w52_qam_wake_dismisses_open_preset_and_drops_already_confirmed_selection() {
        let now = Instant::now();
        let owner = view(42).owner;
        let deadline = now + ARMADA_VALID;
        let mut menu = PresetDropdown::default();
        menu.open_fresh(owner, 1, deadline, 20);
        menu.input(Press::A);
        assert!(menu.retire_if_woke(21));
        assert!(!menu.is_open());
        assert!(!menu.confirm);
        assert!(menu.take_selection_at(owner, now, 21).is_none());

        menu.open_fresh(owner, 1, deadline, 20);
        // Simulates the modal returning a choice just before a confirmed wake.
        menu.checked = None;
        menu.selection = Some((owner, 2));
        assert!(menu.take_selection_at(owner, now, 21).is_none());
        assert!(menu.take_selection_at(owner, now, 20).is_none(), "one-shot retirement");

        menu.open_fresh(owner, 1, deadline, 21);
        assert!(!menu.retire_if_woke(21));
        menu.checked = None;
        menu.selection = Some((owner, 0));
        assert_eq!(menu.take_selection_at(owner, now, 21), Some(ArmadaPowerProfile::Eco));
        assert!(menu.take_selection_at(owner, now, 21).is_none());
    }

    #[test]
    fn w52_qam_idle_preset_late_wake_deadline_or_replacement_never_sends() {
        use std::cell::Cell;
        let start = Instant::now();
        let fence = ArmadaWriteFence { wake: 5, sequence: 9, expires_at: start + ARMADA_VALID };
        for case in 0..=8 {
            let wake = Cell::new(if case == 1 { 6 } else { 5 });
            let sequence = Cell::new(if case == 6 { 10 } else { 9 });
            let now = Cell::new(start + Duration::from_millis(100));
            let receiver_open = Cell::new(case != 7);
            let sent = Cell::new(0);
            let ok = send_armada_preset_if_fresh(
                || fence.permits(receiver_open.get(), sequence.get(), now.get(), wake.get()),
                || {
                    if case == 2 { wake.set(6); }
                    case != 5
                },
                || {
                    if case == 3 { wake.set(6); }
                    if case == 4 { now.set(fence.expires_at); }
                    if case == 8 { receiver_open.set(false); }
                    Some(ArmadaPowerProfile::Eco)
                },
                |target| {
                    assert_eq!(target, ArmadaPowerProfile::Eco);
                    sent.set(sent.get() + 1);
                    true
                },
            );
            assert_eq!((ok, sent.get()), if case == 0 { (true, 1) } else { (false, 0) }, "case {case}");
        }
    }

    #[test]
    fn w52_qam_wake_drops_started_write_receipt_but_does_not_double_dispatch_or_retry() {
        use std::cell::Cell;
        let at = Instant::now();
        let resumed = at + Duration::from_millis(1);
        let wake = Cell::new(30);
        let calls = Cell::new(0);
        let owner = PresetOwner { user: 7, active_app: None, running: None, revision: 2,
            scope: ProfileScope::Global };
        let before = ArmadaView { wake: 30, ..armada_fixture_view(owner) };
        let after = ArmadaView { wake: 31, ..before };
        let mut read = ArmadaReadback::default();
        read.bind_view(Some(before), 1, false);
        let target = ArmadaPowerProfile::Eco;
        let busy = ArmadaWorkerGuard::acquire(&read.apply_busy).unwrap();
        let (issued, tx) = read.begin_apply(target, armada_fixture_provider(1), at).unwrap();
        let fence = ArmadaWriteFence { wake: 30, sequence: 1, expires_at: at + ARMADA_VALID };
        let sent = send_armada_preset_if_fresh(
            || fence.permits(!tx.is_closed(), 1, at, wake.get()), || true, || Some(target),
            |_| { calls.set(calls.get() + 1); wake.set(31); true },
        );
        assert!(sent);
        tx.send(ArmadaApplyReply { ack: true,
            sample: Some(armada_fixture_sample(issued, at, resumed, observed(target, 11))),
        }).unwrap();
        assert_eq!(read.poll_with_wake(|| resumed, || wake.get()), None, "no old success or failure");
        assert!(read.current_in_wake(resumed, 31).is_none());
        read.bind_view(Some(after), 2, false);
        assert!(ArmadaWorkerGuard::acquire(&read.apply_busy).is_none(), "a retired receiver is not a stopped worker");
        assert!(read.begin_probe(resumed).is_none(), "do not use an overlapping read to reauthorize");
        drop(busy);

        let (probe, tx) = read.begin_probe(resumed).unwrap();
        tx.send(Some(armada_fixture_sample(probe, resumed, resumed, observed(target, 11)))).unwrap();
        assert_eq!(read.poll_with_wake(|| resumed, || wake.get()), None, "a new observation is not an apply receipt");
        assert_eq!(read.current_in_wake(resumed, 31).and_then(ArmadaSample::preset), Some(target));
        assert!(read.apply.is_none());
        assert_eq!(calls.get(), 1, "wake and new telemetry never replay the setter");
    }

    #[test]
    fn w22_armada_expired_tuning_keeps_wish_separate_from_release_or_new_authority() {
        assert_eq!(armada_next_tuning(Some(501), Some(616), Some(501), false, false), Some(501));
        assert_eq!(armada_next_tuning(Some(616), Some(616), Some(501), false, true), Some(501));
        assert_eq!(armada_next_tuning(Some(616), None, Some(501), false, false), None);
        assert_eq!(armada_next_tuning(Some(501), Some(501), Some(501), true, false), None);
        assert_eq!(armada_next_tuning(None, Some(616), None, false, true), Some(616));
        assert_eq!(armada_next_tuning(Some(true), None, Some(true), false, false), None);
        assert_eq!(armada_next_tuning(None, Some(true), None, false, false), None);
        let read = ArmadaReadback::default();
        let guard = ArmadaWorkerGuard::acquire(&read.probe_busy).unwrap();
        assert!(ArmadaWorkerGuard::acquire(&read.probe_busy).is_none());
        drop(guard);
        assert!(ArmadaWorkerGuard::acquire(&read.probe_busy).is_some());
    }
}

#[cfg(test)]
mod w20_panel_mode_readback_tests {
    use super::*;

    fn scope(app: AppId, revision: u64) -> PanelModeScope {
        PanelModeScope { owner: 7, running: Some(app), revision, profile: ProfileScope::Global }
    }

    fn observe(began: Instant, observed_at: Instant, mhz: Option<u32>) -> PanelModeObservation {
        PanelModeObservation { began, observed_at, mhz }
    }

    #[test]
    fn w20_panel_readback_preserves_w11_current_owner_scope_and_value_gate() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut panel = Panel::default();
        panel.store.set_per_game_enabled(42, true);
        let context = LiveProfileContext::new(7, 17, Some(42), 3);
        panel.observe_live_context(context);
        let profile = ProfileScope::PerGame(42);
        let key = PanelModeScope { profile, ..scope(42, 3) };
        panel.panel_mode.begin_draw(Some(key), at(0));
        panel.panel_mode.accept(observe(at(0), at(10), Some(120_000)), at(20));
        assert_eq!(panel.observed_panel_refresh(profile, context, at(20)), Some(120_000));
        assert_eq!(panel.observed_panel_refresh(profile, LiveProfileContext { owner: 8, ..context }, at(20)), None);
        assert_eq!(panel.observed_panel_refresh(profile, LiveProfileContext { revision: 4, ..context }, at(20)), None);
        assert_eq!(panel.observed_panel_refresh(profile, LiveProfileContext { login: 18, ..context }, at(20)), None);
        assert_eq!(panel.observed_panel_refresh(ProfileScope::Global, context, at(20)), None);
        assert_eq!(panel.observed_panel_refresh(profile, context, at(2005)), None);
        panel.panel_mode.accept(observe(at(30), at(40), Some(400_000)), at(50));
        assert_eq!(panel.observed_panel_refresh(profile, context, at(50)), None);
        panel.panel_mode.invalidate(at(60));
        panel.panel_mode.accept(observe(at(59), at(70), Some(120_000)), at(80));
        assert_eq!(panel.observed_panel_refresh(profile, context, at(80)), None);
        panel.panel_mode.accept(observe(at(60), at(80), Some(60_000)), at(90));
        assert_eq!(panel.observed_panel_refresh(profile, context, at(90)), Some(60_000));
        let (_tx, rx) = oneshot::channel();
        panel.refresh_apply_pending = Some(rx);
        assert_eq!(panel.observed_panel_refresh(profile, context, at(90)), None);
    }

    #[test]
    fn w20_panel_mode_delayed_delivery_does_not_renew_worker_time() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut cache = PanelModeReadback::default();
        let key = Some(scope(42, 3));
        cache.begin_draw(key, at(0));
        let first = cache.begin_probe(at(0)).unwrap();
        assert!(first.send(observe(at(0), at(0), Some(120_000))).is_ok());
        cache.begin_draw(key, at(1100));
        cache.poll(|| at(1100));
        assert_eq!(cache.observed_mhz(at(1100)), Some(120_000));
        let refresh = cache.begin_probe(at(1100)).unwrap();
        cache.begin_draw(key, at(1950));
        cache.poll(|| at(1950));
        assert_eq!(cache.repaint_after(at(1950)), Duration::from_millis(50));
        assert_eq!(cache.observed_mhz(at(1999)), Some(120_000));
        cache.begin_draw(key, at(2100));
        cache.poll(|| at(2100));
        assert_eq!(cache.observed_mhz(at(2100)), None);
        assert!(cache.begin_probe(at(2100)).is_none());
        assert!(!fps_and_observed_refresh(FpsLimit::Fps120, true, None).contains("120 Hz"));

        assert!(refresh.send(observe(at(1100), at(2200), Some(60_000))).is_ok());
        cache.begin_draw(key, at(2200));
        cache.poll(|| at(2200));
        assert_eq!(cache.observed_mhz(at(2200)), Some(60_000));
        assert!(cache.begin_probe(at(2899)).is_none());
        assert!(cache.begin_probe(at(2900)).is_some());
    }

    #[test]
    fn w20_panel_mode_switch_and_apply_retire_old_receiver_and_floor() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut cache = PanelModeReadback::default();
        cache.begin_draw(Some(scope(42, 3)), at(0));
        let first = cache.begin_probe(at(0)).unwrap();
        cache.begin_draw(Some(scope(43, 4)), at(100));
        assert!(first.send(observe(at(110), at(120), Some(120_000))).is_err());
        assert_eq!(cache.observed_mhz(at(120)), None);

        let before_apply = cache.begin_probe(at(130)).unwrap();
        cache.begin_draw(None, at(140)); // isolated or physical mode apply pending
        assert!(before_apply.send(observe(at(130), at(145), Some(120_000))).is_err());
        assert!(cache.begin_probe(at(150)).is_none());

        cache.begin_draw(Some(scope(43, 4)), at(200));
        cache.accept(observe(at(199), at(210), Some(120_000)), at(220));
        assert_eq!(cache.observed_mhz(at(220)), None);
        let after_apply = cache.begin_probe(at(220)).unwrap();
        assert!(after_apply.send(observe(at(220), at(240), Some(60_000))).is_ok());
        cache.poll(|| at(240));
        assert_eq!(cache.observed_mhz(at(240)), Some(60_000));
    }

    #[test]
    fn w20_panel_mode_out_of_order_future_and_unknown_are_not_evidence() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut cache = PanelModeReadback::default();
        cache.begin_draw(Some(scope(42, 3)), at(0));
        cache.accept(observe(at(100), at(200), Some(60_000)), at(300));
        cache.accept(observe(at(90), at(220), Some(120_000)), at(300));
        cache.accept(observe(at(150), at(180), Some(120_000)), at(300));
        cache.accept(observe(at(220), at(310), Some(120_000)), at(300));
        cache.accept(observe(at(290), at(270), Some(120_000)), at(300));
        assert_eq!(cache.observed_mhz(at(300)), Some(60_000));

        cache.accept(observe(at(250), at(280), None), at(300));
        assert_eq!(cache.observed_mhz(at(300)), None);
        cache.accept(observe(at(30), at(50), Some(120_000)), at(2200));
        assert_eq!(cache.observed_mhz(at(2200)), None);
    }

    #[test]
    fn w52_fast_drawer_reopen_discards_pending_hz_and_recovers_without_changing_cap() {
        let mut panel = Panel::default();
        let app = Some(42);
        panel.store.set_per_game_enabled(42, true);
        panel.store.update_active(app, |p| p.fps_limit = FpsLimit::Fps24);
        let profile = panel.store.active_scope(app);
        let view = RefreshEditView { app, scope: profile, visit: Some(1) };
        let key = Some(PanelModeScope { profile, ..scope(42, 3) });
        panel.observe_refresh_edit_view(view);
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        panel.panel_mode.begin_draw(key, start);
        panel.panel_mode.accept(observe(start, start, Some(120_088)), start);
        let pending = panel.panel_mode.begin_probe(at(700)).unwrap();
        panel.observe_refresh_edit_view(RefreshEditView { visit: Some(2), ..view });
        panel.panel_mode.begin_draw(key, at(710));
        assert!(pending.send(observe(at(700), at(720), Some(120_088))).is_err());
        assert_eq!(panel.panel_mode.observed_mhz(at(720)), None);
        let first = panel.panel_mode.begin_probe(at(720)).unwrap();
        assert!(first.send(observe(at(720), at(730), None)).is_ok());
        panel.panel_mode.poll(|| at(730));
        assert_eq!(panel.panel_mode.observed_mhz(at(730)), None);
        let retry = panel.panel_mode.begin_probe(at(1430)).unwrap();
        assert!(retry.send(observe(at(1430), at(1440), Some(59_940))).is_ok());
        panel.panel_mode.poll(|| at(1440));
        assert_eq!(panel.panel_mode.observed_mhz(at(1440)), Some(59_940));
        assert_eq!(panel.store.active_profile(app).fps_limit, FpsLimit::Fps24);
        assert_eq!(panel.store.active_profile(None).fps_limit, FpsLimit::Off);
    }

    #[test]
    fn w52_qam_basic_restore_never_pairs_old_mode_and_off_uses_confirmed_new_mode() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut cache = PanelModeReadback::default();
        let key = Some(scope(42, 3));
        cache.begin_draw(key, at(0));
        cache.accept(observe(at(0), at(10), Some(59_940)), at(10));
        assert_eq!(cache.observed_mhz(at(10)), Some(59_940));
        cache.begin_draw(None, at(20)); // actual basic view
        cache.begin_draw(key, at(30)); // actual restored advanced view
        cache.accept(observe(at(0), at(40), Some(59_940)), at(40));
        assert_eq!(cache.observed_mhz(at(40)), None);
        let waiting = fps_and_nominal_status(FpsLimit::Fps120, false, None, Some(QamNominalMissing::Waiting));
        assert_eq!(waiting, format!("{} ({})", t!("Off"), t!("Checking…")));
        assert!(!waiting.contains("59.94") && !waiting.contains("Hz"));
        cache.accept(observe(at(31), at(45), Some(120_000)), at(45));
        assert_eq!(fps_and_nominal_status(FpsLimit::Fps120, false, cache.observed_mhz(at(45)), None),
            format!("{} (120 Hz)", t!("Off")));
        assert_eq!(cache.observed_mhz(at(2045)), None);
        for reason in [QamNominalMissing::NoManagedChannel, QamNominalMissing::NoUniqueOutput,
            QamNominalMissing::MissingMode, QamNominalMissing::Unavailable] {
            let caption = QamNominalReadback::missing(reason).caption();
            assert!(!caption.contains("120 Hz") && !caption.contains("59.94 Hz"));
            assert_ne!(caption, QamNominalReadback::missing(QamNominalMissing::Waiting).caption());
        }
        // A running game's cap never borrows this nominal mode or idle status.
        assert_eq!(fps_and_nominal_status(FpsLimit::Fps120, true, None, None),
            fps_and_observed_refresh(FpsLimit::Fps120, true, None));
    }

    #[test]
    fn w20_panel_mode_reopen_retires_still_fresh_sample() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut cache = PanelModeReadback::default();
        let key = Some(scope(42, 3));
        cache.begin_draw(key, at(0));
        cache.accept(observe(at(0), at(0), Some(120_000)), at(0));
        cache.begin_draw(key, at(701));
        let pending = cache.begin_probe(at(701)).unwrap();
        assert_eq!(cache.observed_mhz(at(1902)), Some(120_000));
        cache.begin_draw(key, at(1902)); // 1201 ms since the last draw
        assert!(pending.send(observe(at(710), at(1800), Some(120_000))).is_err());
        assert_eq!(cache.observed_mhz(at(1902)), None);
        assert!(cache.begin_probe(at(1902)).is_some());
    }
}

// Shared by the native-performance and half-rate tests on every test target.
#[cfg(test)]
fn w18_ticket(context: NativePerfContext, output: u64, request: u64) -> NativePerfTicket {
    NativePerfTicket {
        context,
        connection_generation: 1,
        output_generation: output,
        resource_generation: 2,
        request_id: request,
    }
}

#[cfg(test)]
mod uiw07_native_performance_tests {
    use super::*;

    #[test]
    fn uiw09_fps_hz_pair_is_only_current_observed_scope() {
        let now = Instant::now();
        let mut store = ProfileStore::default();
        store.set_per_game_enabled(42, true);
        let sample = super::super::framegen_status::TimingSample {
            app: Some(42), revision: 3, direct: true, refresh_mhz: Some(120_000), sampled_at: Some(now)
        };
        let scope = ProfileScope::PerGame(42);
        assert_eq!(observed_refresh_for_scope(&store, scope, Some(42), 3, Some(sample), None, now), Some(120_000));
        assert_eq!(observed_refresh_for_scope(&store, ProfileScope::Global, Some(42), 3, Some(sample), None, now), None);
        assert_eq!(observed_refresh_for_scope(&store, scope, Some(42), 4, Some(sample), None, now), None);
        assert_eq!(observed_refresh_for_scope(&store, scope, Some(42), 3, Some(sample), Some(now + Duration::from_millis(1)), now), None);
        assert_eq!(observed_refresh_for_scope(&store, scope, Some(42), 3, Some(sample), None, now + Duration::from_secs(10)), None);
        let label = fps_and_observed_refresh(FpsLimit::Fps24, true, Some(120_000));
        assert_eq!(label, "24 FPS (120 Hz)");
        assert!(!fps_and_observed_refresh(FpsLimit::Fps120, true, None).contains("120 Hz"));
        assert_eq!(ScalingFilter::PRIMARY_FILTERS, [ScalingFilter::Linear, ScalingFilter::Nearest, ScalingFilter::Fsr]);
        assert!(ScalingFilter::ALL.contains(&ScalingFilter::Integer));
        let mut panel = Panel::default();
        panel.observe_live_context(LiveProfileContext::new(7, 17, Some(42), 3));
        panel.last_limited_fps.insert(Some(42), FpsLimit::Fps24);
        panel.last_limited_fps.insert(Some(43), FpsLimit::Fps90);
        panel.observe_live_context(LiveProfileContext::new(7, 17, Some(43), 4));
        assert_eq!(panel.last_limited_fps.get(&Some(42)), Some(&FpsLimit::Fps24));
        assert_eq!(panel.last_limited_fps.get(&Some(43)), Some(&FpsLimit::Fps90));
        panel.observe_live_context(LiveProfileContext::new(8, 19, Some(43), 5));
        assert!(panel.last_limited_fps.is_empty());
    }

    #[test]
    fn w52_fps_restore_uses_only_active_persisted_scope_and_supported_finite_stops() {
        use FpsLimit::*;
        let limits = finite_fps_limits();
        let mut store = ProfileStore::default();
        let view = |s: &ProfileStore, app| FpsSelection::new(s.active_profile(app).fps_limit,
            s.remembered_fps(app), &limits).unwrap();
        let select = |s: &mut ProfileStore, app, cap| { s.update_active(app, |p| p.fps_limit=cap); };
        select(&mut store, None, Fps90);
        select(&mut store, None, Off);
        assert!(store.set_per_game_enabled(41, true));
        assert!(store.set_per_game_enabled(42, true));
        select(&mut store, Some(41), Fps40); select(&mut store, Some(41), Off);
        select(&mut store, Some(42), Fps60); select(&mut store, Some(42), Off);
        for (app, expected) in [(None,Fps90),(Some(41),Fps40),(Some(42),Fps60)] {
            let snapshot=store.clone();
            for hz in [Some(120_000),Some(60_000),Some(59_940),None] {
                assert_eq!(view(&store,app).edit(None,Some(false),&limits),Some(expected));
                assert!(fps_and_observed_refresh(expected,false,hz).starts_with(t!("Off")));
                assert_eq!(store,snapshot);
            }
            assert_eq!(view(&store,app).edit(Some(Fps24),None,&limits),None);
        }
        store.set_per_game_enabled(41,false);
        assert_eq!(view(&store,Some(41)).edit(None,Some(false),&limits),Some(Fps90));
        store.set_per_game_enabled(41,true);
        assert_eq!(view(&store,Some(41)).edit(None,Some(false),&limits),Some(Fps40));
        store.reset_active(Some(41));
        assert_eq!(view(&store,Some(41)).edit(None,Some(false),&limits),Some(Fps120));
        assert_eq!(view(&store,None).resume,Fps90);
        assert_eq!(view(&store,Some(42)).resume,Fps60);
        let enabled=FpsSelection::new(Fps90,Some(Fps30),&limits).unwrap();
        assert_eq!(enabled.edit(Some(Fps120),Some(true),&limits),None);
        assert_eq!(enabled.edit(None,Some(true),&limits),Some(Off));
        assert_eq!(enabled.edit(Some(Fps40),None,&limits),Some(Fps40));
        assert_eq!(nearest_fps_limit(&limits,f32::NAN),None);
    }

    #[test]
    fn w25h_fps_receipt_requires_the_choice_actually_painted() {
        use FpsLimit::*;
        let limits = finite_fps_limits();
        let mut store = ProfileStore::default();
        let snapshot = |store: &ProfileStore, app| FpsSelection::new(
            store.active_profile(app).fps_limit, store.remembered_fps(app), &limits);
        let game = Some(41);
        store.update_active(None, |p| p.fps_limit = Fps120);
        store.set_per_game_enabled(41, true);
        store.update_active(game, |p| p.fps_limit = Fps60);
        let drawn = snapshot(&store, game).unwrap();
        for hz in [Some(120_000), Some(60_000), None] {
            assert_eq!(drawn.receipt_target(snapshot(&store, game)), Some(Fps60));
            assert!(fps_and_observed_refresh(drawn.resume, drawn.enabled(), hz).starts_with("60 FPS"));
        }
        // Input is accepted only once; the old visual choice is not allowed
        // to display native feedback as if the new Off choice were painted.
        let off = drawn.edit(None, Some(true), &limits).unwrap();
        assert!(store.update_active(game, |p| p.fps_limit = off));
        assert_eq!(drawn.receipt_target(snapshot(&store, game)), None);
        let drawn_off = snapshot(&store, game).unwrap();
        assert_eq!(drawn_off.receipt_target(snapshot(&store, game)), Some(Off));
        assert_eq!(drawn_off.edit(None, Some(false), &limits), Some(Fps60));
        assert!(store.update_active(game, |p| p.fps_limit = Fps60));
        assert_eq!(drawn_off.receipt_target(snapshot(&store, game)), None);
        // Switching to default does not import a prior game's remembered cap.
        store.set_per_game_enabled(41, false);
        assert_eq!(drawn.receipt_target(snapshot(&store, game)), None);
        assert_eq!(snapshot(&store, game).unwrap().selected, Fps120);
        let off60 = FpsSelection::new(Off, Some(Fps60), &limits).unwrap();
        let off120 = FpsSelection::new(Off, Some(Fps120), &limits).unwrap();
        assert_eq!(off60.receipt_target(Some(off120)), None);
        assert_eq!(off60.receipt_target(None), None);
    }

    #[test]
    fn m26h_manual_fps_steps_stop_at_both_bounds_and_never_select_off_or_wrap() {
        use FpsLimit::*;
        let limits = finite_fps_limits();
        assert_eq!(limits, vec![Fps24, Fps30, Fps40, Fps45, Fps60, Fps90, Fps120]);
        assert_eq!(step_finite_fps_limit(&limits, Fps24, -1), None);
        assert_eq!(step_finite_fps_limit(&limits, Fps120, 1), None);
        assert_eq!(step_finite_fps_limit(&limits, Fps120, i32::MAX), None);
        assert_eq!(step_finite_fps_limit(&limits, Fps24, i32::MIN), None);
        assert_eq!(step_finite_fps_limit(&limits, Off, 1), None);
        assert_eq!(step_finite_fps_limit(&limits, Fps60, 0), None);
        assert_eq!(step_finite_fps_limit(&[Fps24, Fps120], Fps60, 1), None);
        for pair in limits.windows(2) {
            assert_eq!(step_finite_fps_limit(&limits, pair[0], 1), Some(pair[1]));
            assert_eq!(step_finite_fps_limit(&limits, pair[1], -1), Some(pair[0]));
        }
        assert_eq!(step_finite_fps_limit(&[Off, Fps24], Fps24, -1), None);
        assert_eq!(nearest_fps_limit(&limits, 24.0), Some(Fps24));
        assert_eq!(nearest_fps_limit(&limits, 120.0), Some(Fps120));
        assert_eq!(nearest_fps_limit(&limits, 60.0), Some(Fps60));
    }

    #[test]
    fn m26h_fps_refresh_fallback_and_reentry_preserve_saved_scope() {
        use FpsLimit::*;
        let limits = finite_fps_limits();
        let mut store = ProfileStore::default();
        let a = Some(43);
        let b = Some(44);
        let view = |s: &ProfileStore, app| FpsSelection::new(
            s.active_profile(app).fps_limit, s.remembered_fps(app), &limits).unwrap();
        let select = |s: &mut ProfileStore, app, cap| s.update_active(app, |p| p.fps_limit = cap);
        assert!(select(&mut store, None, Fps60));
        assert!(store.update_active(None, |p| p.refresh_target = RefreshTarget::Hz120));
        assert!(store.set_per_game_enabled(43, true));
        assert!(select(&mut store, a, Fps120));
        assert!(store.update_active(a, |p| p.refresh_target = RefreshTarget::Hz60));
        assert_eq!(view(&store, a).selected, Fps120);
        let before = store.clone();
        assert_ne!(fps_and_observed_refresh(Fps120, true, Some(60_000)),
            fps_and_observed_refresh(Fps120, true, Some(120_000)));
        assert_eq!(store, before, "an observed lower ceiling cannot edit the preference");
        assert!(select(&mut store, a, view(&before, a).edit(None, Some(true), &limits).unwrap()));
        assert_eq!(store.remembered_fps(a), Some(Fps120));
        assert!(store.update_active(a, |p| p.refresh_target = RefreshTarget::Auto));
        let plan = plan_refresh_target_sync_for_running(ProfileScope::PerGame(43),
            RefreshTarget::Auto, a, running_game_has_refresh_override(&store, a));
        assert_eq!(plan.request, PanelRefreshRequest::Auto);
        assert!(plan.apply_hardware);
        assert!(!running_game_has_refresh_override(&store, a));

        assert!(store.set_per_game_enabled(44, true));
        assert_eq!(view(&store, b).selected, Fps60);
        assert!(select(&mut store, b, Fps24));
        // A 60 cap at a 120-Hz display is a finite cap, not an output-mode
        // switch, and no adaptive policy may replace it with another number.
        assert_eq!(fps_and_observed_refresh(Fps60, true, Some(120_000)), "60 FPS (120 Hz)");
        let restored = view(&store, a).edit(None, Some(false), &limits).unwrap();
        assert_eq!(restored, Fps120);
        assert!(select(&mut store, a, restored));
        assert_eq!(view(&store, a).selected, Fps120);
        assert_eq!(view(&store, b).selected, Fps24);
        assert_eq!(view(&store, None).selected, Fps60);
        assert_eq!(store.launch_profile(a, None).fps_limit, Fps120);
        assert_eq!(store.launch_profile(b, None).fps_limit, Fps24);
        assert_eq!(store.launch_profile(a, None).refresh_target, RefreshTarget::Auto);

        // A closed/reopened drawer uses the persistent store, not earlier UI
        // state. A real V1 serialization roundtrip is exercised here.
        let mut reopened: ProfileStore = serde_json::from_str(&serde_json::to_string(&store).unwrap()).unwrap();
        reopened.sanitize();
        assert_eq!(view(&reopened, a).selected, Fps120);
        assert_eq!(view(&reopened, b).selected, Fps24);
        assert!(reopened.set_per_game_enabled(43, false));
        assert_eq!(view(&reopened, a).selected, Fps60);
        assert!(reopened.set_per_game_enabled(43, true));
        assert_eq!(view(&reopened, a).selected, Fps120);
        assert_eq!(reopened.active_profile(a).refresh_target, RefreshTarget::Auto);
    }

    #[test]
    fn w52_fps_toggle_contact_cannot_cross_a_changed_choice_refresh_view_or_game() {
        use FpsLimit::*;
        let limits=finite_fps_limits();
        let off40=FpsSelection::new(Off,Some(Fps40),&limits).unwrap();
        let off90=FpsSelection::new(Off,Some(Fps90),&limits).unwrap();
        let on40=FpsSelection::new(Fps40,Some(Fps40),&limits).unwrap();
        let stamp=|frame,owner,selection|FpsToggleStamp{frame,owner:egui::Id::new(owner),selection};
        let mut h=FpsToggleHistory::default();
        assert!(!h.observe(stamp(1,1,off40),true,false,false,false));
        assert!(h.observe(stamp(2,1,off40),true,true,false,true));
        assert!(!h.observe(stamp(3,1,off90),true,false,false,true));
        assert!(!h.observe(stamp(4,1,off90),true,false,true,false));
        assert!(h.observe(stamp(5,1,off90),true,true,false,true));
        assert!(!h.observe(stamp(6,2,off90),true,false,true,false));
        assert!(h.observe(stamp(7,2,off90),true,true,false,true));
        assert!(h.observe(stamp(8,2,off90),true,false,true,false));
        assert!(!h.observe(stamp(9,2,on40),true,false,false,false));
        assert!(h.observe(stamp(10,2,on40),true,false,false,false));
        assert!(!h.observe(stamp(11,2,on40),false,true,false,true));
        assert!(!h.observe(stamp(12,2,on40),true,false,true,false));
    }

    #[test]
    fn w52_panel_ceiling_changes_neither_the_preference_nor_the_managed_receipt() {
        let mut store = ProfileStore::default();
        assert!(store.update_active(None, |p| p.fps_limit = FpsLimit::Fps120));
        let snapshot = store.clone();
        let wanted = store.active_profile(None).fps_limit;
        let now = Instant::now();
        let native = NativePerfUi::default();
        for (mhz, expected) in [
            (Some(120_000), "120 FPS (120 Hz)".to_owned()),
            (Some(60_000), format!("120 FPS ({} ≤60 Hz)", t!("Display"))),
            (Some(59_999), format!("120 FPS ({} ≤59.999 Hz)", t!("Display"))),
            (None, format!("120 FPS ({} Hz)", t!("Unknown"))),
            (Some(120_000), "120 FPS (120 Hz)".to_owned()),
        ] {
            assert_eq!(fps_and_observed_refresh(wanted, true, mhz), expected);
            assert_eq!(native.frame_limit_at(wanted, now).1, NativePerfPhase::Unavailable);
            assert_eq!(store, snapshot);
        }
        assert!(store.update_active(None, |p| p.fps_limit = FpsLimit::Off));
        let last = store.remembered_fps(None).unwrap();
        assert_eq!(last, FpsLimit::Fps120);
        assert_eq!(fps_and_observed_refresh(last, false, Some(60_000)), format!("{} (60 Hz)", t!("Off")));
        assert_eq!(fps_and_observed_refresh(last, true, Some(0)), format!("120 FPS ({} Hz)", t!("Unknown")));
    }

    #[test]
    fn uiw07_launcher_hud_commit_readback_and_timeout_are_distinct() {
        let start = Instant::now();
        let mut policy = LauncherHudPolicy::default();
        assert!(policy.begin(None, start));
        assert!(!policy.begin(None, start + HUD_IO_TIMEOUT));
        assert!(policy.readback_at(start + HUD_IO_TIMEOUT).failed);
        assert_eq!(policy.readback_at(start).enabled, None);
        policy.finish(Ok(false), start);
        assert!(policy.begin(Some((false, true)), start));
        assert!(!policy.begin(Some((false, true)), start));
        assert_eq!(policy.readback_at(start + HUD_IO_TIMEOUT).enabled, Some(false));
        // Closing the UI or switching games does not mutate this process policy.
        policy.finish(Ok(true), start + HUD_IO_TIMEOUT);
        assert_eq!(policy.readback_at(start + HUD_IO_TIMEOUT).enabled, Some(true));
        assert!(!policy.begin(Some((false, true)), start));
        assert!(policy.begin(Some((true, false)), start));
        policy.finish(Err(std::io::Error::other("no commit receipt")), start);
        assert_eq!(policy.readback_at(start).enabled, None);
        assert!(policy.readback_at(start).failed);
        assert!(!policy.begin(None,start));
        assert!(policy.begin(None,start + HUD_IO_TIMEOUT));
        policy.finish(Ok(true),start + HUD_IO_TIMEOUT);
        assert_eq!(policy.readback_at(start + HUD_IO_TIMEOUT).enabled, Some(true));
    }

    #[test]
    fn uiw07_launcher_hud_isolated_from_game_profiles_and_runtime_visibility() {
        let visible = LauncherHudReadback { enabled: Some(true), pending:false, failed:false };
        let mut store = ProfileStore::default();
        let before = store.clone();
        for app in [None, Some(1), Some(2)] {
            for level in OverlayLevel::ALL {
                let actual = effective_launcher_hud(visible, true, app, level);
                assert_eq!(actual, if app.is_none() { PerfOverlayLevel::from_profile_level(level) } else { PerfOverlayLevel::Off });
                assert_eq!(effective_launcher_hud(visible,false,app,level),PerfOverlayLevel::Off);
                assert_eq!(effective_launcher_hud(LauncherHudReadback::default(),true,app,level),PerfOverlayLevel::Off);
            }
        }
        assert_eq!(store,before);
        store.update_active(None, |p| p.overlay_level = OverlayLevel::Detailed);
        assert_eq!(visible.enabled,Some(true));
    }

    #[test]
    fn uiw07_native_routes_do_not_alias_or_infer_hardware_success() {
        assert_eq!(NativePerfLane::<bool>::default().view(true), (false, NativePerfPhase::Unavailable));
        assert_eq!(NativePerfLane::<ScalingMode>::default().view(ScalingMode::Fit),
            (false, NativePerfPhase::Unavailable));
        let limit = armada_power::managed_limit::power_limit_readout(
            armada_power::managed_limit::PowerDomain::System);
        assert!(!limit.writable && limit.readback_mw.is_none() && limit.discrete_targets_mw.is_empty());
        assert!(!gpu_observed_matches(600, Some((false, 600))));
        assert!(!gpu_observed_matches(600, Some((true, 590))));
        assert!(!gpu_observed_matches(600, None));
        assert!(gpu_observed_matches(600, Some((true, 600))));
    }

    #[test]
    fn w18b_panel_hz_does_not_acknowledge_vulkan_frame_pacing() {
        let ui = egui::Context::default();
        let scope = NativePerfContext { owner: 51, app: 71, playing_revision: 6 };
        let target = FpsLimit::Fps60;
        let profile = PerformanceProfile { fps_limit: target, ..Default::default() };
        select_native_perf(&ui, Some(scope), Some(profile));
        let mut store = ProfileStore::default();
        store.set_per_game_enabled(scope.app, true);
        let now = Instant::now();
        let sample = super::super::framegen_status::TimingSample {
            app: Some(scope.app), revision: scope.playing_revision, direct: false,
            refresh_mhz: Some(60_000), sampled_at: Some(now),
        };
        let refresh = |sample| observed_refresh_for_scope(
            &store, ProfileScope::PerGame(scope.app), Some(scope.app),
            scope.playing_revision, sample, None, now,
        );

        // Matching panel Hz and configured FPS alone are not limiter evidence.
        assert_eq!(refresh(Some(sample)), Some(60_000));
        assert_eq!(native_perf_state(&ui).frame_pacing.view(target),
            (false, NativePerfPhase::Unavailable));
        let receipt = NativePerfFeedback {
            ticket: w18_ticket(scope, 1, 1), desired: target,
            phase: NativePerfPhase::Applied { sequence: 18 },
        };
        assert!(publish_native_frame_pacing(&ui, scope, Some(receipt)));
        // A valid renderer receipt does not provide a missing panel probe.
        assert_eq!(refresh(None), None);
        assert_eq!(native_perf_state(&ui).frame_pacing.view(target),
            (true, NativePerfPhase::Applied { sequence: 18 }));
    }

    fn w35_frame_limit_scope() -> (NativePerfContext, crate::overlay::ManagedRenderScope) {
        let scope = crate::overlay::ManagedRenderScope {
            owner: 11, app_id: 22, playing_revision: 33,
            output_generation: 44, peer_pid: 55, peer_start_ticks: 66,
        };
        (NativePerfContext {
            owner: scope.owner, app: scope.app_id, playing_revision: scope.playing_revision,
        }, scope)
    }

    #[test]
    fn m45x_manual_frame_cap_is_owned_across_game_and_renderer_roundtrips() {
        use FpsLimit::{Fps24, Fps60, Fps120, Off};
        use LaunchFrameLimitSource::NoKnownProcessRequest;
        use NativePerfPhase::{Applied, Rejected, Restored, Unavailable};

        let ui = egui::Context::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let (a, sa) = w35_frame_limit_scope();
        let b = NativePerfContext { app: a.app + 1, playing_revision: a.playing_revision + 1, ..a };
        let sb = crate::overlay::ManagedRenderScope {
            app_id: b.app, playing_revision: b.playing_revision, output_generation: sa.output_generation + 1,
            peer_pid: sa.peer_pid + 1, ..sa
        };
        let a2 = NativePerfContext { playing_revision: b.playing_revision + 1, ..a };
        let sa2 = crate::overlay::ManagedRenderScope {
            playing_revision: a2.playing_revision, output_generation: sb.output_generation + 1,
            peer_pid: sb.peer_pid + 1, peer_start_ticks: sb.peer_start_ticks + 1, ..sa
        };

        let mut store = ProfileStore::default();
        assert!(store.update_active(None, |p| p.fps_limit = Fps60));
        assert!(store.set_per_game_enabled(a.app, true));
        assert!(store.set_per_game_enabled(b.app, true));
        let limits = finite_fps_limits();
        let selection = |store: &ProfileStore, app| FpsSelection::new(
            store.active_profile(Some(app)).fps_limit, store.remembered_fps(Some(app)), &limits,
        ).unwrap();
        let edit = |store: &mut ProfileStore, app, rail, disabled, expected| {
            let target = selection(store, app).edit(rail, disabled, &limits);
            assert_eq!(target, Some(expected));
            assert!(store.update_active(Some(app), |p| p.fps_limit = target.unwrap()));
        };
        edit(&mut store, a.app, Some(Fps24), None, Fps24);
        edit(&mut store, b.app, Some(Fps120), None, Fps120);

        let select = |store: &ProfileStore, context: NativePerfContext, visit| {
            begin_native_perf_drawer(&ui, visit);
            let saved = store.launch_profile(Some(context.app), None);
            select_native_perf_scoped(&ui, Some(context), Some(77), Some(saved));
            assert_eq!(native_perf_selection_for_login(&ui, context, Some(77), Some(visit)), Some(saved));
            saved.fps_limit
        };
        let source = Some(NoKnownProcessRequest);
        let publish = |scope, visit, feedback, observed, now| publish_native_frame_limit_with(
            &ui, scope, 77, Some(visit), Some((feedback, at(observed))), at(now), || source,
        );
        let phase = |target, ms| native_perf_state(&ui).frame_limit_at(target, at(ms)).1;

        assert_eq!(select(&store, a, 9), Fps24);
        let a24 = NativePerfFeedback { ticket: w18_ticket(a, sa.output_generation, 1),
            desired: Fps24, phase: Applied { sequence: 10 } };
        publish(sa, 9, a24, 0, 0);
        assert_eq!(phase(Fps24, 0), a24.phase);

        assert_eq!(select(&store, b, 10), Fps120);
        publish(sa, 9, a24, 0, 1);
        publish(sb, 10, a24, 0, 1);
        assert_eq!(phase(Fps120, 1), Unavailable);
        let b120 = NativePerfFeedback { ticket: w18_ticket(b, sb.output_generation, 2),
            desired: Fps120, phase: Applied { sequence: 11 } };
        publish(sb, 10, b120, 2, 2);
        assert_eq!(phase(Fps120, 2), b120.phase);
        let rejected = NativePerfFeedback { phase: Rejected, ..b120 };
        publish(sb, 10, rejected, 3, 3);
        publish(sb, 10, b120, 2, 4);
        assert_eq!(phase(Fps120, 4), Rejected);
        assert_eq!(selection(&store, b.app).selected, Fps120);

        edit(&mut store, b.app, None, Some(true), Off);
        assert_eq!(selection(&store, b.app).resume, Fps120);
        assert_eq!(select(&store, b, 11), Off);
        publish(sb, 10, b120, 2, 5);
        assert_eq!(phase(Off, 5), Unavailable);
        let release = NativePerfFeedback { ticket: w18_ticket(b, sb.output_generation, 3),
            desired: Off, phase: Restored };
        publish(sb, 11, release, 6, 6);
        assert_eq!(phase(Off, 6), Restored);

        assert_eq!(select(&store, a2, 12), Fps24);
        publish(sb, 11, release, 6, 7);
        publish(sa2, 12, a24, 0, 7);
        assert_eq!(phase(Fps24, 7), Unavailable);
        let a24_new = NativePerfFeedback { ticket: w18_ticket(a2, sa2.output_generation, 4),
            phase: Applied { sequence: 12 }, ..a24 };
        publish(sa2, 12, a24_new, 8, 8);
        assert_eq!(phase(Fps24, 8), a24_new.phase);
        assert_eq!(phase(Fps24, 8 + NATIVE_RENDER_FRESH.as_millis() as u64), Unavailable);
        assert_eq!(store.active_profile(None).fps_limit, Fps60);
        assert_eq!(selection(&store, a.app).selected, Fps24);
        assert_eq!(selection(&store, b.app).selected, Off);
        edit(&mut store, b.app, None, Some(false), Fps120);
        assert_eq!(selection(&store, a.app).selected, Fps24);
        assert_eq!(store.active_profile(None).fps_limit, Fps60);
    }


    #[test]
    fn m54j_equal_caps_do_not_share_contact_or_readback_while_basic_view_is_open() {
        use FpsLimit::{Fps60, Fps90, Off};
        use LaunchFrameLimitSource::NoKnownProcessRequest;
        use NativePerfPhase::{Applied, Restored, Unavailable};

        let ctx = egui::Context::default();
        let (a, scope_a) = w35_frame_limit_scope();
        let b = NativePerfContext {
            app: a.app + 1,
            playing_revision: a.playing_revision + 1,
            ..a
        };
        let scope_b = crate::overlay::ManagedRenderScope {
            app_id: b.app,
            playing_revision: b.playing_revision,
            output_generation: scope_a.output_generation + 1,
            peer_pid: scope_a.peer_pid + 1,
            ..scope_a
        };
        let mut store = ProfileStore::default();
        assert!(store.update_active(None, |p| p.fps_limit = Fps90));
        for app in [a.app, b.app] {
            assert!(store.set_per_game_enabled(app, true));
            assert!(store.update_active(Some(app), |p| p.fps_limit = Fps60));
        }
        let limits = finite_fps_limits();
        let selection = |s: &ProfileStore, app| FpsSelection::new(
            s.active_profile(Some(app)).fps_limit, s.remembered_fps(Some(app)), &limits,
        ).unwrap();
        let now = Instant::now();
        let select = |s: &ProfileStore, owner: NativePerfContext| select_native_perf_scoped(
            &ctx, Some(owner), Some(77), Some(s.launch_profile(Some(owner.app), None)),
        );
        let source = Some(NoKnownProcessRequest);
        let publish = |scope, ticket, time| publish_native_frame_limit_with(
            &ctx, scope, 77, Some(9), Some((ticket, now + Duration::from_millis(time))),
            now + Duration::from_millis(time), || source,
        );
        let phase = |target, after| native_perf_state(&ctx)
            .frame_limit_at(target, now + Duration::from_millis(after)).1;
        let stamp = |frame, owner: NativePerfContext, store: &ProfileStore| FpsToggleStamp {
            frame,
            owner: egui::Id::unique((owner.owner, owner.app, owner.playing_revision)),
            selection: selection(store, owner.app),
        };
        let mut contact = FpsToggleHistory::default();
        begin_native_perf_drawer(&ctx, 9);
        select(&store, a);
        let a60 = NativePerfFeedback { ticket: w18_ticket(a, scope_a.output_generation, 1),
            desired: Fps60, phase: Applied { sequence: 10 } };
        publish(scope_a, a60, 0);
        assert_eq!(phase(Fps60, 0), a60.phase);
        assert_eq!(selection(&store, a.app), selection(&store, b.app));

        assert!(!contact.observe(stamp(1, a, &store), true, false, false, false));
        assert!(contact.observe(stamp(2, a, &store), true, true, false, true));
        assert!(!contact.observe(stamp(3, b, &store), true, false, true, false),
            "identically selected cap does not move a toggle contact to another game");

        // Basic does not draw the advanced toggle/rail; selection publication
        // still follows the real running app even while both rows are hidden.
        select(&store, b);
        assert_eq!(phase(Fps60, 1), Unavailable, "same cap is not renderer identity");
        publish(scope_a, a60, 2);
        assert_eq!(phase(Fps60, 2), Unavailable);
        let b60 = NativePerfFeedback { ticket: w18_ticket(b, scope_b.output_generation, 2),
            desired: Fps60, phase: Applied { sequence: 11 } };
        publish(scope_b, b60, 3);
        assert_eq!(phase(Fps60, 3), b60.phase);
        assert!(!contact.observe(stamp(5, b, &store), true, false, false, false),
            "first returning Advanced paint does not reuse the pre-Basic registration");
        assert!(contact.observe(stamp(6, b, &store), true, true, false, true));
        assert!(contact.observe(stamp(7, b, &store), true, false, true, false));
        let painted = selection(&store, b.app);
        let off = painted.edit(None, Some(true), &limits).unwrap();
        assert!(store.update_active(Some(b.app), |p| p.fps_limit = off));
        assert_eq!(painted.receipt_target(Some(selection(&store, b.app))), None);
        assert_eq!(store.remembered_fps(Some(b.app)), Some(Fps60));
        select(&store, b);
        publish(scope_b, b60, 4);
        assert_eq!(phase(Off, 4), Unavailable);
        let release = NativePerfFeedback { ticket: w18_ticket(b, scope_b.output_generation, 3),
            desired: Off, phase: Restored };
        publish(scope_b, release, 5);
        assert_eq!(phase(Off, 5), Restored);
        let remembered = selection(&store, b.app).edit(None, Some(false), &limits).unwrap();
        assert_eq!(remembered, Fps60);
        assert!(store.update_active(Some(b.app), |p| p.fps_limit = remembered));
        select(&store, b);
        assert_eq!(phase(Fps60, 6), Unavailable, "disabling and restoring the same cap needs a new receipt");
        publish(scope_b, b60, 7);
        assert_eq!(phase(Fps60, 7), Unavailable);
        let b60_new = NativePerfFeedback { ticket: w18_ticket(b, scope_b.output_generation, 4),
            phase: Applied { sequence: 12 }, ..b60 };
        publish(scope_b, b60_new, 8);
        assert_eq!(phase(Fps60, 8), b60_new.phase);
        assert_eq!(store.active_profile(None).fps_limit, Fps90);
        assert_eq!(store.active_profile(Some(a.app)).fps_limit, Fps60);
    }

    #[test]
    fn w35_static_cap_60_stays_at_spawn_for_24_120_and_off() {
        use LaunchFrameLimitSource::AuroraStaticRequest;
        use super::super::perf_status::frame_limit_caption;
        let (context, scope) = w35_frame_limit_scope();
        let ui = egui::Context::default();
        let now = Instant::now();
        let source = Some(AuroraStaticRequest { fps: 60 });
        let launch = t!("Frame limit requested at launch: {fps} FPS", fps = 60);
        let mut store = ProfileStore::default();
        store.set_per_game_enabled(scope.app_id, true);
        for (i, desired) in [FpsLimit::Fps60, FpsLimit::Fps24, FpsLimit::Fps120, FpsLimit::Off]
            .into_iter().enumerate()
        {
            store.update_active(Some(scope.app_id), |p| p.fps_limit = desired);
            select_native_perf_scoped(&ui, Some(context), Some(77),
                Some(store.active_profile(Some(scope.app_id)).clone()));
            publish_native_frame_limit_with(&ui, scope, 77, None, None, now, ||
                if i == 0 { source } else { panic!("immutable same-scope spawn was queried again") });
            let (resolved, phase, _) = native_perf_state(&ui).frame_limit_at(desired, now);
            assert_eq!((resolved, phase), (source, NativePerfPhase::Unavailable));
            let expected = if i == 0 { launch.clone() } else {
                format!("{launch} · {}", t!("Restart the game to change the launch frame limit"))
            };
            assert_eq!(frame_limit_caption(desired, resolved, phase), expected);
            assert_eq!(store.active_profile(None).fps_limit, FpsLimit::Off);
        }
    }

    #[test]
    fn w52_failed_cap_cannot_be_revived_by_an_old_ack_or_a_disable_toggle() {
        use LaunchFrameLimitSource::NoKnownProcessRequest;
        use NativePerfPhase::{Applied, Rejected, Restored, Unavailable};
        let (context, scope) = w35_frame_limit_scope();
        let ui = egui::Context::default();
        begin_native_perf_drawer(&ui, 3);
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let select = |fps_limit| select_native_perf_scoped(&ui, Some(context), Some(12),
            Some(PerformanceProfile { fps_limit, ..Default::default() }));
        let send = |feedback, observed, now| publish_native_frame_limit_with(
            &ui, scope, 12, Some(3), Some((feedback, observed)), now, || Some(NoKnownProcessRequest));
        let view = |cap, n| native_perf_state(&ui).frame_limit_at(cap, at(n)).1;
        let cap = FpsLimit::Fps120;
        let applied = NativePerfFeedback { ticket: w18_ticket(context, scope.output_generation, 1),
            desired: cap, phase: Applied { sequence: 7 } };
        select(cap);
        send(applied, at(0), at(0));
        assert_eq!(view(cap, 0), applied.phase);
        send(NativePerfFeedback { phase: Rejected, ..applied }, at(1), at(1));
        assert_eq!(view(cap, 1), Rejected);
        send(applied, at(0), at(2));
        assert_eq!(view(cap, 2), Rejected);

        select(FpsLimit::Off);
        send(applied, at(0), at(3));
        assert_eq!(view(FpsLimit::Off, 3), Unavailable);
        let released = NativePerfFeedback { ticket: w18_ticket(context, scope.output_generation, 2),
            desired: FpsLimit::Off, phase: Restored };
        send(released, at(4), at(4));
        assert_eq!(view(FpsLimit::Off, 4), Restored);
        select(cap);
        send(applied, at(0), at(5));
        assert_eq!(view(cap, 5), Unavailable);
        let fresh = NativePerfFeedback { ticket: w18_ticket(context, scope.output_generation, 3),
            phase: Applied { sequence: 8 }, ..applied };
        send(fresh, at(6), at(6));
        assert_eq!(view(cap, 6), fresh.phase);
    }

    #[test]
    fn w52_fps_readback_cannot_predate_the_new_launch_publication() {
        use LaunchFrameLimitSource::NoKnownProcessRequest;
        use NativePerfPhase::{Applied, Unavailable};
        let (context, scope) = w35_frame_limit_scope();
        let ctx = egui::Context::default();
        let start = Instant::now();
        let published = start + Duration::from_millis(16);
        let fps_limit = FpsLimit::Fps24;
        begin_native_perf_drawer(&ctx, 3);
        select_native_perf_scoped(&ctx, Some(context), Some(12),
            Some(PerformanceProfile { fps_limit, ..Default::default() }));
        let feedback = NativePerfFeedback {
            ticket: w18_ticket(context, scope.output_generation, 1),
            desired: fps_limit,
            phase: Applied { sequence: 5 },
        };
        publish_native_frame_limit_with(&ctx, scope, 12, Some(3), Some((feedback, published)),
            published, || Some(NoKnownProcessRequest));
        let ui = native_perf_state(&ctx);
        assert_eq!(ui.frame_limit_at(fps_limit, start), (None, Unavailable, None));
        assert_eq!(ui.frame_limit_at(fps_limit, published).1, feedback.phase);
        assert_eq!(ui.frame_limit_at(fps_limit, published + NATIVE_RENDER_FRESH), (None, Unavailable, None));
    }

    #[test]
    fn w35_fps_native_24_120_release_require_current_fresh_chain_receipts() {
        use LaunchFrameLimitSource::NoKnownProcessRequest;
        use NativePerfPhase::{Applied, Restored, Unavailable};
        let (context, scope) = w35_frame_limit_scope();
        let ui = egui::Context::default();
        begin_native_perf_drawer(&ui, 9);
        let now = Instant::now();
        let source = Some(NoKnownProcessRequest);
        let select = |fps_limit| select_native_perf_scoped(&ui, Some(context), Some(77),
            Some(PerformanceProfile { fps_limit, ..Default::default() }));
        let publish = |pacing, at| publish_native_frame_limit_with(&ui, scope, 77, Some(9), pacing, at, || source);
        let read = |target, at| native_perf_state(&ui).frame_limit_at(target, at).1;
        let pacing = |desired, request, resource, phase| {
            let mut ticket = w18_ticket(context, scope.output_generation, request);
            ticket.resource_generation = resource;
            NativePerfFeedback { ticket, desired, phase }
        };

        select(FpsLimit::Fps24);
        let p24 = pacing(FpsLimit::Fps24, 1, 2, Applied { sequence: 10 });
        // A future timestamp cannot prove a current renderer acknowledgement.
        publish(Some((p24, now + Duration::from_secs(1))), now);
        assert_eq!(read(FpsLimit::Fps24, now), Unavailable);
        publish(Some((p24, now)), now);
        assert_eq!(read(FpsLimit::Fps24, now), p24.phase);
        select(FpsLimit::Fps120);
        publish(Some((p24, now)), now);
        assert_eq!(read(FpsLimit::Fps120, now), Unavailable);
        let p120 = pacing(FpsLimit::Fps120, 2, 3, Applied { sequence: 12 });
        publish(Some((p120, now)), now);
        let stale_chain = pacing(FpsLimit::Fps120, 99, 2, Applied { sequence: 99 });
        publish(Some((stale_chain, now)), now);
        assert_eq!(read(FpsLimit::Fps120, now), p120.phase);
        select(FpsLimit::Off);
        publish(None, now);
        assert_eq!(read(FpsLimit::Off, now), Unavailable);
        let mut released = pacing(FpsLimit::Off, 3, 3, Restored);
        let right = released;
        released.ticket.output_generation += 1;
        publish(Some((released, now)), now);
        assert_eq!(read(FpsLimit::Off, now), Unavailable);
        publish(Some((right, now)), now);
        assert_eq!(read(FpsLimit::Off, now), Restored);
        assert_eq!(super::super::perf_status::frame_limit_caption(FpsLimit::Off, source, Restored),
            format!("{} · {}", t!("FPS limit"), t!("In-game frame pacing released")));
        let later = now + NATIVE_RENDER_FRESH / 2;
        publish(Some((right, later)), later);
        assert_eq!(read(FpsLimit::Off, now + NATIVE_RENDER_FRESH), Unavailable);
        retire_native_perf_drawer(&ui, context, 9);
        assert_eq!(native_perf_state(&ui).frame_limit_at(FpsLimit::Off, later), (None, Unavailable, None));
    }

    #[test]
    fn m26h_native_fps_same_cap_requires_current_output_and_reopened_visit_receipts() {
        use LaunchFrameLimitSource::NoKnownProcessRequest;
        use NativePerfPhase::{Applied, Restored, Unavailable};
        let (context, old) = w35_frame_limit_scope();
        let new = crate::overlay::ManagedRenderScope { output_generation: old.output_generation + 1, ..old };
        let ui = egui::Context::default();
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let selected = |cap| PerformanceProfile { fps_limit: cap, ..Default::default() };
        let source = Some(NoKnownProcessRequest);
        let cap = FpsLimit::Fps60;
        let send = |scope, visit, feedback, ms| publish_native_frame_limit_with(
            &ui, scope, 77, Some(visit), feedback, at(ms), || source);
        let state = |target, ms| native_perf_state(&ui).frame_limit_at(target, at(ms)).1;
        let receipt = |generation, request, desired, phase| NativePerfFeedback {
            ticket: w18_ticket(context, generation, request), desired, phase,
        };

        begin_native_perf_drawer(&ui, 9);
        select_native_perf_scoped(&ui, Some(context), Some(77), Some(selected(cap)));
        let applied_old = receipt(old.output_generation, 1, cap, Applied { sequence: 4 });
        send(old, 9, Some((applied_old, at(1))), 1);
        assert_eq!(state(cap, 1), applied_old.phase);

        // The unchanged 60 cap must not make the old output rendering lease
        // prove anything on a separately confirmed new output generation.
        send(new, 9, Some((applied_old, at(1))), 2);
        assert_eq!(state(cap, 2), Unavailable);
        let applied_new = receipt(new.output_generation, 2, cap, Applied { sequence: 5 });
        send(new, 9, Some((applied_new, at(3))), 3);
        assert_eq!(state(cap, 3), applied_new.phase);

        select_native_perf_scoped(&ui, Some(context), Some(77), Some(selected(FpsLimit::Off)));
        send(new, 9, Some((applied_new, at(3))), 4);
        assert_eq!(state(FpsLimit::Off, 4), Unavailable);
        let released = receipt(new.output_generation, 3, FpsLimit::Off, Restored);
        send(new, 9, Some((released, at(5))), 5);
        assert_eq!(state(FpsLimit::Off, 5), Restored);

        retire_native_perf_drawer(&ui, context, 9);
        begin_native_perf_drawer(&ui, 10);
        select_native_perf_scoped(&ui, Some(context), Some(77), Some(selected(cap)));
        send(new, 9, Some((applied_new, at(3))), 6);
        assert_eq!(state(cap, 6), Unavailable);
        let reopened = receipt(new.output_generation, 4, cap, Applied { sequence: 6 });
        send(new, 10, Some((reopened, at(7))), 7);
        assert_eq!(state(cap, 7), reopened.phase);
    }

    #[test]
    fn w35_fps_rejects_previous_view_account_launch_peer_and_birth() {
        use LaunchFrameLimitSource::{AuroraStaticRequest, ExternalRequest};
        use NativePerfPhase::{Applied, Unavailable};
        let (context, scope) = w35_frame_limit_scope();
        let ui = egui::Context::default();
        let now = Instant::now();
        let fps_limit = FpsLimit::Fps60;
        let profile = PerformanceProfile { fps_limit, ..Default::default() };
        begin_native_perf_drawer(&ui, 9);
        select_native_perf_scoped(&ui, Some(context), Some(77), Some(profile));
        publish_native_frame_limit_with(&ui, scope, 77, Some(9), None, now,
            || Some(AuroraStaticRequest { fps: 60 }));
        for (orig, login, visit) in [
            (crate::overlay::ManagedRenderScope { owner: scope.owner + 1, ..scope }, 77, 9),
            (crate::overlay::ManagedRenderScope { app_id: scope.app_id + 1, ..scope }, 77, 9),
            (crate::overlay::ManagedRenderScope { playing_revision: scope.playing_revision + 1, ..scope }, 77, 9),
            (scope, 78, 9), (scope, 77, 10),
        ] {
            publish_native_frame_limit_with(&ui, orig, login, Some(visit), None, now,
                || panic!("foreign view was queried"));
        }
        let mut previous = scope;
        for new in [
            crate::overlay::ManagedRenderScope { peer_pid: scope.peer_pid + 1, ..scope },
            crate::overlay::ManagedRenderScope { peer_pid: scope.peer_pid + 1, peer_start_ticks: scope.peer_start_ticks + 1, ..scope },
            crate::overlay::ManagedRenderScope { peer_pid: scope.peer_pid + 1, peer_start_ticks: scope.peer_start_ticks + 1,
                output_generation: scope.output_generation + 1, ..scope },
        ] {
            let wrong_output = (previous.output_generation != new.output_generation).then(|| {
                let feedback = NativePerfFeedback { ticket: w18_ticket(context, previous.output_generation, 1),
                    desired: fps_limit, phase: Applied { sequence: 5 } };
                (feedback, now)
            });
            // A new same-episode foreground requires a fresh source query.
            // The bridge supplies no report from the former pid/birth.
            publish_native_frame_limit_with(&ui, new, 77, Some(9), wrong_output, now, || None);
            let (source, phase, _) = native_perf_state(&ui).frame_limit_at(fps_limit, now);
            assert_eq!((source, phase), (None, Unavailable));
            assert_eq!(super::super::perf_status::frame_limit_caption(fps_limit, source, phase),
                format!("{} · {}", t!("FPS limit"), t!("Readback unavailable")));
            previous = new;
        }
        let (output, phase, _) = native_perf_state(&ui)
            .frame_limit_at(fps_limit, now + NATIVE_RENDER_FRESH);
        assert_eq!((output, phase), (None, Unavailable));
        assert_eq!(super::super::perf_status::frame_limit_caption(fps_limit, Some(ExternalRequest), Applied { sequence: 5 }),
            format!("{} · {}", t!("FPS limit"), t!("Managed by another renderer or launch option")));
        select_native_perf_scoped(&ui, Some(context), Some(78), Some(profile));
        assert_eq!(native_perf_state(&ui).frame_limit_at(fps_limit, now), (None, Unavailable, None));
        begin_native_perf_drawer(&ui, 10);
        assert_eq!(native_perf_state(&ui).frame_limit_at(fps_limit, now), (None, Unavailable, None));
    }

    #[test]
    fn w29_scaling_retry_offer_is_exact_scope_ready_attempt_and_explicit_once() {
        use NativePerfPhase::*;
        let ui = egui::Context::default();
        let context = NativePerfContext { owner: 1, app: 3, playing_revision: 4 };
        let profile = PerformanceProfile { scaling_mode: ScalingMode::Fit, ..Default::default() };
        let visit = Some(11);
        begin_native_perf_drawer(&ui, 11);
        select_native_perf_scoped(&ui, Some(context), Some(2), Some(profile));
        let attempt = w18_ticket(context, 1, 1);
        let ready = NativePerfTicket { connection_generation: 2, output_generation: 3,
            resource_generation: 4, request_id: 0, ..attempt };
        let offer = NativeScaleRetry { ready, attempt, desired: ScalingMode::Fit };
        let failed = NativePerfFeedback { ticket: attempt, desired: ScalingMode::Fit, phase: Rejected };
        let view = NativeScalingView { retry: Some(offer), previous_success: Some(ScalingMode::Auto), ..Default::default() };
        assert!(publish_native_scaling_view(&ui, context, 2, visit, ScalingMode::Fit, Some(failed), view));
        assert_eq!(native_perf_state(&ui).scaling.view(ScalingMode::Fit), (true, Rejected));
        assert_eq!(native_perf_state(&ui).scaling_view.previous_success, Some(ScalingMode::Auto));
        assert!(!take_native_scaling_retry(&ui, context, 2, visit, Some(offer)));
        assert!(!queue_native_scaling_retry(&ui, context, 3, visit, offer));
        assert!(!queue_native_scaling_retry(&ui, context, 2, Some(12), offer));
        assert!(queue_native_scaling_retry(&ui, context, 2, visit, offer));
        assert!(!queue_native_scaling_retry(&ui, context, 2, visit, offer));
        let newer = NativeScaleRetry { ready: NativePerfTicket { output_generation: 5, ..ready }, ..offer };
        assert!(!take_native_scaling_retry(&ui, context, 2, visit, Some(newer)));
        assert!(queue_native_scaling_retry(&ui, context, 2, visit, offer));
        assert!(take_native_scaling_retry(&ui, context, 2, visit, Some(offer)));
        assert!(!take_native_scaling_retry(&ui, context, 2, visit, Some(offer)));
        assert!(queue_native_scaling_retry(&ui, context, 2, visit, offer));
        assert!(publish_native_scaling_view(&ui, context, 2, visit, ScalingMode::Fit, Some(failed),
            NativeScalingView { retry: Some(newer), ..view }));
        assert!(!take_native_scaling_retry(&ui, context, 2, visit, Some(newer)));
        let successful = NativePerfFeedback { ticket: NativePerfTicket { request_id: 2, ..ready },
            phase: Applied { sequence: 8 }, ..failed };
        assert!(publish_native_scaling_view(&ui, context, 2, visit, ScalingMode::Fit, Some(successful),
            NativeScalingView { previous_success: Some(ScalingMode::Fit), ..Default::default() }));
        assert_eq!(native_perf_state(&ui).scaling.view(ScalingMode::Fit), (true, Applied { sequence: 8 }));
        assert!(!publish_native_scaling_view(&ui, context, 2, visit, ScalingMode::Fit, Some(failed), view));
        select_native_perf_scoped(&ui, Some(context), Some(3), Some(profile));
        assert!(!publish_native_scaling_view(&ui, context, 2, visit, ScalingMode::Fit, Some(failed), view));
        assert!(!queue_native_scaling_retry(&ui, context, 2, visit, offer));
        begin_native_perf_drawer(&ui, 12);
        select_native_perf_scoped(&ui, Some(context), Some(3), Some(profile));
        assert!(native_perf_state(&ui).scaling_view.retry.is_none());
        assert!(!queue_native_scaling_retry(&ui, context, 3, Some(12), offer));
    }

    #[test]
    fn w18_native_publishers_isolate_scope_selection_and_feature_evidence() {
        use NativePerfPhase::*;
        let ui = egui::Context::default();
        let scope = NativePerfContext { owner: 51, app: 71, playing_revision: 6 };
        let first = PerformanceProfile { half_rate_shading: true, scaling_mode: ScalingMode::Fit,
            fps_limit: FpsLimit::Fps40, ..Default::default() };
        select_native_perf(&ui, Some(scope), Some(first));
        let mut shading = NativePerfFeedback { ticket: w18_ticket(scope, 1, 8), desired: true, phase: Pending };
        assert!(publish_native_half_rate(&ui, scope, Some(shading)));
        assert_eq!(native_perf_state(&ui).half_rate.view(true), (false, Pending));
        assert_eq!(native_perf_state(&ui).scaling.view(ScalingMode::Fit), (false, Unavailable));
        shading.phase = Partial { sequence: 16 };
        assert!(publish_native_half_rate(&ui, scope, Some(shading)));
        assert_eq!(native_perf_state(&ui).half_rate.view(true), (true, Partial { sequence: 16 }));
        shading.phase = Pending;
        assert!(!publish_native_half_rate(&ui, scope, Some(shading)));
        shading.phase = Applied { sequence: 15 };
        assert!(!publish_native_half_rate(&ui, scope, Some(shading)));
        shading.phase = Applied { sequence: 17 };
        assert!(publish_native_half_rate(&ui, scope, Some(shading)));
        assert_eq!(native_perf_state(&ui).frame_pacing.view(FpsLimit::Fps40), (false, Unavailable));
        let mut pacing = NativePerfFeedback { ticket: w18_ticket(scope, 1, 1), desired: FpsLimit::Fps40,
            phase: Pending };
        assert!(publish_native_frame_pacing(&ui, scope, Some(pacing)));
        pacing.phase = Applied { sequence: 0 };
        assert!(!publish_native_frame_pacing(&ui, scope, Some(pacing)));
        pacing.phase = Applied { sequence: 18 };
        assert!(publish_native_frame_pacing(&ui, scope, Some(pacing)));
        assert_eq!(native_perf_state(&ui).frame_pacing.view(FpsLimit::Fps40), (true, Applied { sequence: 18 }));
        let mut scaling = NativePerfFeedback {
            ticket: w18_ticket(scope, 1, 3), desired: ScalingMode::Fit, phase: Ready,
        };
        assert!(publish_native_scaling(&ui, scope, Some(scaling)));
        assert_eq!(native_perf_state(&ui).half_rate.view(true), (true, Applied { sequence: 17 }));

        // A->B->A UI edits cannot acknowledge A using an old request.
        let changed = PerformanceProfile { scaling_mode: ScalingMode::Fill, ..first };
        select_native_perf(&ui, Some(scope), Some(changed));
        assert_eq!(native_perf_state(&ui).scaling.view(ScalingMode::Fill), (true, Selected));
        select_native_perf(&ui, Some(scope), Some(first));
        scaling.phase = Applied { sequence: 29 };
        assert!(!publish_native_scaling(&ui, scope, Some(scaling)));
        scaling.ticket.request_id += 1;
        assert!(publish_native_scaling(&ui, scope, Some(scaling)));
        assert_eq!(native_perf_selection(&ui, scope), Some(first));
        let relaunch = NativePerfContext { playing_revision: 7, ..scope };
        assert!(native_perf_selection(&ui, relaunch).is_none());
        select_native_perf(&ui, Some(relaunch), Some(first));
        assert!(!publish_native_scaling(&ui, scope, Some(scaling)));
        assert_eq!(native_perf_state(&ui).half_rate.view(true), (false, Unavailable));

        select_native_perf(&ui, None, None);
        assert!(native_perf_selection(&ui, relaunch).is_none());
        assert!(!publish_native_scaling(&ui, scope, Some(scaling)));
    }

    #[test]
    fn w18_native_hotplug_delegation_rejection_and_restore_reject_stale_tickets() {
        use NativePerfPhase::*;
        let scope = NativePerfContext { owner: 51, app: 71, playing_revision: 6 };
        let mut lane = NativePerfLane::<ScalingMode>::default();
        let mut ticket = NativePerfFeedback {
            ticket: w18_ticket(scope, 1, 100), desired: ScalingMode::Fit, phase: Pending,
        };
        assert!(lane.publish(scope, ScalingMode::Fit, Some(ticket)));
        let mut previous = ticket;
        // Fresh output/chain starts a new generation, even if request IDs start over.
        ticket.ticket = w18_ticket(scope, 2, 2);
        ticket.phase = Rejected;
        assert!(lane.publish(scope, ScalingMode::Fit, Some(ticket)));
        assert_eq!(lane.view(ScalingMode::Fit), (true, Rejected));
        previous.phase = Applied { sequence: 4 };
        assert!(!lane.publish(scope, ScalingMode::Fit, Some(previous)));
        ticket.ticket.request_id += 1;
        ticket.phase = Applied { sequence: 1 };
        assert!(lane.publish(scope, ScalingMode::Fit, Some(ticket)));
        ticket.phase = Delegated;
        assert!(lane.publish(scope, ScalingMode::Fit, Some(ticket)));
        assert_eq!(lane.view(ScalingMode::Fit), (false, Delegated));
        ticket.phase = Applied { sequence: 2 };
        assert!(!lane.publish(scope, ScalingMode::Fit, Some(ticket)));
        ticket.ticket.request_id += 1;
        ticket.phase = Restored;
        assert!(lane.publish(scope, ScalingMode::Fit, Some(ticket)));
        assert_eq!(lane.view(ScalingMode::Fit), (true, Restored));
        assert!(lane.publish(scope, ScalingMode::Fit, None));
        assert_eq!(lane.view(ScalingMode::Fit), (false, Unavailable));
        assert!(!lane.publish(scope, ScalingMode::Fit, Some(ticket)));
        ticket.ticket.request_id = 0;
        ticket.ticket.output_generation += 1;
        ticket.phase = Applied { sequence: 3 };
        assert!(!lane.publish(scope, ScalingMode::Fit, Some(ticket)));
    }

    #[test]
    fn w52_half_rate_reason_is_advisory_and_retires_with_view_or_ticket() {
        use client::ingame::wire::HalfRateReason::*;
        let ctx = egui::Context::default();
        let scope = NativePerfContext { owner: 51, app: 71, playing_revision: 6 };
        let profile = PerformanceProfile { half_rate_shading: true, ..Default::default() };
        let at = Instant::now();
        select_native_perf_scoped(&ctx, Some(scope), Some(8), Some(profile));
        let feedback = NativePerfFeedback { ticket: w18_ticket(scope, 2, 9),
            desired: true, phase: NativePerfPhase::Pending };
        assert!(publish_native_half_rate_observation_at(&ctx, scope, Some((feedback, at)),
            Some((WaitingForDraw, at))));
        assert_eq!(native_perf_state(&ctx).half_rate_reason_at(true, at + NATIVE_RENDER_FRESH/2), Some(WaitingForDraw));
        assert_eq!(native_perf_state(&ctx).half_rate_view_at(true, at + NATIVE_RENDER_FRESH/2).0, None);
        assert_eq!(native_perf_state(&ctx).half_rate_reason_at(true, at + NATIVE_RENDER_FRESH), None);
        assert_eq!(native_perf_state(&ctx).half_rate_reason_at(false, at + NATIVE_RENDER_FRESH/2), None);
        select_native_perf_scoped(&ctx, Some(scope), Some(9), Some(profile));
        assert_eq!(native_perf_state(&ctx).half_rate_reason_at(true, at + NATIVE_RENDER_FRESH/2), None);
    }

    #[test]
    fn w20_drawer_late_replay_uses_original_ticket_and_independent_proof_clock() {
        use NativePerfPhase::*;
        let root = egui::Context::default();
        let panel = egui::Context::default();
        let scope = NativePerfContext { owner: 51, app: 71, playing_revision: 6 };
        let login = Some(8);
        let off = PerformanceProfile { half_rate_shading: false, fps_limit: FpsLimit::Off, ..Default::default() };
        let active = PerformanceProfile { half_rate_shading: true, fps_limit: FpsLimit::Fps60, ..off };
        select_native_perf_scoped(&root, Some(scope), login, Some(off));
        let now = Instant::now();
        let original = now - Duration::from_millis(200);
        let shade_ready = NativePerfFeedback {
            ticket: w18_ticket(scope, 2, 5), desired: false, phase: Ready,
        };
        let pace_ready = NativePerfFeedback {
            ticket: w18_ticket(scope, 2, 6), desired: FpsLimit::Off, phase: Ready,
        };
        assert!(publish_native_half_rate_at(&root, scope, Some((shade_ready, original))));
        assert!(publish_native_frame_pacing_at(&root, scope, Some((pace_ready, original))));
        assert_eq!(native_perf_state(&root).half_rate.view(false), (true, Ready));
        assert_eq!(native_perf_state(&root).frame_pacing.view(FpsLimit::Off), (true, Ready));
        let shade = NativePerfFeedback {
            ticket: w18_ticket(scope, 2, 9), desired: true, phase: Partial { sequence: 41 },
        };
        let pace = NativePerfFeedback {
            ticket: w18_ticket(scope, 2, 10), desired: FpsLimit::Fps60, phase: Applied { sequence: 42 },
        };
        assert!(!publish_native_half_rate_at(&root, scope, Some((shade, original))));
        begin_native_perf_drawer(&panel, 140);
        assert!(!publish_native_half_rate_at(&panel, scope, Some((shade, original))));
        select_native_perf_scoped(&panel, Some(scope), login, Some(active));
        assert!(native_perf_selection_for_login(&panel, scope, Some(9), Some(140)).is_none());
        assert!(publish_native_half_rate_at(&panel, scope, Some((shade, original))));
        assert_eq!(native_perf_state(&panel).frame_pacing.view(FpsLimit::Fps60), (false, Unavailable));
        assert!(publish_native_frame_pacing_at(&panel, scope, Some((pace, now))));
        assert!(publish_native_half_rate_at(&panel, scope, Some((shade, now))));
        let state = native_perf_state(&panel);
        assert_eq!(state.half_rate.proof_observed_at, Some(original));
        assert_eq!(state.half_rate.view_at(true, original + NATIVE_RENDER_FRESH), (false, Unavailable));
        assert_eq!(state.frame_pacing.view_at(FpsLimit::Fps60, original + NATIVE_RENDER_FRESH),
            (true, Applied { sequence: 42 }));

        // An FPS-only A -> B -> A edit retires its old ticket, not shading.
        let fps_changed = PerformanceProfile { fps_limit: FpsLimit::Fps24, ..active };
        select_native_perf_scoped(&panel, Some(scope), login, Some(fps_changed));
        select_native_perf_scoped(&panel, Some(scope), login, Some(active));
        assert!(!publish_native_frame_pacing_at(&panel, scope, Some((pace, now))));
        assert_eq!(native_perf_state(&panel).half_rate.view(true), (true, Partial { sequence: 41 }));

        begin_native_perf_drawer(&panel, 141);
        select_native_perf_scoped(&panel, Some(scope), login, Some(active));
        assert!(publish_native_half_rate_at(&panel, scope, Some((shade, original))));
        retire_native_perf_drawer(&panel, scope, 140);
        assert_eq!(native_perf_state(&panel).half_rate.proof_observed_at, Some(original));
        let newer = NativePerfFeedback { phase: Partial { sequence: 43 }, ..shade };
        assert!(publish_native_half_rate_at(&panel, scope, Some((newer, now))));
        assert!(!publish_native_half_rate_at(&panel, scope, Some((shade, original))));
        begin_native_perf_drawer(&panel, 142);
        select_native_perf_scoped(&panel, Some(scope), login, Some(active));
        assert!(!publish_native_half_rate_at(&panel, scope, Some((shade, now - NATIVE_RENDER_FRESH))));
        assert_eq!(native_perf_state(&panel).half_rate.view(true), (false, Unavailable));
    }

    #[test]
    fn uiw07_launcher_hud_transaction_and_stale_writer_guard() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LAUNCHER_HUD_FILE);
        assert!(!read_launcher_hud(&path).unwrap());
        assert!(update_launcher_hud(&path, false, true).unwrap());
        assert!(read_launcher_hud(&path).unwrap());
        let before = std::fs::read(&path).unwrap();
        assert!(update_launcher_hud(&path, false, false).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!update_launcher_hud(&path, true, false).unwrap());
        assert!(!read_launcher_hud(&path).unwrap());
        std::fs::write(&path, b"{invalid").unwrap();
        assert!(read_launcher_hud(&path).is_err());
        assert!(update_launcher_hud(&path, false, true).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{invalid");
    }

    #[test]
    fn uiw07_launcher_hud_preference_is_small_strict_and_independent() {
        let j = serde_json::to_string(&LauncherHudFile::new(true)).unwrap();
        assert_eq!(serde_json::from_str::<LauncherHudFile>(&j).unwrap(), LauncherHudFile::new(true));
        assert!(serde_json::from_str::<LauncherHudFile>(r#"{"version":1,"enabled":true,"overlay_level":4}"#).is_err());
        assert!(serde_json::from_str::<LauncherHudFile>(r#"{"version":1}"#).is_err());
        assert!(serde_json::from_str::<LauncherHudFile>(r#"{"version":1,"enabled":4}"#).is_err());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShortcutHudStatus { OffPreference, NotCurrent, AwaitingPresentation, Presented }

fn shortcut_hud_status(level: PerfOverlayLevel, observed: super::super::ShortcutHudObservation) -> ShortcutHudStatus {
    use crate::overlay::ManagedGameHudPath;
    if !level.is_visible() { return ShortcutHudStatus::OffPreference; }
    let Some(key) = observed.key.filter(|key| key.valid()) else {
        return ShortcutHudStatus::NotCurrent;
    };
    if observed.receipt.is_some_and(|(received, receipt)| received == key
        && receipt.path == ManagedGameHudPath::NativeLayer && receipt.effective_level == level
        && receipt.presented_sequence.is_some_and(|seq| seq != 0))
    {
        ShortcutHudStatus::Presented
    } else {
        ShortcutHudStatus::AwaitingPresentation
    }
}

fn publish_hud(rows: &mut DrawerRows<'_>, overlay: OverlayLevel,
    shortcut: Option<super::super::ShortcutHudObservation>) {
    let hud_level = PerfOverlayLevel::from_profile_level(overlay);
    // Legacy diagnostics read the requested level only. The separate
    // shortcut state below is the actual native layer presentation proof.
    rows.ui.ctx().data_mut(|d| {
        d.insert_temp(egui::Id::unique("aurora_perf_overlay_level"), hud_level);
    });
    if let Some(observed) = shortcut {
        match shortcut_hud_status(hud_level, observed) {
            ShortcutHudStatus::OffPreference => {},
            ShortcutHudStatus::NotCurrent => rows.note(t!("Selected, not yet verified")),
            ShortcutHudStatus::AwaitingPresentation => rows.note(t!("Waiting for confirmation")),
            ShortcutHudStatus::Presented => rows.note(t!("Applied to this game")),
        }
    } else if hud_level.is_visible() && !super::is_steam_skin(rows.ui.ctx()) {
        // Preserve the existing Steam/legacy display (not a shortcut grant).
        rows.note(t!("Native FPS & frame-time HUD"));
    }
}

#[test]
fn w52_qam_hud_level_is_only_the_current_loaded_editor_preference() {
    let scope = super::ManagedHudSession { owner: 7, launch_epoch: 8, login: 9, app: 42,
        playing_revision: 10, game_instance: 11, wake: 12 };
    let mut panel = Panel::default();
    assert_eq!(panel.current_qam_hud_level(scope), None);
    panel.loaded = true;
    panel.last_app = Some(scope.app);
    panel.save_session = Some(ProfileSaveSession { owner: scope.owner, login: scope.login,
        transport: scope.launch_epoch, authenticated: true, isolated: false });
    panel.live_context = Some(LiveProfileContext::new(scope.owner, scope.launch_epoch,
        Some(scope.app), scope.playing_revision));
    assert_eq!(panel.current_qam_hud_level(scope), Some(PerfOverlayLevel::Off));
    panel.store.update_active(Some(scope.app), |profile| profile.overlay_level = OverlayLevel::Detailed);
    assert_eq!(panel.current_qam_hud_level(scope),
        Some(PerfOverlayLevel::from_profile_level(OverlayLevel::Detailed)));
    for stale in [
        super::ManagedHudSession { owner: 19, ..scope },
        super::ManagedHudSession { login: 20, ..scope },
        super::ManagedHudSession { launch_epoch: 21, ..scope },
        super::ManagedHudSession { app: 43, ..scope },
        super::ManagedHudSession { playing_revision: 22, ..scope },
    ] {
        assert_eq!(panel.current_qam_hud_level(stale), None);
    }
    panel.corrupt_fallback = true;
    assert_eq!(panel.current_qam_hud_level(scope), None);
    panel.corrupt_fallback = false;
    panel.loaded = false;
    assert_eq!(panel.current_qam_hud_level(scope), None);
    assert!(panel.hud_profile_read.is_none() && panel.hud_profile_cache.is_none());
}

#[test]
fn w33_shortcut_hud_status_requires_current_exact_layer_and_presented_sequence() {
    use super::super::ShortcutHudObservation;
    use crate::overlay::{ManagedShortcutHudKey, ManagedGameHudReceipt, ManagedGameHudPath};
    let key = ManagedShortcutHudKey { owner: 7, launch_epoch: 8, shortcut: egui::Id::new("synthetic"),
        serial: 9, pid: 500, start_ticks: 11, window: 12, workspace: 13, compositor_pid: 600,
        compositor_birth: 14, output_activation: 15, output_generation: 16 };
    let level = PerfOverlayLevel::HorizontalBar;
    let mut observed = ShortcutHudObservation { key: Some(key), receipt: None };
    assert_eq!(shortcut_hud_status(level, observed), ShortcutHudStatus::AwaitingPresentation);
    let receipt = ManagedGameHudReceipt { path: ManagedGameHudPath::NativeLayer, effective_level: level,
        presented_sequence: None, sample_age: None };
    observed.receipt = Some((key, receipt));
    assert_eq!(shortcut_hud_status(level, observed), ShortcutHudStatus::AwaitingPresentation);
    let presented = ManagedGameHudReceipt { presented_sequence: Some(3), ..receipt };
    observed.receipt = Some((key, presented));
    assert_eq!(shortcut_hud_status(level, observed), ShortcutHudStatus::Presented);
    assert_eq!(shortcut_hud_status(PerfOverlayLevel::DetailVertical, observed),
        ShortcutHudStatus::AwaitingPresentation);
    observed.receipt = Some((key, ManagedGameHudReceipt { path: ManagedGameHudPath::Hook, ..presented }));
    assert_eq!(shortcut_hud_status(level, observed), ShortcutHudStatus::AwaitingPresentation);
    for changed in [
        ManagedShortcutHudKey { launch_epoch: 99, ..key },
        ManagedShortcutHudKey { pid: 501, ..key },
        ManagedShortcutHudKey { start_ticks: 102, ..key },
        ManagedShortcutHudKey { window: 112, ..key },
        ManagedShortcutHudKey { workspace: 130, ..key },
        ManagedShortcutHudKey { output_activation: 150, ..key },
        ManagedShortcutHudKey { output_generation: 160, ..key },
    ] {
        observed.key = Some(changed);
        observed.receipt = Some((key, presented));
        assert_eq!(shortcut_hud_status(level, observed), ShortcutHudStatus::AwaitingPresentation);
    }
    observed.key = None; // cover, exit or loss: old receipt must not survive
    assert_eq!(shortcut_hud_status(level, observed), ShortcutHudStatus::NotCurrent);
    assert_eq!(shortcut_hud_status(PerfOverlayLevel::Off, observed), ShortcutHudStatus::OffPreference);
}

#[allow(clippy::too_many_arguments)]
fn profile_rail<T: Copy + PartialEq, const N: usize>(
    rows: &mut DrawerRows<'_>, step: Step, key: &str, icon: &str, label: &str,
    choices: [T; N], current: T, text: impl Fn(T) -> &'static str, allowed: u8,
) -> Option<T> {
    let index = choices.iter().position(|x| *x == current)?;
    let value = text(current);
    let ticks = choices.map(text);
    let labels = super::steam_perf_tick_labels(rows, Some(&ticks));
    super::qa_notch_slider_impl(rows, step, key, icon, label, value, N, Some(index),
        labels, None, true, Some(allowed)).and_then(|i| choices.get(i).copied())
}

// The generic rail proves where the gesture started and ended. Its enabled mask
// does not identify the native texture that made the Pixel stop selectable.
fn native_pixel_contact_choice(
    ctx: &egui::Context, lease: Option<NativePerfTicket>, choice: Option<ScalingFilter>,
) -> Option<ScalingFilter> {
    let number = ctx.cumulative_frame_nr();
    let key = qa_id("perf-profile-scaling").with(("native-pixel-contact", ctx.viewport_id()));
    let lease = lease.filter(|_| ctx.current_pass_index() == 0 && !ctx.will_discard());
    let (pressed, released, down) = ctx.input(|i| (
        i.pointer.primary_pressed(), i.pointer.primary_released(), i.pointer.primary_down(),
    ));
    let same_contact = ctx.data_mut(|data| {
        // Keep an unarmed hold after loss. A second Down with no intervening
        // release is not a fresh gesture on the replacement texture.
        let held = data.get_temp_mut_or_default::<Option<(u64, Option<NativePerfTicket>)>>(key);
        let armed = lease.filter(|&ticket| match held.take() {
            None => pressed,
            Some((frame, at_press)) => !pressed && frame.checked_add(1) == Some(number)
                && at_press == Some(ticket),
        });
        *held = (down && !released).then_some((number, armed));
        armed.is_some()
    });
    // An explicit controller step has no pointer contact. Keep its current-lease
    // check at consumption; Linear and FSR never depend on a native Pixel lease.
    choice.filter(|&filter| filter != ScalingFilter::Nearest || !released || same_contact)
}

fn primary_filter_rail(
    rows: &mut DrawerRows<'_>, step: Step, current: ScalingFilter, allowed: u8,
    lease: Option<NativePerfTicket>,
) -> Option<ScalingFilter> {
    let choice = profile_rail(rows, step, "perf-profile-scaling", icons::SPARKLE, t!("Scaling filter"),
        ScalingFilter::PRIMARY_FILTERS, current, primary_filter_label, allowed);
    native_pixel_contact_choice(rows.ui.ctx(), lease, choice)
}

struct ProfileHeaderEdit {
    changed: bool,
    scope_changed: bool,
    live_edit: bool,
    apply: Option<ArmadaPowerProfile>,
    refresh_sync: Option<PanelRefreshSyncPlan>,
    displayed_armada: ArmadaPowerProfile,
}

pub(super) enum ProfileNotch {
    GpuClock,
    OverlayLevel,
}

// This closed set takes the performance-track input route, not the
// Display/Colors receipt route. The revision there is a device-color
// readback, not an AppID, profile ID or GPU capability generation.
#[allow(clippy::too_many_arguments)]
pub(super) fn profile_notch_slider(
    rows: &mut DrawerRows<'_>, step: Step, control: ProfileNotch, label: &str,
    value: &str, count: usize, selected: usize, labels: Option<&[&str]>,
) -> Option<usize> {
    let (key, icon) = match control {
        ProfileNotch::GpuClock => ("perf-gpu-mhz", icons::SLIDERS),
        ProfileNotch::OverlayLevel => ("perf-profile-overlay", icons::EYE),
    };
    qa_notch_slider(rows, step, key, icon, label, value, count, selected, labels, None)
}

/// One actual retained QAM HUD slider paint. A prior pass, owner/profile
/// replacement, uncovered game HUD, or saved-store value alone cannot supply it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct HudReaderPaint {
    frame: u64,
    pass: u64,
    viewport: egui::ViewportId,
    owner: Id,
    profile: (Option<AppId>, bool, bool),
    row: Rect,
    field: Rect,
    bar: Rect,
    level: PerfOverlayLevel,
    locale: HudLocale,
    language: i18n::Lang,
}

fn record_hud_reader_paint(rows: &DrawerRows<'_>, row: Rect, bar: Rect, level: OverlayLevel, emitted: bool) {
    let ctx = rows.ui.ctx();
    let frame_number = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    let viewport = ctx.viewport_id();
    let item = qa_id("perf-profile-overlay");
    let track = item.with("hud-track");
    let ui_clip = rows.ui.clip_rect();
    let painter_clip = rows.ui.painter().clip_rect();
    let content = ctx.content_rect();
    let locale = HudLocale::current();
    let language = i18n::language();
    // A selected-stop value is metadata of the real complete painted row,
    // not the looser decorative-bleed input rectangle or last visible thumb.
    let visible = emitted && rows.active && rows.ui.is_visible() && rows.ui.is_enabled()
        && rows.ui.opacity() >= 0.99 && super::super::handoff::focused(ctx)
        && ctx.current_pass_index() == 0 && !ctx.will_discard()
        && row.is_finite() && row.is_positive() && bar.is_finite() && bar.is_positive()
        && rows.clip.is_finite() && ui_clip.is_finite() && painter_clip.is_finite()
        && rows.clip.contains_rect(row) && ui_clip.contains_rect(row) && painter_clip.contains_rect(row)
        && content.contains_rect(row) && row.contains_rect(bar);
    ctx.data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<super::QamPerfEditGate>(super::qam_perf_edit_key());
        let Some(frame) = gate.current.as_mut() else { return; };
        frame.hud_reader_paint = None;
        if !visible || !frame.input.eligible || frame.number != frame_number
            || frame.boundary.is_some() || !frame.viewport.is_finite()
            || !frame.viewport.contains_rect(row) || !frame.rows.contains(&(track, bar)) {
            return;
        }
        let Some(profile) = frame.profile else { return; };
        let Some((_, field)) = frame.rows.iter().find(|(id, _)| *id == item) else { return; };
        if !field.contains_rect(bar) { return; }
        frame.hud_reader_paint = Some(HudReaderPaint {
            frame: frame_number, pass, viewport, owner: frame.owner, profile, row, field: *field,
            bar, level: PerfOverlayLevel::from_profile_level(level), locale, language,
        });
    });
}

fn current_hud_reader_label(
    rows: &DrawerRows<'_>, store: &ProfileStore, app: Option<AppId>, readable: bool,
    persisted: &ProfilePersistenceStatus,
) -> Option<String> {
    let ctx = rows.ui.ctx();
    let item = qa_id("perf-profile-overlay");
    let frame_number = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    let viewport = ctx.viewport_id();
    if !readable || !rows.active || !rows.ui.is_visible() || !rows.ui.is_enabled()
        || rows.ui.opacity() < 0.99 || !super::super::handoff::focused(ctx)
        || ctx.current_pass_index() != 0 || ctx.will_discard()
        || rows.focus.reader_visible_focus(ctx) != Some(item)
    { return None; }
    let proof = ctx.data(|data| {
        let gate = data.get_temp::<super::QamPerfEditGate>(super::qam_perf_edit_key())?;
        let frame = gate.current?;
        let proof = frame.hud_reader_paint?;
        (frame.number == frame_number && frame.input.eligible && frame.boundary.is_none()
            && frame.owner == proof.owner && frame.profile == Some(proof.profile)
            && proof.frame == frame_number && proof.pass == pass && proof.viewport == viewport
            && frame.rows.contains(&(item, proof.field))
            && frame.rows.contains(&(item.with("hud-track"), proof.bar))).then_some(proof)
    })?;
    let (focused, place) = rows.focus.focused()?;
    let current = PerfOverlayLevel::from_profile_level(store.active_profile(app).overlay_level);
    let response = ctx.read_response(item)?;
    if place != Place::Page || focused != proof.row || !response.enabled()
        || !response.interact_rect.is_finite() || !response.interact_rect.contains_rect(proof.row)
        || !rows.clip.is_finite() || !rows.ui.clip_rect().is_finite()
        || !rows.clip.contains_rect(proof.row) || !rows.ui.clip_rect().contains_rect(proof.row)
        || fps_scope_key(store.active_scope(app)) != proof.profile.0 || current != proof.level
        || proof.locale != HudLocale::current() || proof.language != i18n::language()
    { return None; }
    // Speak a bounded, public selected preference only. A store save (even a
    // verified one) does not certify actual presentation in the covered game.
    // Pending/failed/unverified preserve the existing truthful selected note.
    let title = t!("Performance overlay level");
    let label = proof.level.label(proof.locale);
    Some(if matches!(persisted, ProfilePersistenceStatus::Verified) {
        format!("{title}, {label}")
    } else {
        format!("{title}, {label}, {}", t!("Selected, not yet verified"))
    })
}

#[cfg(test)]
#[test]
fn w53_hud_reader_metadata_uses_only_the_current_complete_typed_paint() {
    use super::super::focus::{reader::{self, Effect}, Focus};
    use super as qa;
    let item = qa_id("perf-profile-overlay");
    for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
        crate::builtin::with_language(lang, || {
            // Auto resolved100, manual100, manual high. A narrow high-scale
            // row uses the actual localized title's measured height.
            for (model, s) in [("auto", 1.0_f32), ("manual100", 1.0), ("manual150", 1.5)] {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
                ui::install_fonts(&ctx);
                paint::set_reduced_motion_ctx(&ctx, true);
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(560.0, 720.0));
                let theme = ui::Theme::daylight();
                let mut focus = Focus::default();
                let mut store = ProfileStore::default();
                let _ = store.update_active(None, |p| p.overlay_level = OverlayLevel::ALL[4]);
                // mode: 0 actual paint; 1 covered; 2 no paint; 3 replaced
                // owner/profile after paint; 4 value replaced without paint;
                // 5 discarded + repeat; 6 unavailable owner/readback.
                let mut run = |focus: &mut Focus, store: &mut ProfileStore, visit, mode,
                    clip: Rect, persisted: ProfilePersistenceStatus, opt_in: bool| {
                    let scope = reader::Scope { owner: 1, login: 2, visit, layer: reader::Layer::Qam };
                    let owner = Id::new(("hud-reader", visit, model));
                    let mut metadata = None;
                    let mut rect = Rect::NOTHING;
                    let mut effects = Vec::new();
                    let mut changed = false;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                        focused: true, ..Default::default() }, |ui| {
                        let ctx = ui.ctx();
                        let pass = ctx.current_pass_index();
                        if mode == 5 && pass == 0 { ctx.request_discard("synthetic HUD reader reflow"); }
                        crate::bigpicture::steam_skin_switch::publish_active_skin(ctx,
                            crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                        reader::begin(ctx, opt_in);
                        let top = if mode == 1 { None } else { Some(scope) };
                        reader::begin_layer(ctx, top);
                        focus.current = Some(item);
                        focus.begin(ui, None, false);
                        let active = mode != 1;
                        qa::begin_qam_perf_edits(ctx, owner, screen, qa::QamPerfEditInput {
                            eligible: active, focus: Some(item), ..Default::default()
                        });
                        qa::qam_perf_edit_profile(ctx, store.active_scope(None), false, false);
                        let mut rows = DrawerRows { ui, theme: &theme, focus, clip,
                            span: egui::Rangef::new(110.0, 360.0), y: 80.0,
                            s, active, place: Place::Page, open_style: true };
                        if mode != 2 {
                            changed |= steam_overlay_choice(&mut rows, Step { item: None, delta: 0 }, store, None);
                        }
                        if mode == 3 {
                            let successor = owner.with("new-owner");
                            qa::begin_qam_perf_edits(ctx, successor, screen, qa::QamPerfEditInput {
                                eligible: true, focus: Some(item), ..Default::default()
                            });
                            qa::qam_perf_edit_profile(ctx, ProfileScope::PerGame(42), false, false);
                        }
                        if mode == 4 {
                            let previous = store.active_profile(None).overlay_level;
                            let replacement = if previous == OverlayLevel::Off { OverlayLevel::ALL[4] } else { OverlayLevel::Off };
                            let _ = store.update_active(None, |p| p.overlay_level = replacement);
                        }
                        rect = rows.focus.focused().map(|(rect, _)| rect).unwrap_or(Rect::NOTHING);
                        metadata = current_hud_reader_label(&rows, store, None, mode != 6, &persisted);
                        if let Some(label) = metadata.as_ref() {
                            // The genuine offer path creates only reader metadata;
                            // no reader effect is dispatched or audio generated.
                            qa::offer_qam_reader(&rows, item, label);
                        }
                        let selection = reader::select_public(ctx, top, rows.focus.current,
                            rows.focus.reader_visible_focus(ctx));
                        let retained = reader::end(ctx, true);
                        effects.push(if selection == Effect::None { retained } else { selection });
                        let _ = qa::end_qam_perf_edits(ctx);
                    });
                    textures.finish(&mut out);
                    assert!(!changed, "pure metadata cannot change the store");
                    if mode == 5 { assert_eq!(effects.len(), 2); }
                    (metadata, effects, rect)
                };
                let selected = |level: OverlayLevel| format!("{}, {}", t!("Performance overlay level"), overlay_level_label(level));
                let four = selected(OverlayLevel::ALL[4]);
                let off = selected(OverlayLevel::Off);
                assert_ne!(four, off);
                let first = run(&mut focus, &mut store, 10, 0, screen, ProfilePersistenceStatus::Verified, true);
                assert_eq!(first.0.as_deref(), Some(four.as_str()), "{lang:?} {model}");
                assert!(first.1.contains(&Effect::Speak(four.clone())));
                let current_rect = first.2;
                assert!(current_rect.is_positive() && screen.contains_rect(current_rect));
                let clipped = Rect::from_min_max(screen.min, pos2(screen.right(), current_rect.bottom() - 0.75));
                for (mode, visit, clip) in [(1, 10, screen), (2, 11, screen), (3, 11, screen),
                    (0, 11, clipped), (5, 11, screen), (6, 11, screen)] {
                    let result = run(&mut focus, &mut store, visit, mode, clip, ProfilePersistenceStatus::Verified, true);
                    assert!(result.0.is_none(), "unpresented/covered old HUD mode={mode} {model}");
                    assert!(!result.1.iter().any(|e| matches!(e, Effect::Speak(_))));
                }
                // Cover, then reopen the same visit with the independent true
                // selected Off state. Previously spoken 4 cannot be lent back.
                let _ = store.update_active(None, |p| p.overlay_level = OverlayLevel::Off);
                let covered = run(&mut focus, &mut store, 11, 1, screen, ProfilePersistenceStatus::Verified, true);
                assert!(covered.0.is_none());
                let returned = run(&mut focus, &mut store, 11, 0, screen, ProfilePersistenceStatus::Verified, true);
                assert_eq!(returned.0.as_deref(), Some(off.as_str()));
                assert!(returned.1.contains(&Effect::Speak(off.clone())));
                for status in [ProfilePersistenceStatus::Selected, ProfilePersistenceStatus::Pending, ProfilePersistenceStatus::Failed] {
                    let result = run(&mut focus, &mut store, 11, 0, screen, status, true);
                    assert_eq!(result.0, Some(format!("{off}, {}", t!("Selected, not yet verified"))));
                    assert!(!result.1.iter().any(|e| matches!(e, Effect::Speak(v) if v.contains(t!("Applied to this game")))));
                }
                let mismatch = run(&mut focus, &mut store, 11, 4, screen, ProfilePersistenceStatus::Verified, true);
                assert!(mismatch.0.is_none(), "final store is not the typed value actually painted");
                assert!(!mismatch.1.iter().any(|e| matches!(e, Effect::Speak(_))));
                let opted_out = run(&mut focus, &mut store, 11, 0, screen, ProfilePersistenceStatus::Verified, false);
                assert_eq!(opted_out.0.as_deref(), Some(four.as_str()));
                assert!(!opted_out.1.iter().any(|e| matches!(e, Effect::Speak(_))), "reader opt-out unchanged");
                // The remaining three public typed levels use their existing
                // localized meanings too; no dynamically sourced text.
                for level in OverlayLevel::ALL {
                    let _ = store.update_active(None, |p| p.overlay_level = level);
                    let value = run(&mut focus, &mut store, 11, 0, screen, ProfilePersistenceStatus::Verified, true);
                    let label = value.0.expect("real current typed paint");
                    assert_eq!(label, selected(level));
                    assert!(!label.chars().any(char::is_control) && label.len() <= 512);
                }
            }
        });
    }
}

#[cfg(test)]
#[test]
fn w53_hud_reader_accepted_repaint_reports_new_selection_without_application_claim() {
    use super as qa;
    let ctx = egui::Context::default();
    ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
    ui::install_fonts(&ctx);
    paint::set_reduced_motion_ctx(&ctx, true);
    let mut textures = crate::test_textures::FrameTextures::default();
    let theme = ui::Theme::daylight();
    let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(620.0, 520.0));
    let mut store = ProfileStore::default();
    let _ = store.update_active(None, |p| p.overlay_level = OverlayLevel::ALL[4]);
    let item = qa_id("perf-profile-overlay");
    let owner = Id::new("hud-reader-accepted-real-paint");
    let mut focus = Focus::default();
    for (press, selected) in [(false, OverlayLevel::ALL[4]), (true, OverlayLevel::Off)] {
        let mut changed = false;
        let mut label = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), focused: true,
            ..Default::default() }, |ui| {
            crate::bigpicture::steam_skin_switch::publish_active_skin(&ctx,
                crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
            let _quiet = crate::bigpicture::nav_sound::mute_generic_focus_cues(&ctx);
            focus.current = Some(item);
            focus.begin(ui, None, press);
            qa::begin_qam_perf_edits(&ctx, owner, bounds, qa::QamPerfEditInput {
                eligible: true, focus: Some(item), a: press, ..Default::default()
            });
            qa::qam_perf_edit_profile(&ctx, store.active_scope(None), false, false);
            let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: bounds,
                span: egui::Rangef::new(36.0, 584.0), y: 30.0, s: 1.0,
                active: true, place: Place::Page, open_style: true };
            changed = steam_overlay_choice(&mut rows, Step { item: Some(item), delta: 0 }, &mut store, None);
            // Current selected store matches the actual same-frame replacement
            // thumb, not the removed first paint. No save/provider is invoked.
            label = current_hud_reader_label(&rows, &store, None, true, &ProfilePersistenceStatus::Pending);
            let _ = qa::end_qam_perf_edits(&ctx);
        });
        textures.finish(&mut out);
        assert_eq!(changed, press);
        assert_eq!(store.active_profile(None).overlay_level, selected);
        assert_eq!(label, Some(format!("{}, {}, {}", t!("Performance overlay level"),
            overlay_level_label(selected), t!("Selected, not yet verified"))));
    }
}

fn steam_overlay_choice(rows: &mut DrawerRows<'_>, step: Step, store: &mut ProfileStore, active_app: Option<AppId>) -> bool {
    use super::{QamPerfEditGate, qam_perf_edit_key, steam_perf_track_pointer, visible_qam_tick};
    use super::super::steam_ui::{
        primitives::{SpSliderFocus, visible_selection_pointer}, qam::performance::paint_hud_overlay_slider,
    };

    let item = qa_id("perf-profile-overlay");
    let track_id = item.with("hud-track");
    let overlay = store.active_profile(active_app).overlay_level;
    let selected = usize::from(overlay.as_u8());
    let upper = OverlayLevel::ALL.len() - 1;
    let fraction = |index: usize| index as f32 / upper as f32;
    let title = t!("Performance overlay level");
    let width = rows.span.span() + 2.0 * QAM_CONTENT_PAD_X * rows.s;
    let height = super::super::steam_ui::qam::performance::hud_overlay_row_height(
        rows.ui.painter(), width, rows.s, title);
    let rect = super::steam_qam_field_rect(rows, height);
    let clip = rows.clip.intersect(rows.ui.clip_rect()).intersect(rows.ui.painter().clip_rect());
    let ctx = rows.ui.ctx().clone();
    let enabled = rows.active && rows.ui.is_visible() && rows.ui.is_enabled() && !ctx.will_discard();
    let was_focused = rows.focus.current == Some(item);
    let painter = rows.ui.painter().with_clip_rect(clip);
    let layer = painter.layer_id();
    let scale = rows.s;
    let paint_level = |level: OverlayLevel| paint_hud_overlay_slider(&painter, rect,
        title, overlay_level_label(level), fraction(usize::from(level.as_u8())),
        &[t!("Off"), "1", "2", "3", "4"], was_focused && enabled, scale,
        enabled.then_some(SpSliderFocus { id: item, animate: rect.intersects(clip) }));
    // Admission must use the complete rail actually painted in this pass, never an
    // inferred or previous rectangle. Keep just this row's shape range for a commit.
    let next_shape = || ctx.graphics(|g| g.get(layer).map_or(0, |list| list.next_idx().0));
    let first = next_shape();
    let bar = paint_level(overlay);
    let row_shapes = first..next_shape();
    let binding = ctx.data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key());
        let frame = gate.current.as_mut()?;
        // As in the normal QAM edit gate, exclude decorative horizontal bleed
        // but require complete vertical geometry and the actual painted rail.
        let field = egui::Rect::from_min_max(
            pos2(rect.left().max(frame.viewport.left()), rect.top()),
            pos2(rect.right().min(frame.viewport.right()), rect.bottom()),
        );
        let full = enabled && field.is_finite() && field.is_positive()
            && clip.contains_rect(field) && bar.is_finite() && bar.is_positive()
            && field.contains_rect(bar);
        let eligible = full && frame.input.eligible && frame.profile.is_some();
        let stable = eligible && gate.previous.as_ref().is_some_and(|before| {
            before.number.checked_add(1) == Some(frame.number)
                && before.owner == frame.owner && before.profile == frame.profile
                && before.viewport == frame.viewport
                && before.rows.contains(&(item, field)) && before.rows.contains(&(track_id, bar))
        });
        if eligible {
            frame.rows.push((item, field));
            frame.rows.push((track_id, bar));
        }
        Some((frame.number, frame.owner.with((frame.profile, track_id)), field, frame.input, full, stable))
    });
    let full = binding.is_some_and(|(_, _, _, _, full, _)| full);
    if full {
        rows.focus.mark_steppable(item);
    }
    // Offscreen logical rows remain revealable without registering clickable
    // geometry or reserving Left/Right from the other drawer navigation.
    let hit = rows.focus.item(rows.ui, item, rect, if full { clip } else { egui::Rect::NOTHING }, rows.place);
    let Some((frame, owner, field, input, full, stable)) = binding else { return false };
    record_hud_reader_paint(rows, rect, bar, overlay, row_shapes.start < row_shapes.end);
    if hit.focused != was_focused || (full && input.eligible && !stable) {
        ctx.request_repaint();
    }
    let focused = hit.focused && input.focus == Some(item);
    let pointer_activation = hit.response.as_ref().is_some_and(|response| response.clicked());
    let a = input.a && focused && hit.activated && !pointer_activation;
    if a && !full && enabled {
        ctx.data_mut(|data| {
            data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key()).reveal = Some((item, field));
        });
    }
    if !stable {
        let _ = visible_selection_pointer(rows.ui, owner, field, clip, false, false, false);
        return false;
    }
    // Preserve closest-notch full-row scrubbing, but only if the *press*
    // belongs to this settled profile/visit. The existing capture also
    // revokes an out-and-back contact, not just a release outside the rail.
    let delta = if a { 2 } else if focused && !input.a { step.for_item(item, false) } else { 0 };
    let touch = input.touch && !input.a && delta == 0;
    let pointer = touch.then(|| steam_perf_track_pointer(rows, field, bar, true)).flatten();
    let (down, up) = rows.ui.input(|i| (i.pointer.primary_down(), i.pointer.primary_released()));
    let (released, held) = visible_selection_pointer(rows.ui, owner, field, clip, touch,
        up && pointer.is_some(), down && pointer.is_some());
    let next = if (released || held) && let Some(pointer) = pointer {
        let f = ((pointer.x - bar.left()) / bar.width().max(1.0)).clamp(0.0, 1.0);
        rows.focus.current = Some(item);
        rows.focus.by_pointer = true;
        (f * upper as f32).round() as usize
    } else if delta > 1 {
        (selected + 1) % (upper + 1)
    } else if delta != 0 && !down && !up {
        (selected as i32 + delta.signum()).clamp(0, upper as i32) as usize
    } else {
        return false;
    };
    if next == selected || !visible_qam_tick(bar, field, fraction(next)) {
        return false;
    }
    let accepted = ctx.data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<QamPerfEditGate>(qam_perf_edit_key());
        if gate.used_frame == Some(frame) {
            return false;
        }
        gate.used_frame = Some(frame);
        true
    });
    if !accepted || !OverlayLevel::ALL.get(next).is_some_and(|&next|
        store.update_active(active_app, |profile| profile.overlay_level = next))
    {
        return false;
    }

    // The downstream preview reads the committed store in this very pass. Replace
    // the entire previous row (including fill/halo); simply overpainting leaves
    // the old thumb visible on a translucent surface. No second admission or write.
    ctx.graphics_mut(|graphics| {
        let list = graphics.entry(layer);
        for i in row_shapes {
            list.mutate_shape(egui::layers::ShapeIdx(i), |entry| entry.shape = egui::Shape::Noop);
        }
    });
    let committed_level = store.active_profile(active_app).overlay_level;
    let first = next_shape();
    let bar = paint_level(committed_level);
    record_hud_reader_paint(rows, rect, bar, committed_level, first < next_shape());
    true
}

// Resolve the destination at edit time: enabling per-game above already switched this frame.
fn store_armada_choice(store: &mut ProfileStore, active_app: Option<AppId>, next: ArmadaPowerProfile) -> bool {
    store.update_active(active_app, |p| p.armada_power_profile = Some(preset_from_armada(next)))
}

fn armada_power_choice(rows: &mut DrawerRows<'_>, step: Step, value: &str) -> (i32, bool) {
    if super::is_steam_skin(rows.ui.ctx()) {
        qa_steam_perf_preset(rows, step, t!("Performance profile"), value, true)
    } else {
        (qa_choice(rows, step, qa_id("perf-armada-profile"), icons::LIGHTNING, t!("Power"), value), false)
    }
}

// egui's nearby-widget click radius may select a button outside its face.
// The entire primary gesture must stay in the clipped face, still owned
// by the same mode/geometry and current QAM
// account/game/visit/profile scope. Keep controller activation independent,
// and never replay the same input in a second pass.
#[derive(Clone, Copy, PartialEq)]
struct ViewModePointerScope {
    owner: egui::Id,
    profile: Option<(Option<AppId>, bool, bool)>,
    viewport: egui::Rect,
}

fn view_mode_pointer_scope(gate: &super::QamPerfEditGate, number: u64) -> Option<ViewModePointerScope> {
    let frame = gate.current.as_ref()?;
    if frame.number != number || !frame.input.eligible || !frame.input.touch
        || !frame.viewport.is_finite() || !frame.viewport.is_positive()
        || gate.used_frame == Some(number)
    { return None; }
    // A genuinely loading profile has profile=None. It may still expand or
    // collapse this presentation, but cannot donate a gesture to a loaded
    // profile or another owner, even when the physical face is unchanged.
    Some(ViewModePointerScope { owner: frame.owner, profile: frame.profile, viewport: frame.viewport })
}

#[derive(Clone, Copy, PartialEq)]
struct ViewModePointerBinding {
    face: egui::Rect,
    visible: egui::Rect,
    mode: egui::Id,
    scope: ViewModePointerScope,
}

#[derive(Clone, Copy, Default)]
struct ViewModeActivation {
    frame: Option<u64>,
    pointer: Option<ViewModePointerBinding>,
}

impl ViewModeActivation {
    fn observe(&mut self, frame: u64, binding: Option<ViewModePointerBinding>,
        events: &[egui::Event], primary_down: bool, clicked: bool, non_pointer: bool) -> bool {
        if self.frame.is_none_or(|old| frame < old || frame > old.saturating_add(1))
            || self.pointer != binding {
            self.pointer = None;
        }
        if self.frame == Some(frame) { return false; }
        self.frame = Some(frame);
        let mut accepted = non_pointer;
        for event in events {
            match event {
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } => {
                    if *pressed {
                        self.pointer = binding.filter(|b| b.visible.contains(*pos));
                    } else {
                        accepted |= clicked && binding.is_some_and(|b|
                            self.pointer == Some(b) && b.visible.contains(*pos));
                        self.pointer = None;
                    }
                }
                // egui may report a click after a sub-threshold excursion. A
                // move back inside is not a new press, including in one batch.
                egui::Event::PointerMoved(pos)
                    if self.pointer.is_some_and(|b| !b.visible.contains(*pos)) =>
                {
                    self.pointer = None;
                }
                egui::Event::PointerGone | egui::Event::WindowFocused(false) => {
                    self.pointer = None;
                }
                _ => {}
            }
        }
        if !primary_down || accepted { self.pointer = None; }
        accepted
    }
}

// Focus consumes A even on a clipped item. Only the existing QAM edit
// witness can turn that press into a view change; otherwise an offscreen
// press requests the drawer's normal reveal, with no deferred activation.
fn view_mode_controller_activation(
    rows: &DrawerRows<'_>, id: egui::Id, mode: egui::Id, face: egui::Rect,
    clip: egui::Rect, controller: bool,
) -> bool {
    let ctx = rows.ui.ctx();
    if !rows.active || !rows.ui.is_enabled() || !rows.ui.is_visible()
        || !super::super::handoff::focused(ctx) || ctx.will_discard()
    {
        return false;
    }
    let number = ctx.cumulative_frame_nr();
    let focused = rows.focus.current == Some(id);
    let full = clip.contains_rect(face);
    let witness = (id.with(mode), face);
    let (accept, wake) = ctx.data_mut(|data| {
        let gate = data.get_temp_mut_or_default::<super::QamPerfEditGate>(super::qam_perf_edit_key());
        let Some(frame) = gate.current.as_mut().filter(|frame| frame.number == number) else {
            return (false, false);
        };
        let eligible = full && frame.input.eligible;
        let stable = eligible && gate.previous.as_ref().is_some_and(|before| {
            before.number.checked_add(1) == Some(number)
                && before.owner == frame.owner && before.profile == frame.profile
                && before.viewport == frame.viewport && before.rows.contains(&witness)
        });
        if eligible {
            frame.rows.push(witness);
        }
        let pressed = controller && focused && frame.input.focus == Some(id) && frame.input.a;
        if pressed && !full {
            gate.reveal = Some((id, face));
        }
        let accept = pressed && stable && gate.used_frame != Some(number);
        if accept {
            gate.used_frame = Some(number);
        }
        (accept, eligible && !stable && focused)
    });
    if wake {
        ctx.request_repaint();
    }
    accept
}

// Native Steam mode switch is a centered full-width button rather than
// the icon/value action row used for unrelated QAM controls.
fn view_mode_button(rows: &mut DrawerRows<'_>, label: &str) -> bool {
    use super::super::steam_ui::qam::performance;
    let id = qa_id("perf-advanced-view");
    let row = rows.next_rect(performance::VIEW_MODE_ROW_HEIGHT);
    rows.y = row.bottom();
    let ctx = rows.ui.ctx();
    let key = egui::Id::unique(("perf-view-mode-activation", ctx.viewport_id(), rows.ui.layer_id(), rows.ui.id(), id));
    let frame = ctx.cumulative_frame_nr();
    let Some(face) = performance::view_mode_button_face(row, rows.s) else {
        ctx.data_mut(|d| d.insert_temp(key, ViewModeActivation { frame: Some(frame), pointer: None }));
        return false;
    };
    let visible_clip = performance::view_mode_button_clip(rows.ui, rows.clip);
    let active = rows.active && rows.ui.is_enabled() && rows.ui.is_visible() && !ctx.will_discard();
    let hit_clip = if active { visible_clip } else { egui::Rect::NOTHING };
    let controller = rows.focus.controller_press_on(id);
    let hit = rows.focus.item(rows.ui, id, face, hit_clip, rows.place);
    performance::draw_view_mode_button(rows.ui, row, face, visible_clip, rows.s, hit.focused, label,
        label == t!("Basic View"));
    let pointer_click = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let mode = egui::Id::unique(label);
    let non_pointer = view_mode_controller_activation(rows, id, mode, face, hit_clip, controller);
    let visible = face.intersect(hit_clip);
    // Raw pointer event positions use global coordinates. The actual
    // interacted face is local to this drawer's layer.
    let transform = ctx.layer_transform_to_global(rows.ui.layer_id()).unwrap_or_default();
    let face = transform * face;
    let visible = transform * visible;
    let scope = ctx.data(|data| data.get_temp::<super::QamPerfEditGate>(super::qam_perf_edit_key())
        .and_then(|gate| view_mode_pointer_scope(&gate, frame)));
    let binding = if active && rows.ui.is_visible() && hit.response.is_some()
        && super::super::handoff::focused(ctx) && face.is_finite()
        && visible.is_finite() && visible.is_positive()
    {
        scope.map(|scope| ViewModePointerBinding { face, visible, mode, scope })
    } else { None };
    let mut gesture = ctx.data(|d| d.get_temp::<ViewModeActivation>(key)).unwrap_or_default();
    let accepted = rows.ui.input(|i| gesture.observe(frame, binding, &i.events,
        i.pointer.primary_down(), pointer_click, non_pointer));
    ctx.data_mut(|d| {
        d.insert_temp(key, gesture);
        if !accepted || non_pointer { return accepted; }
        let Some(binding) = binding else { return false; };
        let gate = d.get_temp_mut_or_default::<super::QamPerfEditGate>(super::qam_perf_edit_key());
        // A pointer release must consume only its own current, eligible
        // presentation. Retire another row's edit or a new scope this pass.
        if view_mode_pointer_scope(gate, frame) != Some(binding.scope) { return false; }
        gate.used_frame = Some(frame);
        true
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LaunchHelpControl { FrameLimit, Tearing }

fn launch_control_help(control: LaunchHelpControl, lang: i18n::Lang) -> &'static str {
    use LaunchHelpControl::*;
    match (control, lang) {
        (FrameLimit, i18n::Lang::SimplifiedChinese) =>
            "帧率限制会保存为启动偏好，需要渲染器支持；当前游戏中的实际限制须另行确认。",
        (Tearing, i18n::Lang::SimplifiedChinese) =>
            "允许画面撕裂会保存为启动偏好，需要渲染器支持；开关状态不代表当前已经生效。",
        (FrameLimit, i18n::Lang::Russian) =>
            "Ограничение кадров сохраняется как настройка запуска. Нужна поддержка рендерера; фактическое ограничение в игре подтверждается отдельно.",
        (Tearing, i18n::Lang::Russian) =>
            "Разрешение разрывов сохраняется как настройка запуска. Нужна поддержка рендерера; положение переключателя не подтверждает применение.",
        (FrameLimit, i18n::Lang::French) =>
            "La limite d’images par seconde est enregistrée comme préférence de lancement et nécessite un moteur de rendu compatible. La limite effective dans le jeu doit être vérifiée séparément.",
        (Tearing, i18n::Lang::French) =>
            "L’autorisation du déchirement d’image est enregistrée comme préférence de lancement et nécessite un moteur de rendu compatible. Le réglage ne confirme pas son application dans le jeu en cours.",
        (FrameLimit, i18n::Lang::Spanish) =>
            "El límite de FPS se guarda como preferencia de inicio y requiere un renderizador compatible. El límite efectivo en el juego se debe verificar por separado.",
        (Tearing, i18n::Lang::Spanish) =>
            "La opción de permitir el desgarro de imagen se guarda como preferencia de inicio y requiere un renderizador compatible. El ajuste no confirma que se esté aplicando en el juego actual.",
        (FrameLimit, i18n::Lang::English) =>
            "The frame limit is saved as a launch preference and requires renderer support. The actual in-game limit is confirmed separately.",
        (Tearing, i18n::Lang::English) =>
            "Allow tearing is saved as a launch preference and requires renderer support. The switch alone does not confirm a current effect.",
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PerfLaunchHelpScope {
    owner: u64,
    login: u64,
    app: Option<AppId>,
    running: Option<AppId>,
    revision: u64,
    visit: Option<u64>,
    profile: ProfileScope,
}

#[derive(Default)]
struct PerfLaunchHelp {
    scope: Option<PerfLaunchHelpScope>,
    frame: Option<u64>,
    last_toggle: Option<u64>,
    open: bool,
}

pub(super) fn launch_help_id() -> egui::Id { qa_id("perf-launch-conditions-info") }

fn launch_help_reader_label(open: bool, lang: i18n::Lang) -> &'static str {
    // Fixed public strings, not tooltip or runtime/status data. The expanded
    // string reads the inline help without adding a second focus target.
    match (open, lang) {
        (false, i18n::Lang::SimplifiedChinese) => "性能设置：启动条件帮助按钮，已折叠。",
        (true, i18n::Lang::SimplifiedChinese) =>
            "性能设置：启动条件帮助按钮，已展开。帧率限制和允许撕裂是启动偏好，需要渲染器支持，当前开关或设置不代表已经生效。",
        (false, i18n::Lang::Russian) => "Настройки производительности: кнопка справки об условиях запуска, свёрнута.",
        (true, i18n::Lang::Russian) =>
            "Настройки производительности: кнопка справки об условиях запуска, развёрнута. Ограничение кадров и разрешение разрывов экрана — настройки запуска, требующие поддержки рендерера. Эти настройки не подтверждают, что они действуют в текущей игре.",
        (false, i18n::Lang::French) =>
            "Réglages de performances : bouton d’aide sur les conditions de lancement, replié.",
        (true, i18n::Lang::French) =>
            "Réglages de performances : bouton d’aide sur les conditions de lancement, déplié. La limite d’images par seconde et l’autorisation du déchirement d’image sont des préférences de lancement qui nécessitent un moteur de rendu compatible. Ces réglages ne confirment pas leur application dans le jeu en cours.",
        (false, i18n::Lang::Spanish) =>
            "Ajustes de rendimiento: botón de ayuda sobre las condiciones de inicio, contraído.",
        (true, i18n::Lang::Spanish) =>
            "Ajustes de rendimiento: botón de ayuda sobre las condiciones de inicio, expandido. El límite de FPS y la opción de permitir el desgarro de imagen son preferencias de inicio que requieren un renderizador compatible. Estos ajustes no confirman que se estén aplicando en el juego actual.",
        (false, i18n::Lang::English) => "Performance settings, launch conditions help button, collapsed.",
        (true, i18n::Lang::English) =>
            "Performance settings, launch conditions help button, expanded. Frame limit and tearing are launch preferences that require renderer support. These settings do not confirm an effect in the current game.",
    }
}

impl PerfLaunchHelp {
    fn observe(&mut self, scope: PerfLaunchHelpScope, frame: u64, active: bool) {
        if !active || self.scope != Some(scope)
            || self.frame.is_none_or(|old| frame < old || frame.saturating_sub(old) > 1)
        {
            *self = Self::default();
        }
        if active {
            self.scope = Some(scope);
            self.frame = Some(frame);
        }
    }

    fn toggle(&mut self, frame: u64) {
        if self.frame == Some(frame) && self.last_toggle != Some(frame) {
            self.open = !self.open;
            self.last_toggle = Some(frame);
        }
    }
}

fn perf_note_galley(p: &egui::Painter, width: f32, s: f32, text: &str) -> std::sync::Arc<egui::Galley> {
    perf_note_with_font(p, width, w::font(12.5 * s), None, text)
}

fn perf_note_with_font(
    p: &egui::Painter, width: f32, font: egui::FontId, line_height: Option<f32>, text: &str,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = width.max(1.0);
    job.wrap.break_anywhere = text.split_whitespace().any(|word|
        paint::text_width(p, word, font.clone()) > job.wrap.max_width);
    job.append(text, 0.0, egui::text::TextFormat {
        font_id: font, line_height,
        color: super::super::steam_ui::qam::panel_paint::QamPalette::FIELD_SUBTEXT_INK,
        ..Default::default()
    });
    p.layout_job(job)
}

fn paint_perf_note(
    rows: &mut DrawerRows<'_>, span: egui::Rangef, galley: std::sync::Arc<egui::Galley>, bottom_gap: f32,
) {
    let rect = egui::Rect::from_min_size(pos2(span.min, rows.y),
        vec2(span.span().max(1.0), galley.size().y));
    let visible = rect.intersect(rows.clip).intersect(rows.ui.clip_rect());
    if visible.is_positive() {
        rows.ui.painter().with_clip_rect(visible).galley(rect.min, galley,
            super::super::steam_ui::qam::panel_paint::QamPalette::FIELD_SUBTEXT_INK);
    }
    rows.y = rect.bottom() + bottom_gap * rows.s;
}

// Scope caption #044 shares the heading's column. Its 12/16 CSS type and
// 13 CSS before the rail header are separate from the expanded-help rhythm.
// Exceptionally tall or wrapped locale rows push the rail down rather than
// shrinking, ellipsizing, or drawing over its title and input lane.
fn performance_scope_caption(rows: &mut DrawerRows<'_>, text: &str) {
    let span = rows.span;
    let painter = rows.ui.painter();
    let font = w::font(12.0 * rows.s);
    let line = painter.fonts_mut(|fonts| fonts.row_height(&font)).max(16.0 * rows.s);
    let galley = perf_note_with_font(painter, span.span(), font, Some(line), text);
    paint_perf_note(rows, span, galley, 13.0);
}

fn compact_perf_note(rows: &mut DrawerRows<'_>, text: &str) {
    let inset = (4.0 * rows.s).min(rows.span.span() * 0.1);
    let span = egui::Rangef::new(rows.span.min + inset, rows.span.max - inset);
    let galley = perf_note_galley(rows.ui.painter(), span.span(), rows.s, text);
    paint_perf_note(rows, span, galley, 7.0);
}

fn performance_launch_help_body(rows: &mut DrawerRows<'_>, live_scope: bool) {
    let lang = i18n::language();
    for (label, control) in [(t!("FPS limit"), LaunchHelpControl::FrameLimit),
        (t!("Allow tearing"), LaunchHelpControl::Tearing)]
    {
        compact_perf_note(rows, &format!("{label}: {}", launch_control_help(control, lang)));
    }
    if live_scope {
        compact_perf_note(rows, t!("Launch-only preferences can change on the next game start."));
    }
}

// Use the same existing 26px heading/reference info paint in the loaded
// production body. Register one separate, full-visible header action, not a
// hit over the slider or switch. A/tap deliberately expands the per-control
// explanations; closed state occupies no body rows. New scope or hidden
// visit retires the disclosure, without preference/runtime side-effects.
fn performance_settings_info(rows: &mut DrawerRows<'_>, help: &mut PerfLaunchHelp,
    scope: PerfLaunchHelpScope, live_scope: bool) {
    use super::super::steam_ui::qam::performance;
    rows.gap(PERFORMANCE_SETTINGS_SECTION_GAP);
    let rect = rows.next_rect(performance::PERFORMANCE_SETTINGS_HEADER_HEIGHT);
    rows.y = rect.bottom() + performance::PERFORMANCE_SETTINGS_SCOPE_GAP * rows.s;
    let frame = rows.ui.ctx().cumulative_frame_nr();
    let active = rows.active && rows.ui.is_enabled() && rows.ui.is_visible() && !rows.ui.ctx().will_discard();
    help.observe(scope, frame, active);
    super::super::steam_ui::qam::performance::draw_performance_settings_title(
        rows.ui, rect, rows.clip, rows.s, t!("Performance settings"));
    let clip = rows.clip.intersect(rows.ui.clip_rect());
    if !active || !rect.is_finite() || !rect.is_positive() { return; }
    let full = clip.contains_rect(rect);
    // Keep clipped logical rows navigable/revealable. An A or tap that
    // merely reveals this header cannot activate the disclosure.
    let item = launch_help_id();
    let hit = rows.focus.item(rows.ui, item, rect,
        if full { clip } else { egui::Rect::NOTHING }, rows.place);
    if !full { return; }
    if hit.focused {
        rows.focus.ring_around_clipped(rect, (2.0 * rows.s).max(1.0), clip);
    }
    let lang = i18n::language();
    if let Some(response) = hit.response {
        let mut detail = format!("{}: {}\n{}: {}", t!("FPS limit"),
            launch_control_help(LaunchHelpControl::FrameLimit, lang), t!("Allow tearing"),
            launch_control_help(LaunchHelpControl::Tearing, lang));
        if live_scope {
            detail.push('\n');
            detail.push_str(t!("Launch-only preferences can change on the next game start."));
        }
        response.on_hover_text(detail);
    }
    if hit.activated && !rows.ui.ctx().will_discard() {
        help.toggle(frame);
        rows.ui.ctx().request_repaint();
    }
    if hit.focused {
        super::offer_qam_reader(rows, item, launch_help_reader_label(help.open, lang));
    }
}

/// Retain the passive reference heading for unread/profile-loading surfaces.
fn performance_settings_title(rows: &mut DrawerRows<'_>) {
    use super::super::steam_ui::qam::performance;
    rows.gap(PERFORMANCE_SETTINGS_SECTION_GAP);
    let rect = rows.next_rect(performance::PERFORMANCE_SETTINGS_HEADER_HEIGHT);
    rows.y = rect.bottom() + performance::PERFORMANCE_SETTINGS_SCOPE_GAP * rows.s;
    performance::draw_performance_settings_title(
        rows.ui, rect, rows.clip, rows.s, t!("Performance settings"));
}

fn profile_heading(rows: &mut DrawerRows<'_>, scope: ProfileScope, no_game: bool, state: &client::State) {
    qa_caption(rows, t!("Performance profile"));
    scope_row(rows, scope, state);
    if no_game {
        rows.note(t!("Launch a game to enable a per-game profile. Changes here apply to the global profile."));
    }
}

#[cfg(test)]
#[test]
fn w52_scope_caption_reserves_full_localized_height_above_actual_fps_rail() {
    use super::super::focus::Place;
    use super::super::steam_ui::qam::performance;
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 900.0));
    let texts = ["Fixture for a global performance profile", "示例：当前配置采用全局性能设置",
        "Пример выбора общих настроек производительности",
        "Exemple de configuration globale des performances",
        "Ejemplo de configuración global del rendimiento"];
    for s in [1.0_f32, 1.25, 1.42, 1.5] {
        for pane_width in [492.0_f32, 660.0, 142.0] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let theme = ui::Theme::daylight();
            let span = egui::Rangef::new(90.0, 90.0 + pane_width - 32.0 * s);
            let mut focus = super::super::focus::Focus::default();
            for text in texts {
                let mut measured = (0.0, 0.0);
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    focus.begin(ui, None, false);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus: &mut focus, clip: screen, span, y: 100.0,
                        s, active: true, place: Place::Page, open_style: true,
                    };
                    performance_settings_title(&mut rows);
                    let caption_top = rows.y;
                    performance_scope_caption(&mut rows, text);
                    let rail_top = rows.y;
                    assert!(rail_top > caption_top + 13.0 * s);
                    let height = performance::paired_performance_row_height(
                        ui.painter(), pane_width, s, "Framerate Limit", "120 FPS (120 Hz)");
                    let rect = super::steam_qam_field_rect(&mut rows, height);
                    assert_eq!(rect.top(), rail_top);
                    let rail = performance::paint_performance_slider(
                        ui.painter(), rect, "Framerate Limit", "120 FPS (120 Hz)", Some(1.0),
                        &["24", "120"], false, s, None);
                    measured = (caption_top, rail.top());
                    if pane_width >= 492.0 { assert!(rail.is_positive()); }
                });
                textures.finish(&mut out);
                let caption = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.text() == text => Some((t, shape.clip_rect)),
                    _ => None,
                }).expect("entire scope caption is painted");
                let (caption, clip) = caption;
                assert!(!caption.galley.elided);
                assert!((caption.pos.x - span.min).abs() < 0.02);
                assert!(caption.galley.size().x <= span.span() + 1.0);
                assert!(clip.expand(1.0).contains_rect(caption.galley.mesh_bounds.translate(caption.pos.to_vec2())));
                if pane_width >= 492.0 {
                    assert!(measured.0 + caption.galley.size().y + 13.0 * s < measured.1);
                    let header = out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) if t.galley.text() == t!("Performance settings") => Some(t),
                        _ => None,
                    }).expect("production title");
                    assert!((header.pos.x - caption.pos.x).abs() <= s);
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn w30_perf_launch_help_is_explicit_complete_and_scope_bound() {
    use super::super::focus::Place;
    let scope = PerfLaunchHelpScope {
        owner: 1, login: 2, app: Some(3), running: Some(3),
        revision: 4, visit: Some(5), profile: ProfileScope::PerGame(3),
    };
    let mut policy = PerfLaunchHelp::default();
    policy.observe(scope, 1, true);
    assert!(!policy.open);
    policy.toggle(1);
    policy.toggle(1);
    assert!(policy.open);
    policy.observe(scope, 2, true);
    assert!(policy.open);
    policy.observe(PerfLaunchHelpScope { login: 3, ..scope }, 3, true);
    assert!(!policy.open);
    policy.toggle(3);
    policy.observe(PerfLaunchHelpScope { login: 3, ..scope }, 5, true);
    assert!(!policy.open); // rail/tab departure
    policy.toggle(5);
    policy.observe(scope, 6, false);
    assert!(!policy.open); // cover/disabled surface

    for s in [1.0_f32, 1.42, 1.5] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = egui::Rect::from_min_size(pos2(0., 0.), vec2(1920., 1080.));
        let origin = pos2(100., 100.);
        let width = 250. * s;
        let theme = ui::Theme::daylight();
        let id = qa_id("perf-launch-conditions-info");
        let mut focus = Focus::default();
        let mut help = PerfLaunchHelp::default();
        let mut frame = |press, clip, events| {
            let mut height = 0.0;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events,
                ..Default::default() }, |ui| {
                focus.current = Some(id);
                focus.begin(ui, None, press);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip,
                    span: egui::Rangef::new(origin.x, origin.x + width), y: origin.y,
                    s, active: true, place: Place::Page, open_style: true,
                };
                let before = rows.y;
                performance_settings_info(&mut rows, &mut help, scope, true);
                // Reference DOM: 24 before, 22 for the title, 22 after.
                // Verify the actual host allocation rather than only its painter.
                assert!((rows.y - before - (24. + 22. + 22.) * s).abs() < 0.01);
                performance_scope_caption(&mut rows, t!("Using the per-game profile"));
                if help.open { performance_launch_help_body(&mut rows, true); }
                height = rows.y - before;
                for lang in i18n::Lang::ALL {
                    for control in [LaunchHelpControl::FrameLimit, LaunchHelpControl::Tearing] {
                        let text = launch_control_help(control, lang);
                        let galley = perf_note_galley(ui.painter(), width - 8. * s, s, text);
                        assert_eq!(galley.text(), text);
                        assert!(galley.size().x <= width - 8. * s + 1.0);
                        assert!(!galley.text().is_empty());
                    }
                }
            });
            textures.finish(&mut out);
            (help.open, height, focus.focused())
        };
        let (closed, baseline, target) = frame(false, screen, vec![]);
        assert!(!closed);
        let (header, place) = target.expect("the live info action was registered");
        assert_eq!(place, Place::Page);
        assert!(screen.contains_rect(header));
        assert!((header.top() - origin.y - 24. * s).abs() < 0.01);
        assert!((header.height() - 22. * s).abs() < 0.01);
        let (open, expanded, _) = frame(true, screen, vec![]);
        assert!(open && expanded > baseline);
        let _ = frame(false, screen, vec![]);
        let click = |pressed| vec![egui::Event::PointerMoved(header.center()),
            egui::Event::PointerButton { pos: header.center(), button: egui::PointerButton::Primary,
                pressed, modifiers: egui::Modifiers::NONE }];
        assert!(frame(false, screen, click(true)).0);
        let (closed, collapsed, _) = frame(false, screen, click(false));
        assert!(!closed && (collapsed - baseline).abs() < 0.01);
        let clip = egui::Rect::from_min_max(screen.min, pos2(screen.right(), header.center().y));
        let (_, _, target) = frame(false, clip, vec![]);
        assert_eq!(target, Some((header, Place::Page)),
            "clipped header retains logical focus for reveal, not a visible input hit");
        assert!(!frame(true, clip, vec![]).0);
        assert!(!frame(false, clip, click(true)).0);
        assert!(!frame(false, clip, click(false)).0);
    }
}

#[cfg(test)]
#[test]
fn w52_perf_info_reader_uses_presented_help_state_and_back_returns_focus() {
    use super::super::focus::{Place, reader::{self, Effect}};
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    paint::set_reduced_motion_ctx(&ctx, true);
    assert!(super::is_steam_skin(&ctx), "default SteamGameMode path");

    let screen = egui::Rect::from_min_size(pos2(0., 0.), vec2(800., 600.));
    let clipped = egui::Rect::from_min_max(screen.min, pos2(screen.right(), 130.));
    let theme = ui::Theme::daylight();
    let mut drawer = super::QuickAccess::new(0.0, super::Section::Performance);
    assert!(drawer.steam_mode);
    let section = super::Section::Performance.index();
    let help_id = launch_help_id();
    let tearing_id = qa_id("perf-profile-tearing");
    let help_scope = PerfLaunchHelpScope {
        owner: 1, login: 2, app: Some(3), running: Some(3),
        revision: 4, visit: Some(5), profile: ProfileScope::PerGame(3),
    };
    let scope = reader::Scope { owner: 1, login: 2, visit: 5, layer: reader::Layer::Qam };
    let mut paint = |drawer: &mut super::QuickAccess, clip, enabled, tearing_on| {
        let mut effect = Effect::None;
        let input = std::mem::take(&mut drawer.pending);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
            ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            reader::begin(ctx, enabled);
            reader::begin_layer(ctx, Some(scope));
            let focus = &mut drawer.sections[section].focus;
            focus.begin(ui, None, input.press);
            let mut rows = DrawerRows {
                ui, theme: &theme, focus, clip,
                span: egui::Rangef::new(100., 360.), y: 100.,
                s: 1.0, active: true, place: Place::Page, open_style: true,
            };
            performance_settings_info(&mut rows, &mut drawer.perf_profile.launch_help, help_scope, true);
            if drawer.perf_profile.launch_help.open {
                performance_launch_help_body(&mut rows, true);
            }
            assert_eq!(tearing_with_help(&mut rows, Step { item: None, delta: 0 }, tearing_on), None);
            // Mirror the host: a clipped *different* logical row revokes
            // the prior owner immediately; it cannot carry a reflow pickup.
            let selection = reader::select_public(ctx, Some(scope), rows.focus.current,
                rows.focus.reader_visible_focus(ctx));
            let retained = reader::end(ctx, true);
            effect = if selection == Effect::None { retained } else {
                assert_eq!(retained, Effect::None, "revocation must consume the frame");
                selection
            };
        });
        textures.finish(&mut out);
        effect
    };

    for lang in i18n::Lang::ALL {
        let closed = launch_help_reader_label(false, lang);
        let expanded = launch_help_reader_label(true, lang);
        assert_ne!(closed, expanded);
        for label in [closed, expanded] {
            assert!(!label.trim().is_empty() && label.len() <= 512);
            assert!(!label.chars().any(char::is_control));
        }
    }
    let speak_help_in = |open, lang| Effect::Speak(launch_help_reader_label(open, lang).into());
    let speak_help = |open| speak_help_in(open, i18n::language());
    drawer.sections[section].focus.current = Some(help_id);
    assert_eq!(paint(&mut drawer, screen, false, false), Effect::None);
    assert_eq!(paint(&mut drawer, screen, true, false), speak_help(false));
    assert_eq!(paint(&mut drawer, screen, true, false), Effect::None);

    drawer.input(&[(Press::A, false)], 0.10);
    assert_eq!(paint(&mut drawer, screen, true, false), speak_help(true));
    assert!(drawer.perf_profile.launch_help.open);

    drawer.sections[section].focus.current = Some(tearing_id);
    for on in [false, true] {
        assert_eq!(paint(&mut drawer, screen, true, on),
            Effect::Speak(super::reader_switch(t!("Allow tearing"), on)));
    }
    drawer.sections[section].steam_manual_row = Some(tearing_id);
    drawer.sections[section].focus.by_pointer = true;
    drawer.input(&[(Press::B, false)], 0.20);
    drawer.input(&[(Press::A, false), (Press::B, false)], 0.20);
    assert_eq!(drawer.sections[section].focus.current, Some(help_id));
    assert!(!drawer.sections[section].focus.by_pointer);
    assert_eq!(drawer.sections[section].steam_manual_row, None);
    assert!(drawer.closing.is_none() && !drawer.perf_profile.launch_help.open);
    assert!(drawer.pending.perf_help_back && !drawer.pending.press);
    assert_eq!(paint(&mut drawer, clipped, true, true), Effect::Cancel);
    assert_eq!(paint(&mut drawer, screen, true, true), speak_help(false));

    // One retained presentation per step; changing language on the same
    // visible row is not a focus transition and must not need a new click.
    use i18n::Lang::{French, Spanish};
    let mut paint_in = |drawer: &mut super::QuickAccess, lang, enabled| {
        crate::builtin::with_language(lang, || paint(drawer, screen, enabled, false))
    };
    assert_eq!(paint_in(&mut drawer, French, false), Effect::Cancel);
    assert_eq!(paint_in(&mut drawer, Spanish, false), Effect::None);
    assert_eq!(paint_in(&mut drawer, French, true), speak_help_in(false, French));
    assert_eq!(paint_in(&mut drawer, French, true), Effect::None);
    assert_eq!(paint_in(&mut drawer, Spanish, true), speak_help_in(false, Spanish));
    assert_eq!(paint_in(&mut drawer, Spanish, true), Effect::None);

    drawer.input(&[(Press::A, false)], 0.23);
    assert_eq!(paint_in(&mut drawer, Spanish, true), speak_help_in(true, Spanish));
    assert!(drawer.perf_profile.launch_help.open);
    assert_eq!(paint_in(&mut drawer, French, true), speak_help_in(true, French));
    assert_eq!(paint_in(&mut drawer, French, true), Effect::None);
    drawer.input(&[(Press::B, false)], 0.26);
    assert_eq!(paint_in(&mut drawer, French, true), speak_help_in(false, French));
    assert!(!drawer.perf_profile.launch_help.open && drawer.closing.is_none());

    drawer.input(&[(Press::B, false)], 0.30);
    assert!(drawer.closing.is_some(), "ordinary Back still closes collapsed QAM");
}

#[cfg(test)]
#[test]
fn w52_m13_launch_help_localizes_disclosure_and_non_effect_in_french_and_spanish() {
    use i18n::Lang::{English, French, Spanish};
    use LaunchHelpControl::{FrameLimit, Tearing};
    for (lang, closed, open, launch, preference, separate, spoken_unconfirmed, inline_unconfirmed) in [
        (French, "replié.", "déplié.", "préférences de lancement",
            "préférence de lancement", "vérifiée séparément", "ne confirment pas", "ne confirme pas"),
        (Spanish, "contraído.", "expandido.", "preferencias de inicio",
            "preferencia de inicio", "verificar por separado", "no confirman", "no confirma"),
    ] {
        assert!(launch_help_reader_label(false, lang).ends_with(closed));
        let spoken = launch_help_reader_label(true, lang);
        assert!(spoken.contains(open) && spoken.contains(launch) && spoken.contains(spoken_unconfirmed));
        for control in [FrameLimit, Tearing] {
            let inline = launch_control_help(control, lang);
            assert_ne!(inline, launch_control_help(control, English));
            assert!(inline.contains(preference));
            assert!(inline.contains(if control == FrameLimit { separate } else { inline_unconfirmed }));
        }
    }
}

#[cfg(test)]
#[test]
fn w17_view_mode_real_focus_uses_face_and_consumes_one_activation() {
    use super::super::{focus::Place, steam_ui::qam::performance};
    for (s,left,right) in [
        (0.85_f32,210.0,370.0), (1.0,210.0,370.0), (1.5,210.0,370.0),
        (1.3396226,1432.8774414,1791.2264404),
        (1.42,1518.8499756,1899.4099121), (1.4375,1518.8499756,1904.0999756),
    ] {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = egui::Rect::from_min_size(pos2(0., 0.), vec2(1920., 1080.));
        let theme = ui::Theme::daylight();
        let mut focus = super::super::focus::Focus::default();
        let id = qa_id("perf-advanced-view");
        focus.current = Some(id);
        // Exact live fractional x endpoints, not center-derived size.
        // Keep the native 60-point allocation separate from its 40-point input face.
        let row = egui::Rect::from_min_max(pos2(left,160.),pos2(right,160. + 60. * s));
        let face = performance::view_mode_button_face(row, s).unwrap();
        let mut basic = false;
        let mut now = 0.0;
        let mut frame = |press, clip, events| {
            now += 0.05;
            let mut activations = 0;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), focused: true, events, ..Default::default()
            }, |ui| {
                let prior = focus.current;
                focus.begin(ui, None, press);
                let input = super::PendingInput { press, ..Default::default() };
                super::begin_qam_perf_edits(ui.ctx(), id, clip,
                    super::QamPerfEditInput::from_pending(&input, true, prior, false));
                super::qam_perf_edit_profile(ui.ctx(), ProfileScope::Global, basic, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip,
                    span: egui::Rangef::new(row.left(), row.right()), y: row.top(),
                    s, active: true, place: Place::Page, open_style: true,
                };
                activations += usize::from(view_mode_button(&mut rows, if basic { "Advanced View" } else { "Basic View" }));
                assert!((rows.y - row.bottom()).abs() < 0.001);
                let (registered, place) = rows.focus.focused().unwrap();
                assert!((registered.top() - face.top()).abs() < 0.001);
                assert!((registered.bottom() - face.bottom()).abs() < 0.001);
                assert_eq!((registered.left(), registered.right()), (face.left(),face.right()));
                assert_eq!(place, Place::Page);
                performance_settings_title(&mut rows);
                assert_eq!(rows.focus.current, Some(id));
                assert_eq!(rows.focus.focused(), Some((registered, place)));
                assert!(super::end_qam_perf_edits(ui.ctx()).is_none());
            });
            textures.finish(&mut out);
            assert!(activations <= 1, "a frame may toggle once, even if egui repaints it");
            if activations == 1 { basic = !basic; }
            activations == 1
        };
        assert!(!frame(false, screen, vec![]));
        assert!(frame(true, screen, vec![]));
        assert!(!frame(false, screen, vec![]));

        let click = |p, pressed| vec![egui::Event::PointerMoved(p),
            egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary,
                pressed, modifiers: egui::Modifiers::NONE }];
        let upper = pos2(face.center().x, row.top() + s);
        let lower = pos2(face.center().x, row.bottom() - s);
        for p in [upper, lower] {
            assert!(!frame(false, screen, click(p, true)));
            assert!(!frame(false, screen, click(p, false)));
        }
        // Crossing the edge within egui's fuzzy click distance cannot turn
        // an outside origin or outside release into a real button click.
        let near_inside = pos2(face.center().x, face.top() + 0.5 * s);
        assert!(!frame(false, screen, click(upper, true)));
        assert!(!frame(false, screen, click(near_inside, false)));
        assert!(!frame(false, screen, click(near_inside, true)));
        assert!(!frame(false, screen, click(upper, false)));
        let clip = egui::Rect::from_min_max(screen.min, pos2(screen.right(), face.center().y));
        // A clipped/redrawn owner retires an already-held pointer.
        assert!(!frame(false, screen, click(near_inside, true)));
        assert!(!frame(false, clip, click(near_inside, false)));
        assert!(!frame(false, clip, vec![]));
        let hidden = pos2(face.center().x, face.bottom() - s);
        assert!(!frame(false, clip, click(hidden, true)));
        assert!(!frame(false, clip, click(hidden, false)));
        let visible = pos2(face.center().x, face.top() + 4. * s);
        assert!(!frame(false, clip, click(visible, true)));
        assert!(frame(false, clip, click(visible, false)));
        assert!(!frame(false, clip, vec![]));
        assert!(!basic); // exactly one A + one visible click, no blank/clipped clicks
    }
}

#[cfg(test)]
#[test]
fn w53_native_view_mode_first_retained_paint_reveals_current_complete_face() {
    use super::super::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
    use super::QamPerfModeAnchor;

    let game = Some(42);
    let mut state = client::State::default();
    state.playing = game;
    let scope = ProfileScope::Global;
    let theme = ui::Theme::daylight();
    let id = qa_id("perf-advanced-view");
    let owner = egui::Id::new("slot86-current-game-visit");
    for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
        crate::builtin::with_language(lang, || {
            for s in [1.0, 1.42, 1.5] {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::MIN);
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1024.0, 768.0));
                let view = Rect::from_min_size(pos2(80.0, 80.0), vec2(280.0 * s, 150.0 * s));
                let span = egui::Rangef::new(view.left() + 8.0 * s, view.right() - 8.0 * s);
                let mut panel = Panel::default();
                panel.loaded = true;
                let mut focus = Focus::default();
                focus.current = Some(id);
                let mut scroll = 0.0;
                let mut anchor: Option<QamPerfModeAnchor> = None;
                let mut commits = 0;
                for index in 0..8 {
                    let old_basic = panel.steam_basic_view();
                    let label = if old_basic { t!("Advanced View") } else { t!("Basic View") };
                    let mut painted = None;
                    let mut edit_accepted = false;
                    let mut shifted = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                        ..Default::default() }, |ui| {
                        let press = matches!(index, 2 | 5 | 6 | 7);
                        let repeat = index == 6;
                        let number = ui.ctx().cumulative_frame_nr();
                        let mut body = ui.new_child(egui::UiBuilder::new().max_rect(view));
                        body.set_clip_rect(view);
                        let aperture = super::super::steam_ui::qam::performance::view_mode_button_clip(&body, view);
                        let extent = super::steam_qam_switch_height(body.painter(), span.span(), s,
                            qa_id("perf-profile-per-game"), icons::TAG, t!("Use per-game profile")) * s;
                        if let Some(saved) = anchor.take() {
                            let offset = |o, sc, clip| saved.offset(number, o, sc, view, clip, old_basic,
                                extent, super::STEAM_QAM_FADE * s);
                            let target = offset(owner, scope, aperture);
                            let short = Rect::from_min_size(view.min, vec2(view.width(), 20.0 * s));
                            shifted = Some((target, offset(owner.with("other"), scope, aperture),
                                offset(owner, ProfileScope::PerGame(42), aperture),
                                QamPerfModeAnchor { aperture: short, ..saved }.offset(number, owner, scope,
                                    view, short, old_basic, extent, super::STEAM_QAM_FADE * s)));
                            if let Some(target) = target { scroll = target; }
                        }
                        let painted_scroll = scroll;
                        focus.begin_drawer(&body, None, press, |_| false, false);
                        let input = super::PendingInput { press, ..Default::default() };
                        super::begin_qam_perf_edits(body.ctx(), owner, view,
                            super::QamPerfEditInput::from_pending(&input, true, Some(id), repeat));
                        super::qam_perf_edit_profile(body.ctx(), scope, old_basic, false);
                        let mut rows = DrawerRows { ui: &body, theme: &theme, focus: &mut focus,
                            clip: view, span, y: view.top() + 240.0 * s - scroll, s, active: true,
                            place: Place::Page, open_style: true };
                        // Actual production header (including responsive per-game row)
                        // and native button painter, not a mock height for either mode.
                        let _ = panel.profile_header(&mut rows, Step { item: None, delta: 0 },
                            game, &state, true, true);
                        panel.draw_view_mode_toggle(&mut rows);
                        let face = rows.focus.focused().map(|(face, _)| face);
                        painted = face;
                        let _ = super::end_qam_perf_edits(body.ctx());
                        edit_accepted = super::take_qam_perf_view_boundary(body.ctx(), owner, view, old_basic, true);
                        if edit_accepted {
                            if let Some(face) = face.filter(|face| aperture.contains_rect(*face)) {
                                anchor = Some(QamPerfModeAnchor { pass_frame: number, owner, scope,
                                    viewport: view, aperture, old_face: face, old_scroll: painted_scroll,
                                    next_basic: !old_basic });
                            }
                            panel.commit_view_mode(old_basic);
                            rows.focus.clear_page_geometry();
                            rows.focus.redirect_direction(id);
                        }
                        // Manual scroll to near the bottom of the actually measured face.
                        if matches!(index, 0 | 3) && let Some(face) = face {
                            scroll = (painted_scroll + face.bottom() - (view.bottom() - 3.0 * s)).max(0.0);
                        }
                    });
                    textures.finish(&mut out);
                    let face = painted.expect("real mode face registered");
                    assert_eq!(edit_accepted, matches!(index, 2 | 5 | 7));
                    if edit_accepted { commits += 1; }
                    if index > 0 {
                        assert!(view.contains_rect(face), "first retained layout must show the entire button at {index}");
                        assert!(out.shapes.iter().any(|shape| match &shape.shape {
                            egui::Shape::Text(text) => text.galley.text() == label && !text.galley.elided
                                && shape.clip_rect.contains_rect(Rect::from_min_size(text.pos, text.galley.size())),
                            _ => false,
                        }), "actual current-mode caption is visible");
                    }
                    if matches!(index, 3 | 6) {
                        let (valid, owner_changed, scope_changed, too_short) = shifted.expect("immediate handoff measured");
                        assert!(valid.is_some() && owner_changed.is_none() && scope_changed.is_none() && too_short.is_none());
                    }
                }
                assert_eq!(commits, 3, "only fresh A presses switch modes");
            }
        });
    }
}

#[cfg(test)]
#[test]
fn w52_qam_view_boundary_paints_old_body_once_and_rejects_retired_owner() {
    use super::super::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
    for (width, scale) in [(660.0_f32, 1.0_f32), (855.0, 1.5)] {
        for (old_basic, same_owner) in [(true, true), (false, true), (false, false)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
            let screen = egui::Rect::from_min_size(pos2(0., 0.), vec2(1920., 1800.));
            let theme = ui::Theme::daylight();
            let mode_id = qa_id("perf-advanced-view");
            let owner = egui::Id::new(("qam-boundary-game-visit", 1_u64));
            let mut focus = Focus::default();
            focus.current = Some(mode_id);
            let mut panel = Panel { steam_basic_view: old_basic, ..Panel::default() };
            let mut old_height = None;
            for press in [false, true] {
                let mut called = false;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    if called { return; }
                    called = true;
                    let prior = focus.current;
                    focus.begin(ui, None, press);
                    let input = super::PendingInput { press, ..Default::default() };
                    super::begin_qam_perf_edits(ui.ctx(), owner, screen,
                        super::QamPerfEditInput::from_pending(&input, true, prior, false));
                    // Unready profile has no fabricated edit scope, but it
                    // must retain the old mode through the entire paint.
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus: &mut focus, clip: screen,
                        span: egui::Rangef::new(40.0, 40.0 + width), y: 20.0,
                        s: scale, active: true, place: Place::Page, open_style: true,
                    };
                    let next = unread_steam_profile(&mut rows, true, panel.steam_basic_view(),
                        false, super::PerfUnavailableReason::ProfileLoading);
                    assert_eq!(panel.steam_basic_view(), old_basic);
                    assert_eq!(next, old_basic ^ press);
                    assert_eq!(rows.active, !press);
                    if let Some(previous) = old_height {
                        assert_eq!(rows.y, previous, "the entire switch frame retains the old mode body");
                    } else { old_height = Some(rows.y); }
                    if press {
                        // Another old advanced row cannot consume a forged
                        // step or focus press after the accepted mode button.
                        let item = qa_id("perf-profile-fps-disabled");
                        assert!(super::qa_toggle(&mut rows, Step { item: Some(item), delta: 1 },
                            item, FPS_TOGGLE_ICON, "fixture", false).is_none());
                    }
                    assert!(super::end_qam_perf_edits(ui.ctx()).is_none());
                    let final_owner = if same_owner { owner } else { owner.with(2_u64) };
                    let commit = super::take_qam_perf_view_boundary(ui.ctx(), final_owner, screen, old_basic, true);
                    assert_eq!(commit, press && same_owner);
                    if commit { panel.commit_view_mode(old_basic); }
                    assert!(!super::take_qam_perf_view_boundary(ui.ctx(), final_owner, screen, old_basic, true));
                });
                textures.finish(&mut out);
                assert!(called);
            }
            assert_eq!(panel.steam_basic_view(), old_basic ^ same_owner);
        }
    }
}

#[cfg(test)]
#[test]
fn w52_qam_per_game_boundary_rebinds_before_a_second_editor_can_act() {
    use super::super::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
    let screen = egui::Rect::from_min_size(pos2(0., 0.), vec2(660., 800.));
    let theme = ui::Theme::daylight();
    let owner = egui::Id::new("qam-per-game-boundary-fixture");
    let item = qa_id("perf-profile-per-game");
    let mut focus = Focus::default();
    focus.current = Some(item);
    for press in [false, true] {
        let mut called = false;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), focused: true, ..Default::default()
        }, |ui| {
            if called { return; }
            called = true;
            let prior = focus.current;
            focus.begin(ui, None, press);
            let input = super::PendingInput { press, ..Default::default() };
            super::begin_qam_perf_edits(ui.ctx(), owner, screen,
                super::QamPerfEditInput::from_pending(&input, true, prior, false));
            super::qam_perf_edit_profile(ui.ctx(), ProfileScope::Global, false, false);
            let mut rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: screen,
                span: egui::Rangef::new(40., 620.), y: 20., s: 1., active: true,
                place: Place::Page, open_style: true,
            };
            let change = performance_scope_toggle(&mut rows, Step { item: None, delta: 0 },
                item, icons::TAG, "fixture", false);
            assert_eq!(change, press.then_some(true));
            if change.is_some() {
                super::qam_perf_edit_profile(ui.ctx(), ProfileScope::PerGame(42), false, false);
                assert!(super::fence_qam_perf_boundary(&mut rows, super::QamPerfBoundary::Scope));
                assert!(!rows.active);
                assert!(!view_mode_button(&mut rows, t!("Basic View")));
                let gate = ui.ctx().data(|d| d.get_temp::<super::QamPerfEditGate>(super::qam_perf_edit_key())).unwrap();
                let current = gate.current.unwrap();
                assert_eq!(current.profile, Some((Some(42), false, false)));
                assert!(current.rows.is_empty());
                assert!(current.fps_pad_scope.is_none());
                assert!(!current.input.eligible);
            }
            assert!(super::end_qam_perf_edits(ui.ctx()).is_none());
            assert!(!super::take_qam_perf_view_boundary(ui.ctx(), owner, screen, false, true));
        });
        textures.finish(&mut out);
        assert!(called);
    }
}

#[cfg(test)]
#[test]
fn w34_view_mode_a_reveals_before_any_fresh_toggle() {
    use super::{PendingInput, SectionState};
    use super::super::focus::Place;

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    paint::set_reduced_motion_ctx(&ctx, true);
    let screen = egui::Rect::from_min_size(pos2(0., 0.), vec2(640., 480.));
    let clip = egui::Rect::from_min_size(pos2(260., 100.), vec2(280., 160.));
    let theme = ui::Theme::daylight();
    let id = qa_id("perf-advanced-view");
    let mut section = SectionState::default();
    section.focus.current = Some(id);
    let mut basic = true;
    let mut frame = |section: &mut SectionState, owner: u8, press: bool, manual: bool, repeated_a: bool, focused: bool, basic: &mut bool| {
        let mut toggles = 0;
        let mut reveals = 0;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), focused, ..Default::default()
        }, |ui| {
            let prior = section.focus.current;
            section.focus.begin_drawer(ui, None, press, |_| false, false);
            let input = PendingInput { press, ..Default::default() };
            let settled = !manual && section.scroll.pos == section.scroll.target;
            super::begin_qam_perf_edits(ui.ctx(), egui::Id::new(owner), clip,
                super::QamPerfEditInput::from_pending(&input, settled, prior, repeated_a));
            super::qam_perf_edit_profile(ui.ctx(), ProfileScope::Global, *basic, false);
            let top = clip.top() - section.scroll.pos;
            let mut rows = DrawerRows {
                ui, theme: &theme, focus: &mut section.focus, clip,
                span: egui::Rangef::new(clip.left(), clip.right()), y: top + 24.,
                s: 1., active: true, place: Place::Page, open_style: true,
            };
            if view_mode_button(&mut rows, if *basic { "Advanced View" } else { "Basic View" }) {
                toggles += 1;
                *basic = !*basic;
                super::qam_perf_edit_profile(ui.ctx(), ProfileScope::Global, *basic, false);
            }
            assert_eq!(rows.focus.current, Some(id));
            assert!(!rows.focus.take_press(), "the mode row must consume A, even when offscreen");
            if let Some((item, face)) = super::end_qam_perf_edits(ui.ctx()) {
                assert_eq!(item, id);
                if !manual {
                    // Same content coordinate conversion and reveal used by QAM.
                    assert!(section.reveal_pending_steam_row(clip, 420., 1., face.translate(vec2(0., -top))));
                    reveals += 1;
                }
            }
        });
        textures.finish(&mut out);
        assert!(toggles <= 1);
        (toggles, reveals)
    };

    assert_eq!(frame(&mut section, 1_u8, false, false, false, true, &mut basic), (0, 0));
    // Right-stick/wheel motion scrolls the same logical focus offscreen.
    section.scroll.pos = 120.;
    section.scroll.target = 120.;
    assert_eq!(frame(&mut section, 1, true, true, false, true, &mut basic), (0, 0));
    assert_eq!(section.scroll.target, 120., "manual scrolling keeps priority");
    assert_eq!(frame(&mut section, 1, true, false, false, true, &mut basic), (0, 1));
    assert!(section.scroll.target < 120.);
    assert!(basic);
    section.scroll.pos = section.scroll.target + 18.;
    let (toggles, _) = frame(&mut section, 1, true, false, false, true, &mut basic);
    assert_eq!(toggles, 0, "partial/scrolling face cannot toggle");
    section.scroll.pos = section.scroll.target;
    assert_eq!(frame(&mut section, 1, false, false, false, true, &mut basic), (0, 0));
    assert!(basic, "reveal does not replay the old press");
    assert_eq!(frame(&mut section, 1, true, false, true, true, &mut basic), (0, 0));
    assert_eq!(frame(&mut section, 1, true, false, false, true, &mut basic), (1, 0));
    assert!(!basic);
    assert_eq!(frame(&mut section, 1, false, false, false, true, &mut basic), (0, 0));
    assert_eq!(frame(&mut section, 2, true, false, false, true, &mut basic), (0, 0));
    assert_eq!(frame(&mut section, 2, true, false, false, false, &mut basic), (0, 0));
    assert!(!basic, "scope handoff and window focus loss cannot toggle");
}

#[cfg(test)]
#[test]
fn w17_view_mode_pointer_witness_is_single_use_and_mode_scoped() {
    let face = egui::Rect::from_min_max(pos2(10., 10.), pos2(60., 50.));
    let binding = ViewModePointerBinding {
        face, visible: face, mode: egui::Id::unique("basic"),
        scope: ViewModePointerScope { owner: egui::Id::unique("game-a"), profile: Some((None, false, false)), viewport: face },
    };
    let other = ViewModePointerBinding { mode: egui::Id::unique("advanced"), ..binding };
    let primary = |pressed| egui::Event::PointerButton {
        pos: binding.visible.center(), button: egui::PointerButton::Primary, pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let mut g = ViewModeActivation::default();
    assert!(!g.observe(1, Some(binding), &[primary(true)], true, false, false));
    assert!(!g.observe(2, Some(other), &[primary(false)], false, true, false));
    assert!(!g.observe(3, Some(other), &[primary(true)], true, false, false));
    assert!(g.observe(4, Some(other), &[primary(false)], false, true, true));
    assert!(!g.observe(4, Some(other), &[primary(false)], false, true, true));
    assert!(!g.observe(5, Some(other), &[primary(true)], true, false, false));
    assert!(!g.observe(7, Some(other), &[primary(false)], false, true, false));
    assert!(!g.observe(8, Some(other), &[primary(true)], true, false, false));
    assert!(!g.observe(9, None, &[], true, false, false));
    assert!(!g.observe(10, Some(other), &[primary(false)], false, true, false));
    assert!(!g.observe(11, Some(other), &[primary(true)], true, false, false));
    let moved = ViewModePointerBinding { face: other.face.translate(vec2(0., 1.)), ..other };
    assert!(!g.observe(12, Some(moved), &[primary(false)], false, true, false));
    // Same visible coordinates and mode, but a different game/account/login,
    // current profile, or viewport cannot inherit the held pointer.
    for (i, scope) in [
        ViewModePointerScope { owner: egui::Id::unique("game-b"), ..binding.scope },
        ViewModePointerScope { profile: Some((Some(42), false, false)), ..binding.scope },
        ViewModePointerScope { viewport: face.translate(vec2(1., 0.)), ..binding.scope },
        ViewModePointerScope { profile: None, ..binding.scope },
    ].into_iter().enumerate() {
        let start = 20 + 4 * i as u64;
        let replacement = ViewModePointerBinding { scope, ..binding };
        assert!(!g.observe(start, Some(binding), &[primary(true)], true, false, false));
        assert!(!g.observe(start + 1, Some(replacement), &[primary(false)], false, true, false));
        assert!(!g.observe(start + 2, Some(replacement), &[primary(true)], true, false, false));
        assert!(g.observe(start + 3, Some(replacement), &[primary(false)], false, true, false));
    }
}

#[cfg(test)]
#[test]
fn w52_view_mode_real_pointer_releases_only_current_profile_owner_and_viewport() {
    use super::super::focus::Place;
    use super::super::steam_ui::qam::performance;
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    paint::set_reduced_motion_ctx(&ctx, true);
    let screen = egui::Rect::from_min_size(pos2(0., 0.), vec2(800., 600.));
    let row = egui::Rect::from_min_size(pos2(400., 140.), vec2(260., 60.));
    let face = performance::view_mode_button_face(row, 1.).unwrap();
    let theme = ui::Theme::daylight();
    let id = qa_id("perf-advanced-view");
    let mut focus = Focus::default();
    focus.current = Some(id);
    let mut time = 0.0;
    let click = |pressed| vec![egui::Event::PointerMoved(face.center()), egui::Event::PointerButton {
        pos: face.center(), button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE
    }];
    let mut frame = |owner: u8, profile: Option<ProfileScope>, viewport: egui::Rect,
        eligible: bool, events: Vec<egui::Event>| {
        time += 0.05;
        let mut accepted = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time),
            focused: true, events, ..Default::default() }, |ui| {
            let prior = focus.current;
            focus.begin(ui, None, false);
            let input = super::PendingInput::default();
            super::begin_qam_perf_edits(ui.ctx(), egui::Id::new(owner), viewport,
                super::QamPerfEditInput::from_pending(&input, eligible, prior, false));
            if let Some(profile) = profile {
                super::qam_perf_edit_profile(ui.ctx(), profile, false, false);
            }
            let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: screen,
                span: egui::Rangef::new(row.left(), row.right()), y: row.top(), s: 1.,
                active: true, place: Place::Page, open_style: true };
            let activation = view_mode_button(&mut rows, t!("Basic View"));
            assert!(!accepted || !activation, "one real pass may consume the gesture");
            accepted |= activation;
            let number = ui.ctx().cumulative_frame_nr();
            let used = ui.ctx().data(|d| d.get_temp::<super::QamPerfEditGate>(super::qam_perf_edit_key())
                .and_then(|g| g.used_frame));
            if activation { assert_eq!(used, Some(number)); }
            assert_eq!(rows.focus.focused(), Some((face, Place::Page)));
            assert!(super::end_qam_perf_edits(ui.ctx()).is_none());
        });
        textures.finish(&mut out);
        accepted
    };
    let global = Some(ProfileScope::Global);
    let local = Some(ProfileScope::PerGame(42));
    let alternate = screen.translate(vec2(0., 1.));
    assert!(!frame(1, global, screen, true, vec![]));
    assert!(!frame(1, global, screen, true, click(true)));
    assert!(!frame(2, global, screen, true, click(false)));
    assert!(!frame(2, global, screen, true, click(true)));
    assert!(!frame(2, local, screen, true, click(false)));
    assert!(!frame(2, local, screen, true, click(true)));
    assert!(!frame(2, local, alternate, true, click(false)));
    assert!(!frame(2, local, alternate, true, click(true)));
    assert!(!frame(2, local, alternate, false, click(false)));
    assert!(!frame(2, None, alternate, true, click(true)));
    assert!(!frame(2, local, alternate, true, click(false)));
    assert!(!frame(2, local, alternate, true, click(true)));
    assert!(frame(2, local, alternate, true, click(false)));
    assert!(!frame(2, local, alternate, true, vec![]));
    assert!(!frame(2, None, alternate, true, click(true)));
    assert!(frame(2, None, alternate, true, click(false)));

    // The 2pt round trip can still be an egui click. The presentation may
    // change only on an uninterrupted press in the real mode-button face.
    let inside = pos2(face.right() - 1., face.center().y);
    let outside = pos2(face.right() + 1., inside.y);
    let at_edge = |pressed| egui::Event::PointerButton {
        pos: inside, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
    };
    let down = || vec![egui::Event::PointerMoved(inside), at_edge(true)];
    let up = || vec![egui::Event::PointerMoved(inside), at_edge(false)];
    for profile in [None, local] {
        assert!(!frame(2, profile, alternate, true, down()));
        assert!(!frame(2, profile, alternate, true, vec![egui::Event::PointerMoved(outside)]));
        assert!(!frame(2, profile, alternate, true, up()), "an earlier exit disowns the press");
        assert!(!frame(2, profile, alternate, true, down()));
        assert!(!frame(2, profile, alternate, true, vec![egui::Event::PointerMoved(outside),
            egui::Event::PointerMoved(inside), at_edge(false)]), "batched exit and re-entry");
        assert!(!frame(2, profile, alternate, true, down()));
        assert!(frame(2, profile, alternate, true, up()), "a fresh in-face press still works");
    }
}

#[cfg(test)]
#[test]
fn steam_advanced_sharpness_reveals_passive_tail_without_a_new_focus_target() {
    use super::super::{focus::Place, steam_skin_switch::ActiveSkin};
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    paint::set_reduced_motion_ctx(&ctx, true);
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 480.0));
    let view = egui::Rect::from_min_size(pos2(270.0, 120.0), vec2(340.0, 240.0));
    let theme = ui::Theme::daylight();
    let sharpness = qa_id("perf-profile-sharpness");
    let reset = qa_id("perf-profile-reset");
    for (skin, override_profile) in [
        (ActiveSkin::SteamGameMode, false),
        (ActiveSkin::SteamGameMode, true),
        (ActiveSkin::AuroraDefault, false),
    ] {
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), skin));
        let anchor = if override_profile { reset } else { sharpness };
        let mut section = super::SectionState::default();
        for frame in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                section.focus.current = Some(anchor);
                section.focus.begin(ui, None, false);
                let origin = view.top() - section.scroll.pos;
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut section.focus, clip: view,
                    span: egui::Rangef::new(view.left() + 16.0, view.right() - 16.0),
                    y: origin + 200.0, s: 1.0, active: true, place: Place::Page, open_style: true,
                };
                let step = Step { item: None, delta: 0 };
                assert_eq!(sharpness_step(&mut rows, step, 2), 0);
                assert!(!qa_perf_reset(&mut rows, override_profile));
                assert_eq!(rows.focus.exists(reset), override_profile);
                assert!(rows.focus.exists(sharpness));
                rows.note("Synthetic status");
                let tail = rows.y;
                mark_steam_advanced_tail(&mut rows);
                let footer = super::take_steam_footer(&ctx);
                if skin.is_steam_game_mode() {
                    assert_eq!(footer, Some((anchor, tail)));
                    if frame == 1 {
                        assert!(tail <= view.bottom() - super::STEAM_QAM_FADE);
                        let (rect, place) = rows.focus.focused().unwrap();
                        assert_eq!(place, Place::Page);
                        assert!(view.contains_rect(rect));
                    }
                    let height = rows.y - origin + super::STEAM_QAM_BOTTOM_SPACE;
                    section.reveal_steam_row(view, height, 1.0, false, footer);
                    super::scroll_body(ui, &section.focus, &mut section.scroll, view, height, 0.0, true);
                } else {
                    assert!(footer.is_none());
                    assert_eq!(rows.y, tail);
                }
            });
            textures.finish(&mut out);
        }
    }
}

fn scope_row(rows: &mut DrawerRows<'_>, scope: ProfileScope, state: &client::State) {
    let (kind, icon, color, value) = match scope {
        ProfileScope::PerGame(id) => {
            let name = game_name(state, id);
            let label = if name == id.to_string() {
                t!("Per-game · App {id}", id = id)
            } else {
                t!("Per-game · {name} (#{id})", name = name, id = id)
            };
            (super::ReadoutKind::PerGameProfile, icons::SLIDERS, rows.theme.in_game, label)
        }
        ProfileScope::Global => {
            (super::ReadoutKind::GlobalProfile, icons::GLOBE, rows.theme.accent, t!("Global profile").to_owned())
        }
    };
    if super::is_steam_skin(rows.ui.ctx()) {
        let height = super::super::steam_ui::qam::performance::readout_row_height(
            rows.ui.painter(), rows.span.span(), rows.s, kind, &value,
        ).max(64.0);
        super::draw_steam_performance_readout(rows, "perf-profile-scope", height, kind, &value, false);
        return;
    }
    let rect = rows.next_rect(64.0);
    let (hit, steam_skin) = qa_tile(rows, qa_id("perf-profile-scope"), rect);
    if !rect.intersects(rows.clip) {
        return;
    }
    let s = rows.s;
    let p = rows.ui.painter();
    let palette = SteamSkinPalette::steam_deck_dark();
    let icon_color = if steam_skin && hit.focused { palette.focus_text } else { color };
    let label_fg = if steam_skin && hit.focused { palette.focus_subtext } else { rows.theme.text_dim };
    let value_fg = if steam_skin && hit.focused { palette.focus_text } else { rows.theme.text };
    p.text(
        rect.left_center() + vec2(26.0 * s, 0.0),
        Align2::CENTER_CENTER,
        icon,
        w::font(22.0 * s),
        icon_color,
    );
    let x = rect.left() + 54.0 * s;
    let max_w = (rect.right() - x - 16.0 * s).max(40.0);
    paint::line(
        p,
        pos2(x, rect.top() + 11.0 * s),
        Align2::LEFT_TOP,
        t!("Active profile"),
        w::font_semibold(15.5 * s),
        label_fg,
        max_w,
    );
    paint::line(
        p,
        pos2(x, rect.bottom() - 11.0 * s),
        Align2::LEFT_BOTTOM,
        &value,
        w::font_semibold(18.5 * s),
        value_fg,
        max_w,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w41a_running_1080p_first_screen_and_actual_controller_edit_share_the_profile_header() {
        use crate::bigpicture::{focus::{Dir, Focus, Place}, quick_access as qa, steam_skin_switch::ActiveSkin};
        use egui::{Id, Rangef, Rect};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let game = Some(553420);
        let mut state = client::State::default();
        state.playing = game;
        let mut drawer = qa::QuickAccess::new(0.0, qa::Section::Performance);
        let mut panel = Panel::default();
        panel.store.global.armada_power_profile = Some(PowerProfilePreset::Eco);
        let global = panel.store.global.clone();
        let mut focus = Focus::default();
        let tab = qa::SteamRailTab::Performance.tab_id();
        let toggle = qa_id("perf-profile-per-game");
        let power = qa_id("perf-armada-profile");
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let s = 1.495;
        let layout = qa::rail::compute_qam_layout(screen, s, 1.0, true);
        let banner = qa::qam_banner_top(layout.viewport.top(), layout.viewport.bottom(), s, true);
        let body = banner + 208.0 * s; // pinned running-game banner, scroll offset zero
        assert!(layout.viewport.bottom() - body >= 140.0 * s);
        let viewport = Rect::from_min_max(pos2(layout.content_pane.left(), body),
            pos2(layout.content_pane.right(), qa::qam_viewport_bottom(true, layout.viewport.bottom(), banner, body, s)));
        let pad = qa::steam_qam_content_pad(layout.content_pane.width(), s);
        let span = Rangef::new(viewport.left() + pad, viewport.right() - pad);
        let theme = ui::Theme::daylight();
        let preferred = qa::initial_focus_candidates(qa::Section::Performance, false, game);
        focus.current = Some(tab);
        // A switches the per-game profile, retiring the old Global power
        // receipt. The same header must keep its painted field while unable
        // to offer a mutation target, then register it again after a real
        // current-scope reply and allow the original Down/Right edit.
        let mut old_ticket: Option<ArmadaReadTicket> = None;
        for (i, (press, expected, readback_ready)) in [
            (None, tab, true),
            (Some(qa::Press::Move(Dir::Right)), toggle, true),
            (Some(qa::Press::A), toggle, false),
            (None, toggle, false), // old-scope reply after opening the new view
            (None, toggle, true),  // current-scope readback re-registers the row
            (Some(qa::Press::Move(Dir::Down)), power, true),
            (Some(qa::Press::Move(Dir::Right)), power, true),
        ].into_iter().enumerate() {
            let time = i as f64 + 1.0;
            let scope = panel.armada_owner(&state, game);
            let at = Instant::now();
            panel.armada.bind_view(Some(armada_fixture_view(scope)), i as u64 + 1, false);
            let telemetry = || ArmadaPowerTelemetry {
                profile: Some(ArmadaPowerProfile::Balanced), ..Default::default()
            };
            if i == 3 {
                let late = old_ticket.expect("receipt from the previous Global scope");
                assert_ne!(late.view.owner, scope);
                assert!(!panel.armada.accept(late, Some(armada_fixture_sample(late, at, at, telemetry())), at),
                    "an old-scope reply must not restore a mutation target");
            } else if panel.armada.current_for(scope, at).is_none() {
                let ticket = panel.armada.ticket(at).expect("current controller view");
                assert!(panel.armada.accept(ticket, Some(armada_fixture_sample(ticket, at, at, telemetry())), at));
            }
            if i == 2 {
                old_ticket = Some(panel.armada.current_for(scope, at).expect("old Global receipt before A").ticket);
            }
            let mut passive_row = None;
            if let Some(press) = press { drawer.input(&[(press, false)], time); }
            let pending = std::mem::take(&mut drawer.pending);
            let mut passes = 0;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() }, |ui| {
                // An optional font/layout discard must not replay one physical press.
                let first = passes == 0;
                passes += 1;
                let (_, step, empty) = qa::begin_quick_access_focus(ui, &mut focus, true, qa::rail::RailInput {
                    visible_tabs: &[tab], preferred_entry: &preferred, active_tab: tab, decky_subpage: false,
                    dir: pending.dir.filter(|_| first), pressed: pending.press && first, active: true,
                });
                focus.item(ui, tab, layout.rail_rect, layout.bounds, Place::Bar);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: layout.bounds, span,
                    y: banner + 4.0 * s, s, active: true, place: Place::Bar, open_style: true };
                let (view, stop, fully_visible) = qa::running_banner_rows(&mut rows, &state, 553420, false);
                assert_eq!((view, stop), (false, false));
                assert!(fully_visible, "the pinned running-game stop row is wholly inside the visible drawer");
                rows.place = Place::Page;
                rows.clip = viewport;
                rows.y = body + 6.0 * s;
                let battery = rows.next_rect(66.0);
                rows.focus.item(ui, qa_id("perf-battery"), battery, viewport, Place::Page);
                rows.note("Battery time remaining");
                let edit = panel.profile_header(&mut rows, step, game, &state, true, false);
                let header_bottom = rows.y;
                assert!(edit.apply.is_none(), "this controller flow must not request an unscoped preset");
                let active_scope = panel.armada_owner(&state, game);
                assert_eq!(active_scope.scope, if i < 2 { ProfileScope::Global } else { ProfileScope::PerGame(553420) });
                assert_eq!(panel.armada.current_for(active_scope, Instant::now()).and_then(ArmadaSample::preset).is_some(),
                    readback_ready, "frame {i}: actual scope-matched power readback");
                if !readback_ready {
                    assert_eq!(panel.store.per_game[&553420].profile.armada_power_profile, global.armada_power_profile,
                        "the stale/blocked field never persists a preset edit");
                }
                if empty { focus.end_drawer_entry(&preferred, tab); } else { focus.end(&preferred, tab); }
                assert_eq!(focus.current, Some(expected));
                let saved = focus.current;
                let mut previous_bottom = battery.bottom();
                let mut previous_rect = battery;
                for id in [qa_id("perf-profile-overlay"), toggle, power] {
                    focus.current = Some(id);
                    if id == power && !readback_ready {
                        assert!(focus.focused().is_none() && !focus.exists(power) && !focus.was_steppable(power),
                            "a revoked provider may not leave any power focus/step target");
                        // The 86 CSS field remains on the first screen;
                        // a distinct note now follows its fixed field lane.
                        let rect = Rect::from_min_max(pos2(previous_rect.left(), previous_bottom),
                            pos2(previous_rect.right(), previous_bottom + 86.0 * s));
                        let reason = Rect::from_min_max(rect.left_bottom(),
                            pos2(rect.right(), header_bottom));
                        assert!(reason.is_positive(), "passive reason must advance layout");
                        assert!(rect.intersect(viewport).is_positive(), "disabled first-screen field vanished");
                        passive_row = Some((rect, reason));
                        continue;
                    }
                    let (r, place) = focus.focused().expect("real registered row, not its clipped response");
                    assert_eq!(place, Place::Page);
                    assert!(r.top() >= previous_bottom - 0.01);
                    assert!(r.intersects(viewport) || id == power, "{r:?} outside {viewport:?}");
                    if id == power {
                        assert!(r.intersect(viewport).is_positive() && focus.was_steppable(power),
                            "a fresh receipt must restore the actual visible power control");
                        assert!((r.height() - 86.0 * s).abs() < 0.01);
                        assert!((r.bottom() - header_bottom).abs() < 0.01);
                    }
                    previous_bottom = r.bottom();
                    previous_rect = r;
                }
                focus.current = saved;
            });
            textures.finish(&mut out);
            if let Some((field, note)) = passive_row {
                // Inspect actual clipped paint, not a fake focus rectangle
                // or a synthetic replacement readout.
                for (rect, caption) in [
                    (field, t!("Performance profile")),
                    (field, ArmadaPowerProfile::Eco.label(i18n::language())),
                    (note, qa::steam_perf_unavailable_reason()),
                ] {
                    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                        egui::Shape::Text(text) if text.galley.text() == caption
                        && Rect::from_min_size(text.pos, text.galley.size())
                            .intersect(shape.clip_rect).intersect(rect).intersect(viewport).is_positive())),
                        "frame {i}: disabled field must paint {caption}");
                }
            }
            assert_eq!(panel.store.global, global);
        }
        assert!(panel.store.per_game[&553420].enabled);
        assert!(panel.store.per_game[&553420].profile.armada_power_profile.is_some());
        assert_ne!(panel.store.per_game[&553420].profile.armada_power_profile, global.armada_power_profile);
        assert_eq!(panel.store.per_game[&553420].profile.armada_power_profile,
            Some(preset_from_armada(stepped(&ArmadaPowerProfile::ALL, ArmadaPowerProfile::Eco, 1))),
            "Right steps the inherited Eco selection, not the fresh Balanced device readback");
    }

    #[test]
    fn w52_advanced_power_scope_round_trip_keeps_saved_choices_and_real_readback_separate() {
        use crate::bigpicture::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let mut panel = Panel::default();
        panel.steam_basic_view = false;
        let game = Some(42);
        let mut state = client::State::default();
        state.playing = game;
        panel.store.global.armada_power_profile = Some(PowerProfilePreset::Performance);
        assert!(edit_scope(&mut panel.store, game, game, ScopeEdit::PerGame(true)).0);
        assert!(store_armada_choice(&mut panel.store, game, ArmadaPowerProfile::Eco));
        let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0));
        let theme = ui::Theme::daylight();

        for (per_game, selected) in [(false, ArmadaPowerProfile::Performance),
            (true, ArmadaPowerProfile::Eco), (false, ArmadaPowerProfile::Performance)]
        {
            assert!(edit_scope(&mut panel.store, game, game, ScopeEdit::PerGame(per_game)).0);
            let owner = panel.armada_owner(&state, game);
            armada_fixture_panel_sample(&mut panel, owner, ArmadaPowerTelemetry {
                profile: Some(ArmadaPowerProfile::Balanced), ..Default::default()
            });
            // Paint settled frames after the handoff, not just the checkbox frame.
            for _ in 0..2 {
                let mut focus = Focus::default();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    focus.begin(ui, None, false);
                    let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: screen,
                        span: egui::Rangef::new(30.0, 800.0), y: 20.0, s: 1.0, active: true,
                        place: Place::Page, open_style: true };
                    let edit = panel.profile_header(&mut rows, Step { item: None, delta: 0 }, game, &state, true, false);
                    assert_eq!(edit.displayed_armada, selected);
                    assert!(!edit.changed && !edit.live_edit && edit.apply.is_none());
                });
                textures.finish(&mut out);
                assert_eq!(panel.armada.observed_power_policy_at(owner, Instant::now(), super::super::current_wake_epoch()),
                    Some(ArmadaPowerProfile::Balanced));
                assert_eq!(panel.store.global.armada_power_profile, Some(PowerProfilePreset::Performance));
                assert_eq!(panel.store.per_game[&42].profile.armada_power_profile, Some(PowerProfilePreset::Eco));
            }
        }
    }

    #[test]
    fn w53_basic_advanced_preserve_saved_preset_when_readback_is_pending_or_unavailable() {
        use crate::bigpicture::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        use egui::{Event, Id, Modifiers, PointerButton, Rangef};

        let game = Some(42);
        let mut state = client::State::default();
        state.playing = game;
        let power = qa_id("perf-armada-profile");
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 700.0));
        let viewport = Rect::from_min_max(pos2(260.0, 24.0), pos2(620.0, 650.0));
        let theme = ui::Theme::daylight();
        let reading = || ArmadaPowerTelemetry {
            profile: Some(ArmadaPowerProfile::Balanced), ..Default::default()
        };

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English, i18n::Lang::French] {
            crate::builtin::with_language(lang, || {
                for s in [1.0, 1.5] {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    ui::install_fonts(&ctx);
                    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
                    let mut panel = Panel::default();
                    panel.store.global.armada_power_profile = Some(PowerProfilePreset::Performance);
                    assert!(edit_scope(&mut panel.store, game, game, ScopeEdit::PerGame(true)).0);
                    assert!(store_armada_choice(&mut panel.store, game, ArmadaPowerProfile::Eco));

                    for (per_game, saved) in [
                        (false, ArmadaPowerProfile::Performance),
                        (true, ArmadaPowerProfile::Eco),
                    ] {
                        assert!(edit_scope(&mut panel.store, game, game, ScopeEdit::PerGame(per_game)).0);
                        let owner = panel.armada_owner(&state, game);
                        let global = panel.store.global.clone();
                        let mut focus = Focus::default();
                        let mut pointer = None;

                        for frame in 0..7 {
                            let ready = matches!(frame, 0 | 6);
                            panel.steam_basic_view = matches!(frame, 4 | 5);
                            panel.armada.apply_busy.store(matches!(frame, 2..=5), Ordering::Release);
                            if matches!(frame, 0 | 2 | 6) {
                                armada_fixture_panel_sample(&mut panel, owner, reading());
                            }
                            if frame == 1 {
                                let at = Instant::now().checked_sub(ARMADA_VALID + Duration::from_secs(1)).unwrap();
                                let expired = panel.armada.sample.as_mut().unwrap();
                                expired.ticket.issued = at;
                                expired.read_at = at;
                                expired.finished_at = at;
                                assert!(panel.armada.current_for(owner, Instant::now()).is_none());
                            }
                            let events = if matches!(frame, 2 | 3) {
                                let pos = pointer.expect("fresh face supplies the tap location");
                                vec![Event::PointerMoved(pos), Event::PointerButton {
                                    pos, button: PointerButton::Primary, pressed: frame == 2,
                                    modifiers: Modifiers::NONE,
                                }]
                            } else { vec![] };
                            let mut out = ctx.run_ui(egui::RawInput {
                                focused: true, screen_rect: Some(screen), events, ..Default::default()
                            }, |ui| {
                                focus.current = Some(power);
                                focus.begin(ui, None, frame == 2);
                                let mut body = ui.new_child(egui::UiBuilder::new().max_rect(viewport));
                                body.set_clip_rect(viewport);
                                let mut rows = DrawerRows { ui: &body, theme: &theme, focus: &mut focus,
                                    clip: viewport, span: Rangef::new(284.0, 596.0),
                                    y: if frame == 4 { -400.0 } else { 42.0 }, s,
                                    active: true, place: Place::Page, open_style: true };
                                let step = Step { item: (frame == 1).then_some(power),
                                    delta: if frame == 1 { 1 } else { 0 } };
                                let edit = panel.profile_header(&mut rows, step, game, &state, true, false);
                                assert_eq!(edit.displayed_armada, saved);
                                assert!(!edit.changed && !edit.scope_changed && !edit.live_edit);
                                assert!(edit.apply.is_none() && edit.refresh_sync.is_none());
                                assert_eq!(rows.focus.exists(power), ready);
                                assert_eq!(rows.focus.was_steppable(power), ready);
                                if frame == 0 {
                                    let rect = rows.focus.focused().expect("fresh field is focusable").0;
                                    pointer = Some(pos2(rect.center().x, rect.top() + 56.0 * s));
                                }
                            });
                            textures.finish(&mut out);
                            let text_box = |caption: &str| out.shapes.iter().find_map(|shape| match &shape.shape {
                                egui::Shape::Text(text) if text.galley.text() == caption
                                    && !text.galley.elided && !text.galley.rows.is_empty() => {
                                    let rect = Rect::from_min_size(text.pos, text.galley.size());
                                    (rect.is_positive() && shape.clip_rect.intersect(viewport)
                                        .expand(1.0).contains_rect(rect)).then_some(rect)
                                }
                                _ => None,
                            });
                            let unavailable = super::super::steam_perf_unavailable_reason();
                            let applying = t!("Applying\u{2026}");
                            if frame != 4 {
                                assert!(text_box(t!("Performance profile")).is_some());
                                let name = text_box(saved.label(lang)).expect("saved name remains readable");
                                if ready {
                                    assert!(text_box(unavailable).is_none() && text_box(applying).is_none());
                                } else {
                                    let reason = text_box(if frame == 1 { unavailable } else { applying })
                                        .expect("separate readback reason remains readable");
                                    assert!(name.bottom() <= reason.top(), "status below the saved name");
                                }
                            }
                            assert!(!panel.preset_preview.is_open());
                            assert_eq!(panel.store.global, global);
                            assert_eq!(panel.store.per_game[&42].profile.armada_power_profile,
                                Some(PowerProfilePreset::Eco));
                            assert_eq!(panel.armada.observed_power_policy_at(
                                owner, Instant::now(), super::super::current_wake_epoch()),
                                ready.then_some(ArmadaPowerProfile::Balanced));
                        }
                    }

                    // An unset scope with no evidence must still be unknown.
                    let mut panel = Panel::default();
                    let mut focus = Focus::default();
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        focus.begin(ui, None, false);
                        let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: viewport,
                            span: Rangef::new(284.0, 596.0), y: 42.0, s, active: true,
                            place: Place::Page, open_style: true };
                        let edit = panel.profile_header(&mut rows, Step { item: Some(power), delta: 1 },
                            None, &client::State::default(), true, false);
                        assert!(!edit.changed && !edit.live_edit && edit.apply.is_none());
                        assert!(!rows.focus.exists(power) && !rows.focus.was_steppable(power));
                    });
                    textures.finish(&mut out);
                    let painted = |caption: &str| out.shapes.iter().any(|shape| matches!(&shape.shape,
                        egui::Shape::Text(text) if text.galley.text() == caption));
                    assert!(painted(super::super::steam_perf_unavailable_reason()));
                    assert!(!painted(ArmadaPowerProfile::Balanced.label(lang)));
                    assert!(panel.store.global.armada_power_profile.is_none());
                }
            });
        }
    }

    #[test]
    fn w06_performance_fps_track_never_invents_backend_values() {
        let limits = finite_fps_limits();
        assert!(!limits.contains(&FpsLimit::Off));
        assert_eq!(limits.last(), Some(&FpsLimit::Fps120));
        assert!(limits.windows(2).all(|pair| pair[0].as_u32() < pair[1].as_u32()));
        for value in 24..=120 {
            assert!(limits.contains(&nearest_fps_limit(&limits, value as f32).unwrap()));
        }
        assert_eq!(nearest_fps_limit(&limits, 24.0), limits.first().copied());
    }

    #[test]
    fn w06_performance_dropdown_confirms_actual_controller_option() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1024.0, 640.0));
        let owner = PresetOwner { user: 3, active_app: Some(70), running: Some(70),
            revision: 4, scope: ProfileScope::PerGame(70) };
        let mut menu = PresetDropdown::default();
        menu.open_for(owner, 1);
        for (index, press) in [None, Some(Press::Move(Dir::Down)), Some(Press::A)].into_iter().enumerate() {
            if let Some(press) = press { menu.input(press); }
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                menu.draw(ui, screen, 1.0, ["Eco", "Balanced", "Performance"]);
            });
            textures.finish(&mut out);
            if index < 2 { assert!(menu.is_open()); }
        }
        assert!(!menu.is_open());
        assert_eq!(menu.take_selection(owner), Some(ArmadaPowerProfile::Performance));
        assert_eq!(menu.take_selection(owner), None);
    }

    #[test]
    fn w51_owned_performance_dropdown_keeps_text_scale_and_all_choices_reachable() {
        use super::super::super::steam_ui::qam::performance::preset_dropdown_scale;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 180.0));
        let owner = PresetOwner { user: 3, active_app: Some(70), running: Some(70),
            revision: 4, scope: ProfileScope::PerGame(70) };
        let zoom = 1.5;
        // Fit at least one complete row and scroll. The former four-row
        // cap would shrink this 150% control below its nominal text size.
        let fitted = preset_dropdown_scale(screen, zoom).unwrap();
        assert!(fitted > 1.0 && fitted <= zoom);
        assert!(fitted > screen.height() * 0.85 / 224.0);
        let mut frame = |menu: &mut PresetDropdown, screen, press| {
            if let Some(press) = press { menu.input(press); }
            let mut closed = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                closed = menu.draw(ui, screen, zoom, [
                    "Power saving mode", "Balanced performance", "Performance mode",
                ]);
            });
            textures.finish(&mut out);
            closed
        };
        for (movement, expected) in [
            (Some(Dir::Up), ArmadaPowerProfile::Eco),
            (None, ArmadaPowerProfile::Balanced),
            (Some(Dir::Down), ArmadaPowerProfile::Performance),
        ] {
            let mut menu = PresetDropdown::default();
            menu.open_for(owner, 1);
            assert!(!frame(&mut menu, screen, None));
            if let Some(movement) = movement {
                assert!(!frame(&mut menu, screen, Some(Press::Move(movement))));
                assert!(!frame(&mut menu, screen, None));
            }
            assert!(frame(&mut menu, screen, Some(Press::A)));
            assert_eq!(menu.take_selection(owner), Some(expected));
        }
        let mut menu = PresetDropdown::default();
        menu.open_for(owner, 1);
        assert!(!frame(&mut menu, screen, None));
        assert!(!frame(&mut menu, screen, Some(Press::Move(Dir::Down))));
        assert!(!frame(&mut menu, screen, Some(Press::Move(Dir::Down))));
        assert!(!frame(&mut menu, screen, None));
        assert!(frame(&mut menu, screen, Some(Press::A)));
        assert!(menu.take_selection(owner).is_none());

        // If even one row cannot fit, dismiss without selecting any value.
        let too_narrow = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(20.0, 180.0));
        menu.open_for(owner, 1);
        assert!(frame(&mut menu, too_narrow, Some(Press::A)));
        assert!(menu.take_selection(owner).is_none());
    }

    #[test]
    fn w53_preset_completed_option_rejects_repeat_and_discarded_confirmation() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1024.0, 640.0));
        let owner = PresetOwner { user: 3, active_app: Some(70), running: Some(70),
            revision: 4, scope: ProfileScope::PerGame(70) };
        let mut menu = PresetDropdown::default();
        menu.open_for(owner, 1);
        let labels = ["Eco", "Balanced", "Performance"];
        let input = |events| egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
        let key = |key, pressed, repeat| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat,
            modifiers: egui::Modifiers::NONE,
        };
        // The opening gesture has already been routed to the parent. Seed
        // that real held key while the child paints, without forwarding an A
        // to the child. egui derives repeat from keys_down, not the raw flag.
        let mut out = ctx.run_ui(input(vec![key(egui::Key::Enter, true, false)]), |ui| {
            menu.draw(ui, screen, 1.0, labels);
        });
        textures.finish(&mut out);
        assert!(menu.confirm_paint.is_some());
        menu.input(Press::A);
        let mut normalized_repeat = false;
        let mut out = ctx.run_ui(input(vec![key(egui::Key::Enter, true, true)]), |ui| {
            normalized_repeat = ui.input(|i| i.raw.events.iter().any(|event| matches!(event,
                egui::Event::Key { key: egui::Key::Enter, pressed: true, repeat: true, .. })));
            menu.draw(ui, screen, 1.0, labels);
        });
        textures.finish(&mut out);
        assert!(normalized_repeat, "fixture must dispatch an actual held-key repeat");
        assert!(menu.is_open() && menu.selection.is_none(), "a held key is not a new confirm");

        let mut out = ctx.run_ui(input(vec![key(egui::Key::Enter, false, false)]), |ui| {
            menu.draw(ui, screen, 1.0, labels);
        });
        textures.finish(&mut out);
        assert!(menu.is_open() && menu.selection.is_none(), "release does not confirm");

        menu.input(Press::A);
        let mut out = ctx.run_ui(input(vec![key(egui::Key::Enter, true, false)]), |ui| {
            if ui.ctx().current_pass_index() == 0 {
                menu.draw(ui, screen, 1.0, labels);
                ui.ctx().request_discard("discard a provisionally accepted preset frame");
            }
        });
        textures.finish(&mut out);
        assert_eq!(menu.selection, Some((owner, 1)), "exercise the provisional successful legacy outcome");
        let mut actual = None;
        let mut out = ctx.run_ui(input(vec![]), |ui| { actual = menu.take_selection_after_paint(owner, ui.ctx()); });
        textures.finish(&mut out);
        assert_eq!(actual, None, "late pass replay cannot authorize the in-memory profile intent");
        assert!(menu.selection.is_none());
        for (cancel, origin, expected) in [
            (true, owner, None),
            (false, PresetOwner { revision: owner.revision + 1, ..owner }, None),
            (false, owner, Some(ArmadaPowerProfile::Balanced)),
        ] {
            menu.open_for(owner, 1);
            let mut out = ctx.run_ui(input(vec![key(egui::Key::Enter, false, false)]), |ui| {
                menu.draw(ui, screen, 1.0, labels);
            });
            textures.finish(&mut out);
            assert!(menu.confirm_paint.is_some(), "reopened picker needs fresh complete paint");

            menu.input(Press::A);
            let events = if cancel {
                vec![key(egui::Key::Escape, true, false)]
            } else {
                vec![key(egui::Key::Enter, true, false)]
            };
            let mut out = ctx.run_ui(input(events), |ui| {
                menu.draw(ui, screen, 1.0, labels);
            });
            textures.finish(&mut out);
            assert!(!menu.is_open());
            assert_eq!(menu.selection, (!cancel).then_some((owner, 1)));

            let mut accepted = None;
            let mut out = ctx.run_ui(input(vec![key(egui::Key::Escape, false, false)]), |ui| {
                accepted = menu.take_selection_after_paint(origin, ui.ctx());
            });
            textures.finish(&mut out);
            assert_eq!(accepted, expected, "only a fresh accepted frame from this scope may commit");
            assert!(menu.selection.is_none(), "confirmation receipts are single-use");
        }
    }

    #[test]
    fn m43p_preset_pointer_gate_binds_paint_to_owner_and_visible_geometry() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1024.0, 640.0));
        let owner = PresetOwner { user: 3, active_app: Some(70), running: Some(70),
            revision: 4, scope: ProfileScope::PerGame(70) };
        let global = PresetOwner { active_app: None, running: None, revision: 5,
            scope: ProfileScope::Global, ..owner };
        let pos = screen.center();
        let edge = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE };
        let mut gate = PresetPointerGate::default();
        let mut draw = |owner: Option<PresetOwner>, clip, events| {
            let mut admitted = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events,
                ..Default::default() }, |ui| {
                let layout = owner.map(|owner| PresetConfirmLayout {
                    parent_generation: 1, owner: Some(owner), ui: ui.id(), layer: ui.layer_id(),
                    screen, clip, scale: 1.0_f32.to_bits(),
                    pixels_per_point: ui.ctx().pixels_per_point().to_bits(),
                    text_pct: 100, labels: egui::Id::new("preset-labels"),
                });
                let edges = ui.input(|input| (
                    input.pointer.primary_pressed(), input.pointer.primary_released(), input.pointer.primary_down(),
                ));
                admitted = gate.release(ui.ctx(), layout, edges);
                gate.remember(ui.ctx(), layout);
            });
            textures.finish(&mut out);
            admitted
        };
        let narrow = screen.shrink(36.0);
        for (next_owner, next_clip) in [(Some(global), screen), (Some(owner), narrow), (None, screen)] {
            assert!(!draw(Some(owner), screen, vec![]));
            assert!(!draw(Some(owner), screen, vec![egui::Event::PointerMoved(pos), edge(true)]));
            assert!(!draw(next_owner, next_clip, vec![edge(false)]), "stale contact survived");
        }
        assert!(!draw(Some(global), narrow, vec![]));
        assert!(!draw(Some(global), narrow, vec![edge(true)]));
        assert!(draw(Some(global), narrow, vec![edge(false)]), "fresh release was lost");
        assert!(draw(Some(global), narrow, vec![edge(true), edge(false)]), "fresh quick tap was lost");
        assert!(!draw(Some(global), narrow, vec![edge(false)]), "release cannot arm a contact");
    }

    #[test]
    fn m43p_preset_refit_reveals_current_option_then_accepts_fresh_confirm() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1024.0, 640.0));
        let narrow = Rect::from_center_size(screen.center(), vec2(325.0, 140.0));
        let owner = PresetOwner { user: 3, active_app: Some(70), running: Some(70),
            revision: 4, scope: ProfileScope::PerGame(70) };
        let mut menu = PresetDropdown::default();
        menu.open_for(owner, 2);
        let mut frame = |menu: &mut PresetDropdown, clip, a| {
            if a { menu.input(Press::A); }
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(clip);
                menu.draw(ui, screen, 1.5, ["Eco", "Balanced", "Performance"]);
            });
            textures.finish(&mut out);
        };
        frame(&mut menu, screen, false);
        let selected = menu.focus.current;
        assert_eq!(selected, Some(egui::Id::unique(("sp-dropdown-opt", "", 2usize))));
        frame(&mut menu, narrow, true);
        assert!(menu.is_open() && menu.selection.is_none(), "pre-refit controller intent is retired");
        assert_eq!(menu.focus.current, selected);
        assert!(menu.focus.focused().is_some_and(|(row, _)| narrow.contains_rect(row)),
            "same actual option fully fits after refit, without a D-pad detour");
        frame(&mut menu, narrow, true);
        assert_eq!(menu.take_selection(owner), Some(ArmadaPowerProfile::Performance));
    }

    #[test]
    fn m43p_preset_discards_same_geometry_release_after_owner_changes() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1024.0, 640.0));
        let game = PresetOwner { user: 3, active_app: Some(70), running: Some(70),
            revision: 4, scope: ProfileScope::PerGame(70) };
        let global = PresetOwner { active_app: None, running: None, revision: 5,
            scope: ProfileScope::Global, ..game };
        let mut frame = |menu: &mut PresetDropdown, events, generation| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events,
                ..Default::default() }, |ui| {
                menu.draw_with_backdrop(ui, screen, 1.0, ["Eco", "Balanced", "Performance"],
                    false, Some(generation));
            });
            textures.finish(&mut out);
        };
        let mut menu = PresetDropdown::default();
        menu.open_for(game, 1);
        frame(&mut menu, vec![], 1);
        let pos = menu.focus.focused().expect("real Balanced row").0.center();
        let edge = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE };
        frame(&mut menu, vec![egui::Event::PointerMoved(pos), edge(true)], 1);
        menu.open_for(global, 1);
        frame(&mut menu, vec![edge(false)], 2);
        assert!(menu.is_open() && menu.selection.is_none(), "old Game touch cannot choose Global");
        frame(&mut menu, vec![], 2);
        frame(&mut menu, vec![edge(true)], 2);
        frame(&mut menu, vec![edge(false)], 2);
        assert_eq!(menu.take_selection(global), Some(ArmadaPowerProfile::Balanced));
        assert_eq!(menu.take_selection(global), None);
    }

    #[test]
    fn w06_performance_dropdown_cancels_and_rejects_wrong_session() {
        let owner = PresetOwner { user: 3, active_app: Some(70), running: Some(70),
            revision: 4, scope: ProfileScope::PerGame(70) };
        let mut menu = PresetDropdown::default();
        menu.open_for(owner, 1);
        menu.selection = Some((owner, 2));
        assert_eq!(menu.take_selection(PresetOwner { revision: 5, ..owner }), None);
        assert_eq!(menu.take_selection(owner), None);
        menu.selection = Some((owner, 2));
        assert_eq!(menu.take_selection(owner), Some(ArmadaPowerProfile::Performance));
        menu.selection = Some((owner, 2));
        menu.dismiss();
        assert_eq!(menu.take_selection(owner), None);
    }

    #[test]
    fn w52_native_scaling_pointer_matches_all_five_mode_stops_at_supported_scales() {
        use super::super::{QamPerfEditInput, begin_qam_perf_edits, end_qam_perf_edits, qam_perf_edit_profile};
        use super::super::super::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        // Literal truth order, deliberately independent of the profile enum's wire/storage order.
        let official = [ScalingMode::Auto, ScalingMode::Integer, ScalingMode::Fit, ScalingMode::Stretch, ScalingMode::Fill];
        assert_eq!(QAM_SCALING_MODES, official);
        assert_eq!(ScalingMode::ALL[3], ScalingMode::Fill);
        let item = qa_id("perf-profile-scaling-mode");
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
            let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 650.0));
            let painted = std::cell::Cell::new(None::<egui::Rect>);
            let mut frame = |visit: u64, current: ScalingMode, delta: i32, events: Vec<egui::Event>| {
                let theme = ui::Theme::daylight();
                let mut focus = Focus::default();
                let mut result = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                    focus.current = Some(item);
                    focus.begin(ui, None, false);
                    begin_qam_perf_edits(ui.ctx(), egui::Id::new(("w52-mode", visit)), screen,
                        QamPerfEditInput { eligible: true, focus: Some(item), touch: true, ..Default::default() });
                    qam_perf_edit_profile(ui.ctx(), ProfileScope::PerGame(42), false, false);
                    let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: screen,
                        span: egui::Rangef::new(40.0, 560.0), y: 150.0, s: scale, active: true, place: Place::Page, open_style: true };
                    result = profile_rail(&mut rows, Step { item: Some(item), delta }, "perf-profile-scaling-mode",
                        icons::MONITOR, t!("Scaling mode"), QAM_SCALING_MODES, current, scaling_mode_label, 31);
                    painted.set(ui.ctx().data(|d|
                        d.get_temp::<super::super::QamPerfEditGate>(super::super::qam_perf_edit_key())
                            .and_then(|g| g.current).and_then(|f| f.profile_rails[0]).map(|(_, bar, _, _, _)| bar)));
                    let _ = end_qam_perf_edits(ui.ctx());
                });
                textures.finish(&mut out);
                result
            };
            for (i, &expected) in official.iter().enumerate() {
                let start = if i == 0 { official[1] } else { official[i-1] };
                assert_eq!(frame(1, start, 0, vec![]), None);
                assert_eq!(frame(1, start, if i == 0 { -1 } else { 1 }, vec![]), Some(expected));
                let bar = painted.get().expect("native mode rail");
                let p = pos2(bar.left() + bar.width() * (i as f32 / 4.0), bar.center().y);
                let button = |pressed| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary,
                    pressed, modifiers: egui::Modifiers::NONE };
                assert_eq!(frame(1, start, 0, vec![egui::Event::PointerMoved(p)]), None);
                assert_eq!(frame(1, start, 0, vec![button(true)]), None);
                assert_eq!(frame(1, start, 0, vec![button(false)]), Some(expected));
                assert_eq!(frame(1, start, 0, vec![button(true)]), None);
                assert_eq!(frame(2, start, 0, vec![button(false)]), None, "old visit's release must not select a mode");
            }
        }
    }


    #[test]
    fn w53_m34r_profile_rail_known_index_and_missing_or_disabled_stop_are_exact() {
        use super::super::{QamPerfEditInput, begin_qam_perf_edits, end_qam_perf_edits, qam_perf_edit_profile};
        use super::super::super::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        let item=qa_id("perf-profile-scaling-mode");
        for scale in [1.0,1.5] {
            let ctx=egui::Context::default();
            let mut textures=crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            ctx.data_mut(|d|d.insert_temp(egui::Id::unique("aurora_active_skin"),ActiveSkin::SteamGameMode));
            let screen=egui::Rect::from_min_size(pos2(0.0,0.0),vec2(1000.0,650.0));
            let name=|i:u8|match i {0=>"A",1=>"B",2=>"C",_=>panic!("missing index has no label")};
            let mut frame=|current:u8,allowed:u8,delta:i32,events:Vec<egui::Event>| {
                let theme=ui::Theme::daylight();
                let mut focus=Focus::default();
                let mut result=None;
                let mut painted=None;
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),events,..Default::default()},|ui|{
                    focus.current=Some(item);
                    focus.begin(ui,None,false);
                    begin_qam_perf_edits(ui.ctx(),egui::Id::new("w53-m34r-profile-rail"),screen,
                        QamPerfEditInput{eligible:true,focus:Some(item),touch:true,..Default::default()});
                    qam_perf_edit_profile(ui.ctx(),ProfileScope::PerGame(42),false,false);
                    let mut rows=DrawerRows{ui,theme:&theme,focus:&mut focus,clip:screen,
                        span:egui::Rangef::new(40.0,560.0),y:150.0,s:scale,active:true,place:Place::Page,open_style:true};
                    result=profile_rail(&mut rows,Step{item:Some(item),delta},"perf-profile-scaling-mode",
                        icons::MONITOR,"Synthetic choice",[0u8,1,2],current,name,allowed);
                    painted=ui.ctx().data(|d|
                        d.get_temp::<super::super::QamPerfEditGate>(super::super::qam_perf_edit_key())
                            .and_then(|gate|gate.current).and_then(|frame|frame.profile_rails[0]).map(|(_,bar,_,_,_)|bar));
                    let _=end_qam_perf_edits(ui.ctx());
                });
                textures.finish(&mut out);
                (result,painted)
            };
            // Missing value cannot be mistaken for a zero notch, and no
            // previous witness can turn that absence into a write.
            assert_eq!(frame(99,0b101,1,vec![]),(None,None));
            let (change,bar)=frame(0,0b101,0,vec![]);
            assert_eq!(change,None);
            let bar=bar.expect("known stop zero must still be painted");
            let disabled=bar.center();
            let event=|pressed|egui::Event::PointerButton{pos:disabled,button:egui::PointerButton::Primary,
                pressed,modifiers:egui::Modifiers::NONE};
            assert_eq!(frame(0,0b101,0,vec![egui::Event::PointerMoved(disabled)]).0,None);
            assert_eq!(frame(0,0b101,0,vec![event(true)]).0,None);
            assert_eq!(frame(0,0b101,0,vec![event(false)]).0,None,"disabled pointer stop cannot be selected");
            assert_eq!(frame(0,0b101,0,vec![]).0,None);
            assert_eq!(frame(0,0b101,1,vec![]).0,Some(2),"explicit direction skips the disabled stop");
            let (change,painted)=frame(1,0b101,0,vec![]);
            assert_eq!(change,None);
            assert!(painted.is_some(),"already-selected disabled stop is still known, not silently reset");
            assert_eq!(frame(99,0b101,-1,vec![]),(None,None));
        }
    }

    #[test]
    fn m44t_pixel_release_needs_press_lease() {
        use super::super::{QamPerfEditGate, QamPerfEditInput, begin_qam_perf_edits,
            end_qam_perf_edits, qam_perf_edit_key, qam_perf_edit_profile};
        use super::super::super::steam_skin_switch::ActiveSkin;
        use ScalingFilter::{Fsr, Linear, Nearest};

        let context = NativePerfContext { owner: 7, app: 11, playing_revision: 13 };
        let a = NativePerfTicket { context, connection_generation: 17, output_generation: 19,
            resource_generation: 23, request_id: 0 };
        let b = NativePerfTicket { output_generation: 20, ..a };
        let c = NativePerfTicket { resource_generation: 24, ..b };
        let app = Some(context.app);
        let mut store = ProfileStore::default();
        store.update_active(app, |p| p.scaling_filter = Linear);
        let mut native = NativePerfUi::default();
        native.select(Some(context), Some(1), Some(store.active_profile(app)));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 650.0));
        let item = qa_id("perf-profile-scaling");
        let painted = std::cell::Cell::new(None::<Rect>);
        let mut frame = |lease: Option<NativePerfTicket>, delta, events| {
            let mut result = None;
            let mut focus = Focus::default();
            let theme = ui::Theme::daylight();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                focus.current = Some(item);
                focus.begin(ui, None, false);
                begin_qam_perf_edits(ui.ctx(), Id::unique("m44t-pixel-visit"), screen,
                    QamPerfEditInput { eligible: true, focus: Some(item), touch: true, ..Default::default() });
                qam_perf_edit_profile(ui.ctx(), store.active_scope(app), false, false);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: egui::Rangef::new(40.0, 560.0), y: 150.0, s: 1.42, active: true,
                    place: Place::Page, open_style: true };
                let allowed = qam_filter_mask(&ScalingFilter::PRIMARY_FILTERS, None, lease.is_some());
                result = primary_filter_rail(&mut rows, Step { item: Some(item), delta },
                    store.active_profile(app).scaling_filter, allowed, lease);
                painted.set(ui.ctx().data(|d| d.get_temp::<QamPerfEditGate>(qam_perf_edit_key())
                    .and_then(|g| g.current).and_then(|f| f.profile_rails[1]).map(|(_, bar, _, _, _)| bar)));
                let _ = end_qam_perf_edits(ui.ctx());
            });
            textures.finish(&mut out);
            if let Some(filter) = result { store.update_active(app, |p| p.scaling_filter = filter); }
            let selected = store.active_profile(app);
            native.select(Some(context), Some(1), Some(selected));
            (result, selected.scaling_filter, native.filter_revision)
        };
        let idle = (None, Linear, 0);
        assert_eq!(frame(Some(a), 0, vec![]), idle);
        let bar = painted.get().expect("real filter rail");
        let pixel = bar.center();
        let edge = |pos, pressed| vec![egui::Event::PointerMoved(pos),
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }];
        // Same app, mask, value, rect and focus. Only the true producer changes.
        for (origin, end) in [(a, b), (b, c), (c, NativePerfTicket { connection_generation: 18, ..c })] {
            assert_eq!(frame(Some(origin), 0, edge(pixel, true)), idle);
            assert_eq!(frame(Some(end), 0, edge(pixel, false)), idle, "old Pixel release");
            assert_eq!(painted.get(), Some(bar));
            assert_eq!(frame(Some(end), 0, vec![]), idle, "no replay and no filter revision");
        }
        assert_eq!(frame(Some(a), 0, edge(pixel, true)), idle);
        assert_eq!(frame(Some(b), 0, edge(pixel, true)), idle);
        assert_eq!(frame(Some(b), 0, edge(pixel, false)), idle, "duplicate Down is not a fresh B gesture");
        assert_eq!(frame(Some(a), 0, edge(pixel, true)), idle);
        assert_eq!(frame(None, 0, edge(pixel, false)), idle, "release after native permission was lost");
        assert_eq!(frame(Some(a), 0, vec![]), idle, "reauthorization is not a deferred edit");
        for interruption in [Some(b), None] {
            assert_eq!(frame(Some(a), 0, edge(pixel, true)), idle);
            assert_eq!(frame(interruption, 0, vec![]), idle);
            assert_eq!(frame(Some(a), 0, edge(pixel, false)), idle, "no A → other → A resurrection");
        }
        assert_eq!(frame(Some(b), 0, edge(pixel, true)), idle);
        assert_eq!(frame(Some(b), 0, edge(pixel, false)), (Some(Nearest), Nearest, 1), "fresh B gesture");
        assert_eq!(frame(None, 0, vec![]), (None, Nearest, 1), "losing a lease never rewrites a saved option");
        let left = pos2(bar.left() + 1.0, pixel.y);
        let right = pos2(bar.right() - 1.0, pixel.y);
        assert_eq!(frame(Some(a), 0, vec![]), (None, Nearest, 1));
        assert_eq!(frame(Some(a), 0, edge(right, true)), (None, Nearest, 1));
        assert_eq!(frame(Some(b), 0, edge(right, false)), (Some(Fsr), Fsr, 2));
        assert_eq!(frame(Some(b), 0, vec![]), (None, Fsr, 2));
        assert_eq!(frame(Some(b), 0, edge(left, true)), (None, Fsr, 2));
        assert_eq!(frame(Some(c), 0, edge(left, false)), (Some(Linear), Linear, 3));
        assert_eq!(frame(Some(a), 0, vec![]), (None, Linear, 3));
        assert_eq!(frame(Some(a), 0, edge(pixel, true)), (None, Linear, 3));
        assert_eq!(frame(Some(a), 0, edge(pixel, false)), (Some(Nearest), Nearest, 4), "stable A gesture");
    }

    #[test]
    fn w52_saved_pixel_is_not_migrated_and_real_route_controls_new_selection() {
        use super::super::qam_profile_notch_target;
        let filters = ScalingFilter::PRIMARY_FILTERS;
        for raw in [None, Some("WINE_FULLSCREEN_FSR=1 %command%"), Some("ENABLE_LSFG=1 %command%")] {
            let allowed = qam_filter_mask(&filters, raw, false);
            let pixel = client::perf_profile::scaling_launch_route_for_options(ScalingFilter::Nearest, raw)
                != client::perf_profile::ScalingLaunchRoute::NearestUnavailable;
            assert_eq!(allowed & 0b101, 0b101);
            assert_eq!(allowed & 0b010 != 0, pixel, "take admission from the actual launch route");
            assert_eq!(qam_profile_notch_target(3, 0, allowed, Some(1), 0), pixel.then_some(1));
            assert_eq!(qam_profile_notch_target(3, 0, allowed, None, 1), Some(if pixel { 1 } else { 2 }));
            let mut store = ProfileStore::default();
            store.update_active(None, |p| p.scaling_filter = ScalingFilter::Nearest);
            assert_eq!(qam_profile_notch_target(3, 1, allowed, None, 0), None);
            assert_eq!(store.active_profile(None).scaling_filter, ScalingFilter::Nearest);
            for (delta, expected) in [(-1, ScalingFilter::Linear), (1, ScalingFilter::Fsr)] {
                let next = qam_profile_notch_target(3, 1, allowed, None, delta).unwrap();
                assert_eq!(filters[next], expected);
            }
        }
    }

    #[test]
    fn w52_gpu_confirm_requires_prior_visible_same_candidate_and_generation() {
        use super::super::{QamPerfEditInput, begin_qam_perf_edits, end_qam_perf_edits, qam_perf_edit_profile};
        use super::super::super::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(700.0, 480.0));
        let item = qa_id("perf-gpu-confirm-supported");
        let view = armada_fixture_view(PresetOwner { user: 7, active_app: Some(42), running: Some(42),
            revision: 1, scope: ProfileScope::PerGame(42) });
        let mut frame = |wake: u64, generation: u64, candidate: u16, confirm: bool| {
            let view = ArmadaView { wake, ..view };
            let cap = armada_power::GpuCapability::fixture(&[501, 616], generation, true);
            let theme = ui::Theme::daylight();
            let mut focus = Focus::default();
            let mut committed = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(item);
                focus.begin(ui, None, confirm);
                begin_qam_perf_edits(ui.ctx(), egui::Id::new("w52-confirm"), screen, QamPerfEditInput {
                    eligible: true, focus: Some(item), a: confirm, touch: true, ..Default::default()
                });
                qam_perf_edit_profile(ui.ctx(), ProfileScope::PerGame(42), false, false);
                super::super::qam_perf_gpu_proof(ui.ctx(), GpuEditProof {
                    capability: Some((view, cap.generation.clone(), vec![501,616])), configured: None, observed_manual: None,
                    pending: false, preview: Some(candidate), wake: view.wake,
                });
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: egui::Rangef::new(45.0, 470.0), y: 80.0, s: 1.0, active: true, place: Place::Page, open_style: true };
                committed = qa_button(&mut rows, item, icons::SLIDERS, t!("Confirm"), &telemetry_quantity(candidate,"MHz"), false);
                let _ = end_qam_perf_edits(ui.ctx());
            });
            textures.finish(&mut out);
            committed
        };
        assert!(!frame(5, 7, 501, false));
        assert!(!frame(5, 7, 616, true), "old candidate's A is not authority for the new one");
        assert!(!frame(5, 8, 616, true), "same value after hardware-generation replacement is a new review");
        assert!(!frame(6, 8, 616, true), "same value and device after wake still need a new paint");
        assert!(!frame(6, 8, 616, false), "painting the candidate cannot submit it");
        assert!(frame(6, 8, 616, true), "a separate stable explicit confirm succeeds");
    }

    #[test]
    fn w52_gpu_preview_back_does_not_write_and_shields_buffered_confirm() {
        use super::super::{QuickAccess, Section};
        let mut drawer = QuickAccess::new(1.0, Section::Performance);
        drawer.steam_mode = true;
        let view = armada_fixture_view(PresetOwner { user: 7, active_app: Some(42), running: Some(42),
            revision: 1, scope: ProfileScope::PerGame(42) });
        let cap = armada_power::GpuCapability::fixture(&[501, 616], 7, true);
        let key = (view, cap.generation.clone(), None, None);
        let panel = &mut drawer.perf_profile;
        let before = panel.store.active_profile(Some(42)).manual_gpu_clock_mhz;
        panel.gpu_target_picker.arm(&key, &[501, 616], None);
        panel.gpu_target_picker.browse(-1);
        assert_eq!(panel.gpu_target_picker.preview, Some(501));
        panel.gpu_target_picker.browse(1);
        assert_eq!(panel.gpu_target_picker.preview, Some(616));
        assert_eq!(panel.store.active_profile(Some(42)).manual_gpu_clock_mhz, before);
        drawer.input(&[(Press::B, false)], 2.0);
        drawer.input(&[(Press::A, false), (Press::B, false)], 2.0);
        assert!(drawer.pending.perf_gpu_back && !drawer.pending.press && drawer.closing.is_none());
        assert_eq!(drawer.active_focus().current, Some(qa_id("perf-manual-gpu")));
        assert!(!drawer.perf_profile.gpu_target_picker.armed());
        assert_eq!(drawer.perf_profile.store.active_profile(Some(42)).manual_gpu_clock_mhz, before);
    }

    #[test]
    fn w52_gpu_notch_retires_same_rail_on_provider_or_target_change() {
        use super::super::{QamPerfEditInput, begin_qam_perf_edits, end_qam_perf_edits, qam_perf_edit_profile};
        use super::super::super::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        // Step and pointer calls share this cache without borrowing the frame closure mutably.
        let textures = std::cell::RefCell::new(crate::test_textures::FrameTextures::default());
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 640.0));
        let item = qa_id("perf-gpu-mhz");
        let view = armada_fixture_view(PresetOwner {
            user: 7, active_app: Some(42), running: Some(42), revision: 1,
            scope: ProfileScope::PerGame(42),
        });
        let painted_bar = std::cell::Cell::new(None::<egui::Rect>);
        let frame = |generation: u64, targets: &[u16], delta: i32, events: Vec<egui::Event>| {
            let cap = armada_power::GpuCapability::fixture(targets, generation, true);
            let theme = ui::Theme::daylight();
            let mut focus = Focus::default();
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                focus.current = Some(item);
                focus.begin(ui, None, false);
                begin_qam_perf_edits(ui.ctx(), egui::Id::new("w52-gpu-same-view"), screen,
                    QamPerfEditInput { eligible: true, focus: Some(item), touch: true, ..Default::default() });
                qam_perf_edit_profile(ui.ctx(), ProfileScope::PerGame(42), false, false);
                super::super::qam_perf_gpu_proof(ui.ctx(), GpuEditProof {
                    capability: Some((view, cap.generation.clone(), targets.to_vec())),
                    configured: Some(targets[0]), observed_manual: Some((true, targets[0])),
                    pending: false, preview: None, wake: view.wake,
                });
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: egui::Rangef::new(40.0, 560.0), y: 150.0, s: 1.5,
                    active: true, place: Place::Page, open_style: true,
                };
                result = profile_notch_slider(&mut rows, Step { item: Some(item), delta },
                    ProfileNotch::GpuClock, "GPU clock target", "501 MHz", targets.len(), 0, None);
                painted_bar.set(ui.ctx().data(|d|
                    d.get_temp::<super::super::QamPerfEditGate>(super::super::qam_perf_edit_key())
                        .and_then(|gate| gate.current)
                        .and_then(|frame| frame.gpu_rail).map(|(_, bar, _)| bar)));
                let _ = end_qam_perf_edits(ui.ctx());
            });
            textures.borrow_mut().finish(&mut out);
            result
        };
        let step = |generation, targets: &[u16], delta| frame(generation, targets, delta, vec![]);
        assert_eq!(step(1, &[501, 616], 0), None);
        assert_eq!(step(1, &[501, 616], 1), Some(1));
        assert_eq!(step(2, &[501, 616], 1), None, "identical target text is not the same provider generation");
        assert_eq!(step(2, &[501, 616], 1), Some(1));
        assert_eq!(step(2, &[501, 734], 1), None, "same slot and count, different actual target set");
        assert_eq!(step(2, &[501, 734], 1), Some(1));
        assert_eq!(step(1, &[501, 616], 1), None, "returning to old-looking capability is a new paint");
        assert_eq!(step(1, &[501, 616], 1), Some(1));

        // Take the actual production painter's rail point, not a guessed field.
        let bar = painted_bar.get().expect("real GPU rail painted");
        let point = egui::pos2(bar.right() - 1.0, bar.center().y);
        let pointer = |pressed| egui::Event::PointerButton {
            pos: point, button: egui::PointerButton::Primary, pressed,
            modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(frame(1, &[501, 616], 0, vec![egui::Event::PointerMoved(point)]), None);
        assert_eq!(frame(1, &[501, 616], 0, vec![pointer(true)]), None);
        assert_eq!(frame(2, &[501, 616], 0, vec![pointer(false)]), None,
            "old held pointer cannot commit to a replacement generation");
        assert_eq!(step(2, &[501, 616], 0), None);
        assert_eq!(frame(2, &[501, 616], 0, vec![pointer(true)]), None);
        assert_eq!(frame(2, &[501, 616], 0, vec![pointer(false)]), Some(1),
            "fresh same-generation real rail release still selects the target");
    }

    #[test]
    fn w53_gpu_notch_physical_hold_cannot_cross_profiles_and_respects_sparse_bounds() {
        use crate::bigpicture::{focus::{Dir, Place}, input, quick_access as qa, steam_skin_switch::ActiveSkin};
        use crate::bigpicture::steam_ui::qam::performance::{gpu_exact_notch, gpu_notch_target};
        use egui::{Event, Id, Key, Modifiers, Rangef, RawInput, Rect};

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0, 1.25, 1.5] {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    ui::install_fonts(&ctx);
                    crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
                    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
                    let mut pad = input::qam_fps_test_sender(&ctx);
                    let right = client::LauncherPadSample { id: 19, buttons: 0x0008, ..Default::default() };
                    let neutral = client::LauncherPadSample { buttons: 0, ..right };
                    let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(1400.0, 850.0));
                    let item = qa_id("perf-gpu-mhz");
                    let targets = [345, 515, 724, 975, 1150];
                    let labels: Vec<_> = targets.iter().map(|mhz| telemetry_quantity(mhz, "MHz")).collect();
                    let ticks: Vec<_> = labels.iter().map(String::as_str).collect();
                    let title = t!("GPU clock target");
                    let mut draw = |game: AppId, selected: u16, focused: bool, delta: i32,
                        from_pad: bool, events: Vec<Event>| {
                        let scope = ProfileScope::PerGame(game);
                        let view = armada_fixture_view(PresetOwner {
                            user: 7, active_app: Some(game), running: Some(game), revision: 1, scope,
                        });
                        let cap = armada_power::GpuCapability::fixture(&targets, 1, true);
                        let index = gpu_exact_notch(&targets, selected).expect("real saved target");
                        let caption = telemetry_quantity(selected, "MHz");
                        let theme = ui::Theme::daylight();
                        let mut focus = Focus::default();
                        let mut result = None;
                        let mut rail = None;
                        let mut out = ctx.run_ui(RawInput { screen_rect: Some(bounds), events, ..Default::default() }, |ui| {
                            focus.current = focused.then_some(item);
                            focus.begin(ui, None, false);
                            let pad_dir = (from_pad && delta != 0)
                                .then_some(if delta < 0 { Dir::Left } else { Dir::Right });
                            qa::begin_qam_perf_edits(ui.ctx(), Id::new("w53-gpu-same-drawer"), bounds,
                                qa::QamPerfEditInput {
                                    eligible: true, focus: focused.then_some(item), track_pad: true, pad_dir,
                                    touch: delta == 0, ..Default::default()
                                });
                            qa::qam_perf_edit_profile(ui.ctx(), scope, false, false);
                            qa::qam_perf_gpu_proof(ui.ctx(), GpuEditProof {
                                capability: Some((view, cap.generation.clone(), targets.to_vec())),
                                configured: Some(selected), observed_manual: Some((true, targets[0])),
                                pending: false, preview: None, wake: view.wake,
                            });
                            let mut rows = DrawerRows {
                                ui, theme: &theme, focus: &mut focus, clip: bounds,
                                span: Rangef::new(60.0, 60.0 + 600.0 * scale), y: 100.0,
                                s: scale, active: true, place: Place::Page, open_style: true,
                            };
                            result = profile_notch_slider(&mut rows, Step { item: Some(item), delta },
                                ProfileNotch::GpuClock, title, &caption, targets.len(), index, Some(&ticks))
                                .and_then(|next| gpu_notch_target(&targets, next));
                            rail = rows.ui.ctx().data(|d| {
                                d.get_temp::<qa::QamPerfEditGate>(qa::qam_perf_edit_key())
                                    .and_then(|gate| gate.current).and_then(|frame| frame.gpu_rail)
                            });
                            let _ = qa::end_qam_perf_edits(rows.ui.ctx());
                        });
                        textures.finish(&mut out);
                        let (painted_item, bar, visible) = rail.expect("production GPU rail");
                        assert_eq!(painted_item, item);
                        assert!(bar.is_positive() && visible.contains_rect(bar));
                        for (i, expected) in labels.iter().enumerate() {
                            assert_eq!(gpu_notch_target(&targets, i), Some(targets[i]));
                            assert!(visible.contains(pos2(bar.left() + bar.width() * i as f32
                                / (targets.len() - 1) as f32, bar.center().y)));
                            assert!(out.shapes.iter().any(|shape| match &shape.shape {
                                egui::Shape::Text(text) if text.galley.text() == expected.as_str() =>
                                    !text.galley.elided && shape.clip_rect.expand(0.1)
                                        .contains_rect(text.galley.mesh_bounds.translate(text.pos.to_vec2())),
                                _ => false,
                            }), "exact sparse target label must remain visible: {expected}");
                        }
                        assert!(out.shapes.iter().any(|shape| match &shape.shape {
                            egui::Shape::Text(text) if text.galley.text() == title =>
                                !text.galley.elided && shape.clip_rect.expand(0.1)
                                    .contains_rect(text.galley.mesh_bounds.translate(text.pos.to_vec2())),
                            _ => false,
                        }), "localized GPU title remains visible");
                        result
                    };
                    assert_eq!(draw(101, 515, true, 0, false, vec![]), None);
                    pad(&right, true);
                    assert_eq!(draw(101, 515, true, 1, true, vec![]), Some(724));
                    pad(&right, true);
                    assert_eq!(draw(101, 724, true, 1, true, vec![]), None, "own edit settles first");
                    pad(&right, true);
                    assert_eq!(draw(101, 724, true, 1, true, vec![]), Some(975), "same rail keeps its own hold");

                    // Equal-looking rail in another game, then return. All
                    // old directional packets remain ineligible after both
                    // views have painted, not merely the transition frame.
                    for game in [202, 101] {
                        for _ in 0..3 {
                            pad(&right, true);
                            assert_eq!(draw(game, 975, true, 1, true, vec![]), None);
                        }
                    }
                    pad(&neutral, false);
                    pad(&right, true);
                    assert_eq!(draw(101, 975, true, 1, true, vec![]), Some(1150));
                    pad(&right, true);
                    assert_eq!(draw(101, 1150, true, 1, true, vec![]), None);
                    pad(&right, true);
                    assert_eq!(draw(101, 1150, true, 1, true, vec![]), None, "manual cap never wraps");
                    assert_eq!(draw(101, 1150, false, 0, false, vec![]), None);
                    assert_eq!(draw(101, 975, true, 0, false, vec![]), None);
                    pad(&right, true);
                    assert_eq!(draw(101, 975, true, 1, true, vec![]), None, "focus return cannot revive that hold");
                    pad(&neutral, false);

                    let key = |pressed, repeat| Event::Key {
                        key: Key::ArrowLeft, physical_key: None, pressed, repeat, modifiers: Modifiers::NONE,
                    };
                    assert_eq!(draw(101, 975, true, -1, false, vec![key(true, false)]), Some(724));
                    for _ in 0..3 {
                        assert_eq!(draw(202, 724, true, -1, false, vec![key(true, true)]), None);
                    }
                    assert_eq!(draw(202, 724, true, 0, false, vec![key(false, false)]), None);
                    assert_eq!(draw(202, 724, true, -1, false, vec![key(true, false)]), Some(515));
                }
            });
        }
    }


    #[test]
    fn w40_gpu_pending_native_row_allows_only_removing_the_saved_override() {
        use super::super::{QamPerfEditInput, begin_qam_perf_edits, end_qam_perf_edits, qam_perf_edit_profile};
        use super::super::super::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 640.0));
        let item = qa_id("perf-manual-gpu");
        let mut selected = Some(734);
        let mut frame = |active, delta| {
            let theme = ui::Theme::daylight();
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(item);
                focus.begin(ui, None, false);
                begin_qam_perf_edits(ui.ctx(), egui::Id::new("w40-gpu-pending"), screen,
                    QamPerfEditInput { eligible: active, focus: Some(item), a: false, touch: false, ..Default::default() });
                qam_perf_edit_profile(ui.ctx(), ProfileScope::PerGame(42), false, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: egui::Rangef::new(40.0, 560.0), y: 150.0, s: 1.5,
                    active, place: Place::Page, open_style: true,
                };
                release_only_gpu_rows(&mut rows, Step { item: Some(item), delta }, &mut selected, true,
                    super::super::current_wake_epoch());
                let _ = end_qam_perf_edits(ui.ctx());
            });
            textures.finish(&mut out);
            selected
        };
        assert_eq!(frame(false, -1), Some(734));
        assert_eq!(frame(true, 0), Some(734));  // reveal/settle is not an edit
        assert_eq!(frame(true, 1), Some(734));  // cannot select another target
        assert_eq!(frame(true, -1), None);      // release preference only
        assert_eq!(frame(true, 1), None);       // unresolved removal cannot re-arm
    }

    #[test]
    fn w40a_scrolling_game_power_confirm_steps_and_save_are_scoped() {
        use super::super::{QamPerfEditInput, begin_qam_perf_edits, end_qam_perf_edits, qam_perf_edit_profile};
        use super::super::super::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 420.0));
        let toggle = qa_id("perf-profile-per-game");
        let power = qa_id("perf-armada-profile");
        let none = (None, (0, false), None);
        let mut frame = |item, active, bottom, confirm, delta, on, scope| {
            let theme = ui::Theme::daylight();
            let mut focus = Focus::default();
            let mut result = none;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(item);
                focus.begin(ui, None, confirm);
                let clip = egui::Rect::from_min_max(screen.min, pos2(screen.right(), bottom));
                begin_qam_perf_edits(ui.ctx(), egui::Id::new(("w26-test-owner", 553420)), clip,
                    QamPerfEditInput { eligible: active, focus: Some(item), a: confirm, touch: true, ..Default::default() });
                qam_perf_edit_profile(ui.ctx(), scope, false, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip,
                    span: egui::Rangef::new(40.0, 560.0), y: 150.0, s: 1.5,
                    active, place: Place::Page, open_style: true,
                };
                let step = Step { item: Some(item), delta };
                result.0 = qa_toggle(&mut rows, step, toggle, icons::TAG, "fixture", on);
                result.1 = armada_power_choice(&mut rows, step, "fixture");
                result.2 = end_qam_perf_edits(ui.ctx()).map(|(id, _)| id);
            });
            textures.finish(&mut out);
            assert!(focus.was_steppable(toggle));
            result
        };
        let global_scope = ProfileScope::Global;
        // A is deliberately delivered to Focus even while the drawer is inactive.
        assert_eq!(frame(toggle, false, 48.0, true, 0, false, global_scope), none);
        assert_eq!(frame(power, false, 48.0, true, 0, false, global_scope), none);
        assert_eq!(frame(toggle, true, 360.0, false, 0, false, global_scope), none);
        assert_eq!(frame(toggle, true, 360.0, false, -1, true, global_scope),
            (Some(false), (0, false), None));
        assert_eq!(frame(toggle, true, 360.0, false, 1, false, global_scope),
            (Some(true), (0, false), None));

        let game = Some(553420);
        let mut panel = Panel::default();
        let global = panel.store.global.clone();
        assert_eq!(frame(toggle, true, 48.0, true, 0, false, global_scope),
            (None, (0, false), Some(toggle)), "hidden A: reveal only, zero writes");
        assert_eq!(frame(toggle, true, 180.0, true, 0, false, global_scope),
            (None, (0, false), Some(toggle)), "150% clipped row: reveal only");
        assert_eq!(frame(toggle, true, 360.0, true, 0, false, global_scope), none,
            "first fully visible paint is not a stable frame");
        assert_eq!(frame(toggle, true, 360.0, false, 0, false, global_scope), none,
            "swallowed A is not replayed");
        assert_eq!(panel.store.active_scope(game), global_scope);
        assert_eq!(panel.store.global, global);
        let (on, other, reveal) = frame(toggle, true, 360.0, true, 0, false, global_scope);
        assert_eq!((on, other, reveal), (Some(true), (0, false), None));
        assert!(edit_scope(&mut panel.store, game, game, ScopeEdit::PerGame(on.unwrap())).0);
        let per_game = ProfileScope::PerGame(553420);
        assert_eq!(panel.store.active_scope(game), per_game);
        assert_eq!(frame(power, true, 360.0, false, 1, true, per_game), none,
            "old scope cannot authorize the first step under PerGame");
        // Steam-skin confirm opens the preset preview; it never supplies a write delta.
        assert_eq!(frame(power, true, 360.0, true, 0, true, per_game),
            (None, (0, true), None));
        let (other_toggle, (delta, preview), reveal) = frame(power, true, 360.0, false, 1, true, per_game);
        assert_eq!((other_toggle, delta, preview, reveal), (None, 1, false, None));
        let next = stepped(&ArmadaPowerProfile::ALL, ArmadaPowerProfile::Balanced, delta);
        assert_ne!(next, ArmadaPowerProfile::Balanced);
        assert!(store_armada_choice(&mut panel.store, game, next));
        assert_eq!(panel.store.global, global);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROFILES_FILENAME);
        let rev = panel.saver.enqueue(path.clone(), &ProfileStore::default(), LoadStatus::Missing, &panel.store, None).unwrap();
        panel.saver.flush();
        assert!(panel.saver.committed(rev));
        let (saved, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Loaded);
        assert_eq!(saved.global, global);
        assert!(saved.per_game[&553420].enabled);
        assert_eq!(saved.per_game[&553420].profile.armada_power_profile, Some(preset_from_armada(next)));
    }

    #[test]
    fn w26b_panel_watts_use_real_pack_and_never_promote_charge_or_sentinel() {
        use super::super::super::perf_hud_layout::{PackReadout, instant_supply_mw};
        let sample = |primary, uv, ua| instant_supply_mw(|key| match key {
            "POWER_NOW" => primary, "VOLTAGE_NOW" => uv, "CURRENT_NOW" => ua, _ => None,
        });
        let show = |mw, charging, ac| system_draw_readout(PackReadout::new(mw, None, charging, ac));
        for mw in [sample(Some("8000000"), None, None), sample(None, Some("4000000"), Some("-2000000"))] {
            assert_eq!(mw, Some(8000));
            assert!(show(mw, Some(false), Some(false)).unwrap().contains("8.0"));
            assert_eq!(show(mw, Some(true), Some(true)), None);
        }
        assert_eq!(sample(Some("4294967295"), Some("4000000"), Some("2000000")), None);
        assert_eq!(show(None, Some(false), Some(false)), None);
        assert_eq!(show(Some(8000), Some(false), None), None);
    }

    #[test]
    fn narrow_telemetry_wraps_between_readings_and_keeps_units_together() {
        let rpm = telemetry_quantity(2400, "RPM");
        let mhz = telemetry_quantity(800, "MHz");
        assert_eq!(rpm, "2400\u{00A0}RPM");
        assert_eq!(mhz, "800\u{00A0}MHz");
        let parts = vec![rpm, "调速器：按需".to_owned(), mhz];
        let count = |s: &str| s.chars().count() as f32;
        assert_eq!(telemetry_lines(&parts, 10.0, count), parts);
        assert_eq!(telemetry_lines(&parts, 80.0, count), vec![parts.join(" · ")]);
        assert_eq!(scheduler_readout(false), t!("LAVD CPU scheduler: {state}", state = t!("Off")));
    }

    use client::perf_profile::{
        GameProfileEntry, PROFILES_FILENAME, build_runtime_env, clear_runtime_overrides, is_protected_env_key,
        merge_runtime_env,
    };

    #[cfg(target_os = "linux")]
    #[test]
    fn late_a_and_relaunch_receipts_cannot_replace_b_or_home_readback() {
        use client::armada_session::parse_perf_state_str as parse;
        use client::perf_profile::ArmadaScopeReceipt as R;
        let a = ReceiptTag { owner: 7, login: 17, running: Some(11), revision: 10, expected: ProfileScope::PerGame(11) };
        let b = ReceiptTag { running: Some(22), revision: 11, expected: ProfileScope::Global, ..a };
        let home = ReceiptTag { running: None, revision: 12, expected: ProfileScope::Global, ..a };
        let new_a = ReceiptTag { revision: 13, ..a };
        let a_file = parse(r#"{"override":{"appid":"11","pid":110},"global":{"nice":0}}"#).unwrap();
        let clean = parse(r#"{"override":null,"global":{"nice":0}}"#).unwrap();
        let mut probe = ScopeReceiptProbe::default();
        probe.bind(a);
        probe.accept(a, Ok(Some(a_file.clone())));
        assert_eq!(probe.last, Some(R::OverrideFor(11)));
        probe.bind(b);
        probe.accept(a, Ok(Some(a_file.clone())));
        assert!(probe.last.is_none());
        probe.accept(b, Ok(Some(a_file.clone())));
        assert_eq!(probe.last, Some(R::OtherOverride(11)));
        probe.accept(b, Ok(Some(clean.clone())));
        assert_eq!(probe.last, Some(R::GlobalRestored));
        probe.bind(home);
        probe.accept(b, Ok(Some(clean.clone())));
        assert!(probe.last.is_none());
        probe.accept(home, Err("unavailable".into()));
        assert_eq!(probe.last, Some(R::Unconfirmed));
        probe.accept(home, Ok(Some(clean)));
        // The actual A -> global restoration was already observed while B ran.
        assert_eq!(probe.last, Some(R::GlobalObserved));
        probe.bind(new_a);
        probe.accept(a, Ok(Some(a_file)));
        assert!(probe.last.is_none());
    }

    #[test]
    fn per_game_profiles_are_strictly_isolated_by_app_id() {
        let mut store = ProfileStore::default();
        store.update_active(None, |p| {
            p.fps_limit = FpsLimit::Fps60;
            p.refresh_target = RefreshTarget::Hz120;
        });

        // App 100 enables per-game profile (seeded from global) and customizes it.
        assert!(store.set_per_game_enabled(100, true));
        assert_eq!(store.active_scope(Some(100)), ProfileScope::PerGame(100));
        assert_eq!(store.active_profile(Some(100)).fps_limit, FpsLimit::Fps60);

        assert!(store.update_active(Some(100), |p| {
            p.fps_limit = FpsLimit::Fps40;
            p.allow_tearing = true;
            p.overlay_level = OverlayLevel::Detailed;
            p.scaling_filter = ScalingFilter::Fsr;
        }));

        // Global profile remains untouched.
        assert_eq!(store.active_scope(None), ProfileScope::Global);
        assert_eq!(store.active_profile(None).fps_limit, FpsLimit::Fps60);
        assert!(!store.active_profile(None).allow_tearing);
        assert_eq!(store.active_profile(None).overlay_level, OverlayLevel::Off);
        assert_eq!(store.active_profile(None).scaling_filter, ScalingFilter::Linear);

        // App 200 has no per-game profile and sees global, never App 100's overrides.
        assert_eq!(store.active_scope(Some(200)), ProfileScope::Global);
        assert_eq!(store.active_profile(Some(200)), store.global);

        // App 200 enables its own per-game profile independently.
        assert!(store.set_per_game_enabled(200, true));
        assert!(store.update_active(Some(200), |p| {
            p.fps_limit = FpsLimit::Fps90;
            p.scaling_filter = ScalingFilter::Nearest;
        }));
        assert_eq!(store.active_profile(Some(100)).fps_limit, FpsLimit::Fps40);
        assert_eq!(store.active_profile(Some(200)).fps_limit, FpsLimit::Fps90);
        assert_eq!(store.active_profile(Some(100)).scaling_filter, ScalingFilter::Fsr);
        assert_eq!(store.active_profile(Some(200)).scaling_filter, ScalingFilter::Nearest);

        // Invalid AppID 0 is ignored and always resolves to Global.
        assert!(!store.set_per_game_enabled(0, true));
        assert_eq!(store.active_scope(Some(0)), ProfileScope::Global);
    }

    #[test]
    fn disabling_per_game_or_switching_games_resets_to_global_without_leakage() {
        let mut store = ProfileStore::default();
        assert!(store.set_per_game_enabled(420, true));
        assert!(store.update_active(Some(420), |p| {
            p.fps_limit = FpsLimit::Fps45;
            p.refresh_target = RefreshTarget::Hz60;
            p.allow_tearing = true;
            p.overlay_level = OverlayLevel::Fps;
        }));

        // Switching from App 420 to App 730 (no per-game profile) falls back immediately.
        let mut panel = Panel::default();
        panel.loaded = true;
        panel.store = store.clone();
        assert!(panel.observe_app(Some(420)));
        assert_eq!(panel.store.active_scope(Some(420)), ProfileScope::PerGame(420));

        assert!(panel.observe_app(Some(730)));
        assert_eq!(panel.store.active_scope(Some(730)), ProfileScope::Global);
        assert_eq!(panel.store.active_profile(Some(730)), PerformanceProfile::default());

        // Exiting back to launcher (None) also resets cleanly to Global.
        assert!(panel.observe_app(None));
        assert_eq!(panel.store.active_scope(None), ProfileScope::Global);
        assert_eq!(panel.store.active_profile(None), PerformanceProfile::default());

        // Turning off "Use per-game profile" for App 420 falls back to Global.
        assert!(panel.store.set_per_game_enabled(420, false));
        assert_eq!(panel.store.active_scope(Some(420)), ProfileScope::Global);
        assert_eq!(panel.store.active_profile(Some(420)), PerformanceProfile::default());

        // Editing while per-game is off updates Global, not App 420's disabled snapshot.
        assert!(panel.store.update_active(Some(420), |p| p.fps_limit = FpsLimit::Fps30));
        assert_eq!(panel.store.global.fps_limit, FpsLimit::Fps30);
        // Re-enabling App 420 restores its own saved 45 FPS profile.
        assert!(panel.store.set_per_game_enabled(420, true));
        assert_eq!(panel.store.active_profile(Some(420)).fps_limit, FpsLimit::Fps45);

        // Session invalidation clears loaded/active-app state cleanly.
        panel.invalidate();
        assert!(!panel.loaded);
        assert_eq!(panel.last_app, None);
    }

    #[test]
    fn atomic_json_roundtrip_and_corrupt_file_safe_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(PROFILES_FILENAME);

        // Missing file loads defaults cleanly.
        let (store, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Missing);
        assert_eq!(store, ProfileStore::default());

        // Save customized global + per-game store atomically and reload.
        let mut saved = ProfileStore::default();
        saved.global.fps_limit = FpsLimit::Fps60;
        saved.global.refresh_target = RefreshTarget::Hz120;
        saved.set_per_game_enabled(1091500, true);
        saved.update_active(Some(1091500), |p| {
            p.fps_limit = FpsLimit::Fps40;
            p.allow_tearing = true;
            p.overlay_level = OverlayLevel::Detailed;
            p.scaling_filter = ScalingFilter::Fsr;
        });
        // Insert invalid app 0 directly to verify sanitize strips it on save.
        saved.per_game.insert(0, GameProfileEntry { enabled: true, profile: PerformanceProfile::default() });
        save_to_path(&path, &saved).unwrap();

        // No leftover temp files in directory.
        let entries: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![PROFILES_FILENAME.to_owned()]);

        let (loaded, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Loaded);
        assert!(!loaded.per_game.contains_key(&0));
        assert_eq!(loaded.global.fps_limit, FpsLimit::Fps60);
        assert_eq!(loaded.active_profile(Some(1091500)).fps_limit, FpsLimit::Fps40);
        assert!(loaded.active_profile(Some(1091500)).allow_tearing);
        assert_eq!(loaded.active_profile(Some(1091500)).overlay_level, OverlayLevel::Detailed);
        assert_eq!(loaded.active_profile(Some(1091500)).scaling_filter, ScalingFilter::Fsr);

        // Corrupt JSON, truncated JSON, invalid types, and binary garbage all fall back safely.
        for bad in [
            b"{not valid json".as_slice(),
            b"{\"version\": 1, \"global\": {\"fps_limit\": \"999\"}}".as_slice(),
            b"".as_slice(),
            [0xFFu8, 0xFE, 0x00, 0x01].as_slice(),
        ] {
            std::fs::write(&path, bad).unwrap();
            let (fallback, status) = load_from_path(&path);
            assert_eq!(status, LoadStatus::CorruptFallback);
            assert_eq!(fallback, ProfileStore::default());
        }
    }

    #[test]
    fn env_export_preserves_auto_hdr_plugins_and_never_touches_npu_power() {
        let mut baseline = BTreeMap::new();
        // Auto-HDR & Wayland display stack.
        baseline.insert("DXVK_HDR".into(), "1".into());
        baseline.insert("PROTON_ENABLE_HDR".into(), "1".into());
        baseline.insert("ENABLE_HDR_WSI".into(), "1".into());
        baseline.insert("WINE_ENABLE_HDR".into(), "1".into());
        baseline.insert("VK_HDR_ENABLE".into(), "1".into());
        baseline.insert("WAYLANDDRV_PRIMARY_MONITOR".into(), "DP-1".into());
        // Armada Control & read-only NPU marker.
        baseline.insert("ARMADA_PROFILE".into(), "balanced".into());
        baseline.insert("ODIN_NPU_POWER_MODE".into(), "readonly-stock".into());

        // Default profile emits zero overrides and preserves baseline bit-for-bit.
        assert!(build_runtime_env(&PerformanceProfile::default(), &baseline).is_empty());
        assert_eq!(merge_runtime_env(&PerformanceProfile::default(), &baseline), baseline);

        // Full profile with FPS limit, refresh target, tearing, detailed overlay, and FSR.
        let full = PerformanceProfile {
            fps_limit: FpsLimit::Fps40,
            refresh_target: RefreshTarget::Hz120,
            allow_tearing: true,
            overlay_level: OverlayLevel::Detailed,
            scaling_filter: ScalingFilter::Fsr,
            sharpness: 3,
            ..Default::default()
        };
        let overrides = build_runtime_env(&full, &baseline);
        assert_eq!(overrides.get("MANGOHUD").map(String::as_str), Some("1"));
        assert_eq!(overrides.get("AURORA_PERF_FPS_LIMIT").map(String::as_str), Some("40"));
        assert_eq!(overrides.get("AURORA_PERF_REFRESH_HZ").map(String::as_str), Some("120"));
        assert_eq!(overrides.get("AURORA_PERF_ALLOW_TEARING").map(String::as_str), Some("1"));
        assert_eq!(overrides.get("MESA_VK_WSI_PRESENT_MODE").map(String::as_str), Some("immediate"));
        assert_eq!(overrides.get("AURORA_PERF_SCALING_FILTER").map(String::as_str), Some("fsr"));
        assert_eq!(overrides.get("WINE_FULLSCREEN_FSR").map(String::as_str), Some("1"));
        assert_eq!(overrides.get("AURORA_PERF_SHARPNESS").map(String::as_str), Some("3"));
        assert_eq!(overrides.get("WINE_FULLSCREEN_FSR_STRENGTH").map(String::as_str), Some("2"));
        let mh = overrides.get("MANGOHUD_CONFIG").unwrap();
        assert!(mh.contains("fps_limit=40") && mh.contains("cpu_stats") && mh.contains("battery_watt"), "{mh}");
        assert!(!mh.contains("no_display"), "{mh}");

        // None of the emitted overrides may ever touch Auto-HDR, plugins, or NPU power keys.
        for key in overrides.keys() {
            assert!(!is_protected_env_key(key), "emitted protected key: {key}");
        }

        let merged = merge_runtime_env(&full, &baseline);
        for &hdr_key in &[
            "DXVK_HDR",
            "PROTON_ENABLE_HDR",
            "ENABLE_HDR_WSI",
            "WINE_ENABLE_HDR",
            "VK_HDR_ENABLE",
            "WAYLANDDRV_PRIMARY_MONITOR",
            "ARMADA_PROFILE",
            "ODIN_NPU_POWER_MODE",
        ] {
            assert_eq!(merged.get(hdr_key), baseline.get(hdr_key), "mutated protected key {hdr_key}");
        }
    }

    #[test]
    fn env_export_respects_lsfg_vk_vela_existing_mangohud_and_game_switch_isolation() {
        // LSFG-VK active: must preserve LSFG env and avoid conflicting present mode / Wine FSR.
        let mut lsfg_env = BTreeMap::new();
        lsfg_env.insert("ENABLE_LSFG_VK".into(), "1".into());
        lsfg_env.insert("LSFG_MULTIPLIER".into(), "2".into());
        lsfg_env.insert("MANGOHUD_CONFIG".into(), "position=top-right,fps_limit=30".into());

        let profile = PerformanceProfile {
            fps_limit: FpsLimit::Fps60,
            refresh_target: RefreshTarget::Hz120,
            allow_tearing: true,
            overlay_level: OverlayLevel::Fps,
            scaling_filter: ScalingFilter::Fsr,
            sharpness: 4,
            ..Default::default()
        };
        let overrides = build_runtime_env(&profile, &lsfg_env);
        assert_eq!(overrides.get("MANGOHUD").map(String::as_str), Some("1"));
        assert_eq!(
            overrides.get("MANGOHUD_CONFIG").map(String::as_str),
            Some("position=top-right,fps_limit=30,fps_only")
        );
        assert!(!overrides.contains_key("MESA_VK_WSI_PRESENT_MODE"));
        assert!(!overrides.contains_key("WINE_FULLSCREEN_FSR"));
        assert!(!overrides.contains_key("WINE_FULLSCREEN_FSR_STRENGTH"));

        // Vela active: also preserves Vela env and avoids conflicting scaling/tearing overrides.
        let mut vela_env = BTreeMap::new();
        vela_env.insert("ENABLE_VELA".into(), "1".into());
        vela_env.insert("VELA_MODE".into(), "quality".into());
        let vela_overrides = build_runtime_env(&profile, &vela_env);
        assert!(!vela_overrides.contains_key("MESA_VK_WSI_PRESENT_MODE"));
        assert!(!vela_overrides.contains_key("WINE_FULLSCREEN_FSR"));
        assert!(!vela_overrides.contains_key("ENABLE_VELA"));
        assert!(!vela_overrides.contains_key("VELA_MODE"));

        // Explicit MANGOHUD=0 in user launch options is respected.
        let mut no_mh = BTreeMap::new();
        no_mh.insert("MANGOHUD".into(), "0".into());
        let no_mh_overrides = build_runtime_env(&profile, &no_mh);
        assert!(!no_mh_overrides.contains_key("MANGOHUD"));
        assert!(!no_mh_overrides.contains_key("MANGOHUD_CONFIG"));

        // FPS limit with OverlayLevel::Off sets MangoHud no_display + fps_limit and strips prior fps_only.
        let cap_only = PerformanceProfile {
            fps_limit: FpsLimit::Fps45,
            overlay_level: OverlayLevel::Off,
            ..Default::default()
        };
        let cap_overrides = build_runtime_env(
            &cap_only,
            &BTreeMap::from([("MANGOHUD_CONFIG".to_owned(), "position=top-left,fps_only".to_owned())]),
        );
        assert_eq!(cap_overrides.get("MANGOHUD").map(String::as_str), Some("1"));
        assert_eq!(
            cap_overrides.get("MANGOHUD_CONFIG").map(String::as_str),
            Some("position=top-left,no_display,fps_limit=45")
        );

        // Game switch reset: Game A's overrides never leak into Game B's merged env.
        let mut store = ProfileStore::default();
        store.set_per_game_enabled(101, true);
        store.update_active(Some(101), |p| {
            p.fps_limit = FpsLimit::Fps30;
            p.allow_tearing = true;
            p.scaling_filter = ScalingFilter::Nearest;
        });
        let base = BTreeMap::from([("DXVK_HDR".to_owned(), "1".to_owned())]);
        let env_a = merge_runtime_env(&store.active_profile(Some(101)), &base);
        let env_b = merge_runtime_env(&store.active_profile(Some(202)), &base);
        assert_eq!(env_a.get("AURORA_PERF_FPS_LIMIT").map(String::as_str), Some("30"));
        assert_eq!(env_a.get("AURORA_PERF_SCALING_FILTER").map(String::as_str), Some("nearest"));
        assert!(!env_a.contains_key("WINE_FULLSCREEN_INTEGER_SCALING"));
        assert!(!env_a.contains_key("WINE_FULLSCREEN_FSR"));
        assert_eq!(env_b, base);
    }

    #[test]
    fn cold_missing_or_zero_byte_store_is_ready_only_after_load_and_first_edit_is_persisted() {
        let dir = tempfile::tempdir().unwrap();
        for empty in [false, true] {
            let path = dir.path().join(if empty { "empty" } else { "new" }).join("aurora").join(PROFILES_FILENAME);
            if empty {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, []).unwrap();
            }
            let mut panel = Panel::default();
            let (tx, rx) = oneshot::channel();
            panel.pending_load = Some(rx);
            panel.last_app = Some(210970);
            panel.poll_store_load();
            assert!(!panel.store_ready());
            let (store, status) = open_for_edit(&path).unwrap();
            assert_eq!(status, LoadStatus::Missing);
            assert!(path.parent().unwrap().is_dir());
            assert_eq!(path.exists(), empty); // do not overwrite a first-use file just by opening
            tx.send(Ok((store, status))).unwrap();
            panel.poll_store_load();
            assert!(panel.store_ready());
            assert!(panel.store.set_per_game_enabled(210970, true));
            assert!(panel.store.update_active(Some(210970), |p| p.armada_power_profile = Some(PowerProfilePreset::Performance)));
            let rev = panel.saver.enqueue_profile(path.clone(), panel.persistence.save_intent(&panel.store), None, false).unwrap();
            panel.saver.flush();
            assert!(panel.saver.committed(rev));
            let (saved, status) = load_from_path(&path);
            assert_eq!(status, LoadStatus::Loaded);
            assert_eq!(saved, panel.store);
            assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
            // A returning reader must see all games, not overwrite them with placeholder defaults.
            assert_eq!(open_for_edit(&path).unwrap().0, saved);
        }
    }

    #[test]
    fn failed_cold_load_never_authorizes_placeholder_edits() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, b"preserve").unwrap();
        let path = blocker.join(PROFILES_FILENAME);
        let mut p = Panel::default();
        let (tx, rx) = oneshot::channel(); p.pending_load = Some(rx);
        tx.send(open_for_edit(&path).map_err(|e| e.kind())).unwrap();
        p.poll_store_load();
        assert!(!p.store_ready() && p.load_retry.is_some());
        assert_eq!(std::fs::read(&blocker).unwrap(), b"preserve");
        let (tx, rx) = oneshot::channel(); p.pending_load = Some(rx);
        drop(tx); // cancelled I/O must not masquerade as a successfully empty store
        p.poll_store_load();
        assert!(!p.store_ready());
    }


    #[test]
    fn m29g_reset_profile_requires_settled_scope_whole_row_and_same_contact() {
        use crate::bigpicture::{focus::{Focus, Place}, quick_access as qa, steam_skin_switch::ActiveSkin};
        use egui::{Event, Modifiers, PointerButton, RawInput, Rect, TouchPhase};

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 260.0));
        let item = qa_id("perf-profile-reset");
        let mut panel = Panel::default();
        let game = Some(41);
        let other = Some(42);
        for id in [41, 42] { panel.store.set_per_game_enabled(id, true); }
        for (app, cap) in [(None, FpsLimit::Fps60), (game, FpsLimit::Fps40), (other, FpsLimit::Fps90)] {
            panel.store.update_active(app, |p| p.fps_limit = cap);
            panel.last_limited_fps.insert(app, cap);
        }
        #[derive(Clone, Copy)]
        struct Frame { visit: u64, app: Option<AppId>, clip: Rect, settled: bool, bound: bool, basic: bool, stale_global: bool }
        let global = Frame { visit: 1, app: None, clip: screen, settled: true, bound: true, basic: false, stale_global: false };
        let local = Frame { app: game, ..global };
        let next = Frame { visit: 2, ..local };
        let mut focus = Focus::default();
        let theme = ui::Theme::daylight();
        let mut frame = |panel: &mut Panel, f: Frame, a: bool, repeat: bool, events: Vec<Event>| {
            let before = panel.store.clone();
            let memory = panel.last_limited_fps.clone();
            let expected_scope = before.active_scope(f.app);
            let mut state = (false, false, false); // dispatched, requested reveal, registered
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                focus.current = Some(item);
                focus.begin(ui, None, a);
                qa::begin_qam_perf_edits(ui.ctx(), egui::Id::new(("reset-fixture", f.visit)), screen,
                    qa::QamPerfEditInput::from_pending(&qa::PendingInput { press: a, ..Default::default() },
                        f.settled, Some(item), repeat));
                if f.bound {
                    let painted = if f.stale_global { ProfileScope::Global } else { panel.store.active_scope(f.app) };
                    qa::qam_perf_edit_profile(ui.ctx(), painted, f.basic, false);
                }
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: f.clip,
                    span: egui::Rangef::new(40.0, 500.0), y: 30.0, s: 1.0,
                    active: true, place: Place::Page, open_style: true };
                // Production row and mutation, no hardware worker or file-backed store.
                let receipt = panel.reset_profile_from_row(&mut rows, f.app, None);
                if let Some((scope, receipt)) = receipt {
                    assert_eq!(scope, expected_scope);
                    assert!(receipt.saved_changed && receipt.cache_cleared);
                    assert_eq!(receipt.power_request, None);
                    state.0 = true;
                }
                state.1 = qa::end_qam_perf_edits(ui.ctx()).is_some_and(|(id, _)| id == item);
                state.2 = rows.focus.exists(item);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            if state.0 {
                assert_eq!(before.changed_scopes(&panel.store), vec![expected_scope]);
            } else {
                assert!(before.changed_scopes(&panel.store).is_empty());
                assert_eq!(memory, panel.last_limited_fps);
            }
            state
        };

        let idle = (false, false, true);
        let reveal = (false, true, true);
        let accepted = (true, false, true);
        let cut = |y| Rect::from_min_max(pos2(0.0, y), screen.max);
        for (f, a, repeat, expected) in [
            (global, false, false, idle),
            (Frame { clip: cut(60.0), ..global }, true, false, reveal),
            (Frame { clip: cut(90.0), ..global }, true, false, reveal),
            (global, true, false, idle), // first whole row after reveal
            (global, true, true, idle), // no fresh press
            (Frame { stale_global: true, ..local }, true, false, idle), // painted Global, store is PerGame
            (local, true, false, idle), // same rect, new target
            (Frame { settled: false, ..local }, true, false, idle), // covered
            (local, true, false, idle), // first uncovered paint
            (next, true, false, idle), // new visit
            (Frame { bound: false, ..next }, true, false, idle),
            (Frame { bound: false, ..next }, true, false, idle),
            (Frame { basic: true, ..next }, true, false, idle),
            (Frame { basic: true, ..next }, true, false, idle),
            (next, false, false, idle),
            (next, true, false, accepted),
        ] {
            assert_eq!(frame(&mut panel, f, a, repeat, vec![]), expected);
        }
        assert_eq!(panel.last_limited_fps.get(&None), Some(&FpsLimit::Fps60));
        assert_eq!(panel.last_limited_fps.get(&other), Some(&FpsLimit::Fps90));
        assert!(!panel.can_reset_profile(game));
        assert_eq!(frame(&mut panel, next, true, false, vec![]), (false, false, false));

        let at = pos2(140.0, 54.0);
        let edge = |finger, start| vec![
            Event::Touch { device_id: egui::TouchDeviceId(7), id: egui::TouchId(finger),
                phase: if start { TouchPhase::Start } else { TouchPhase::End }, pos: at, force: None },
            Event::PointerMoved(at),
            Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: start, modifiers: Modifiers::NONE },
        ];
        assert_eq!(frame(&mut panel, global, false, false, vec![]), idle);
        assert_eq!(frame(&mut panel, global, false, false, edge(1, true)), idle);
        assert_eq!(frame(&mut panel, global, false, false, edge(2, false)), idle, "another finger, same spot");
        // Balance the synthetic native contacts before the next independent tap.
        let cancel = Event::Touch { device_id: egui::TouchDeviceId(7), id: egui::TouchId(1),
            phase: TouchPhase::Cancel, pos: at, force: None };
        assert_eq!(frame(&mut panel, global, false, false, vec![cancel]), idle);
        assert_eq!(frame(&mut panel, global, false, false, edge(3, true)), idle);
        let foreign = Frame { app: other, ..global };
        assert_eq!(frame(&mut panel, foreign, false, false, edge(3, false)), idle, "release on another profile");
        assert_eq!(frame(&mut panel, foreign, false, false, edge(4, true)), idle);
        assert_eq!(frame(&mut panel, foreign, false, false, edge(4, false)), accepted);
        assert!(!panel.can_reset_profile(other));
        assert_eq!(panel.last_limited_fps.get(&None), Some(&FpsLimit::Fps60));
    }

    #[test]
    fn w25_qam_reset_off_clears_both_fps_memories_without_a_power_request() {
        let mut panel = Panel::default();
        let game = Some(41);
        let other = Some(42);
        for scope in [game, other] {
            panel.store.set_per_game_enabled(scope.unwrap(), true);
        }
        for (scope, cap) in [(None, FpsLimit::Fps60), (game, FpsLimit::Fps40), (other, FpsLimit::Fps90)] {
            panel.store.update_active(scope, |p| p.fps_limit = cap);
            panel.store.update_active(scope, |p| p.fps_limit = FpsLimit::Off);
            panel.last_limited_fps.insert(scope, cap);
        }
        assert_eq!(panel.store.active_profile(game), PerformanceProfile::default());
        assert!(panel.can_reset_profile(game));
        let before = panel.store.clone();
        let receipt = panel.reset_profile(game, game);
        assert!(receipt.saved_changed && receipt.cache_cleared);
        assert_eq!(receipt.power_request, None);
        assert_eq!(before.changed_scopes(&panel.store), vec![ProfileScope::PerGame(41)]);
        assert!(!panel.can_reset_profile(game));
        assert_eq!(panel.last_limited_fps.get(&None), Some(&FpsLimit::Fps60));
        assert_eq!(panel.last_limited_fps.get(&other), Some(&FpsLimit::Fps90));
        assert_eq!(panel.store.remembered_fps(other), Some(FpsLimit::Fps90));

        // A transient-only cap also makes Reset available, but must not force
        // an otherwise identical disk write or touch another scope.
        panel.last_limited_fps.insert(game, FpsLimit::Fps40);
        assert!(panel.can_reset_profile(game));
        let receipt = panel.reset_profile(game, other);
        assert!(!receipt.saved_changed && receipt.cache_cleared);
        assert_eq!(receipt.power_request, None);
        assert!(!panel.can_reset_profile(game));
    }

    #[test]
    fn w52_rate_preferences_never_borrow_the_running_games_receipt() {
        let scope = NativePerfContext { owner: 17, app: 41, playing_revision: 3 };
        assert_eq!(rate_receipt_context(Some(scope), Some(41), true, true), Some(scope));
        for (active, alive, live) in [(Some(42), true, true), (None, true, true),
            (Some(41), false, true), (Some(41), true, false)] {
            assert!(rate_receipt_context(Some(scope), active, alive, live).is_none());
        }
        for native in [false, true] {
            for login in [false, true] {
                for inherits in [false, true] {
                    assert_eq!(can_prepare_rate_preferences(native, login, inherits), native && login && !inherits);
                }
            }
        }
    }

    #[test]
    fn w52_tearing_observation_is_not_preference_or_physical_scanout_proof() {
        use crate::overlay::TearingView::*;
        assert_eq!(tearing_control_caption(false, false, true, None, None), t!("Not confirmed"));
        assert_eq!(tearing_control_caption(true, true, true, None, None), t!("Can apply on the next game start"));
        assert_eq!(tearing_control_caption(false, false, true, Some(true), Some(Pending)), t!("Waiting for a runtime receipt"));
        assert_eq!(tearing_control_caption(false, false, true, None, Some(Rejected)), t!("The current request was rejected"));
        assert_eq!(tearing_control_caption(false, false, true, Some(true), Some(EnableSent)), t!("Enable hint sent to game surface"));
        assert_eq!(tearing_control_caption(false, false, false, Some(true), Some(RestoreSent)), t!("Restore hint sent to game surface"));
        assert_eq!(tearing_control_caption(true, false, false, Some(true), Some(EnableSent)),
            native_phase_caption(NativePerfPhase::Selected));
        assert_eq!(tearing_control_caption(true, false, true, Some(false), None),
            t!("Restart the game to apply launch preferences."));
        assert_eq!(tearing_control_caption(false, false, false, Some(false), None), t!("Not confirmed"));
        assert_eq!(half_rate_control_caption(NativePerfPhase::NextLaunch),
            t!("Restart the game to apply launch preferences."));
        assert_eq!(half_rate_control_caption(NativePerfPhase::Partial { sequence: 7 }),
            t!("Only partly applied to this game"));
    }

    #[test]
    fn w52_half_rate_restore_uses_original_receipt_clock_and_rejects_replay() {
        let scope = NativePerfContext { owner: 17, app: 41, playing_revision: 3 };
        let receipt = NativePerfFeedback {
            ticket: NativePerfTicket {
                context: scope, connection_generation: 4, output_generation: 5,
                resource_generation: 6, request_id: 7,
            },
            desired: false, phase: NativePerfPhase::Restored,
        };
        let mut lane = NativePerfLane::default();
        let at = Instant::now();
        assert_eq!(lane.publish_with_receipt_clock(scope, false, Some(receipt), Some(at), true), Some(true));
        assert_eq!(lane.view_at(false, at), (true, NativePerfPhase::Restored));
        assert_eq!(lane.publish_with_receipt_clock(scope, false, Some(receipt), Some(Instant::now()), true), Some(false));
        assert_eq!(lane.proof_observed_at, Some(at));
        assert_eq!(lane.view_at(false, at + NATIVE_RENDER_FRESH), (false, NativePerfPhase::Unavailable));
        assert!(!native_phase_uses_receipt_clock(NativePerfPhase::Restored, false));
    }

    #[test]
    fn w52_half_rate_fixture_preserves_ticket_identity() {
        let scope = NativePerfContext {
            owner: 17,
            app: 41,
            playing_revision: 3,
        };
        let new_scope = NativePerfContext {
            playing_revision: 4,
            ..scope
        };

        for (context, output, request) in [(scope, 1, 5), (scope, 1, 6), (new_scope, 3, 1), (new_scope, 2, 9)] {
            let ticket = w18_ticket(context, output, request);
            assert_eq!(ticket.context, context);
            assert_eq!((ticket.connection_generation, ticket.resource_generation), (1, 2));
            assert_eq!((ticket.output_generation, ticket.request_id), (output, request));
        }
    }

    #[test]
    fn w52_half_rate_active_return_requires_fresh_current_admission_and_never_rearms_old_ticket() {
        use NativePerfPhase::*;
        let scope = NativePerfContext { owner: 17, app: 41, playing_revision: 3 };
        let old = PerformanceProfile { half_rate_shading: false, ..Default::default() };
        let next = PerformanceProfile { half_rate_shading: true, ..old };
        let mut view = NativePerfUi::default();
        view.select(Some(scope), Some(9), Some(old));
        let at = Instant::now();
        assert!(!view.observe_half_rate_wake(0, at));
        let ready = NativePerfFeedback { ticket: w18_ticket(scope, 1, 5), desired: false, phase: Ready };
        assert_eq!(view.publish_half_rate(scope, false, Some((ready, at)), at), Some(true));
        let (proof, phase) = view.half_rate_view_at(false, at);
        assert!(proof.is_some());
        assert_eq!(phase, Ready);
        let later = at + Duration::from_millis(200);
        assert_eq!(view.publish_half_rate(scope, false, Some((ready, later)), later), Some(true));
        assert_eq!(view.half_rate_view_at(false, later), (proof, Ready));
        let expired = later + NATIVE_RENDER_FRESH;
        assert_eq!(view.half_rate_view_at(false, expired), (None, Unavailable));
        // A fresh poll of the actual Ready lease after a gap is editable but
        // never certifies a pointer/confirm begun before the gap.
        assert_eq!(view.publish_half_rate(scope, false, Some((ready, expired)), expired), Some(true));
        let fresh = view.half_rate_view_at(false, expired).0.expect("fresh Ready");
        assert_ne!(Some(fresh), proof);
        assert!(view.publish_half_rate(scope, false, Some((ready, expired + Duration::from_millis(1))), expired).is_none());
        // User change retires the old lease; even retained readiness cannot
        // arm another gesture until the new choice's actual receipt.
        view.select(Some(scope), Some(9), Some(next));
        assert!(view.half_rate_view_at(true, expired).0.is_none());
        assert!(view.publish_half_rate(scope, true, Some((ready, expired)), expired).is_none());
        let mut incoming = NativePerfFeedback { ticket: w18_ticket(scope, 1, 6), desired: true, phase: Pending };
        assert_eq!(view.publish_half_rate(scope, true, Some((incoming, expired)), expired), Some(true));
        assert_eq!(view.half_rate_view_at(true, expired), (None, Pending));
        incoming.phase = Partial { sequence: 7 };
        assert_eq!(view.publish_half_rate(scope, true, Some((incoming, expired)), expired), Some(true));
        let admitted = view.half_rate_view_at(true, expired).0.expect("same current covered draw");
        let received_again = expired + Duration::from_millis(200);
        assert_eq!(view.publish_half_rate(scope, true, Some((incoming, received_again)), received_again), Some(false));
        assert_eq!(view.half_rate_view_at(true, received_again), (Some(admitted), incoming.phase));
        assert_eq!(view.half_rate_readback.unwrap().at, expired);
        assert_eq!(view.half_rate_view_at(true, expired + NATIVE_RENDER_FRESH), (None, Unavailable));
        // A genuinely newer sequence in the same chain can become live, but
        // after expiry it has a distinct edit identity.
        incoming.phase = Partial { sequence: 8 };
        let wake = expired + NATIVE_RENDER_FRESH;
        assert_eq!(view.publish_half_rate(scope, true, Some((incoming, wake)), wake), Some(true));
        assert_ne!(view.half_rate_view_at(true, wake).0, Some(admitted));
        incoming.phase = Unavailable;
        assert_eq!(view.publish_half_rate(scope, true, Some((incoming, wake)), wake), Some(true));
        assert_eq!(view.half_rate_view_at(true, wake), (None, Unavailable));
        incoming.phase = Partial { sequence: 9 };
        assert!(view.publish_half_rate(scope, true, Some((incoming, wake)), wake).is_none());
        assert_eq!(view.publish_half_rate(scope, true, None, wake), Some(true));
        assert_eq!(view.half_rate_view_at(true, wake), (None, Unavailable));
        assert!(view.publish_half_rate(scope, true, Some((incoming, wake)), wake).is_none());
        let new_scope = NativePerfContext { playing_revision: 4, ..scope };
        view.select(Some(new_scope), Some(9), Some(next));
        assert_eq!(view.half_rate_view_at(true, wake), (None, Unavailable));
        assert!(view.publish_half_rate(new_scope, true, Some((incoming, wake)), wake).is_none());

        let awake_ready = NativePerfFeedback { ticket: w18_ticket(new_scope, 3, 1), desired: true, phase: Ready };
        assert_eq!(view.publish_half_rate(new_scope, true, Some((awake_ready, wake)), wake), Some(true));
        let before_sleep = view.half_rate_view_at(true, wake).0.expect("before suspend");
        let resumed = wake + Duration::from_millis(1);
        assert!(view.observe_half_rate_wake(1, resumed));
        assert_eq!(view.half_rate_view_at(true, resumed), (None, Unavailable));
        assert!(view.publish_half_rate(new_scope, true, Some((awake_ready, wake)), resumed).is_none(),
            "pre-wake receipt cannot return even if Instant still regards it fresh");
        let prior_ticket = NativePerfFeedback { ticket: w18_ticket(new_scope, 2, 9), ..awake_ready };
        assert!(view.publish_half_rate(new_scope, true, Some((prior_ticket, resumed)), resumed).is_none());
        assert_eq!(view.publish_half_rate(new_scope, true, Some((awake_ready, resumed)), resumed), Some(true));
        assert_ne!(view.half_rate_view_at(true, resumed).0, Some(before_sleep));
        assert!(view.half_rate_view_at(true, resumed).0.is_some(), "actual post-wake Ready remains operable");
    }

    #[test]
    fn w52_qam_nominal_output_caption_is_not_a_game_limit_or_present_rate() {
        let a = QamNominalOutputMode { connector: "DSI-1".into(), mhz: 120_000, observed_generation: 3 };
        let b = QamNominalOutputMode { connector: "DP-1".into(), mhz: 59_940, observed_generation: 4 };
        let same = QamNominalOutputMode { connector: "HDMI-A-1".into(), observed_generation: 5, ..b.clone() };
        let idle = fps_and_observed_refresh(FpsLimit::Fps120, true, Some(a.mhz));
        assert_eq!(idle, "120 FPS (120 Hz)");
        let running = fps_and_observed_refresh(FpsLimit::Fps120, true, None);
        assert_eq!(running, format!("120 FPS ({} Hz)", t!("Unknown")));
        assert_eq!(nominal_output_caption(Some(&a)), format!("{} · DSI-1: 120 Hz", t!("Display refresh rate")));
        assert_eq!(nominal_output_caption(Some(&b)), format!("{} · DP-1: 59.94 Hz", t!("Display refresh rate")));
        assert_ne!(nominal_output_caption(Some(&b)), nominal_output_caption(Some(&same)));
        assert_eq!(nominal_output_caption(None), format!("{}: {}", t!("Display refresh rate"), t!("Unknown")));
        assert_eq!(nominal_output_caption(Some(&QamNominalOutputMode { observed_generation: 0, ..b.clone() })),
            nominal_output_caption(None));
        assert_eq!(nominal_output_caption(Some(&QamNominalOutputMode { mhz: 0, ..b })),
            nominal_output_caption(None));
        // No matching game connector/authority: keep even a lower display
        // nominal readout distinct from the configured 120 FPS request.
        assert!(!running.contains("59.94 Hz") && !running.contains('≤'));
    }

    #[test]
    fn w52_half_rate_saved_on_can_only_clear_verified_exact_scope_and_visit() {
        let now = Instant::now();
        let app = Some(42);
        let other = Some(43);
        let context = NativePerfContext { owner: 17, app: 42, playing_revision: 5 };
        let session = ProfileSaveSession { owner: 17, login: 31, transport: 32,
            authenticated: true, isolated: false };
        for per_game in [false, true] {
            let mut panel = Panel::default();
            panel.loaded = true;
            panel.save_session = Some(session);
            panel.live_context = Some(LiveProfileContext::new(17, 32, app, 5));
            panel.store.set_per_game_enabled(42, per_game);
            panel.store.update_active(app, |p| {
                p.half_rate_shading = true;
                p.allow_tearing = true;
                p.fps_limit = FpsLimit::Fps60;
            });
            panel.store.set_per_game_enabled(43, true);
            let scope = panel.store.active_scope(app);
            let before = panel.store.active_profile(app);
            let before_global = panel.store.active_profile(None);
            let before_other = panel.store.active_profile(other);
            panel.persistence.load(&panel.store, LoadStatus::Loaded, 0);
            let native = NativePerfUi {
                context: Some(context), login: Some(32), drawer_visit: Some(10), selected: Some(before),
                half_rate_wake_epoch: Some(9), ..Default::default()
            };
            let proof = panel.saved_half_rate_clear_proof(app, scope, session, Some(context), native, 9, true, now)
                .expect("verified saved On with current unavailable renderer");
            assert!(panel.saved_half_rate_clear_proof(other, scope, session, Some(context), native, 9, true, now).is_none());
            assert!(panel.saved_half_rate_clear_proof(app, scope, session, Some(context), native, 9, false, now).is_none());
            assert!(panel.saved_half_rate_clear_proof(app, scope,
                ProfileSaveSession { login: 99, ..session }, Some(context), native, 9, true, now).is_none());
            assert!(panel.saved_half_rate_clear_proof(app, scope, session, Some(context), native, 10, true, now).is_none());
            panel.persistence.load(&panel.store, LoadStatus::Missing, 0);
            assert!(panel.saved_half_rate_clear_proof(app, scope, session, Some(context), native, 9, true, now).is_none());
            panel.persistence.load(&panel.store, LoadStatus::Loaded, 0);

            let visit = NativePerfUi { drawer_visit: Some(11), ..native };
            assert_ne!(panel.saved_half_rate_clear_proof(app, scope, session, Some(context), visit, 9, true, now), Some(proof));
            assert!(!panel.clear_saved_half_rate(app, scope, session, Some(context), visit, 9, true, now, proof));
            assert!(panel.store.active_profile(app).half_rate_shading);
            let scope_other = if per_game { ProfileScope::Global } else { ProfileScope::PerGame(42) };
            assert!(panel.saved_half_rate_clear_proof(app, scope_other, session, Some(context), native, 9, true, now).is_none());

            let mut admitted = native;
            let ready = NativePerfFeedback { ticket: super::w18_ticket(context, 7, 1),
                desired: true, phase: NativePerfPhase::Ready };
            assert!(admitted.publish_half_rate(context, true, Some((ready, now)), now).is_some());
            assert_ne!(admitted.half_rate_view_at(true, now), (None, NativePerfPhase::Unavailable));
            assert!(panel.saved_half_rate_clear_proof(app, scope, session, Some(context), admitted, 9, true, now).is_none());

            let proof = panel.saved_half_rate_clear_proof(app, scope, session, Some(context), visit, 9, true, now).unwrap();
            assert!(panel.clear_saved_half_rate(app, scope, session, Some(context), visit, 9, true, now, proof));
            assert_eq!(panel.store.active_profile(app), PerformanceProfile { half_rate_shading: false, ..before });
            assert_eq!(panel.store.active_profile(other), before_other);
            assert_eq!(panel.store.active_profile(None), if per_game { before_global }
                else { PerformanceProfile { half_rate_shading: false, ..before_global } });
            assert_ne!(panel.persistence.status(&panel.store, app), ProfilePersistenceStatus::Verified,
                "clearing the selection is not a persisted or restored hardware receipt");
            assert!(!panel.clear_saved_half_rate(app, scope, session, Some(context), visit, 9, true, now, proof));
        }
    }

    #[test]
    fn w52_half_rate_clear_action_requires_new_same_visit_and_proof_input() {
        use crate::bigpicture::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        use egui::{Event, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let bounds = egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 250.0));
        let item = qa_id("perf-profile-half-rate-shading");
        let old = egui::Id::new("fixture-live-not-clear");
        let clear = egui::Id::new("fixture-saved-clear");
        let replacement = egui::Id::new("fixture-next-verified-clear");
        // Like the live drawer, retain the observed primary down across paint
        // frames. A fresh Focus on every release correctly rejects an orphan up.
        let mut focus = Focus::default();
        let mut frame = |visit, proof, live, a, events: Vec<Event>| {
            let theme = ui::Theme::daylight();
            let mut result = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), events, ..Default::default() }, |ui| {
                focus.current = Some(item);
                focus.begin(ui, None, a);
                super::super::begin_qam_perf_edits(ui.ctx(), egui::Id::new(("fixture-clear-visit", visit)), bounds,
                    super::super::QamPerfEditInput { eligible: true, focus: Some(item), a, touch: true, ..Default::default() });
                super::super::qam_perf_edit_profile(ui.ctx(), ProfileScope::Global, false, false);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: bounds,
                    span: egui::Rangef::new(40.0, 300.0), y: 50.0, s: 1.5,
                    active: true, place: Place::Page, open_style: true };
                if live {
                    super::super::qam_perf_half_rate_proof(rows.ui.ctx(), Some(proof));
                    result = qa_toggle(&mut rows, Step { item: Some(item), delta: 0 },
                        item, HALF_RATE_ICON, "Half-rate shading", true).is_some();
                } else {
                    result = half_rate_clear_action(&mut rows, proof);
                }
                let _ = super::super::end_qam_perf_edits(ui.ctx());
            });
            textures.finish(&mut out);
            result
        };
        assert!(!frame(1, old, true, false, vec![]));
        assert!(!frame(1, clear, false, true, vec![]), "no A from old live row");
        assert!(!frame(1, clear, false, false, vec![]));
        assert!(frame(1, clear, false, true, vec![]), "fresh current clear confirmation");
        assert!(!frame(2, clear, false, true, vec![]), "different actual QAM visit");
        assert!(!frame(2, clear, false, false, vec![]));
        let pointer = pos2(110.0, 80.0);
        let button = |pressed| Event::PointerButton { pos: pointer, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        assert!(!frame(2, clear, false, false, vec![Event::PointerMoved(pointer), button(true)]));
        assert!(!frame(2, replacement, false, false, vec![button(false)]), "not an old release");
        assert!(!frame(2, replacement, false, false, vec![]));
        assert!(!frame(2, replacement, false, false, vec![Event::PointerMoved(pointer), button(true)]));
        assert!(frame(2, replacement, false, false, vec![button(false)]), "fresh same-proof contact");
        assert!(!frame(2, replacement, false, false, vec![button(false)]), "orphan release cannot repeat edit");
        assert!(!frame(2, replacement, false, false, vec![Event::PointerMoved(pointer), button(true)]));
        let outside = pos2(bounds.right() - 1.0, bounds.bottom() - 1.0);
        assert!(!frame(2, replacement, false, false, vec![Event::PointerMoved(outside),
            Event::PointerMoved(pointer), button(false)]), "leaving the row revokes the contact even on return");
        assert!(!frame(2, replacement, false, false, vec![Event::PointerMoved(pointer), button(true)]));
        assert!(frame(2, replacement, false, false, vec![button(false)]), "next fresh contact remains usable");
    }

    #[test]
    fn w52_half_rate_disabled_long_reason_keeps_no_focus_or_edit_target_at_150_percent() {
        use crate::bigpicture::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(500.0, 800.0));
        let reason = "The current game cannot confirm its shading capability; return to the game before choosing a new setting.";
        let theme = ui::Theme::daylight();
        let id = qa_id("perf-profile-half-rate-shading");
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let mut focus = Focus::default();
            focus.current = Some(id);
            focus.begin(ui, None, true);
            let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: screen,
                span: egui::Rangef::new(40.0, 260.0), y: 20.0, s: 1.5,
                active: true, place: Place::Page, open_style: true };
            disabled_native_toggle(&mut rows, HALF_RATE_ICON, "Half-rate shading", Some(true), reason);
            assert!(!rows.focus.exists(id));
            assert!(rows.y > 20.0 + 48.0 * 1.5);
        });
        textures.finish(&mut out);
        let (text, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == reason => Some((text, shape.clip_rect)),
            _ => None,
        }).expect("real disabled reason painted");
        assert!(!text.galley.elided && text.galley.rows.len() > 1);
        assert!(clip.expand(0.01).contains_rect(egui::Rect::from_min_size(text.pos, text.galley.size())));
    }

    #[test]
    fn w25_unread_steam_profile_preserves_rows_without_setting_focus_targets() {
        use crate::bigpicture::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 1450.0));
        let theme = ui::Theme::daylight();
        use super::super::PerfUnavailableReason as Reason;
        for (reason, native_power) in [(Reason::ProfileLoading, false), (Reason::Unknown, true)] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut focus = Focus::default();
                focus.current = Some(qa_id("perf-profile-fps-disabled"));
                focus.begin(ui, None, true);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: egui::Rangef::new(40.0, 540.0), y: 20.0, s: 1.0,
                    active: true, place: Place::Page, open_style: true,
                };
                assert!(!unread_steam_profile(&mut rows, true, false, native_power, reason));
                assert!(rows.y > 780.0, "real control shapes must not collapse into one note");
                for key in ["perf-profile-overlay", "perf-profile-per-game", "perf-armada-profile",
                    "perf-profile-fps-limit", "perf-profile-fps-disabled", "perf-profile-tearing",
                    "perf-tdp-limit", "perf-tdp-watts", "perf-manual-gpu", "perf-profile-scaling-mode", "perf-profile-reset"] {
                    assert!(!rows.focus.exists(qa_id(key)), "{key} registered while the store was unread");
                }
            });
            textures.finish(&mut out);
            let y = |caption: &str| out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == caption => Some(text.pos.y),
                _ => None,
            });
            for caption in [t!("FPS limit"), t!("Scaling mode"), t!("Performance profile"), reason.label()] {
                assert!(y(caption).is_some(), "{caption} not painted");
            }
            let mut controls = vec![t!("Disable Frame Limit"), t!("Allow tearing"),
                t!("Half-rate shading"), t!("Manual GPU clock")];
            if native_power { controls.extend(["TDP", native_tdp_note(), t!("Power limit")]); }
            controls.push(t!("Refresh rate"));
            for pair in controls.windows(2) {
                assert!(y(pair[0]).expect(pair[0]) < y(pair[1]).expect(pair[1]), "reordered: {pair:?}");
            }
            assert_eq!(y(native_tdp_note()).is_some(), native_power);
            assert_eq!(y("TDP").is_some(), native_power);
            assert_eq!(y(t!("Power limit")).is_some(), native_power);
            assert_eq!(y(TDP_ICON).is_some(), native_power);
            let glyphs = [FPS_TOGGLE_ICON, TEARING_ICON, HALF_RATE_ICON, GPU_CLOCK_ICON];
            for (i, glyph) in glyphs.iter().enumerate() {
                assert!(!glyphs[..i].contains(glyph), "repeated performance glyph");
            }
            // Each control now paints a vector in its own measured icon column
            // rather than a label-font icon; count independently clipped rows.
            let mut glyph_rows: Vec<f32> = out.shapes.iter()
                .filter(|shape| (shape.clip_rect.left() - 40.0).abs() < 0.001
                    && (shape.clip_rect.width() - 36.0).abs() < 0.001
                    && !matches!(&shape.shape, egui::Shape::Text(_)))
                .map(|shape| shape.clip_rect.top()).collect();
            glyph_rows.sort_by(f32::total_cmp);
            glyph_rows.dedup_by(|a, b| (*a - *b).abs() < 0.001);
            assert_eq!(glyph_rows.len(), glyphs.len(), "missing measured stock glyph row");
        }
    }

    #[test]
    fn w43_unverified_tdp_has_one_empty_rail_no_knob_or_mutation_target() {
        use crate::bigpicture::focus::{Focus, Place};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let theme = ui::Theme::daylight();
        let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(650.0, 420.0));
        for (scale, observed_profile) in [(1.0, None), (1.5, Some(ArmadaPowerProfile::Eco))] {
            let mut end = 0.0;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut focus = Focus::default();
                focus.begin(ui, None, true);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: egui::Rangef::new(40.0, 540.0), y: 20.0, s: scale, active: true,
                    place: Place::Page, open_style: true };
                native_tdp_controls(&mut rows, observed_profile);
                end = rows.y;
                for item in ["perf-tdp-limit", "perf-tdp-watts"] {
                    assert!(!rows.focus.exists(qa_id(item)));
                }
            });
            textures.finish(&mut out);
            let slider_top = end - 64.0 * scale;
            let rails: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.rect.center().y > slider_top && r.rect.width() > 5.0 * r.rect.height() => Some(r.rect),
                _ => None,
            }).collect();
            assert_eq!(rails.len(), 1, "only the unfilled rail belongs to the slider");
            assert!(!out.shapes.iter().any(|s| matches!(&s.shape,
                egui::Shape::Circle(c) if rails[0].expand(2.0 * scale).contains(c.center))));
            let captions: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text()), _ => None,
            }).collect();
            assert!(captions.contains(&"TDP") && captions.contains(&t!("Power limit")));
            assert!(captions.contains(&native_tdp_note()));
            assert_eq!(captions.contains(&t!("Use a performance profile for policy, not watts.")), observed_profile.is_some());
            let actual_label = t!("Active power profile: {profile}",
                profile = ArmadaPowerProfile::Eco.label(i18n::language()));
            assert_eq!(captions.contains(&actual_label.as_str()), observed_profile.is_some());
            assert!(!captions.iter().any(|c| *c == t!("Off") || c.chars().any(|v| v.is_ascii_digit())),
                "absent authority cannot paint an off, measured or permitted wattage");
        }
    }

    #[test]
    fn w40_qam_unavailable_readouts_use_current_game_and_never_infer_system_watts() {
        use armada_power::managed_limit::{power_limit_readout, PowerDomain, PowerLimitAvailability};
        let phase = NativePerfPhase::Unavailable;
        assert_eq!(unavailable_half_rate_reason(false, Some(42), Some(42), phase), t!("Unavailable on this platform"));
        assert_eq!(unavailable_half_rate_reason(true, None, Some(42), phase), t!("Start a game first"));
        assert_eq!(unavailable_half_rate_reason(true, Some(42), Some(7), phase), t!("Return to game"));
        assert_eq!(unavailable_half_rate_reason(true, Some(42), Some(42), phase), t!("Not available for this game"));
        let power = power_limit_readout(PowerDomain::System);
        assert_eq!(power.availability, PowerLimitAvailability::NoVerifiedProvider);
        assert_eq!((power.writable, power.readback_mw, power.legal_range_mw), (false, None, None));
        assert_eq!(native_tdp_note(), t!("No verified CPU, GPU or system power-limit range or readback."));
    }

    #[test]
    fn m36b_hud_committed_frame_has_one_current_thumb_fill_and_preview() {
        use crate::bigpicture::{focus::Place, quick_access as qa, steam_skin::SpPalette};
        use egui::{Event, Id, Modifiers, PointerButton, Shape};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let theme = ui::Theme::daylight();
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(620.0, 720.0));
        let scope = qa::ManagedHudSession { owner: 7, launch_epoch: 8, login: 9, app: 42,
            playing_revision: 10, game_instance: 11, wake: 12 };
        let app = Some(scope.app);
        let mut panel = Panel::default();
        panel.loaded = true;
        panel.last_app = app;
        panel.save_session = Some(ProfileSaveSession { owner: scope.owner, login: scope.login,
            transport: scope.launch_epoch, authenticated: true, isolated: false });
        panel.live_context = Some(LiveProfileContext::new(scope.owner, scope.launch_epoch, app, scope.playing_revision));
        assert!(panel.store.set_per_game_enabled(scope.app, true));
        assert!(panel.store.update_active(app, |p| p.overlay_level = OverlayLevel::ALL[4]));
        let global = panel.store.global;
        let item = qa_id("perf-profile-overlay");
        let left = pos2(38.0, 68.0);
        let right = pos2(581.0, 68.0);
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        for (settled, a, delta, events, write, index) in [
            (true, false, 0, vec![], false, 4),
            (false, true, 0, vec![], false, 4), // covered; cannot lend its input
            (true, false, 0, vec![], false, 4), // settle the returned row
            (true, true, 0, vec![], true, 0),   // a new A wraps 4 -> Off
            (true, false, 1, vec![], true, 1),  // Off -> 1
            (true, false, 0, vec![Event::PointerMoved(right), button(right, true)], true, 4),
            (true, false, 0, vec![Event::PointerMoved(left)], true, 0), // owned drag to Off
            (true, false, 0, vec![button(left, false)], false, 0),
        ] {
            let mut focus = Focus::default();
            let mut changed = false;
            let mut track = None;
            let mut preview = None;
            let pending = qa::PendingInput { press: a, dir: (delta != 0).then_some(Dir::Right),
                block_activate: delta != 0, ..Default::default() };
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), events, ..Default::default() }, |ui| {
                focus.current = Some(item);
                focus.begin(ui, None, a);
                qa::begin_qam_perf_edits(ui.ctx(), Id::new("m36b-same-game-visit"), bounds,
                    qa::QamPerfEditInput::from_pending(&pending, settled, Some(item), false));
                qa::qam_perf_edit_profile(ui.ctx(), panel.store.active_scope(app), false, false);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: bounds,
                    span: egui::Rangef::new(36.0, 584.0), y: 30.0, s: 1.0,
                    active: settled, place: Place::Page, open_style: true };
                changed |= steam_overlay_choice(&mut rows, Step { item: Some(item), delta }, &mut panel.store, app);
                track = ui.ctx().data(|data| data.get_temp::<qa::QamPerfEditGate>(qa::qam_perf_edit_key())?
                    .current?.rows.into_iter().find(|(id, _)| *id == item.with("hud-track")).map(|(_, r)| r));
                let witness = qa::hud_state::CoveredHudVisit::new(scope, qa::NativeQamPaintScope {
                    viewport: ui.ctx().viewport_id(), pass: ui.ctx().cumulative_pass_nr(), instance: 2,
                    visit: 3, page: 4, tab: qa::SteamRailTab::Performance }, Some(6), ui.ctx().cumulative_frame_nr());
                // Native QAM uses this same gate for both the preview and its observation note.
                preview = qa::hud_state::preview_level(if settled { witness } else { None }, witness,
                    panel.current_qam_hud_level(scope));
                if let Some(level) = preview {
                    qa::hud_state::paint_preview(&mut rows, level, 100);
                }
                let _ = qa::end_qam_perf_edits(ui.ctx());
            });
            textures.finish(&mut out);
            let expected = OverlayLevel::ALL[index];
            let hud = PerfOverlayLevel::from_profile_level(expected);
            assert_eq!(changed, write);
            assert_eq!(panel.store.active_profile(app).overlay_level, expected);
            assert_eq!(panel.store.global, global);
            assert_eq!(preview, (settled && hud.is_visible()).then_some(hud));
            if !write { continue; }
            let bar = track.expect("committed row supplied its actual rail");
            let x = bar.left() + bar.width() * index as f32 / 4.0;
            let mut rails = Vec::new();
            let mut thumbs = Vec::new();
            let mut fills = Vec::new();
            for draw in &out.shapes {
                match &draw.shape {
                    Shape::Rect(r) if r.fill == SpPalette::SLIDER_TRACK_UNFILLED
                        && draw.clip_rect.contains_rect(r.rect) && (r.rect.center().y - bar.center().y).abs() < 0.01 => rails.push(r.rect),
                    Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG && draw.clip_rect.contains(c.center)
                        && (c.center.y - bar.center().y).abs() < 0.01 => thumbs.push(c.center.x),
                    Shape::Rect(r) if r.fill == SpPalette::BLUE_8 && draw.clip_rect.contains_rect(r.rect)
                        && (r.rect.center().y - bar.center().y).abs() < 0.01 => fills.push(r.rect),
                    _ => {}
                }
            }
            assert_eq!((rails.len(), thumbs.len(), fills.len()), (1, 1, usize::from(index != 0)));
            assert!((thumbs[0] - x).abs() < 0.01, "retained thumb must already match the new level");
            if let Some(fill) = fills.first() {
                let end = if index == 4 { rails[0].right() } else { x };
                assert!((fill.left() - rails[0].left()).abs() < 0.01 && (fill.right() - end).abs() < 0.01);
            }
            let has_preview = out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t)
                if t.galley.text() == t!("Overlay preview")));
            assert_eq!(has_preview, index != 0, "Off keeps the slider, not a preview");
        }
    }

    #[test]
    fn w41_qam_overlay_uses_fresh_visible_owner_input_and_preserves_drag_and_profile() {
        use super::super::{PendingInput, QamPerfEditInput, begin_qam_perf_edits, end_qam_perf_edits, qam_perf_edit_profile};
        use super::super::super::focus::Place;
        use egui::{Event, Modifiers, PointerButton};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut store = ProfileStore::default();
        let app = Some(553420);
        assert_eq!(edit_scope(&mut store, app, app, ScopeEdit::PerGame(true)), (true, None));
        store.update_active(app, |p| p.overlay_level = OverlayLevel::ALL[0]);
        store.update_active(None, |p| p.overlay_level = OverlayLevel::ALL[4]);
        let bounds = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(620.0, 250.0));
        let cut = egui::Rect::from_min_max(pos2(0.0, 88.0), bounds.max);
        let theme = ui::Theme::daylight();
        let item = qa_id("perf-profile-overlay");
        let no_pointer = Vec::new;
        let mut frame = |visit, active_app, scope_toggle, clip, press, delta, events: Vec<Event>| {
            if let Some(on) = scope_toggle {
                let _ = edit_scope(&mut store, active_app, active_app, ScopeEdit::PerGame(on));
            }
            let pending = PendingInput {
                press, dir: (delta != 0).then_some(Dir::Right), block_activate: delta != 0,
                ..Default::default()
            };
            let mut focus = Focus::default();
            let mut changed = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), events, ..Default::default() }, |ui| {
                focus.current = Some(item);
                focus.begin(ui, None, press);
                begin_qam_perf_edits(ui.ctx(), egui::Id::new(("w41-overlay-visit", visit)), bounds,
                    QamPerfEditInput::from_pending(&pending, true, Some(item), false));
                qam_perf_edit_profile(ui.ctx(), store.active_scope(active_app), false, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip, span: egui::Rangef::new(36.0, 584.0),
                    y: 30.0, s: 1.0, active: true, place: Place::Page, open_style: true,
                };
                changed |= steam_overlay_choice(&mut rows, Step { item: Some(item), delta }, &mut store, active_app);
                assert!((rows.y - 106.0).abs() < 0.01, "preserve the 76px profile slot");
                let reveal = end_qam_perf_edits(ui.ctx());
                if clip == cut && press && delta == 0 {
                    assert_eq!(reveal.map(|(id, _)| id), Some(item), "hidden A only reveals");
                }
            });
            textures.finish(&mut out);
            (changed, focus.was_steppable(item), store.active_profile(active_app).overlay_level.as_u8())
        };
        assert_eq!(frame(1, app, None, cut, false, 1, no_pointer()), (false, false, 0));
        assert_eq!(frame(1, app, None, cut, true, 0, no_pointer()), (false, false, 0));
        assert_eq!(frame(1, app, None, bounds, false, 1, no_pointer()), (false, true, 0));
        assert_eq!(frame(1, app, None, bounds, false, 1, no_pointer()), (true, true, 1));
        assert_eq!(frame(1, app, None, bounds, true, 0, no_pointer()), (true, true, 2));
        assert_eq!(frame(1, app, Some(false), bounds, true, 0, no_pointer()), (false, true, 4));
        assert_eq!(frame(1, app, None, bounds, false, 0, no_pointer()), (false, true, 4));
        assert_eq!(frame(1, app, None, bounds, true, 0, no_pointer()), (true, true, 0), "A wraps");
        assert_eq!(frame(2, None, None, bounds, false, 1, no_pointer()), (false, true, 0));
        assert_eq!(frame(2, None, None, bounds, false, 1, no_pointer()), (true, true, 1));

        let left = pos2(38.0, 68.0);
        let right = pos2(581.0, 68.0);
        let button = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let press = |pos| vec![Event::PointerMoved(pos), button(pos, true)];
        assert_eq!(frame(2, None, None, bounds, false, 0, press(left)), (true, true, 0));
        assert_eq!(frame(2, None, None, bounds, false, 0, vec![Event::PointerMoved(right)]), (true, true, 4));
        assert_eq!(frame(2, None, None, cut, false, 0, no_pointer()), (false, false, 4));
        assert_eq!(frame(3, None, None, bounds, false, 0, no_pointer()), (false, true, 4));
        assert_eq!(frame(3, None, None, bounds, false, 0,
            vec![Event::PointerMoved(left), button(left, false)]), (false, true, 4), "never reuse old release");
        assert_eq!(frame(3, None, None, bounds, false, 0, press(left)), (true, true, 0));
    }

    #[test]
    fn toggling_the_live_game_applies_only_effective_armada_changes() {
        let mut store = ProfileStore::default();
        let game = Some(570);
        let toggle = |store: &mut ProfileStore, on| edit_scope(store, game, game, ScopeEdit::PerGame(on));
        // The seed is copied from global: enabling an identical profile must not write hardware.
        assert_eq!(toggle(&mut store, true), (true, None));
        assert!(store.update_active(game, |p| p.armada_power_profile = Some(PowerProfilePreset::Performance)));
        assert_eq!(toggle(&mut store, false), (true, Some(ArmadaPowerProfile::Balanced)));
        assert_eq!(toggle(&mut store, true), (true, Some(ArmadaPowerProfile::Performance)));
        assert_eq!(toggle(&mut store, true), (false, None));
        store.global.armada_power_profile = Some(PowerProfilePreset::Eco);
        assert_eq!(toggle(&mut store, false), (true, Some(ArmadaPowerProfile::Eco)));
        // A different running game is never a hardware target for a pre-launch edit.
        assert_eq!(edit_scope(&mut store, game, Some(730), ScopeEdit::PerGame(true)), (true, None));
        assert_eq!(store.active_profile(game).armada_power_profile, Some(PowerProfilePreset::Performance));
        store.global.armada_power_profile = None;
        store.update_active(game, |p| p.armada_power_profile = Some(PowerProfilePreset::Balanced));
        assert_eq!(toggle(&mut store, false), (true, None)); // explicit vs implicit Balanced
    }

    #[test]
    fn w37_paired_fps_input_rejects_clipped_ticks_and_cross_scope_releases() {
        use crate::bigpicture::{focus::Place, quick_access as qa, steam_skin_switch::ActiveSkin};
        use egui::{Event, Id, Key, Modifiers, PointerButton, Rangef, RawInput, Rect};

        let limits = &FpsLimit::ALL[1..];
        for scale in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(920.0, 440.0));
            let item = qa_id("perf-profile-fps-limit");
            let mut frame = |owner, scope, clip, eligible, enabled, delta, events: Vec<Event>| {
                let theme = ui::Theme::daylight();
                let mut focus = Focus::default();
                let mut next = None;
                let mut bar = None;
                let mut steppable = false;
                let mut exists = false;
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                    focus.current = Some(item);
                    focus.begin(ui, None, false);
                    qa::begin_qam_perf_edits(ui.ctx(), Id::new(("w37-fps", owner)), clip,
                        qa::QamPerfEditInput { eligible, focus: Some(item), a: false, touch: delta == 0, ..Default::default() });
                    qa::qam_perf_edit_profile(ui.ctx(), scope, false, false);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus: &mut focus, clip,
                        span: Rangef::new(100.0, 760.0), y: 50.0, s: scale,
                        active: true, place: Place::Page, open_style: true,
                    };
                    next = paired_fps_slider(&mut rows, Step { item: Some(item), delta },
                        limits, FpsLimit::Fps90, enabled, Some(119_880), None);
                    bar = rows.ui.ctx().data(|d| d.get_temp::<qa::QamPerfEditGate>(qa::qam_perf_edit_key()))
                        .and_then(|gate| gate.current.and_then(|frame| frame.fps.map(|paint| paint.bar)));
                    steppable = rows.focus.was_steppable(item);
                    exists = rows.focus.exists(item);
                    let _ = qa::end_qam_perf_edits(rows.ui.ctx());
                });
                textures.finish(&mut out);
                (next, bar, steppable, exists)
            };
            let game = ProfileScope::PerGame(101);
            let other = ProfileScope::PerGame(202);
            let global = ProfileScope::Global;
            let full = frame(1, game, screen, true, true, 0, vec![]);
            let bar = full.1.unwrap();
            assert!(full.2 && full.3, "a complete rail is a real steppable focus item");
            let point = pos2(bar.right() - bar.width() * 0.075, bar.center().y);
            let right_clip = Rect::from_min_max(screen.min,
                pos2(bar.right() - bar.width() * 0.035, screen.bottom()));
            let vertical_clip = Rect::from_min_max(screen.min, pos2(screen.right(), bar.center().y - 0.5));
            assert!(right_clip.contains(point) && !right_clip.contains(pos2(bar.right(), bar.center().y)));
            assert_eq!(nearest_fps_limit(limits, 24.0 + 96.0 * 0.925), Some(FpsLimit::Fps120));
            let button = |pressed| Event::PointerButton {
                pos: point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            let down = || vec![Event::PointerMoved(point), button(true)];
            let up = || vec![button(false)];
            let key = |pressed, repeat| Event::Key {
                key: Key::ArrowRight, physical_key: None, pressed, repeat, modifiers: Modifiers::NONE,
            };

            // Both actual routes may target the same quantized 120 center.
            let clipped = frame(1, game, right_clip, true, true, 0, vec![]);
            assert_eq!(clipped.0, None);
            assert!(clipped.1.is_none() && !clipped.2 && clipped.3,
                "a cut end-stop keeps only a logical reveal anchor, not horizontal stepping");
            assert_eq!(frame(1, game, right_clip, true, true, 1, vec![]).0, None);
            assert_eq!(frame(1, game, right_clip, true, true, 0, down()).0, None);
            assert_eq!(frame(1, game, right_clip, true, true, 0, up()).0, None);
            let clipped = frame(1, game, vertical_clip, true, true, 0, vec![]);
            assert_eq!(clipped.0, None);
            assert!(clipped.1.is_none() && !clipped.2 && clipped.3,
                "a cut thumb cannot trap Left/Right on a non-editable rail");
            assert_eq!(frame(1, game, vertical_clip, true, true, 1, vec![]).0, None);
            let returned = frame(1, game, screen, true, true, 1, vec![]);
            assert_eq!(returned.0, None, "clip just settled");
            assert!(returned.1.is_some() && returned.2 && returned.3);
            assert_eq!(frame(1, game, screen, true, true, 1, vec![]).0, Some(FpsLimit::Fps120));

            // Same AppID/different owner or launch, other AppID, and Global
            // do not inherit a still-held click. A new click can edit.
            assert_eq!(frame(1, game, screen, true, true, 0, down()).0, None);
            assert_eq!(frame(2, game, screen, true, true, 0, up()).0, None);
            assert_eq!(frame(2, game, screen, true, true, 0, down()).0, None);
            assert_eq!(frame(2, global, screen, true, true, 0, up()).0, None);
            assert_eq!(frame(2, global, screen, true, true, 0, down()).0, None);
            assert_eq!(frame(3, other, screen, true, true, 0, up()).0, None);
            assert_eq!(frame(3, other, screen, true, true, 0, down()).0, None);
            assert_eq!(frame(3, other, screen, false, true, 0, vec![]).0, None);
            assert_eq!(frame(3, other, screen, true, true, 0, up()).0, None, "covered/Back");
            assert_eq!(frame(3, other, screen, true, true, 0, down()).0, None);
            assert_eq!(frame(3, other, screen, true, true, 0, up()).0, Some(FpsLimit::Fps120));
            assert_eq!(frame(3, other, screen, true, false, 1, vec![]).0, None, "Off is not an FPS edit");

            assert_eq!(frame(3, other, screen, true, true, 0, vec![]).0, None);
            assert_eq!(frame(3, other, screen, true, true, 1, vec![key(true, false)]).0, Some(FpsLimit::Fps120));
            assert_eq!(frame(3, other, screen, true, true, 1, vec![key(true, true)]).0, Some(FpsLimit::Fps120));
            assert_eq!(frame(4, other, screen, true, true, 1, vec![key(true, true)]).0, None);
            assert_eq!(frame(4, other, screen, true, true, 1, vec![key(true, true)]).0, None);
            assert_eq!(frame(4, other, screen, true, true, 0, vec![key(false, false)]).0, None);
            assert_eq!(frame(4, other, screen, true, true, 1, vec![key(true, false)]).0, Some(FpsLimit::Fps120));
        }
        assert_eq!(fps_and_observed_refresh(FpsLimit::Fps90, true, Some(119_880)), "90 FPS (119.88 Hz)");
    }

    #[test]
    fn w53_paired_fps_drag_uses_release_before_later_hover_and_rejects_changed_paint() {
        use crate::bigpicture::{focus::Place, quick_access as qa, steam_skin_switch::ActiveSkin};
        use egui::{Event, Id, Modifiers, PointerButton, Pos2, Rangef, RawInput, Rect};

        let limits = finite_fps_limits();
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 440.0));
        let reduced = Rect::from_min_max(screen.min, pos2(660.0, 350.0));
        let id = qa_id("perf-profile-fps-limit");
        let mut focus = Focus::default();
        let theme = ui::Theme::daylight();
        let mut frame = |scale: f32, area: Rect, popup: bool, basic: bool, enabled: bool, events: Vec<Event>| {
            let mut result = (None, None);
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                qa::begin_qam_perf_edits(ui.ctx(), Id::unique(("w53-drag", scale.to_bits())), area,
                    qa::QamPerfEditInput { eligible: !popup, touch: true, ..Default::default() });
                qa::qam_perf_edit_profile(ui.ctx(), ProfileScope::Global, basic, false);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: area,
                    span: Rangef::new(70.0, area.right() - 70.0), y: 55.0, s: scale,
                    active: true, place: Place::Page, open_style: true };
                if !basic {
                    result.0 = paired_fps_slider(&mut rows, Step { item: None, delta: 0 },
                        &limits, FpsLimit::Fps60, enabled, Some(60_000), None);
                }
                result.1 = ui.ctx().data(|d| d.get_temp::<qa::QamPerfEditGate>(qa::qam_perf_edit_key()))
                    .and_then(|g| g.current?.fps.map(|p| p.bar));
                let _ = qa::end_qam_perf_edits(ui.ctx());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            result
        };
        let edge = |at, pressed| Event::PointerButton {
            pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let down = |at| vec![Event::PointerMoved(at), edge(at, true)];
        let release_then_hover = |at, after| vec![Event::PointerMoved(at), edge(at, false), Event::PointerMoved(after)];
        let bar = frame(1.0, screen, false, false, true, vec![]).1.expect("presented rail");
        // Move within the rail before releasing. The subsequent hover is free to leave.
        for (end, limit) in [(bar.left_center(), FpsLimit::Fps24), (bar.right_center(), FpsLimit::Fps120)] {
            let away = end + vec2(0.0, 48.0);
            assert_eq!(frame(1.0, screen, false, false, true, down(bar.center())).0, None);
            assert_eq!(frame(1.0, screen, false, false, true, release_then_hover(end, away)).0, Some(limit),
                "a later hover cannot invalidate the selected endpoint");
            assert_eq!(frame(1.0, screen, false, false, true, down(bar.center())).0, None);
            assert_eq!(frame(1.0, screen, false, false, true, release_then_hover(away, end)).0, None,
                "a later hover cannot rescue an out-of-bounds release");
        }
        // Each interruption must retire the old contact without needing an intervening idle frame.
        for (scale, area, popup, basic, enabled) in [
            (1.0, screen, true, false, true), (1.0, screen, false, true, true),
            (1.0, screen, false, false, false), (1.0, reduced, false, false, true),
            (1.5, reduced, false, false, true),
        ] {
            let _ = frame(1.0, screen, false, false, true, vec![]);
            assert_eq!(frame(1.0, screen, false, false, true, down(bar.center())).0, None);
            assert_eq!(frame(scale, area, popup, basic, enabled, vec![]).0, None);
            assert_eq!(frame(1.0, screen, false, false, true, vec![edge(bar.right_center(), false)]).0, None);
        }
        let small = frame(1.5, reduced, false, false, true, vec![]).1.expect("returned scaled rail");
        assert_ne!(small, bar);
        assert_eq!(frame(1.5, reduced, false, false, true, down(small.center())).0, None);
        assert_eq!(frame(1.5, reduced, false, false, true, vec![
            Event::PointerMoved(small.right_center()), edge(small.right_center(), false), Event::PointerGone,
        ]).0, Some(FpsLimit::Fps120), "fresh native touch on the new rail");
    }

    #[test]
    fn w45_paired_fps_requires_presented_value_or_immediate_own_edit() {
        use crate::bigpicture::{focus::Place, quick_access as qa, steam_skin_switch::ActiveSkin};
        use egui::{Event, Id, Key, Modifiers, Rangef, RawInput, Rect};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(920.0, 440.0));
        let item = qa_id("perf-profile-fps-limit");
        let limits = finite_fps_limits();
        let mut frame = |owner, scope, basic, selected, delta, events: Vec<Event>, save| {
            let theme = ui::Theme::daylight();
            let mut focus = Focus::default();
            let mut next = None;
            let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                focus.current = Some(item);
                focus.begin(ui, None, false);
                qa::begin_qam_perf_edits(ui.ctx(), Id::new(("w45-fps", owner)), screen,
                    qa::QamPerfEditInput { eligible: true, focus: Some(item), a: false, touch: delta == 0, ..Default::default() });
                qa::qam_perf_edit_profile(ui.ctx(), scope, basic, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: Rangef::new(100.0, 760.0), y: 50.0, s: 1.5,
                    active: true, place: Place::Page, open_style: true,
                };
                if !basic {
                    next = paired_fps_slider(&mut rows, Step { item: Some(item), delta },
                        &limits, selected, true, Some(119_880), None);
                    if let Some(saved) = next.filter(|_| save) {
                        remember_fps_rail_edit(rows.ui.ctx(), saved);
                    }
                }
                let _ = qa::end_qam_perf_edits(rows.ui.ctx());
            });
            textures.finish(&mut output);
            next
        };
        let game = ProfileScope::PerGame(101);
        let other = ProfileScope::PerGame(202);
        let key = |pressed, repeat| Event::Key {
            key: Key::ArrowRight, physical_key: None, pressed, repeat, modifiers: Modifiers::NONE,
        };

        let f = FpsLimit::Fps40;
        let g = FpsLimit::Fps60;
        assert_eq!(frame(1, game, false, f, 0, vec![], false), None);
        assert_eq!(frame(1, game, false, g, 1, vec![key(true, false)], false), None,
            "a late value may not absorb an input aimed at the previous cap");
        assert_eq!(frame(1, game, false, g, 1, vec![key(true, true)], false), None);
        assert_eq!(frame(1, game, false, g, 0, vec![key(false, false)], false), None);

        assert_eq!(frame(1, game, false, g, 1, vec![key(true, false)], true), Some(FpsLimit::Fps90));
        assert_eq!(frame(1, game, false, FpsLimit::Fps90, 1, vec![key(true, true)], true),
            Some(FpsLimit::Fps120), "a confirmed own step still allows same-rail repeats");

        // The external value can arrive between repeats, while the physical
        // key is held but no new event/step is delivered in this frame.
        assert_eq!(frame(1, game, false, FpsLimit::Fps45, 0, vec![], false), None);
        assert_eq!(frame(1, game, false, FpsLimit::Fps45, 1, vec![key(true, true)], false), None,
            "a silent value change must retire the old held-key lease");
        assert_eq!(frame(1, game, false, FpsLimit::Fps45, 0, vec![key(false, false)], false), None);
        assert_eq!(frame(1, game, false, FpsLimit::Fps45, 1, vec![key(true, false)], true), Some(FpsLimit::Fps60));

        assert_eq!(frame(2, other, true, f, 0, vec![key(true, true)], false), None);
        assert_eq!(frame(2, other, false, f, 1, vec![key(true, true)], false), None);
        assert_eq!(frame(2, other, false, f, 1, vec![key(true, true)], false), None);
        assert_eq!(frame(2, other, false, f, 0, vec![key(false, false)], false), None);
        assert_eq!(frame(2, other, false, f, 1, vec![key(true, false)], false), Some(FpsLimit::Fps45));
        assert_eq!(frame(2, other, false, f, 1, vec![key(true, true)], true), Some(FpsLimit::Fps45),
            "a proposal without an accepted edit leaves the painted base in force");
        assert_eq!(frame(2, other, false, f, 1, vec![key(true, true)], false), None,
            "after an accepted edit the older painted cap cannot renew a held key");
        assert_eq!(frame(2, other, false, FpsLimit::Fps45, 1, vec![key(true, true)], false), None,
            "catching up to the accepted cap cannot reacquire a retired hold");
        assert_eq!(frame(2, other, false, FpsLimit::Fps45, 0, vec![key(false, false)], false), None);
        assert_eq!(frame(2, other, false, FpsLimit::Fps45, 1, vec![key(true, false)], true), Some(FpsLimit::Fps60),
            "a fresh key after release can edit the now-settled readback");
    }

    #[test]
    fn w53_paired_fps_first_single_pad_step_arrives_after_focus_move() {
        use crate::bigpicture::{focus::{Dir, Place}, input, quick_access as qa, steam_skin_switch::ActiveSkin};
        use egui::{Id, Rangef, RawInput, Rect};
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for profile in [ProfileScope::Global, ProfileScope::PerGame(101)] {
        for (direction, buttons, delta, expected) in [
            (Dir::Right, 0x0008, 1, FpsLimit::Fps60),
            (Dir::Left, 0x0004, -1, FpsLimit::Fps40),
        ] {
            for scale in [1.0, 1.25, 1.5] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
                ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
                let mut pad = input::qam_fps_test_sender(&ctx);
                let sample = client::LauncherPadSample { id: 19, buttons, ..Default::default() };
                let neutral = client::LauncherPadSample { buttons: 0, ..sample };
                let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(1100.0, 620.0));
                let item = qa_id("perf-profile-fps-limit");
                let adjacent = qa_id("perf-profile-fps-disabled");
                let limits = finite_fps_limits();
                let mut focus = Focus::default();
                focus.current = Some(adjacent);
                let mut draw = |direction_move: Option<Dir>, pad_dir: Option<Dir>, step: i32| {
                    let theme = ui::Theme::daylight();
                    let mut result = None;
                    let mut receipt = false;
                    let mut output = ctx.run_ui(RawInput { screen_rect: Some(bounds), focused: true, ..Default::default() }, |ui| {
                        // Actual ROOT order: take the previous focused row,
                        // then register navigation and paint the new row.
                        let previous = focus.current;
                        focus.begin_drawer(ui, direction_move, false, |_| false, false);
                        let _ = focus.item(ui, adjacent, Rect::from_min_size(pos2(100.0, 8.0), vec2(660.0, 42.0)), bounds, Place::Page);
                        qa::begin_qam_perf_edits(ui.ctx(), Id::new("w53-first-fps"), bounds, qa::QamPerfEditInput {
                            eligible: true, focus: previous, track_pad: true, pad_dir,
                            touch: step == 0, ..Default::default()
                        });
                        qa::qam_perf_edit_profile(ui.ctx(), profile, false, false);
                        let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: bounds,
                            span: Rangef::new(100.0, 930.0), y: 90.0, s: 1.495 * scale,
                            active: true, place: Place::Page, open_style: true };
                        result = paired_fps_slider(&mut rows, Step { item: Some(item), delta: step },
                            &limits, FpsLimit::Fps45, true, Some(119_880), None);
                        if let Some(saved) = result { remember_fps_rail_edit(rows.ui.ctx(), saved); }
                        let _ = qa::end_qam_perf_edits(rows.ui.ctx());
                        receipt = rows.ui.ctx().data(|data| data.get_temp::<qa::QamPerfEditGate>(qa::qam_perf_edit_key())
                            .and_then(|gate| gate.previous).is_some_and(|frame| frame.fps_pad_scope.is_some()));
                        rows.focus.end(&[adjacent], item);
                    });
                    textures.finish(&mut output);
                    (result, focus.current, receipt, output.viewport_output[&egui::ViewportId::ROOT].repaint_delay)
                };
                pad(&neutral, false);
                for _ in 0..3 {
                    let (result, focused, registered, _) = draw(None, None, 0);
                    assert_eq!(focused, Some(adjacent));
                    assert!(result.is_none() && !registered);
                }
                let (result, focused, registered, delay) = draw(Some(Dir::Down), None, 0);
                assert_eq!(focused, Some(item), "actual focus navigation enters the stable FPS rail");
                assert!(result.is_none() && !registered, "entry frame may not inherit a physical scope");
                assert!(delay.is_zero(), "stable entry must schedule the next settling paint");
                let (result, focused, registered, _) = draw(None, None, 0);
                assert_eq!(focused, Some(item));
                assert!(result.is_none() && registered, "settling paint registers the real scope before input");
                pad(&sample, true);
                assert_eq!(draw(None, Some(direction), delta).0, Some(expected),
                    "first single real pad edge must arrive after focus move");
            }
        }
                }
            });
        }
    }

    #[test]
    fn w46_paired_fps_rejects_inherited_physical_holds_and_keeps_normal_same_rail_repeat() {
        use crate::bigpicture::{focus::{Dir, Place}, input, quick_access as qa, steam_skin_switch::ActiveSkin};
        use egui::{Event, Id, Key, Modifiers, Rangef, RawInput, Rect};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let mut pad = input::qam_fps_test_sender(&ctx);
        let right = client::LauncherPadSample { id: 19, buttons: 0x0008, ..Default::default() };
        let neutral = client::LauncherPadSample { buttons: 0, ..right };
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(920.0, 440.0));
        let item = qa_id("perf-profile-fps-limit");
        let limits = finite_fps_limits();
        let mut draw = |game: AppId, basic: bool, focused: bool, selected: FpsLimit, delta: i32, from_pad: bool, events: Vec<Event>| {
            let theme = ui::Theme::daylight();
            let mut focus = Focus::default();
            let mut result = None;
            let mut output = ctx.run_ui(RawInput { screen_rect: Some(bounds), events, ..Default::default() }, |ui| {
                focus.current = focused.then_some(item);
                focus.begin(ui, None, false);
                let pad_dir = (from_pad && delta != 0).then_some(if delta < 0 { Dir::Left } else { Dir::Right });
                qa::begin_qam_perf_edits(ui.ctx(), Id::new("w46-fps"), bounds, qa::QamPerfEditInput {
                    eligible: true, focus: focused.then_some(item), track_pad: true, pad_dir,
                    touch: delta == 0, ..Default::default()
                });
                qa::qam_perf_edit_profile(ui.ctx(), ProfileScope::PerGame(game), basic, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip: bounds,
                    span: Rangef::new(100.0, 760.0), y: 50.0, s: 1.5,
                    active: true, place: Place::Page, open_style: true,
                };
                if !basic {
                    result = paired_fps_slider(&mut rows, Step { item: Some(item), delta },
                        &limits, selected, true, Some(119_880), None);
                    if let Some(saved) = result { remember_fps_rail_edit(rows.ui.ctx(), saved); }
                }
                let _ = qa::end_qam_perf_edits(rows.ui.ctx());
            });
            textures.finish(&mut output);
            result
        };

        let forty = FpsLimit::Fps40;
        let forty_five = FpsLimit::Fps45;
        pad(&right, true);
        assert_eq!(draw(101, false, true, forty, 0, false, vec![]), None);
        pad(&right, true);
        assert_eq!(draw(101, false, true, forty, 1, true, vec![]), None);
        pad(&neutral, false);
        pad(&right, true);
        assert_eq!(draw(101, false, true, forty, 1, true, vec![]), Some(forty_five));
        pad(&right, true);
        assert_eq!(draw(101, false, true, forty_five, 1, true, vec![]), Some(FpsLimit::Fps60));
        assert_eq!(draw(101, false, true, forty, 0, false, vec![]), None);
        pad(&right, true);
        assert_eq!(draw(101, false, true, forty, 1, true, vec![]), None,
            "a value change between pad repeats cannot renew the old physical hold");
        // Re-establish a real current rail receipt and fresh physical edge.
        assert_eq!(draw(101, false, true, forty, 0, false, vec![]), None);
        pad(&neutral, false);
        pad(&right, true);
        assert_eq!(draw(101, false, true, forty, 1, true, vec![]), Some(forty_five));
        pad(&right, true);
        assert_eq!(draw(101, false, true, forty, 1, true, vec![]), None,
            "a late external readback must retire the held gesture");
        assert_eq!(draw(101, false, true, forty, 0, false, vec![]), None);
        pad(&right, true);
        assert_eq!(draw(101, false, true, forty, 1, true, vec![]), None);

        assert_eq!(draw(202, true, false, forty, 0, false, vec![]), None);
        assert_eq!(draw(202, false, true, forty, 0, false, vec![]), None);
        pad(&right, true);
        assert_eq!(draw(202, false, true, forty, 1, true, vec![]), None);
        assert_eq!(draw(202, false, false, forty, 0, false, vec![]), None);
        assert_eq!(draw(202, false, true, forty, 0, false, vec![]), None);
        pad(&right, true);
        assert_eq!(draw(202, false, true, forty, 1, true, vec![]), None);

        let key = Event::Key { key: Key::ArrowRight, physical_key: None, pressed: true,
            repeat: false, modifiers: Modifiers::NONE };
        assert_eq!(draw(202, false, true, forty, 1, false, vec![key]), Some(forty_five));
    }

    #[test]
    fn w45_scope_and_disable_switches_require_a_new_direction_key_after_handoff() {
        use crate::bigpicture::{focus::Place, quick_access as qa, steam_skin_switch::ActiveSkin};
        use egui::{Event, Id, Key, Modifiers, Rangef, RawInput, Rect};

        for name in ["perf-profile-per-game", "perf-profile-fps-disabled"] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(920.0, 440.0));
            let item = qa_id(name);
            let mut draw = |owner, scope, basic, on, delta, events: Vec<Event>| {
                let theme = ui::Theme::daylight();
                let mut focus = Focus::default();
                let mut next = None;
                let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                    focus.current = Some(item);
                    focus.begin(ui, None, false);
                    qa::begin_qam_perf_edits(ui.ctx(), Id::new(("w45-toggle", owner)), screen,
                        qa::QamPerfEditInput { eligible: true, focus: Some(item), a: false, touch: delta == 0, ..Default::default() });
                    qa::qam_perf_edit_profile(ui.ctx(), scope, basic, false);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus: &mut focus, clip: screen,
                        span: Rangef::new(100.0, 760.0), y: 50.0, s: 1.25,
                        active: true, place: Place::Page, open_style: true,
                    };
                    if !basic {
                        next = performance_scope_toggle(&mut rows, Step { item: Some(item), delta },
                            item, icons::TAG, "Toggle test", on);
                    }
                    let _ = qa::end_qam_perf_edits(rows.ui.ctx());
                });
                textures.finish(&mut output);
                next
            };
            let key = |key, pressed, repeat| Event::Key { key, physical_key: None, pressed,
                repeat, modifiers: Modifiers::NONE };
            let global = ProfileScope::Global;
            let other = ProfileScope::PerGame(202);
            assert_eq!(draw(1, global, false, false, 0, vec![]), None);
            assert_eq!(draw(1, global, false, false, 1, vec![key(Key::ArrowRight, true, false)]), Some(true));
            assert_eq!(draw(2, other, true, false, 1, vec![key(Key::ArrowRight, true, true)]), None);
            assert_eq!(draw(2, other, false, false, 1, vec![key(Key::ArrowRight, true, true)]), None);
            assert_eq!(draw(2, other, false, false, 1, vec![key(Key::ArrowRight, true, true)]), None,
                "a repeated key still has no authority after the new row settles");
            assert_eq!(draw(2, other, false, false, 0, vec![key(Key::ArrowRight, false, false)]), None);
            assert_eq!(draw(2, other, false, false, 1, vec![key(Key::ArrowRight, true, false)]), Some(true));
            assert_eq!(draw(2, other, false, true, -1, vec![key(Key::ArrowLeft, true, false)]), Some(false));
            assert_eq!(draw(2, other, false, false, 1, vec![]), Some(true), "normal routed pad step");
        }
    }

    #[test]
    fn w37_releasing_running_title_preserves_the_workers_original_global_and_other_title() {
        let (a, b, unconfigured) = (11, 22, 33);
        let mut store = ProfileStore::default();
        store.update_active(None, |p| {
            p.armada_power_profile = Some(PowerProfilePreset::Eco);
            p.manual_gpu_clock_mhz = Some(501);
            p.cpu_lavd = Some(false);
            p.fps_limit = FpsLimit::Fps60;
            p.refresh_target = RefreshTarget::Hz120;
        });
        let global = store.global;
        assert!(store.set_per_game_enabled(a, true));
        assert!(store.set_per_game_enabled(b, true));
        store.update_active(Some(a), |p| {
            p.armada_power_profile = Some(PowerProfilePreset::Performance);
            p.manual_gpu_clock_mhz = Some(616);
            p.cpu_lavd = Some(true);
            p.fps_limit = FpsLimit::Fps40;
            p.refresh_target = RefreshTarget::Hz60;
        });
        store.update_active(Some(b), |p| p.fps_limit = FpsLimit::Fps90);
        let a_saved = store.active_profile(Some(a));
        let b_saved = store.active_profile(Some(b));
        let before = store.active_scope(Some(a));
        let context = LiveProfileContext::new(7, 17, Some(a), 24);
        assert!(!changes_live_profile_scope(context, Some(a), before, &store));

        let (edited, preset) = edit_scope(&mut store, Some(a), Some(a), ScopeEdit::PerGame(false));
        assert!(edited);
        assert_eq!(preset, Some(ArmadaPowerProfile::Eco));
        let release = changes_live_profile_scope(context, Some(a), before, &store);
        assert!(release);
        // Without the same-scope sample, ordinary live power edits cannot
        // submit a Some preset; releasing the current override takes the
        // existing reconciler path instead. It does not use the old preset.
        assert!(!should_submit_game_power(false, global.armada_power_profile, false));
        assert!(should_submit_game_power(release, global.armada_power_profile, false));
        let worker = armada_power::confirmed_tuning_store_for_test(&store);
        for app in [None, Some(a), Some(unconfigured)] {
            assert_eq!(worker.active_profile(app), global);
        }
        assert_eq!(worker.active_profile(Some(b)), b_saved);
        assert_eq!(worker.global, global);
        assert_eq!(store.global, global);
        assert_eq!(store.per_game[&a].profile, a_saved);
        assert!(!store.is_per_game_enabled(Some(a)));
        for wrong in [
            LiveProfileContext { running: Some(b), ..context },
            LiveProfileContext { running: None, ..context },
            LiveProfileContext { owner: 0, ..context },
            LiveProfileContext { revision: 0, ..context },
        ] {
            assert!(!changes_live_profile_scope(wrong, Some(a), before, &store));
        }
        assert!(!changes_live_profile_scope(context, Some(b), before, &store));
        assert!(!changes_live_profile_scope(context, Some(a), ProfileScope::Global, &store));

        let (edited, preset) = edit_scope(&mut store, Some(a), Some(a), ScopeEdit::PerGame(true));
        assert!(edited);
        assert_eq!(preset, Some(ArmadaPowerProfile::Performance));
        let enable = changes_live_profile_scope(context, Some(a), ProfileScope::Global, &store);
        assert!(enable);
        assert!(should_submit_game_power(enable, a_saved.armada_power_profile, false));
        let worker = armada_power::confirmed_tuning_store_for_test(&store);
        assert_eq!(worker.active_profile(Some(a)), a_saved);
        assert_eq!(worker.active_profile(Some(b)), b_saved);
        assert_eq!(worker.active_profile(None), global);
        assert!(!changes_live_profile_scope(
            LiveProfileContext { running: Some(b), ..context }, Some(a), ProfileScope::Global, &store,
        ));
    }

    #[test]
    fn w37_refresh_error_is_not_projected_into_another_edit_visit_or_scope() {
        let mut panel = Panel::default();
        let a = RefreshEditView { app: Some(11), scope: ProfileScope::Global, visit: Some(1) };
        let b = RefreshEditView { app: Some(22), ..a };
        let scope_toggle = RefreshEditView { scope: ProfileScope::PerGame(11), ..a };

        for next in [b, scope_toggle, RefreshEditView { visit: Some(2), ..a }] {
            panel.observe_refresh_edit_view(a);
            panel.refresh_reply_view = Some(a);
            let (tx, rx) = oneshot::channel();
            panel.refresh_apply_pending = Some(rx);
            panel.observe_refresh_edit_view(next);
            tx.send(Err(PanelRefreshError::ApplyFailed("old editor"))).unwrap();
            panel.poll_background();
            // An honest scoped error is available for diagnostics, but cannot
            // reappear on the new editor or when returning to the same ID.
            assert!(panel.refresh_error.is_some());
            assert!(panel.visible_refresh_error().is_none());
            panel.observe_refresh_edit_view(a);
            assert!(panel.visible_refresh_error().is_none());
        }

        panel.refresh_reply_view = Some(a);
        let (tx, rx) = oneshot::channel();
        panel.refresh_apply_pending = Some(rx);
        tx.send(Err(PanelRefreshError::ApplyFailed("current editor"))).unwrap();
        panel.poll_background();
        assert!(matches!(panel.visible_refresh_error(), Some(PanelRefreshError::ApplyFailed("current editor"))));
    }

    #[test]
    fn w37_running_handoff_revokes_refresh_writers_before_polling_old_results() {
        let mut panel = Panel::default();
        let a = LiveProfileContext::new(7, 17, Some(11), 24);
        let b = LiveProfileContext { running: Some(22), revision: 25, ..a };
        let home = LiveProfileContext { running: None, revision: 26, ..b };
        let relaunched = LiveProfileContext { login: 18, ..a };
        let switch_owner = LiveProfileContext { owner: 8, ..a };
        panel.observe_live_context(a);
        for next in [b, home, relaunched, switch_owner] {
            panel.observe_live_context(a);
            let (tx, rx) = oneshot::channel();
            let seq = panel.refresh_write_seq.load(Ordering::SeqCst);
            panel.refresh_apply_pending = Some(rx);
            panel.observe_live_context(next);
            assert_ne!(panel.refresh_write_seq.load(Ordering::SeqCst), seq);
            assert!(tx.send(Err(PanelRefreshError::ApplyFailed("stale worker"))).is_err());
            panel.poll_background();
            assert!(panel.refresh_apply_pending.is_none());
            assert!(panel.refresh_error.is_none());
        }
    }

    #[test]
    fn reset_uses_the_post_reset_active_profile_and_restores_implicit_balanced() {
        let mut store = ProfileStore::default();
        let game = Some(570);
        store.set_per_game_enabled(570, true);
        store.update_active(game, |p| p.armada_power_profile = Some(PowerProfilePreset::Performance));
        assert_eq!(edit_scope(&mut store, game, game, ScopeEdit::Reset), (true, Some(ArmadaPowerProfile::Balanced)));
        assert_eq!(edit_scope(&mut store, game, game, ScopeEdit::Reset), (false, None));
        // The active per-game default is Balanced even when global is explicitly Eco.
        store.global.armada_power_profile = Some(PowerProfilePreset::Eco);
        store.update_active(game, |p| p.armada_power_profile = Some(PowerProfilePreset::Performance));
        assert_eq!(edit_scope(&mut store, game, game, ScopeEdit::Reset), (true, Some(ArmadaPowerProfile::Balanced)));
        assert_eq!(store.global.armada_power_profile, Some(PowerProfilePreset::Eco));
        store.update_active(game, |p| p.armada_power_profile = Some(PowerProfilePreset::Performance));
        assert_eq!(edit_scope(&mut store, game, None, ScopeEdit::Reset), (true, None));
        assert_eq!(edit_scope(&mut store, None, None, ScopeEdit::Reset), (true, Some(ArmadaPowerProfile::Balanced)));
    }

    #[test]
    fn fit_fill_stretch_follow_the_selected_catalog() {
        for (lang, expected) in [
            (i18n::Lang::English, ["Fit", "Fill", "Stretch"]),
            (i18n::Lang::SimplifiedChinese, ["适应屏幕", "填充屏幕", "拉伸"]),
            (i18n::Lang::Spanish, ["Ajustar", "Rellenar", "Estirar"]),
            (i18n::Lang::French, ["Ajuster", "Remplir", "Étirer"]),
            (i18n::Lang::Russian, ["По размеру", "Заполнить", "Растянуть"]),
        ] {
            crate::builtin::with_language(lang, || {
                assert_eq!([ScalingMode::Fit, ScalingMode::Fill, ScalingMode::Stretch].map(scaling_mode_label), expected);
            });
        }
    }

    #[test]
    fn reset_active_only_resets_current_scope() {
        let mut store = ProfileStore::default();
        store.global.fps_limit = FpsLimit::Fps90;
        store.set_per_game_enabled(555, true);
        store.update_active(Some(555), |p| {
            p.fps_limit = FpsLimit::Fps40;
            p.allow_tearing = true;
        });

        // Resetting while App 555 is active only resets App 555, leaving Global intact.
        assert!(store.reset_active(Some(555)));
        assert_eq!(store.active_profile(Some(555)), PerformanceProfile::default());
        assert_eq!(store.global.fps_limit, FpsLimit::Fps90);

        // Resetting while Global is active resets Global.
        assert!(store.reset_active(None));
        assert_eq!(store.global, PerformanceProfile::default());
    }

    #[test]
    fn s03_npu_and_vela_npu_env_knobs_are_strictly_excluded_and_preserved() {
        for protected in [
            "VELA_NPU_POWER",
            "vela-npu-mode",
            "VELA_NPU_FREQ",
            "ODIN_NPU_TDP",
            "NPU_POWER_LIMIT",
            "npu_governor",
            "TDP_LIMIT",
            "POWER_LIMIT_W",
            "aurora_npu_override",
            "CUSTOM_NPU",
        ] {
            assert!(is_protected_env_key(protected), "must protect NPU/power key: {protected}");
        }
        assert!(!is_protected_env_key("MANGOHUD"));
        assert!(!is_protected_env_key("AURORA_PERF_FPS_LIMIT"));

        let mut baseline = BTreeMap::new();
        baseline.insert("VELA_NPU_POWER".into(), "stock".into());
        baseline.insert("vela-npu-mode".into(), "readonly".into());
        baseline.insert("ODIN_NPU_POWER_MODE".into(), "auto".into());
        baseline.insert("NPU_POWER_LIMIT".into(), "default".into());
        let profile = PerformanceProfile {
            fps_limit: FpsLimit::Fps60,
            refresh_target: RefreshTarget::Hz120,
            allow_tearing: true,
            overlay_level: OverlayLevel::Detailed,
            scaling_filter: ScalingFilter::Fsr,
            sharpness: 5,
            ..Default::default()
        };
        let merged = merge_runtime_env(&profile, &baseline);
        for (k, v) in &baseline {
            assert_eq!(merged.get(k), Some(v), "NPU knob {k} must remain read-only");
        }
    }

    #[test]
    fn w24_scaling_notes_distinguish_pixel_integer_and_fsr_without_runtime_receipt() {
        let ctx = egui::Context::default();
        let preview = |options: Option<&str>| refresh_launch_preference(&ctx, None, options.map(str::to_owned), Instant::now());
        let pixel = scaling_launch_notes(ScalingFilter::Nearest, &preview(None), false);
        assert!(pixel.iter().any(|s| s.contains(primary_filter_label(ScalingFilter::Nearest))
            && s.contains(t!("Unavailable"))));
        assert!(!pixel.iter().any(|s| s.contains(t!("Integer scaling filter"))));
        let integer = scaling_launch_notes(ScalingFilter::Integer, &preview(None), false);
        assert!(integer.iter().any(|s| s.contains(t!("Integer scaling filter"))));
        for filter in [ScalingFilter::Linear, ScalingFilter::Nearest, ScalingFilter::Integer] {
            assert!(scaling_launch_notes(filter, &preview(None), false).iter()
                .any(|s| s.contains(t!("Sharpness")) && s.contains(t!("Unavailable"))));
        }
        let fsr = scaling_launch_notes(ScalingFilter::Fsr, &preview(None), false);
        assert!(fsr.iter().any(|s| s == t!("FSR is a launch filter; native sharpening is unavailable.")));
        for options in ["WINE_FULLSCREEN_FSR=0 %command%", "lsfg-vk %command%"] {
            let deferred = scaling_launch_notes(ScalingFilter::Fsr, &preview(Some(options)), false);
            assert!(deferred.iter().any(|s| s.contains(t!("Sharpness")) && s.contains(t!("Unavailable"))));
            assert!(!deferred.iter().any(|s| s == t!("Applies the next time this game starts.")));
        }
    }

    #[test]
    fn s04_sharpness_and_integer_scaling_persist_clamp_export_and_reset() {
        assert_eq!(
            ScalingFilter::ALL,
            [ScalingFilter::Linear, ScalingFilter::Nearest, ScalingFilter::Integer, ScalingFilter::Fsr]
        );
        for filter in ScalingFilter::ALL {
            assert!(!scaling_filter_label(filter).trim().is_empty());
        }
        assert_eq!(clamp_sharpness(0), 0);
        assert_eq!(clamp_sharpness(5), 5);
        assert_eq!(clamp_sharpness(99), MAX_SHARPNESS);

        let mut store = ProfileStore::default();
        store.update_active(None, |p| {
            p.scaling_filter = ScalingFilter::Integer;
            p.sharpness = 42;
        });
        assert_eq!(store.global.scaling_filter, ScalingFilter::Integer);
        assert_eq!(store.global.sharpness, MAX_SHARPNESS);

        // Integer scaling exports integer filter + WINE_FULLSCREEN_INTEGER_SCALING, and sharpness.
        let int_env = build_runtime_env(&store.global, &BTreeMap::new());
        assert_eq!(int_env.get("AURORA_PERF_SCALING_FILTER").map(String::as_str), Some("integer"));
        assert_eq!(int_env.get("WINE_FULLSCREEN_INTEGER_SCALING").map(String::as_str), Some("1"));
        assert_eq!(int_env.get("AURORA_PERF_SHARPNESS").map(String::as_str), Some("5"));
        assert!(!int_env.contains_key("WINE_FULLSCREEN_FSR_STRENGTH"));

        // Persist and reload round-trip, including clamping out-of-range JSON sharpness and serde alias.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(PROFILES_FILENAME);
        save_to_path(&path, &store).unwrap();
        let (reloaded, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Loaded);
        assert_eq!(reloaded.global.scaling_filter, ScalingFilter::Integer);
        assert_eq!(reloaded.global.sharpness, 5);

        let raw_json = r#"{
            "version": 1,
            "global": {"scaling_filter": "integer", "sharpness": 12},
            "per_game": {
                "730": {
                    "use_per_game_profile": true,
                    "profile": {"scaling_filter": "fsr", "sharpness": 3}
                }
            }
        }"#;
        std::fs::write(&path, raw_json).unwrap();
        let (sanitized, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Loaded);
        assert_eq!(sanitized.global.sharpness, MAX_SHARPNESS);
        assert_eq!(sanitized.global.scaling_filter, ScalingFilter::Integer);
        assert!(sanitized.use_per_game_profile(Some(730)));
        assert_eq!(sanitized.active_profile(Some(730)).scaling_filter, ScalingFilter::Fsr);
        assert_eq!(sanitized.active_profile(Some(730)).sharpness, 3);

        // Reset restores clean defaults including sharpness = 0 and Linear scaling.
        let mut resettable = sanitized;
        assert!(resettable.reset_active(Some(730)));
        assert_eq!(resettable.active_profile(Some(730)), PerformanceProfile::default());
        assert_eq!(resettable.active_profile(Some(730)).sharpness, 0);
        assert_eq!(resettable.active_profile(Some(730)).scaling_filter, ScalingFilter::Linear);
    }

    #[test]
    fn s04_per_game_fork_revert_and_game_switch_override_cleanup() {
        let mut store = ProfileStore::default();
        store.update_active(None, |p| {
            p.fps_limit = FpsLimit::Fps60;
            p.scaling_filter = ScalingFilter::Integer;
            p.sharpness = 2;
        });

        // Enabling use_per_game_profile forks cleanly from current global defaults.
        assert!(store.set_use_per_game_profile(1001, true));
        assert!(store.use_per_game_profile(Some(1001)));
        assert_eq!(store.active_profile(Some(1001)), store.global);

        // Customize Game 1001 without affecting global.
        assert!(store.update_active(Some(1001), |p| {
            p.fps_limit = FpsLimit::Fps40;
            p.scaling_filter = ScalingFilter::Fsr;
            p.sharpness = 5;
            p.allow_tearing = true;
        }));
        assert_eq!(store.global.fps_limit, FpsLimit::Fps60);
        assert_eq!(store.global.sharpness, 2);

        // Switching to Game 2002 (no per-game override) or Home (None) clears Game 1001's active override.
        let mut panel = Panel::default();
        panel.loaded = true;
        panel.store = store.clone();
        assert!(panel.observe_app(Some(1001)));
        assert_eq!(panel.active_override_app, Some(1001));

        let baseline = RuntimeEnvBaseline::from(BTreeMap::from([
            ("DXVK_HDR".to_owned(), "1".to_owned()),
            ("MANGOHUD_CONFIG".to_owned(), "position=top-left".to_owned()),
        ]));
        let mut env_from_game_a = transition_runtime_env(
            &panel.store,
            Some(1001),
            &baseline,
        );
        assert_eq!(env_from_game_a.get("AURORA_PERF_FPS_LIMIT").map(String::as_str), Some("40"));
        assert_eq!(env_from_game_a.get("AURORA_PERF_SHARPNESS").map(String::as_str), Some("5"));
        assert_eq!(env_from_game_a.get("AURORA_PERF_ALLOW_TEARING").map(String::as_str), Some("1"));

        // Transitioning to Game 2002 clears Game 1001's active override and applies Global cleanly.
        assert!(panel.observe_app(Some(2002)));
        assert_eq!(panel.active_override_app, None);
        let env_game_b = transition_runtime_env(&panel.store, Some(2002), &baseline);
        assert_eq!(env_game_b.get("DXVK_HDR").map(String::as_str), Some("1"));
        assert_eq!(env_game_b.get("AURORA_PERF_FPS_LIMIT").map(String::as_str), Some("60"));
        assert_eq!(env_game_b.get("AURORA_PERF_SCALING_FILTER").map(String::as_str), Some("integer"));
        assert_eq!(env_game_b.get("WINE_FULLSCREEN_INTEGER_SCALING").map(String::as_str), Some("1"));
        assert_eq!(env_game_b.get("AURORA_PERF_SHARPNESS").map(String::as_str), Some("2"));
        assert!(!env_game_b.contains_key("AURORA_PERF_ALLOW_TEARING"));
        assert!(!env_game_b.contains_key("MESA_VK_WSI_PRESENT_MODE"));
        assert!(!env_game_b.contains_key("WINE_FULLSCREEN_FSR"));
        assert!(!env_game_b.contains_key("WINE_FULLSCREEN_FSR_STRENGTH"));

        // Returning to Home (None) also clears any active override and preserves protected vars.
        let home_no_overlays = transition_runtime_env(&ProfileStore::default(), None, &baseline);
        assert_eq!(home_no_overlays.get("MANGOHUD_CONFIG").map(String::as_str), Some("position=top-left"));
        assert!(!home_no_overlays.contains_key("MANGOHUD"));
        assert!(!home_no_overlays.contains_key("DXVK_FRAME_RATE"));
        assert!(!home_no_overlays.contains_key("WINE_FULLSCREEN_FSR"));
        clear_runtime_overrides(&mut env_from_game_a);
        assert_eq!(env_from_game_a.get("DXVK_HDR").map(String::as_str), Some("1"));
        assert!(!env_from_game_a.keys().any(|k| k.starts_with("AURORA_PERF_")));

        assert!(panel.observe_app(None));
        assert_eq!(panel.active_override_app, None);

        // Disabling per-game override on Game 1001 reverts immediately to Global.
        assert!(panel.store.set_use_per_game_profile(1001, false));
        assert!(!panel.store.use_per_game_profile(Some(1001)));
        assert_eq!(panel.store.active_profile(Some(1001)), panel.store.global);
    }

    #[test]
    fn high_bit_shortcut_switch_and_debounced_edits_keep_separate_scopes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROFILES_FILENAME);
        let mut panel = Panel::default();
        let a = 42;
        let b = 0x8000_002a;
        for (id, fps) in [(a, FpsLimit::Fps30), (b, FpsLimit::Fps90)] {
            assert!(panel.observe_app(Some(id)));
            assert!(panel.store.set_per_game_enabled(id, true));
            panel.store.update_active(Some(id), |p| p.fps_limit = fps);
            panel.saver.enqueue(path.clone(), &ProfileStore::default(), LoadStatus::Missing, &panel.store, None).unwrap();
        }
        assert!(panel.observe_app(None));
        panel.saver.flush();
        let (saved, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Loaded);
        assert_eq!(saved.active_profile(Some(a)).fps_limit, FpsLimit::Fps30);
        assert_eq!(saved.active_profile(Some(b)).fps_limit, FpsLimit::Fps90);
        assert_eq!(saved.active_profile(None).fps_limit, FpsLimit::Off);
    }

    #[test]
    fn w16_async_saver_receipt_binds_exact_coalesced_store_and_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(PROFILES_FILENAME);
        let mut saver = AsyncSaver::default();
        let mut store = ProfileStore::default();
        store.global.fps_limit = FpsLimit::Fps30;
        let old = saver.enqueue(path.clone(), &ProfileStore::default(), LoadStatus::Missing, &store, None).unwrap();
        store.global.fps_limit = FpsLimit::Fps90;
        let new = saver.enqueue(path.clone(), &ProfileStore::default(), LoadStatus::Missing, &store, None).unwrap();
        saver.flush();
        let (verified, failed) = saver.receipts_after(0, 0);
        assert_eq!(verified, Some((new, store.clone())));
        assert!(failed.is_none());
        assert!(!saver.committed(old));
        assert!(saver.committed(new));

        let bad = path.join("not-a-directory");
        let _ = saver.enqueue(bad, &store, LoadStatus::Loaded, &ProfileStore::default(), None);
        let bad_gen = saver.next_gen;
        saver.flush();
        let (verified, failed) = saver.receipts_after(new, 0);
        assert!(verified.is_none());
        assert_eq!(failed.unwrap().0, bad_gen);
        assert!(!saver.committed(bad_gen));
        assert_eq!(load_from_path(&path), (store, LoadStatus::Loaded));
    }

    fn m47k_open(path: &std::path::Path) -> Panel {
        let (store, status) = open_for_edit(path).unwrap();
        let mut panel = Panel::default();
        panel.persistence.load(&store, status, 0);
        panel.store = store;
        panel.loaded = true;
        panel.last_app = Some(42);
        panel
    }

    fn m47k_seed(path: &std::path::Path) -> ProfileStore {
        let mut p = ProfileStore::default();
        p.global.fps_limit = FpsLimit::Fps30;
        for (id, cap) in [(42, FpsLimit::Fps40), (202, FpsLimit::Fps90)] {
            assert!(p.set_per_game_enabled(id, true));
            assert!(p.update_active(Some(id), |v| v.fps_limit = cap));
        }
        assert_eq!(save_to_path_verified(path, &p).unwrap(), p);
        p
    }

    #[test]
    fn m49r_qam_late_game_receipt_keeps_current_global_cap_and_own_restore() {
        use FpsLimit::*;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("profiles.json");
        let app = Some(42);
        let mut base = m47k_seed(&path);
        assert!(base.update_active(None, |p| p.fps_limit = Off));
        assert!(base.update_active(app, |p| p.fps_limit = Off));
        assert_eq!(save_to_path_verified(&path, &base).unwrap(), base);
        let mut panel = m47k_open(&path);
        let limits = finite_fps_limits();
        let shown = |panel: &Panel, app| {
            FpsSelection::new(panel.store.active_profile(app).fps_limit,
                panel.store.remembered_fps(app), &limits).unwrap()
        };
        assert_eq!(shown(&panel, app), FpsSelection { selected: Off, resume: Fps40 });
        let restore_game = shown(&panel, app).edit(None, Some(false), &limits).unwrap();
        assert!(panel.store.update_active(app, |p| p.fps_limit = restore_game));
        let intent = panel.persistence.capture_save(&panel.store, app, 1);
        assert_eq!(panel.saver.enqueue_profile(path.clone(), intent, None, false).unwrap(), 1);
        panel.persistence.record_selection(1, &panel.store, false);
        panel.saver.flush();
        assert!(panel.saver.committed(1));

        // The old write is on disk, but its receipt has not yet reached the panel.
        assert!(edit_scope(&mut panel.store, app, app, ScopeEdit::PerGame(false)).0);
        assert_eq!(shown(&panel, app), FpsSelection { selected: Off, resume: Fps30 });
        let restore_global = shown(&panel, app).edit(None, Some(false), &limits).unwrap();
        assert!(panel.store.update_active(app, |p| p.fps_limit = restore_global));
        let step_global = shown(&panel, app).edit(Some(Fps24), None, &limits).unwrap();
        assert!(panel.store.update_active(app, |p| p.fps_limit = step_global));
        let intent = panel.persistence.capture_save(&panel.store, app, 2);
        panel.persistence.record_selection(2, &panel.store, false);
        panel.poll_save_receipts();
        assert_eq!(panel.store.active_scope(app), ProfileScope::Global, "late game receipt must not revive an override");
        assert_eq!(shown(&panel, app), FpsSelection { selected: Fps24, resume: Fps24 });
        assert_eq!(panel.persistence.status(&panel.store, app), ProfilePersistenceStatus::Pending);
        assert_eq!(base.per_game[&202], panel.store.per_game[&202]);

        // Save the choice based on the predecessor's verified CAS, not on recapturing user input.
        assert_eq!(panel.saver.enqueue_profile(path.clone(), intent, None, false).unwrap(), 2);
        panel.saver.flush();
        panel.poll_save_receipts();
        assert!(panel.saver.committed(2));
        assert_eq!(panel.store, open_for_edit(&path).unwrap().0);
        assert_eq!(panel.persistence.status(&panel.store, app), ProfilePersistenceStatus::Verified);

        assert!(edit_scope(&mut panel.store, app, app, ScopeEdit::PerGame(true)).0);
        let step_game = shown(&panel, app).edit(Some(Fps60), None, &limits).unwrap();
        assert!(panel.store.update_active(app, |p| p.fps_limit = step_game));
        panel.persist_to(path.clone(), None, true, false);
        assert!(panel.saver.committed(3));
        assert_eq!(panel.store, open_for_edit(&path).unwrap().0);
        assert_eq!(shown(&panel, app), FpsSelection { selected: Fps60, resume: Fps60 });
        assert_eq!(shown(&panel, None), FpsSelection { selected: Fps24, resume: Fps24 });
        assert_eq!(panel.store.scope_snapshot(ProfileScope::PerGame(202)),
            base.scope_snapshot(ProfileScope::PerGame(202)));
    }


    #[test]
    fn m51w_qam_profile_handoff_preserves_scope_memory_and_retires_refresh() {
        use FpsLimit::*;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("profiles.json");
        let (a,b)=(Some(42),Some(202));
        let mut base=ProfileStore::default();
        let limits=finite_fps_limits();
        base.update_active(None, |p| p.fps_limit=Fps90);
        base.update_active(None, |p| p.fps_limit=Off);
        assert!(base.set_per_game_enabled(42,true));
        assert!(base.set_per_game_enabled(202,true));
        base.update_active(a, |p| { p.fps_limit=Fps40; p.refresh_target=RefreshTarget::Hz60; });
        base.update_active(a, |p| p.fps_limit=Off);
        base.update_active(b, |p| p.fps_limit=Fps24);
        base.update_active(b, |p| p.fps_limit=Off);
        assert_eq!(save_to_path_verified(&path,&base).unwrap(),base);
        let mut panel=m47k_open(&path);
        let scope=|p:&Panel, app| FpsSelection::new(p.store.active_profile(app).fps_limit,p.store.remembered_fps(app),&limits).unwrap();
        let old=LiveProfileContext::new(7,17,a,1);
        panel.observe_live_context(old);
        assert_eq!(scope(&panel,a).resume,Fps40);
        let cap=scope(&panel,a).edit(None,Some(false),&limits).unwrap();
        panel.store.update_active(a, |p| p.fps_limit=cap);
        let intent=panel.persistence.capture_save(&panel.store,a,1);
        assert_eq!(panel.saver.enqueue_profile(path.clone(),intent,None,false).unwrap(),1);
        panel.persistence.record_selection(1,&panel.store,false);
        panel.saver.flush();
        assert!(panel.saver.committed(1));

        let handoff=|p:&mut Panel, next:LiveProfileContext| {
            let (tx,rx)=oneshot::channel();
            let seq=p.refresh_write_seq.load(Ordering::SeqCst);
            p.refresh_apply_pending=Some(rx);
            p.observe_live_context(next);
            assert_ne!(p.refresh_write_seq.load(Ordering::SeqCst),seq);
            assert!(tx.send(Err(PanelRefreshError::ApplyFailed("retired scope"))).is_err());
            assert!(p.refresh_apply_pending.is_none());
            assert!(p.refresh_error.is_none());
            assert!(p.observe_app(next.running));
        };
        let next=LiveProfileContext { running:b,revision:2,..old };
        handoff(&mut panel,next);
        assert_eq!(scope(&panel,b),FpsSelection {selected:Off,resume:Fps24});
        let cap=scope(&panel,b).edit(None,Some(false),&limits).unwrap();
        panel.store.update_active(b, |p| p.fps_limit=cap);
        let intent=panel.persistence.capture_save(&panel.store,b,2);
        panel.persistence.record_selection(2,&panel.store,false);
        panel.poll_save_receipts();
        assert_eq!(scope(&panel,b).selected,Fps24,"A receipt must not replace unsaved B");
        assert_eq!(panel.persistence.status(&panel.store,b),ProfilePersistenceStatus::Pending);
        assert_eq!(scope(&panel,None),FpsSelection{selected:Off,resume:Fps90});
        assert_eq!(panel.store.global.refresh_target,RefreshTarget::Auto);
        assert_eq!(panel.saver.enqueue_profile(path.clone(),intent,None,false).unwrap(),2);
        panel.saver.flush();
        panel.poll_save_receipts();
        assert_eq!(panel.store,open_for_edit(&path).unwrap().0);
        let home=LiveProfileContext{running:None,revision:3,..next};
        handoff(&mut panel,home);
        assert_eq!(scope(&panel,None).resume,Fps90);
        let reentry=LiveProfileContext{revision:4,..old};
        handoff(&mut panel,reentry);
        assert_eq!(scope(&panel,a).selected,Fps40);
        assert!(running_game_has_refresh_override(&panel.store,a));
        let transition=|p:&mut Panel, enable:bool, running| {
            let before_scope=p.store.active_scope(a);
            let before_target=p.store.active_profile(a).refresh_target;
            let edit=ScopeEdit::PerGame(enable);
            let changed=edit_scope(&mut p.store,a,running,edit).0;
            let plan=if changed { plan_scope_refresh_sync_for_running(before_scope,before_target,
                p.store.active_scope(a),p.store.active_profile(a).refresh_target,running,
                running_game_has_refresh_override(&p.store,running),edit) } else { None };
            (changed,plan)
        };
        assert_eq!(transition(&mut panel,false,a),(true,Some(PanelRefreshSyncPlan{
            scope:PanelRefreshScope::PerGame(42),request:PanelRefreshRequest::Auto,apply_hardware:true})));
        assert_eq!(scope(&panel,a).resume,Fps90);
        assert_eq!(transition(&mut panel,false,a),(false,None));
        assert_eq!(transition(&mut panel,true,b),(true,Some(PanelRefreshSyncPlan{
            scope:PanelRefreshScope::PerGame(42),request:PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60),apply_hardware:false})));
        assert_eq!(transition(&mut panel,true,a),(false,None));
        assert_eq!(scope(&panel,a).selected,Fps40);
        assert_eq!(scope(&panel,b).selected,Fps24);
        assert_eq!(scope(&panel,None),FpsSelection{selected:Off,resume:Fps90});
        assert_eq!(panel.store.global.refresh_target,RefreshTarget::Auto);
        let off=scope(&panel,a).edit(None,Some(true),&limits).unwrap();
        panel.store.update_active(a, |p| p.fps_limit=off);
        assert_eq!(scope(&panel,a).edit(None,Some(false),&limits),Some(Fps40));
        panel.persist_to(path.clone(),None,true,false);
        assert!(panel.saver.committed(3));
        assert_eq!(panel.store,open_for_edit(&path).unwrap().0);
    }



    #[test]
    fn w53_m47k_real_worker_keeps_new_global_and_restores_editor_without_rewriting_it() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("profiles.json");
        let base = m47k_seed(&path);
        let mut panel = m47k_open(&path);
        assert!(panel.store.update_active(Some(42), |v| v.fps_limit = FpsLimit::Fps60));
        let mut external = base.clone();
        assert!(external.update_active(None, |v| v.fps_limit = FpsLimit::Fps120));
        save_to_path_verified(&path, &external).unwrap();
        assert_eq!(open_for_edit(&path).unwrap().0.global.fps_limit, FpsLimit::Fps120);
        panel.persist_to(path.clone(), None, false, false);
        panel.saver.request_flush_async();
        panel.saver.flush();
        panel.poll_save_receipts();
        let (disk, status) = open_for_edit(&path).unwrap();
        assert_eq!(status, LoadStatus::Loaded);
        assert_eq!(disk.scope_snapshot(ProfileScope::PerGame(202)), base.scope_snapshot(ProfileScope::PerGame(202)));
        assert_eq!(disk.global.fps_limit, FpsLimit::Fps120, "M47F external global must survive");
        assert_eq!(disk.last_global_fps, Some(FpsLimit::Fps120));
        assert_eq!(disk.active_profile(Some(42)).fps_limit, FpsLimit::Fps60);
        assert!(panel.saver.committed(1));
        assert_eq!(panel.store, disk, "the UI and hardware receipt must use actual merged values");
        assert_eq!(panel.persistence.status(&panel.store, None), ProfilePersistenceStatus::Verified);

        assert!(panel.store.set_per_game_enabled(42, false));
        panel.persist_to(path.clone(), None, true, false);
        let disabled = open_for_edit(&path).unwrap().0;
        assert!(panel.saver.committed(2));
        assert_eq!(disabled.active_profile(Some(42)), external.global);
        assert_eq!(disabled.per_game[&42].profile.fps_limit, FpsLimit::Fps60);
        assert_eq!(disabled.last_game_fps[&42], FpsLimit::Fps60);
        assert_eq!(disabled.per_game[&202], base.per_game[&202]);
    }

    #[test]
    fn w53_m47k_same_scope_conflict_cannot_be_committed_by_retry_or_navigation() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("profiles.json");
        let mut external = m47k_seed(&path);
        let mut panel = m47k_open(&path);
        assert!(panel.store.update_active(Some(42), |v| v.fps_limit = FpsLimit::Fps60));
        // Even a change only to the remembered cap is a change to this scope.
        external.last_game_fps.insert(42, FpsLimit::Fps90);
        save_to_path_verified(&path, &external).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        for retry in [false, true] {
            if retry { panel.last_app = None; }
            panel.persist_to(path.clone(), None, true, retry);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            assert!(!panel.saver.committed(panel.saver.next_gen));
            assert!(panel.saver.needs_conflict_review(panel.saver.next_gen));
            assert_eq!(panel.persistence.status(&panel.store, Some(42)), ProfilePersistenceStatus::Failed);
        }
        let mut reopened = m47k_open(&path);
        assert_eq!(reopened.store, external);
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "review isn't a write");
        assert!(reopened.store.update_active(Some(42), |v| v.fps_limit = FpsLimit::Fps60));
        reopened.persist_to(path.clone(), None, true, false);
        assert!(reopened.saver.committed(1));
        assert_eq!(open_for_edit(&path).unwrap().0, reopened.store);
    }

    #[test]
    fn w53_m47k_transient_retry_rechecks_disk_preserving_other_game_and_global() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("profiles.json");
        let mut external = m47k_seed(&path);
        let mut panel = m47k_open(&path);
        assert!(panel.store.update_active(Some(42), |v| v.fps_limit = FpsLimit::Fps60));
        panel.persist_to(path.join("not-a-directory"), None, true, false);
        assert!(!panel.saver.committed(1));
        assert!(!panel.saver.needs_conflict_review(panel.saver.next_gen));
        assert_eq!(panel.persistence.retry_revision(&panel.store), Some(1));
        assert!(external.update_active(Some(202), |v| v.fps_limit = FpsLimit::Off));
        assert!(external.update_active(None, |v| v.fps_limit = FpsLimit::Fps120));
        save_to_path_verified(&path, &external).unwrap();
        panel.last_app = None;
        panel.persist_to(path.clone(), None, true, true);
        let disk = open_for_edit(&path).unwrap().0;
        assert!(panel.saver.committed(2));
        assert_eq!(disk.scope_snapshot(ProfileScope::Global), external.scope_snapshot(ProfileScope::Global));
        assert_eq!(disk.scope_snapshot(ProfileScope::PerGame(202)), external.scope_snapshot(ProfileScope::PerGame(202)));
        assert_eq!(disk.active_profile(Some(42)).fps_limit, FpsLimit::Fps60);
        assert_eq!(panel.store, disk);
        assert_eq!(panel.persistence.retry_revision(&panel.store), None);
    }

    #[test]
    fn w53_m47k_unseen_own_commit_is_not_authority_for_a_merged_scope() {
        for same in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("profiles.json");
            let mut external = m47k_seed(&path);
            let mut panel = m47k_open(&path);
            assert!(external.update_active(Some(202), |v| v.fps_limit = FpsLimit::Fps120));
            save_to_path_verified(&path, &external).unwrap();
            assert!(panel.store.update_active(Some(42), |v| v.fps_limit = FpsLimit::Fps60));
            // Admit revision 1 normally but do not poll its receipt until after revision 2 is staged.
            let intent = panel.persistence.capture_save(&panel.store, Some(42), 1);
            panel.saver.enqueue_profile(path.clone(), intent, None, false).unwrap();
            panel.persistence.record_selection(1, &panel.store, false);
            panel.saver.flush();
            assert!(panel.saver.committed(1));
            let app = if same { 42 } else { 202 };
            panel.last_app = Some(app);
            assert!(panel.store.update_active(Some(app), |v| v.fps_limit = FpsLimit::Fps40));
            panel.persist_to(path.clone(), None, true, false);
            let disk = open_for_edit(&path).unwrap().0;
            assert_eq!(panel.saver.committed(2), same, "only our own earlier edit can advance its baseline");
            assert_eq!(disk.active_profile(Some(202)).fps_limit, FpsLimit::Fps120);
            assert_eq!(disk.active_profile(Some(42)).fps_limit, if same { FpsLimit::Fps40 } else { FpsLimit::Fps60 });
        }
    }

    #[test]
    fn w53_m47k_global_inheritance_and_first_fork_require_the_reviewed_scope() {
        for fork in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("profiles.json");
            let mut external = m47k_seed(&path);
            let mut panel = m47k_open(&path);
            panel.last_app = Some(333);
            if fork {
                assert!(panel.store.set_per_game_enabled(333, true));
                assert!(external.update_active(None, |v| v.fps_limit = FpsLimit::Fps120));
            } else {
                assert!(panel.store.update_active(Some(333), |v| v.fps_limit = FpsLimit::Fps60));
                assert!(external.set_per_game_enabled(333, true));
            }
            save_to_path_verified(&path, &external).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            panel.persist_to(path.clone(), None, true, false);
            assert!(!panel.saver.committed(1));
            assert!(panel.saver.needs_conflict_review(panel.saver.next_gen));
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn w52_home_per_title_failure_retries_only_the_current_store_and_reads_it_back() {
        use ProfilePersistenceStatus::*;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(PROFILES_FILENAME);
        let mut panel = Panel::default();
        let owner = ProfileSaveSession { owner: 7, login: 2, transport: 19, authenticated: true, isolated: false };
        panel.observe_save_session(owner);
        panel.loaded = true;
        let mut original = ProfileStore::default();
        original.set_per_game_enabled(42, true);
        save_to_path(&path, &original).unwrap();
        panel.store = original.clone();
        panel.persistence.load(&panel.store, LoadStatus::Loaded, 0);

        panel.observe_app(Some(42));
        panel.store.update_active(Some(42), |p| p.fps_limit = FpsLimit::Fps60);
        // An existing regular file cannot be the parent of a destination.
        let bad = path.join("not-a-directory");
        panel.persist_to(bad.clone(), None, true, false);
        let first = panel.saver.next_gen;
        let failed_snapshot = panel.store.clone();
        assert_eq!(panel.persistence.status(&panel.store, Some(42)), Failed);

        assert!(panel.observe_app(None));
        assert_eq!(panel.saver.next_gen, first, "navigating Home does not enqueue");
        assert_eq!(panel.store.active_profile(None), original.global, "Home keeps its own profile");
        let scope = panel.persistence.status(&panel.store, None);
        assert_eq!(scope, Verified);
        assert_eq!(profile_save_notice(scope, panel.persistence.session_status(&panel.store)), Failed);
        assert_eq!(panel.profile_retry_revision(owner, false), Some(first));
        assert_eq!(panel.profile_retry_revision(owner, true), None);
        assert_eq!(panel.profile_retry_revision(ProfileSaveSession { login: 3, ..owner }, false), None);

        panel.store.update_active(None, |p| p.fps_limit = FpsLimit::Fps90);
        assert_eq!(panel.profile_retry_revision(owner, false), None, "new untracked current value");
        panel.persist_to(bad, None, true, false);
        let failed = panel.saver.next_gen;
        assert!(failed > first);
        assert!(!panel.persistence.accept_verified(first, failed_snapshot.clone()));
        assert_eq!(load_from_path(&path), (original, LoadStatus::Loaded));
        assert_eq!(panel.profile_retry_revision(owner, false), Some(failed));
        let current = panel.store.clone();
        assert_ne!(current, failed_snapshot);

        panel.persist_to(path.clone(), None, true, true);
        assert!(panel.saver.next_gen > failed);
        assert!(panel.saver.committed(panel.saver.next_gen));
        assert_eq!(load_from_path(&path), (current, LoadStatus::Loaded));
        assert_eq!(panel.persistence.status(&panel.store, Some(42)), Verified);
        assert_eq!(panel.persistence.status(&panel.store, None), Verified);
        assert_eq!(panel.persistence.session_status(&panel.store), None);
        assert_eq!(panel.profile_retry_revision(owner, false), None);
    }

    #[test]
    fn w52_profile_editor_retires_unstarted_and_quarantines_in_flight_on_relogin() {
        use ProfilePersistenceStatus::*;
        let old = ProfileSaveSession { owner: 7, login: 2, transport: 19, authenticated: true, isolated: false };
        let same_account_relogin = ProfileSaveSession { login: 3, ..old };
        let mut panel = Panel::default();
        panel.observe_save_session(old);
        panel.loaded = true;
        panel.persistence.load(&panel.store, LoadStatus::Loaded, 0);
        panel.store.set_per_game_enabled(42, true);
        panel.persistence.record_selection(4, &panel.store, false);
        assert!(panel.persistence.accept_failure(4, std::io::ErrorKind::StorageFull));
        assert_eq!(panel.profile_retry_revision(old, false), Some(4));

        let stale = panel.store.clone();
        panel.saver.next_gen = 6;
        {
            let mut io = panel.saver.shared.0.lock().unwrap();
            io.in_flight = true;
            io.pending = Some((PathBuf::from("never-opened"), panel.persistence.save_intent(&stale), 6));
        }
        panel.observe_save_session(same_account_relogin);
        assert!(panel.saver.shared.0.lock().unwrap().pending.is_none());
        assert!(!panel.saver.drained(), "retired higher request does not drain older in-flight I/O");
        assert!(!panel.store.is_per_game_enabled(Some(42)));
        assert!(!panel.store_ready());
        {
            let mut io = panel.saver.shared.0.lock().unwrap();
            io.in_flight = false;
            io.last_verified = Some((5, stale));
            io.last_error = Some((4, std::io::ErrorKind::StorageFull));
        }
        panel.poll_save_receipts();
        assert!(panel.saver.drained());
        let (tx, rx) = oneshot::channel();
        panel.pending_load = Some(rx);
        tx.send(Ok((ProfileStore::default(), LoadStatus::Loaded))).unwrap();
        panel.poll_store_load();
        panel.poll_save_receipts();
        assert_eq!(panel.persistence.verified_revision(), 6);
        assert_eq!(panel.persistence.failed_revision(), 6);
        assert_eq!(panel.persistence.status(&panel.store, None), Verified);
        assert_eq!(panel.persistence.session_status(&panel.store), None);
        assert_eq!(panel.profile_retry_revision(old, false), None);
        assert_eq!(panel.profile_retry_revision(same_account_relogin, false), None);
        assert!(!panel.store.is_per_game_enabled(Some(42)));
        assert_eq!(panel.saver.next_gen, 6, "no replay on relogin");
    }

    #[test]
    fn async_saver_coalesces_rapid_edits_and_flushes_atomically_on_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(PROFILES_FILENAME);

        {
            let mut saver = AsyncSaver::default();
            for fps in [FpsLimit::Fps30, FpsLimit::Fps40, FpsLimit::Fps60, FpsLimit::Fps90] {
                let mut store = ProfileStore::default();
                store.global.fps_limit = fps;
                saver.enqueue(path.clone(), &ProfileStore::default(), LoadStatus::Missing, &store, None).unwrap();
            }
            // Drop must flush the final coalesced state atomically before returning.
        }

        let (loaded, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Loaded);
        assert_eq!(loaded.global.fps_limit, FpsLimit::Fps90);

        // Explicit flush also persists immediately without waiting for the debounce window.
        let mut saver = AsyncSaver::default();
        let mut store = ProfileStore::default();
        store.global.fps_limit = FpsLimit::Fps120;
        store.global.allow_tearing = true;
        saver.enqueue(path.clone(), &loaded, status, &store, None).unwrap();
        saver.flush();
        let (reloaded, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Loaded);
        assert_eq!(reloaded.global.fps_limit, FpsLimit::Fps120);
        assert!(reloaded.global.allow_tearing);
        let (failed, succeeded) = saver.poll_status();
        assert!(!failed && succeeded);
    }

    #[test]
    fn s04_10_and_s04_11_pre_launch_per_game_profiles_are_exposed_and_isolated() {
        // Pre-launch target is detected when viewing Game A while no game is running.
        assert_eq!(pre_launch_target(Some(1091500), None), Some(1091500));
        // When Game A is already running, it is not a pre-launch edit.
        assert_eq!(pre_launch_target(Some(1091500), Some(1091500)), None);
        // AppId 0 or None is never a pre-launch target.
        assert_eq!(pre_launch_target(Some(0), None), None);
        assert_eq!(pre_launch_target(None, None), None);

        // Switching Page::Game(A) -> Page::Game(B) isolates per-game overrides cleanly.
        let mut panel = Panel::default();
        panel.loaded = true;
        assert!(panel.observe_app(Some(1091500)));
        assert!(panel.store.set_per_game_enabled(1091500, true));
        assert!(panel.store.update_active(Some(1091500), |p| p.fps_limit = FpsLimit::Fps40));

        assert!(panel.observe_app(Some(730)));
        assert_eq!(panel.store.active_scope(Some(730)), ProfileScope::Global);
        assert_eq!(panel.store.active_profile(Some(730)).fps_limit, FpsLimit::Off);

        assert!(panel.store.set_per_game_enabled(730, true));
        assert!(panel.store.update_active(Some(730), |p| p.fps_limit = FpsLimit::Fps120));
        assert_eq!(panel.store.active_profile(Some(1091500)).fps_limit, FpsLimit::Fps40);
        assert_eq!(panel.store.active_profile(Some(730)).fps_limit, FpsLimit::Fps120);
    }

    #[test]
    fn armada_power_profile_commands_never_touch_forbidden_npu_prefix() {
        for profile in ArmadaPowerProfile::ALL {
            let cmd = build_armada_profile_command(profile).expect("valid armada busctl command");
            assert_eq!(cmd.program, armada_power::BUSCTL_PROGRAM);
            assert!(!armada_power::is_forbidden_npu_str(&cmd.program));
            assert!(
                cmd.args.iter().all(|a| !armada_power::is_forbidden_npu_str(a) && !a.contains("/run/vela-npu/power")),
                "command must never touch NPU power: {:?}",
                cmd.args
            );
        }
    }

    #[test]
    fn s04_04_five_level_overlay_stepper_syncs_per_game_and_roundtrips() {
        let mut store = ProfileStore::default();
        assert_eq!(OverlayLevel::ALL.len(), 5);
        for (level, expected_hud) in OverlayLevel::ALL.into_iter().zip(PerfOverlayLevel::ALL) {
            let hud = PerfOverlayLevel::from_profile_level(level);
            assert_eq!(hud, expected_hud);
            assert!(!overlay_level_label(level).trim().is_empty());
        }

        // Stepping forward across all 5 levels stays isolated to per-game scope:
        // D-pad Right (delta = 1) steps Off -> Full and clamps at Full;
        // A/click (delta = 2) wraps cleanly from Full back to Off.
        assert!(store.set_per_game_enabled(70300, true));
        let mut cur = store.active_profile(Some(70300)).overlay_level;
        assert_eq!(cur, OverlayLevel::Off);
        for expected in [
            OverlayLevel::Fps,
            OverlayLevel::HorizontalBar,
            OverlayLevel::Detailed,
            OverlayLevel::Full,
        ] {
            cur = stepped(&OverlayLevel::ALL, cur, 1);
            assert_eq!(cur, expected);
            store.update_active(Some(70300), |p| p.overlay_level = cur);
            assert_eq!(
                PerfOverlayLevel::from_profile_level(store.active_profile(Some(70300)).overlay_level),
                PerfOverlayLevel::from_profile_level(expected)
            );
        }
        assert_eq!(stepped(&OverlayLevel::ALL, cur, 1), OverlayLevel::Full);
        cur = stepped(&OverlayLevel::ALL, cur, 2);
        assert_eq!(cur, OverlayLevel::Off);
        store.update_active(Some(70300), |p| p.overlay_level = cur);
        assert_eq!(
            PerfOverlayLevel::from_profile_level(store.active_profile(Some(70300)).overlay_level),
            PerfOverlayLevel::Off
        );
        // Global profile was never mutated by per-game overlay stepping.
        assert_eq!(store.global.overlay_level, OverlayLevel::Off);
    }

    #[test]
    fn scaling_mode_cycles_all_five_modes_and_respects_per_game_isolation() {
        assert_eq!(ScalingMode::ALL.len(), 5);
        let mut mode = ScalingMode::Auto;
        for expected in [
            ScalingMode::Integer,
            ScalingMode::Fit,
            ScalingMode::Fill,
            ScalingMode::Stretch,
        ] {
            mode = scaling_mode_step(mode, 1);
            assert_eq!(mode, expected);
            assert!(!scaling_mode_label(mode).trim().is_empty());
        }
        // D-pad Right clamps at Stretch; A/click (delta = 2) wraps cleanly back to Auto.
        assert_eq!(scaling_mode_step(mode, 1), ScalingMode::Stretch);
        assert_eq!(scaling_mode_step(mode, 2), ScalingMode::Auto);
        // D-pad Left steps backward from Stretch to Auto and clamps at Auto.
        assert_eq!(scaling_mode_step(ScalingMode::Stretch, -1), ScalingMode::Fill);
        assert_eq!(scaling_mode_step(ScalingMode::Auto, -1), ScalingMode::Auto);

        // Per-game isolation for ScalingMode and Half-Rate Shading.
        let mut panel = Panel::default();
        assert!(panel.store.set_per_game_enabled(570, true));
        panel.update_active_extra(Some(570), |e| {
            e.scaling_mode = ScalingMode::Integer;
            e.half_rate_shading = true;
        });
        assert_eq!(panel.active_extra(Some(570)).scaling_mode, ScalingMode::Integer);
        assert!(panel.active_extra(Some(570)).half_rate_shading);
        assert_eq!(panel.active_extra(None), ExtraPerfOptions::default());
        panel.reset_active_extra(Some(570));
        assert_eq!(panel.active_extra(Some(570)), ExtraPerfOptions::default());
    }

    #[test]
    fn perf_controls_enforce_44px_minimum_height_floor() {
        for scale in [0.5_f32, 0.75, 1.0, 1.5, 2.0, f32::NAN, -1.0] {
            assert!(
                perf_control_height(48.0, scale) >= MIN_PERF_CONTROL_HEIGHT_PX,
                "control height must stay >= 44px at scale={scale}"
            );
            assert!(
                perf_control_height(32.0, scale) >= MIN_PERF_CONTROL_HEIGHT_PX,
                "compact control height must clamp to >= 44px at scale={scale}"
            );
        }
    }


    #[cfg(target_os = "linux")]
    fn s04_conflict_frame(
        panel: &mut Panel,
        state: &client::State,
        page: &super::super::Page,
    ) -> (Option<AppId>, Option<(ConflictProbeTag, bool)>) {
        let app = super::super::perf_profile_app(state.playing, page);
        panel.observe_app(app);
        (app, panel.poll_conflict_probe(app, state))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn p10_08_cross_plugin_conflict_notice_tracks_active_game_switch_and_clears_on_exit() {
        let (a,b) = (401,402);
        let mut panel = Panel::default();
        panel.store.global.fps_limit = FpsLimit::Off;
        assert!(panel.store.set_per_game_enabled(a,true));
        panel.store.update_active(Some(a), |p| p.fps_limit = FpsLimit::Fps40);
        let original = panel.store.clone();
        let plugins = ["LSFG-VK + SGSR", "Vela", "Armada Control"].map(str::to_owned);
        panel.observe_app(Some(a));
        panel.armada_tweaks_active = true;
        let a_notices = panel.conflict_notices(panel.store.active_profile(Some(a)),None,&plugins);
        assert!(a_notices.iter().any(|n| n.kind == PluginConflictKind::DualFrameGen && n.plugins.len() == 2));
        assert!(a_notices.iter().any(|n| n.kind == PluginConflictKind::PowerProfileOverlap && n.armada_tweaks_active));
        panel.observe_app(Some(b));
        assert_eq!(panel.store.active_profile(Some(b)).fps_limit,FpsLimit::Off);
        assert!(!panel.armada_tweaks_active);
        let b_notices = panel.conflict_notices(panel.store.active_profile(Some(b)),None,&plugins);
        assert!(b_notices.iter().any(|n| n.kind == PluginConflictKind::DualFrameGen));
        assert!(b_notices.iter().all(|n| !n.armada_tweaks_active));
        panel.armada_tweaks_active = true;
        panel.observe_app(None);
        assert!(!panel.armada_tweaks_active);
        assert!(panel.conflict_notices(panel.store.active_profile(None),None,&[]).is_empty());
        assert_eq!(panel.store, original);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn s04_11_qam_rejects_late_a_receipt_but_paints_fresh_b_warning() {
        use super::super::{Page, Tab};
        use crate::bigpicture::focus::{Focus, Place};
        use egui::{Rangef, Shape};

        fn painted(shape: &Shape, value: &str) -> bool {
            match shape {
                Shape::Text(text) => !text.galley.elided && text.galley.job.text.contains(value),
                Shape::Vec(parts) => parts.iter().any(|part| painted(part, value)),
                _ => false,
            }
        }

        fn assert_banners(panel: &Panel, app: Option<AppId>, show_power: bool, show_npu: bool) {
            let profile = panel.store.active_profile(app);
            let notices = panel.conflict_notices(profile, None, &[]);
            let power = PluginConflictNotice {
                kind: PluginConflictKind::PowerProfileOverlap,
                severity: PluginConflictSeverity::Warning,
                plugins: vec!["Armada Control".into()],
                armada_tweaks_active: true,
            };
            let npu = PluginConflictNotice {
                kind: PluginConflictKind::NpuReadOnlyInvariant,
                severity: PluginConflictSeverity::Info,
                plugins: vec!["Odin3 NPU Power".into()],
                armada_tweaks_active: false,
            };
            assert_eq!(notices.iter().any(|n| n.kind == power.kind && n.armada_tweaks_active), show_power);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            // Bind the real painter's font family to egui's bundled fonts only.
            // The desktop font loader also probes system font dirs, forbidden here.
            let mut fonts = egui::FontDefinitions::default();
            let bundled = fonts.families[&egui::FontFamily::Proportional].clone();
            fonts.families.insert(egui::FontFamily::Name("medium".into()), bundled);
            ctx.set_fonts(fonts);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
            let theme = ui::Theme::daylight();
            let mut focus = Focus::default();
            let id = qa_id("perf-profile-scope");
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(id);
                focus.begin(ui, None, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: Rangef::new(80.0, 720.0), y: 110.0, s: 1.0, active: true,
                    place: Place::Page, open_style: true,
                };
                render_conflict_banners(&mut rows, &notices);
                assert_eq!(rows.focus.current, Some(id), "read-only cards do not acquire focus");
            });
            textures.finish(&mut out);
            assert_eq!(out.shapes.iter().any(|s| painted(&s.shape, &power.plugins[0])), show_power);
            assert_eq!(out.shapes.iter().any(|s| painted(&s.shape, &npu.plugins[0])), show_npu);
        }

        const A: AppId = 4_000_000_641;
        const B: AppId = 4_000_000_642;
        let mut panel = Panel::default();
        panel.store.global.fps_limit = FpsLimit::Fps60;
        assert!(panel.store.set_per_game_enabled(A, true));
        assert!(panel.store.update_active(Some(A), |p| p.fps_limit = FpsLimit::Fps40));
        let original_store = panel.store.clone();
        let live_telemetry = ArmadaPowerTelemetry { temperature_c: Some(52.25), ..Default::default() };
        let mut state = client::State::default();
        let own = panel.armada_owner(&state, None);
        armada_fixture_panel_sample(&mut panel, own, live_telemetry.clone());
        state.apply(&client::Event::GameStarted { app_id: A });
        assert_eq!(s04_conflict_frame(&mut panel, &state, &Page::Game(B)), (Some(A), None));
        let (a, a_tx) = panel.begin_conflict_probe().unwrap();
        assert_eq!(a.scope.app, Some(A));
        assert_eq!(a.scope.playing_revision, state.playing_revision);

        state.apply(&client::Event::GameStopped { app_id: A });
        state.apply(&client::Event::GameStarted { app_id: B });
        let shared_plugins = vec!["Odin3 NPU Power".to_owned()];
        a_tx.send(ConflictProbeReply { tag: a, plugins: shared_plugins.clone(), tweaks_active: true }).unwrap();
        assert_eq!(s04_conflict_frame(&mut panel, &state, &Page::Game(A)), (Some(B), Some((a, false))));
        assert_eq!(panel.store.active_scope(Some(B)), ProfileScope::Global);
        assert_eq!(panel.store.active_profile(Some(B)).fps_limit, FpsLimit::Fps60);
        assert_eq!(panel.cached_plugins, shared_plugins);
        assert_banners(&panel, Some(B), false, true);

        let (b, b_tx) = panel.begin_conflict_probe().unwrap();
        assert_eq!(b.scope.app, Some(B));
        assert_eq!(b.scope.playing_revision, state.playing_revision);
        assert_ne!(b.request, a.request);
        b_tx.send(ConflictProbeReply { tag: b, plugins: Vec::new(), tweaks_active: true }).unwrap();
        assert_eq!(s04_conflict_frame(&mut panel, &state, &Page::Game(A)), (Some(B), Some((b, true))));
        assert_banners(&panel, Some(B), true, true);
        assert!(panel.begin_conflict_probe().is_none(), "one request per scope");

        state.apply(&client::Event::GameStopped { app_id: B });
        assert_eq!(s04_conflict_frame(&mut panel, &state, &Page::Tab(Tab::Home)), (None, None));
        assert_banners(&panel, None, false, true);
        assert_eq!(panel.cached_plugins, shared_plugins);
        // Scope transitions (None -> A -> B -> None) intentionally clear prior telemetry
        // so one scope's readback is never displayed for another game or Home.
        assert!(panel.armada.current(Instant::now()).is_none());
        let home = panel.armada_owner(&state, None);
        armada_fixture_panel_sample(&mut panel, home, live_telemetry.clone());
        assert_eq!(panel.armada.current(Instant::now()).map(|sample| &sample.telemetry), Some(&live_telemetry));
        assert_eq!(panel.store, original_store);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn s04_11_qam_same_app_relaunch_rejects_old_generation_without_an_intermediate_frame() {
        use super::super::{Page, Tab};

        const A: AppId = 4_000_000_651;
        let mut state = client::State::default();
        let mut panel = Panel::default();
        let page = Page::Tab(Tab::Home);
        state.apply(&client::Event::GameStarted { app_id: A });
        assert_eq!(s04_conflict_frame(&mut panel, &state, &page), (Some(A), None));
        let (first, tx) = panel.begin_conflict_probe().unwrap();

        // The UI has not rendered between the two real lifecycle events.
        state.apply(&client::Event::GameStopped { app_id: A });
        state.apply(&client::Event::GameStarted { app_id: A });
        assert_eq!(state.playing, first.scope.app);
        assert_ne!(state.playing_revision, first.scope.playing_revision);
        tx.send(ConflictProbeReply { tag: first, plugins: Vec::new(), tweaks_active: true }).unwrap();
        assert_eq!(s04_conflict_frame(&mut panel, &state, &page), (Some(A), Some((first, false))));
        assert!(!panel.armada_tweaks_active);

        let (current, tx) = panel.begin_conflict_probe().unwrap();
        assert_ne!(current.request, first.request);
        tx.send(ConflictProbeReply { tag: current, plugins: Vec::new(), tweaks_active: true }).unwrap();
        assert_eq!(s04_conflict_frame(&mut panel, &state, &page), (Some(A), Some((current, true))));
        assert!(panel.armada_tweaks_active);

        // A delayed stop for another App does not revoke the current observation.
        state.apply(&client::Event::GameStopped { app_id: A + 1 });
        assert_eq!(state.playing_revision, current.scope.playing_revision);
        assert_eq!(s04_conflict_frame(&mut panel, &state, &page), (Some(A), None));
        assert!(panel.armada_tweaks_active);

        // Even an ALREADY ACCEPTED A flag must disappear on the first B frame.
        state.apply(&client::Event::GameStarted { app_id: A + 1 });
        assert_eq!(s04_conflict_frame(&mut panel, &state, &page), (Some(A + 1), None));
        assert!(!panel.armada_tweaks_active);
    }

    #[test]
    fn unsupported_governor_does_not_mask_verified_power_profile() {
        let raw = armada_power::ArmadaBusctlRawOutputs {
            profile: Some(r#"s "Performance""#), governor: Some(r#"s "future-driver""#),
            ..Default::default()
        };
        let sample = validated_panel_telemetry(&raw);
        assert_eq!(sample.profile, Some(ArmadaPowerProfile::Performance));
        assert_eq!(sample.governor, None);
    }

    #[test]
    fn armada_selector_uses_live_readback_without_changing_a_saved_override() {
        let mut panel = Panel::default();
        let sample = |profile| ArmadaPowerTelemetry { profile: Some(profile), ..Default::default() };
        let own = panel.armada_owner(&client::State::default(), None);
        let initial = Instant::now() - Duration::from_secs(4);
        panel.armada.bind_view(Some(armada_fixture_view(own)), 1, false);
        let ticket = panel.armada.ticket(initial).unwrap();
        assert!(panel.armada.accept(ticket, Some(armada_fixture_sample(ticket, initial, initial,
            sample(ArmadaPowerProfile::Performance))), initial));
        let configured = Some(PowerProfilePreset::Eco);
        panel.store.global.armada_power_profile = configured;
        let global = ProfileScope::Global;
        let game = ProfileScope::PerGame(42);
        assert_eq!(panel.displayed_armada(None, global, None), ArmadaPowerProfile::Performance);
        assert_eq!(panel.displayed_armada(configured, global, None), ArmadaPowerProfile::Performance);
        assert_eq!(panel.displayed_armada(configured, game, Some(42)), ArmadaPowerProfile::Performance);
        assert_eq!(panel.displayed_armada(configured, game, None), ArmadaPowerProfile::Eco);
        assert_eq!(panel.displayed_armada(configured, game, Some(99)), ArmadaPowerProfile::Eco);
        assert_eq!(panel.store.global.armada_power_profile, configured);
        assert_eq!(panel.displayed_armada(None, game, None), ArmadaPowerProfile::Balanced);

        for (index, (observed, confirmed)) in [(ArmadaPowerProfile::Balanced, false), (ArmadaPowerProfile::Eco, true)]
            .into_iter().enumerate()
        {
            let started = initial + Duration::from_secs(index as u64 + 1);
            let (ticket, write) = panel.armada.begin_apply(ArmadaPowerProfile::Eco, armada_fixture_provider(1),
                started).unwrap();
            assert_eq!(panel.displayed_armada(None, global, None), ArmadaPowerProfile::Eco);
            // A live write must not replace the preset of an unrelated, stopped game.
            assert_eq!(panel.displayed_armada(Some(PowerProfilePreset::Balanced), game, None), ArmadaPowerProfile::Balanced);
            write.send(ArmadaApplyReply {
                ack: true, sample: Some(armada_fixture_sample(ticket, started, started, sample(observed))),
            }).unwrap();
            panel.poll_background();
            assert_eq!(panel.displayed_armada(configured, global, None), observed);
            assert_eq!(panel.armada_unconfirmed.is_none(), confirmed);
            assert!(panel.armada.apply.is_none());
        }
        panel.armada.invalidate_probe();
        assert_eq!(panel.displayed_armada(configured, global, None), ArmadaPowerProfile::Eco);
        assert_eq!(panel.displayed_armada(None, global, None), ArmadaPowerProfile::Balanced);
    }

    #[test]
    fn npu_notice_at_narrow_chinese_width_never_strands_an_opening_parenthesis() {
        let message = npu_read_only_notice("Odin3 NPU Power", "只读");
        assert_eq!(message.lines().nth(1), Some("/run/vela-npu/power/"));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for width in [90.0, 145.0, 260.0] {
                let galley = ui.painter().layout(message.clone(), egui::FontId::proportional(15.5), egui::Color32::WHITE, width);
                assert!(galley.rows.len() >= 2);
                for row in &galley.rows {
                    let last = row.glyphs.iter().rev().find(|g| !g.chr.is_whitespace()).map(|g| g.chr);
                    assert!(!matches!(last, Some('(' | '（')));
                }
            }
        });
        textures.finish(&mut out);
    }

    fn offline_conflict_banner_context(geist: bool) -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let family = w::font_medium(15.5).family;
        let mut bundled = fonts.families[&egui::FontFamily::Proportional].clone();
        if geist {
            // Production default medium face, without scanning machine font dirs.
            let name = "fixture-geist-bold";
            let bytes = include_bytes!("../../../../../crates/ui/assets/fonts/Geist-Bold.ttf");
            fonts
                .font_data
                .insert(name.into(), Arc::new(egui::FontData::from_static(bytes)));
            bundled.insert(0, name.into());
        }
        fonts.families.insert(family, bundled);
        ctx.set_fonts(fonts);
        ctx
    }

    #[test]
    fn w32_framegen_bilingual_possible_overlap_wraps_in_short_qam() {
        use i18n::{Lang, tr_for_language};

        let plugins = "LSFG-VK + SGSR with a long plugin compatibility name / Vela";
        let notice = PluginConflictNotice {
            kind: PluginConflictKind::FrameGenVsAuroraPerf,
            severity: client::perf_profile::PluginConflictSeverity::Info,
            plugins: vec![plugins.to_owned()],
            armada_tweaks_active: false,
        };
        for geist in [false, true] {
            let ctx = offline_conflict_banner_context(geist);
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                for lang in [Lang::English, Lang::SimplifiedChinese] {
                    for s in [1.0, 1.25, 1.42, 1.5] {
                        let viewport = vec2(252.0, 240.0);
                        let (galley, inset) = layout_conflict_banner(
                            ui.painter(), &notice, lang, viewport, s, egui::Color32::WHITE,
                        );
                        let message = &galley.job.text;
                        assert!(message.ends_with(tr_for_language(lang, "Not confirmed")));
                        assert!(message.contains(plugins));
                        for label in ["Frame generation", "Performance profile", "Compatibility"] {
                            assert!(message.contains(tr_for_language(lang, label)));
                        }
                        assert!(!message.contains("active"));
                        assert!(!message.contains("defers automatically"));
                        assert_eq!(galley.job.sections[0].format.font_id, w::font_medium(15.5 * s));
                        let width = conflict_banner_text_width(viewport.x, s, inset);
                        assert!(galley.rows.len() >= 2 && !galley.elided);
                        assert!(galley.size().x <= width + 1.0);
                        assert!(
                            galley.size().y + 16.0 * s < 240.0,
                            "{lang:?}, s={s}, Geist={geist}, size={:?}, rows={}",
                            galley.size(),
                            galley.rows.len()
                        );
                    }
                }
            });
            textures.finish(&mut out);
        }
        let launch = refresh_launch_preference(&egui::Context::default(), None,
            Some("ENABLE_LSFG_VK=1 %command%".into()), Instant::now());
        let request = scaling_launch_notes(ScalingFilter::Fsr, &launch, false);
        assert!(request.iter().any(|note| note.starts_with(t!("Per-game pipeline request"))));
        assert!(request.iter().all(|note| !note.contains(t!("Not measured"))));
    }

    #[test]
    fn w32_framegen_banner_keeps_regular_layout_and_never_elides_long_names() {
        let ctx = offline_conflict_banner_context(true);
        let mut textures = crate::test_textures::FrameTextures::default();
        let lang = i18n::Lang::English;
        let plugin = "LongUnbrokenFrameGenerationPluginName".repeat(6);
        let notice = PluginConflictNotice {
            kind: PluginConflictKind::DualFrameGen,
            severity: client::perf_profile::PluginConflictSeverity::Warning,
            plugins: vec![plugin.clone(), "Vela".into()],
            armada_tweaks_active: false,
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let (wide, inset) = layout_conflict_banner(
                ui.painter(), &notice, lang, vec2(752.0, 480.0), 1.5, egui::Color32::WHITE,
            );
            assert_eq!(inset, 12.0 * 1.5);
            assert!(wide.job.text.contains("\nCompatibility: Not confirmed"));
            assert!(!wide.elided);

            let viewport = vec2(160.0, 60.0);
            let (short, inset) = layout_conflict_banner(
                ui.painter(), &notice, lang, viewport, 1.5, egui::Color32::WHITE,
            );
            assert!(short.size().y + 16.0 * 1.5 > viewport.y, "must remain scrollable");
            assert!(short.size().x <= conflict_banner_text_width(viewport.x, 1.5, inset) + 1.0);
            assert!(short.job.text.contains(&plugin) && short.job.text.contains(" / Vela"));
            assert!(short.job.text.ends_with("Compatibility: Not confirmed"));
            assert!(!short.elided);
        });
        textures.finish(&mut out);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w32_framegen_empty_loader_cache_never_promotes_old_names_to_live() {
        use client::perf_profile::PluginConflictSeverity::Info;
        let panel = Panel { cached_plugins: vec!["LSFG-VK".to_owned()], ..Default::default() };
        let profile = PerformanceProfile { fps_limit: FpsLimit::Fps60, ..Default::default() };
        let notices = panel.conflict_notices(profile, None, &[]);
        assert_eq!(notices.len(), 1);
        assert_eq!((notices[0].kind, notices[0].severity), (PluginConflictKind::FrameGenVsAuroraPerf, Info));
        assert!(panel.conflict_notices(profile, None, &["Other plugin".to_owned()]).is_empty());
    }

    #[test]
    fn w52_performance_launch_preferences_replace_edits_and_retire_unavailable_sources() {
        let ctx = egui::Context::default();
        let key = |owner, epoch, app, rev, generation|
            PipelinePreferenceScope::new(owner, epoch, app, rev, ctx.viewport_id(), generation).unwrap();
        let scope = key(7, 8, 42, 9, 10);
        let now = Instant::now();
        let read = |scope, raw: Option<&str>| refresh_launch_preference(&ctx, scope, raw.map(str::to_owned), now);
        let first = read(Some(scope), Some("ENABLE_LSFG_VK=1 LSFG_MULTIPLIER=3 %command%"));
        let note = pipeline_request_note(first.saved.unwrap());
        assert!(note.contains("3x") && note.contains(t!("Saved for the next launch")));
        let edited = read(Some(scope), Some("ENABLE_LSFG_VK=1 LSFG_MULTIPLIER=2 %command%"));
        assert_eq!(edited.saved.unwrap().configured(),
            super::super::framegen_status::ConfiguredPipeline::FrameGeneration(Some(2)));
        assert_eq!(current_pipeline_preference(&ctx, scope, now).unwrap().intent, edited.saved);
        assert_eq!(read(Some(scope), Some("")).saved, Some(PipelineIntent::default()));
        assert!(read(Some(scope), None).saved.is_none());
        assert!(current_pipeline_preference(&ctx, scope, now).unwrap().intent.is_none());
        for other in [key(1,8,42,9,10), key(7,2,42,9,10), key(7,8,43,9,10),
            key(7,8,42,11,10), key(7,8,42,9,12)] {
            read(Some(scope), Some("ENABLE_LSFG_VK=1 %command%"));
            assert!(read(Some(other), None).saved.is_none());
            assert!(current_pipeline_preference(&ctx, scope, now).is_none());
        }
        read(Some(scope), Some("ENABLE_LSFG_VK=1 %command%"));
        let idle = read(None, Some("WINE_FULLSCREEN_FSR=0 MANGOHUD=0 %command%"));
        assert!(current_pipeline_preference(&ctx, scope, now).is_none());
        assert!(scaling_launch_notes(ScalingFilter::Fsr, &idle, false).iter().any(|n| n.contains(t!("Launch options"))));
        let conflicts = client::perf_profile::evaluate_plugin_overlaps(&client::perf_profile::PluginOverlapInput {
            active_plugins: &[], launch_options: idle.options.as_deref(), env: None,
            profile: PerformanceProfile { fps_limit: FpsLimit::Fps60, ..Default::default() },
            armada_tweaks_active: false,
        });
        assert!(conflicts.iter().any(|n| n.kind == PluginConflictKind::MangoHudContradiction));
    }

    #[test]
    fn w52_performance_basic_hides_inventory_and_keeps_current_conflicts() {
        use client::perf_profile::{evaluate_plugin_overlaps, PluginOverlapInput, PluginConflictSeverity::Warning};
        use PluginConflictKind::*;
        let plugins = ["LSFG-VK + SGSR".into(), "Vela".into(), "Armada Control".into(), "Odin3 NPU Power".into()];
        let profile = PerformanceProfile { fps_limit: FpsLimit::Fps60, ..Default::default() };
        let overlaps = |options: Option<&str>, tweaks| evaluate_plugin_overlaps(&PluginOverlapInput {
            active_plugins: &plugins, launch_options: options, env: None, profile, armada_tweaks_active: tweaks,
        });
        let kinds = |notices: &[PluginConflictNotice]| notices.iter().map(|n| n.kind).collect::<Vec<_>>();
        let inventory = overlaps(None, false);
        assert_eq!(kinds(&inventory), [DualFrameGen, FrameGenVsAuroraPerf, PowerProfileOverlap, NpuReadOnlyInvariant]);
        assert!(performance_notices(inventory.clone(), false, None).is_empty());
        assert!(performance_notices(inventory.clone(), false, Some(42)).is_empty());
        let advanced = performance_notices(inventory.clone(), true, None);
        assert_eq!(kinds(&advanced), [FrameGenVsAuroraPerf, PowerProfileOverlap, NpuReadOnlyInvariant]);
        assert_eq!(advanced[0].plugins, inventory[0].plugins);
        assert!(format_conflict_notice(&advanced[2]).contains("/run/vela-npu/power/"));
        // A global probe may reflect a different title. Keep a real scoped
        // override visible and clear it when the current evidence disappears.
        assert!(performance_notices(overlaps(None, true), false, None).is_empty());
        let current = performance_notices(overlaps(Some("MANGOHUD=0 vela-launch %command%"), true), false, Some(42));
        assert_eq!(kinds(&current), [FrameGenVsAuroraPerf, PowerProfileOverlap, MangoHudContradiction]);
        assert!(current.iter().all(|n| n.severity == Warning));
        let both = performance_notices(overlaps(Some("ENABLE_LSFG_VK=1 vela-launch %command%"), false), false, Some(42));
        assert_eq!(kinds(&both), [DualFrameGen, FrameGenVsAuroraPerf]);
        assert!(both.iter().all(|n| n.severity == Warning));
        assert!(performance_notices(inventory, false, Some(42)).is_empty());
    }

    #[test]
    fn w52_basic_and_advanced_keep_current_refresh_fault_until_scope_changes() {
        let mut panel = Panel::default();
        let view = RefreshEditView { app: Some(42), scope: ProfileScope::Global, visit: Some(2) };
        panel.observe_refresh_edit_view(view);
        panel.refresh_reply_view = Some(view);
        panel.accept_refresh_reply(Err(PanelRefreshError::ApplyFailed("fixture")));
        for basic in [true, false, true] {
            panel.steam_basic_view = basic;
            assert!(matches!(panel.visible_refresh_error(), Some(PanelRefreshError::ApplyFailed("fixture"))));
        }
        panel.observe_refresh_edit_view(RefreshEditView { visit: Some(3), ..view });
        assert!(panel.visible_refresh_error().is_none());
    }

    #[test]
    fn p10_08_conflict_banner_formatting_names_active_plugins_and_npu_invariant() {
        let notices = client::perf_profile::evaluate_plugin_overlaps(&client::perf_profile::PluginOverlapInput {
            active_plugins: &[
                "LSFG-VK + SGSR".to_owned(),
                "Vela".to_owned(),
                "Armada Control".to_owned(),
                "Odin3 NPU Power".to_owned(),
            ],
            launch_options: Some("MANGOHUD=0 vela-launch %command%"),
            env: None,
            profile: PerformanceProfile {
                fps_limit: FpsLimit::Fps60,
                scaling_filter: ScalingFilter::Fsr,
                ..Default::default()
            },
            armada_tweaks_active: true,
        });
        assert_eq!(notices.len(), 5);
        let rendered: Vec<String> = notices.iter().map(format_conflict_notice).collect();
        assert!(rendered[0].contains("LSFG-VK + SGSR") && rendered[0].contains("Vela"));
        assert!(rendered[1].contains("LSFG-VK + SGSR") && rendered[1].contains("Vela"));
        assert!(rendered[2].contains("Armada Control"));
        assert!(rendered[3].contains("MANGOHUD=0"));
        assert!(rendered[4].contains("Odin3 NPU Power") && rendered[4].contains("/run/vela-npu/power/"));
    }
}

#[cfg(test)]
mod w21_timing_tests {
    use super::*;
    use super::super::framegen_status::{ConfiguredPipeline, TimingSample};
    #[test]
    fn output_budget_does_not_overwrite_settings_or_cross_launch_scopes() {
        let profile = PerformanceProfile { fps_limit: FpsLimit::Fps60, refresh_target: RefreshTarget::Hz120, ..Default::default() };
        let sample = TimingSample { app: Some(42), revision: 1, direct: true, refresh_mhz: Some(60_000),
            sampled_at: Some(Instant::now()) };
        let fg = ConfiguredPipeline::FrameGeneration(Some(2));
        assert_eq!(timing_notices(Some(42),1,fg,profile,sample),(true,Some((60,2,60))));
        assert_eq!(timing_notices(Some(42),1,fg,profile,TimingSample {refresh_mhz:Some(120_000), ..sample}),(true,None));
        for invalid in [1_000, 19_999, 360_001, u32::MAX] {
            let bad = TimingSample { refresh_mhz: Some(invalid), ..sample };
            assert_eq!(timing_notices(Some(42), 1, fg, profile, bad), (true, None));
            let lower = PerformanceProfile { refresh_target: RefreshTarget::Hz60, ..profile };
            assert_eq!(timing_notices(Some(42), 1, fg, lower, bad), (true, Some((60, 2, 60))));
        }
        assert_eq!(timing_notices(Some(42),1,ConfiguredPipeline::Upscale,profile,sample),(true,None));
        for (app, rev) in [(None,2), (Some(43),1), (Some(42),3)] {
            assert_eq!(timing_notices(app,rev,fg,profile,sample),(false,None));
        }
        for sampled_at in [None, Instant::now().checked_sub(std::time::Duration::from_secs(10))] {
            assert_eq!(timing_notices(Some(42),1,fg,profile,TimingSample {sampled_at, ..sample}),(false,None));
        }
        assert_eq!(profile.refresh_target, RefreshTarget::Hz120);
    }
    #[test]
    fn warnings_render_without_a_focus_target_on_both_skins() {
        use crate::bigpicture::{focus::{Focus, Place},steam_skin_switch::ActiveSkin};
        for skin in ActiveSkin::ALL {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), skin));
            let theme = ui::Theme::daylight();
            let mut focus = Focus::default();
            let rect = egui::Rect::from_min_size(pos2(0.0,0.0),vec2(640.0,480.0));
            let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(rect),..Default::default()},|ui| {
                focus.begin(ui,None,false);
                let mut rows = DrawerRows {ui,theme:&theme,focus:&mut focus,clip:rect,
                    span:egui::Rangef::new(8.0,620.0),y:8.0,s:1.0,active:true,place:Place::Page,open_style:true};
                render_timing_notices(&mut rows,(true,Some((60,2,60))));
                assert!(rows.y>8.0);
                assert!(rows.focus.current.is_none());
            });
            textures.finish(&mut out);
        }
    }
}

#[cfg(test)]
mod w94_p02b05_perf_refresh_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn w53_stopped_rate_follows_only_the_verified_profile_write_or_its_explicit_retry() {
        use client::perf_profile::PROFILES_FILENAME;
        use std::sync::atomic::AtomicUsize;
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let a = Some(42);
        let owner = ProfileSaveSession { owner: 7, login: 11, transport: 19, authenticated: true, isolated: false };
        let view = RefreshEditView { app: a, scope: ProfileScope::PerGame(42), visit: Some(2) };
        for attempt in ["ok", "retry", "different-visit", "different-login", "superseded", "closed-retry"] {
            let temp = tempfile::tempdir().unwrap();
            let main = temp.path().join(PROFILES_FILENAME);
            let side = temp.path().join("panel_refresh.json");
            let mut editor = Panel::default();
            editor.observe_save_session(owner);
            editor.loaded = true;
            editor.live_context = Some(LiveProfileContext::new(owner.owner, owner.transport, None, 1));
            editor.observe_refresh_edit_view(view);
            editor.store.global.refresh_target = RefreshTarget::Hz120;
            for id in [42, 77] {
                editor.store.set_per_game_enabled(id, true);
                editor.store.update_active(Some(id), |p| p.refresh_target = RefreshTarget::Hz60);
            }
            save_to_path(&main, &editor.store).unwrap();
            let initial = editor.store.clone();
            editor.persistence.load(&initial, LoadStatus::Loaded, 0);
            let mut secondary = panel_refresh::PanelRefreshStore::load_or_init_from_path(side.clone(), || Some(OdinRefreshRate::Hz120));
            for id in [42, 77] { secondary.set_game_override(id, OdinRefreshRate::Hz60).unwrap(); }
            let old_bytes = std::fs::read(&side).unwrap();
            let writes = Arc::new(AtomicUsize::new(0));
            let read_target = || {
                let mut reopened = panel_refresh::PanelRefreshStore::load_or_init_from_path(side.clone(), || panic!("lost panel store"));
                assert_eq!(reopened.observe_active_game(Some(77)), Some(OdinRefreshRate::Hz60));
                assert_eq!(reopened.observe_active_game(None), Some(OdinRefreshRate::Hz120));
                reopened.observe_active_game(a).unwrap()
            };
            let plan = editor.edit_refresh_choice(a, None, view.scope, RefreshTarget::Hz60, 1).unwrap();
            assert!(!plan.apply_hardware && plan.stopped_game(None));
            let send = |readback| {
                let path = side.clone();
                let writes = Arc::clone(&writes);
                runtime.block_on(dispatch_refresh_after_save(Some(readback), || true, move |current| {
                    assert!(current(), "the panel writer must receive the same verified gate");
                    writes.fetch_add(1, Ordering::SeqCst);
                    panel_refresh::PanelRefreshStore::load_or_init_from_path(path, || panic!("lost panel store"))
                        .apply_and_persist_with(plan.scope, plan.request, plan.apply_hardware,
                            |_| panic!("stopped game cannot apply hardware"), || panic!("cannot probe hardware"))
                }))
            };
            let mut previous = editor.saver.next_gen;
            let retry = matches!(attempt, "retry" | "closed-retry");
            if retry || attempt == "different-visit" {
                // Windows denies replacement of this exact synthetic primary file.
                // On other platforms inject an unwritable parent for the main store alone.
                #[cfg(windows)]
                let (blocked, primary_handle) = {
                    use std::os::windows::fs::OpenOptionsExt;
                    (main.clone(), std::fs::OpenOptions::new().read(true).share_mode(1).open(&main).unwrap())
                };
                #[cfg(not(windows))]
                let blocked = main.join(PROFILES_FILENAME);
                editor.persist_to(blocked, None, true, false);
                #[cfg(windows)]
                drop(primary_handle);
                let failed = editor.saver.next_gen;
                let gate = editor.stopped_refresh_readback(plan, previous, false).unwrap();
                assert!(send(gate).is_err());
                assert_eq!(writes.load(Ordering::SeqCst), 0);
                assert_eq!(std::fs::read(&side).unwrap(), old_bytes);
                assert_eq!(load_from_path(&main), (initial.clone(), LoadStatus::Loaded));
                assert_eq!(read_target(), OdinRefreshRate::Hz60);
                assert_eq!(editor.stopped_retry_plan(failed), Some(plan));
                assert_eq!(editor.stopped_retry_plan(failed + 1), None);
                if attempt == "different-visit" {
                    editor.observe_refresh_edit_view(RefreshEditView { visit: Some(3), ..view });
                    editor.observe_refresh_edit_view(view);
                    assert_eq!(editor.stopped_retry_plan(failed), None);
                    continue;
                }
                previous = failed;
            }
            // No forced flush: subscribe to the same queued save as the real explicit Retry row.
            editor.persist_to(main.clone(), None, false, retry);
            let gate = editor.stopped_refresh_readback(plan, previous, retry).unwrap();
            if attempt == "closed-retry" {
                drop(editor); // The flushed main revision remains real; the old retry loses its editor.
                assert!(send(gate).is_err());
                assert_eq!(writes.load(Ordering::SeqCst), 0);
                assert_eq!(read_target(), OdinRefreshRate::Hz60);
                continue;
            }
            if attempt == "different-login" {
                editor.saver.flush();
                editor.observe_save_session(ProfileSaveSession { login: 12, ..owner });
            } else if attempt == "superseded" {
                editor.persist_to(main.clone(), None, true, false); // same data, different revision
            }
            let receipt = send(gate);
            if matches!(attempt, "different-login" | "superseded") {
                assert!(receipt.is_err());
                assert_eq!(writes.load(Ordering::SeqCst), 0);
                assert_eq!(read_target(), OdinRefreshRate::Hz60);
                continue;
            }
            assert_eq!(receipt.unwrap().observed_live, None);
            assert_eq!(writes.load(Ordering::SeqCst), 1);
            assert_eq!(read_target(), OdinRefreshRate::Hz120);
            assert_eq!(load_from_path(&main), (editor.store.clone(), LoadStatus::Loaded));
            assert_eq!(editor.store.active_profile(Some(77)), initial.active_profile(Some(77)));
            assert_eq!(editor.store.global, initial.global);
            editor.poll_save_receipts();
            assert!(editor.stopped_retry_plan(editor.saver.next_gen).is_none());
        }
    }

    #[test]
    fn w94_p02b05_refresh_target_plans_and_syncs_60hz_120hz_auto_across_scopes() {
        // Home (no active game): stepping Auto -> 60 Hz -> 120 Hz -> Auto always applies live + persists Global.
        let mut store = ProfileStore::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let panel_path = dir.path().join("panel_refresh.json");
        let mut panel_store =
            panel_refresh::PanelRefreshStore::load_or_init_from_path(panel_path.clone(), || {
                Some(OdinRefreshRate::Hz120)
            });
        let live = Cell::new(Some(OdinRefreshRate::Hz120));

        let mut target = store.active_profile(None).refresh_target;
        assert_eq!(target, RefreshTarget::Auto);
        for (delta, expected_target, expected_hz) in [
            (1, RefreshTarget::Hz60, OdinRefreshRate::Hz60),
            (1, RefreshTarget::Hz120, OdinRefreshRate::Hz120),
            (2, RefreshTarget::Auto, OdinRefreshRate::Hz120),
            (1, RefreshTarget::Hz60, OdinRefreshRate::Hz60),
            (-1, RefreshTarget::Auto, OdinRefreshRate::Hz120),
        ] {
            target = stepped(&RefreshTarget::ALL, target, delta);
            assert_eq!(target, expected_target);
            assert!(store.update_active(None, |p| p.refresh_target = target));
            let plan = plan_refresh_target_sync(store.active_scope(None), target, None, None);
            assert_eq!(plan.scope, PanelRefreshScope::Global);
            assert!(plan.apply_hardware);
            let receipt = panel_store
                .apply_and_persist_with(
                    plan.scope,
                    plan.request,
                    plan.apply_hardware,
                    |rate| {
                        live.set(Some(rate));
                        Ok(())
                    },
                    || live.get(),
                )
                .expect("home refresh sync must succeed");
            assert_eq!(receipt.target, expected_hz);
            assert_eq!(receipt.observed_live, Some(expected_hz));
            assert!(receipt.persisted);
            assert_eq!(live.get(), Some(expected_hz));
            assert_eq!(
                panel_refresh::read_config_from_path(&panel_path).unwrap().baseline,
                expected_hz
            );
        }

        // Running game with per-game profile enabled: writes per_game[553420] and switches DSI-1 live.
        let game = Some(553420);
        assert!(store.set_per_game_enabled(553420, true));
        assert!(store.update_active(game, |p| p.refresh_target = RefreshTarget::Hz60));
        let running_plan = plan_refresh_target_sync(
            store.active_scope(game),
            RefreshTarget::Hz60,
            game,
            game,
        );
        assert_eq!(
            running_plan,
            PanelRefreshSyncPlan {
                scope: PanelRefreshScope::PerGame(553420),
                request: PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60),
                apply_hardware: true,
            }
        );
        let receipt = panel_store
            .apply_and_persist_with(
                running_plan.scope,
                running_plan.request,
                running_plan.apply_hardware,
                |rate| {
                    live.set(Some(rate));
                    Ok(())
                },
                || live.get(),
            )
            .unwrap();
        assert_eq!(receipt.observed_live, Some(OdinRefreshRate::Hz60));
        assert_eq!(
            panel_refresh::read_config_from_path(&panel_path).unwrap().per_game.get(&553420),
            Some(&OdinRefreshRate::Hz60)
        );

        // Pre-launch Detail/Manage edit: persists to panel_refresh.json without touching live hardware.
        let pre_plan = plan_refresh_target_sync(
            store.active_scope(game),
            RefreshTarget::Hz120,
            game,
            None,
        );
        assert_eq!(
            pre_plan,
            PanelRefreshSyncPlan {
                scope: PanelRefreshScope::PerGame(553420),
                request: PanelRefreshRequest::Explicit(OdinRefreshRate::Hz120),
                apply_hardware: false,
            }
        );
        let pre_other_running = plan_refresh_target_sync(
            store.active_scope(game),
            RefreshTarget::Hz120,
            game,
            Some(730),
        );
        assert!(!pre_other_running.apply_hardware);
    }

    #[test]
    fn w94_p02b05_scope_toggle_and_reset_sync_panel_refresh_without_redundant_writes() {
        let game = Some(570);
        // 1. First-time enable seeded from Auto global must NOT emit a redundant refresh sync.
        assert_eq!(
            plan_scope_refresh_sync(
                ProfileScope::Global,
                RefreshTarget::Auto,
                ProfileScope::PerGame(570),
                RefreshTarget::Auto,
                game,
                game,
                ScopeEdit::PerGame(true),
            ),
            None
        );

        // 2. Re-enabling a saved 60 Hz per-game profile on a running game applies 60 Hz live.
        assert_eq!(
            plan_scope_refresh_sync(
                ProfileScope::Global,
                RefreshTarget::Auto,
                ProfileScope::PerGame(570),
                RefreshTarget::Hz60,
                game,
                game,
                ScopeEdit::PerGame(true),
            ),
            Some(PanelRefreshSyncPlan {
                scope: PanelRefreshScope::PerGame(570),
                request: PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60),
                apply_hardware: true,
            })
        );

        // 3. Disabling a 60 Hz per-game profile on a running game clears per-game override and restores baseline.
        assert_eq!(
            plan_scope_refresh_sync(
                ProfileScope::PerGame(570),
                RefreshTarget::Hz60,
                ProfileScope::Global,
                RefreshTarget::Auto,
                game,
                game,
                ScopeEdit::PerGame(false),
            ),
            Some(PanelRefreshSyncPlan {
                scope: PanelRefreshScope::PerGame(570),
                request: PanelRefreshRequest::Auto,
                apply_hardware: true,
            })
        );

        // 4. Disabling a 60 Hz per-game profile pre-launch clears per-game override without touching live DSI-1.
        assert_eq!(
            plan_scope_refresh_sync(
                ProfileScope::PerGame(570),
                RefreshTarget::Hz60,
                ProfileScope::Global,
                RefreshTarget::Auto,
                game,
                None,
                ScopeEdit::PerGame(false),
            ),
            Some(PanelRefreshSyncPlan {
                scope: PanelRefreshScope::PerGame(570),
                request: PanelRefreshRequest::Auto,
                apply_hardware: false,
            })
        );

        // 5. Resetting Global 60 Hz restores Auto (120 Hz baseline); resetting Auto emits None.
        assert_eq!(
            plan_scope_refresh_sync(
                ProfileScope::Global,
                RefreshTarget::Hz60,
                ProfileScope::Global,
                RefreshTarget::Auto,
                None,
                None,
                ScopeEdit::Reset,
            ),
            Some(PanelRefreshSyncPlan {
                scope: PanelRefreshScope::Global,
                request: PanelRefreshRequest::Auto,
                apply_hardware: true,
            })
        );
        assert_eq!(
            plan_scope_refresh_sync(
                ProfileScope::Global,
                RefreshTarget::Auto,
                ProfileScope::Global,
                RefreshTarget::Auto,
                None,
                None,
                ScopeEdit::Reset,
            ),
            None
        );
    }

    #[test]
    fn w94_p02b05_refresh_errors_are_never_swallowed_and_surface_in_panel() {
        let mut panel = Panel::default();

        for err in [
            PanelRefreshError::ApplyFailed("swaymsg rejected output mode command"),
            PanelRefreshError::ReadbackMismatch {
                requested: OdinRefreshRate::Hz60,
                observed: Some(OdinRefreshRate::Hz120),
            },
            PanelRefreshError::PersistFailed("permission denied".to_owned()),
            PanelRefreshError::StoreLockPoisoned,
            PanelRefreshError::InvalidAppId,
        ] {
            let (tx, rx) = oneshot::channel();
            panel.refresh_apply_pending = Some(rx);
            tx.send(Err(err.clone())).unwrap();
            panel.poll_background();
            assert!(panel.refresh_apply_pending.is_none());
            assert_eq!(panel.refresh_error.as_ref(), Some(&err));
            assert!(!format_refresh_error_note(&err).trim().is_empty());
        }

        // Cancelled worker channel must also surface an explicit error instead of succeeding silently.
        let (tx, rx) = oneshot::channel::<Result<PanelRefreshReceipt, PanelRefreshError>>();
        panel.refresh_apply_pending = Some(rx);
        drop(tx);
        panel.poll_background();
        assert!(matches!(
            panel.refresh_error,
            Some(PanelRefreshError::ApplyFailed("panel refresh worker cancelled"))
        ));

        // Subsequent verified receipt clears error and records receipt cleanly.
        let ok_receipt = PanelRefreshReceipt {
            target: OdinRefreshRate::Hz60,
            observed_live: Some(OdinRefreshRate::Hz60),
            persisted: true,
        };
        let (tx, rx) = oneshot::channel();
        panel.refresh_apply_pending = Some(rx);
        tx.send(Ok(ok_receipt)).unwrap();
        panel.poll_background();
        assert_eq!(panel.refresh_error, None);
        assert_eq!(panel.refresh_receipt, Some(ok_receipt));

        // Invalidate clears pending/error/receipt cleanly.
        panel.invalidate();
        assert_eq!(panel.refresh_receipt, None);
        assert_eq!(panel.refresh_error, None);
    }

    #[test]
    fn w97_p02b05_global_refresh_on_unlaunched_detail_page_applies_live_hardware() {
        // Exact QA-AGY025 Odin 3 reproduction: user is on TUNIC (553420) Detail screen
        // (`active_app = Some(553420)`, `running = None`) with per-game profile OFF
        // (`scope = ProfileScope::Global`), and switches Global Refresh rate 120Hz -> 60Hz -> 120Hz.
        let mut store = ProfileStore::default();
        let tunic = Some(553420);
        assert_eq!(store.active_scope(tunic), ProfileScope::Global);
        assert!(!running_game_has_refresh_override(&store, None));

        let dir = tempfile::tempdir().expect("tempdir");
        let panel_path = dir.path().join("panel_refresh.json");
        let mut panel_store =
            panel_refresh::PanelRefreshStore::load_or_init_from_path(panel_path.clone(), || {
                Some(OdinRefreshRate::Hz120)
            });
        let live = Cell::new(Some(OdinRefreshRate::Hz120));
        let mut applied_rates = Vec::new();

        // 1. Global 120Hz -> 60Hz while viewing TUNIC Detail page MUST switch live DSI-1 to 60Hz.
        assert!(store.update_active(tunic, |p| p.refresh_target = RefreshTarget::Hz60));
        let plan_60 = plan_refresh_target_sync_for_running(
            store.active_scope(tunic),
            RefreshTarget::Hz60,
            None,
            running_game_has_refresh_override(&store, None),
        );
        assert_eq!(
            plan_60,
            PanelRefreshSyncPlan {
                scope: PanelRefreshScope::Global,
                request: PanelRefreshRequest::Explicit(OdinRefreshRate::Hz60),
                apply_hardware: true,
            }
        );
        let receipt_60 = panel_store
            .apply_and_persist_with(
                plan_60.scope,
                plan_60.request,
                plan_60.apply_hardware,
                |rate| {
                    applied_rates.push(rate);
                    live.set(Some(rate));
                    Ok(())
                },
                || live.get(),
            )
            .expect("global 60Hz edit from Detail page must apply to live DSI-1");
        assert_eq!(receipt_60.target, OdinRefreshRate::Hz60);
        assert_eq!(receipt_60.observed_live, Some(OdinRefreshRate::Hz60));
        assert!(receipt_60.persisted);
        assert_eq!(live.get(), Some(OdinRefreshRate::Hz60));
        assert_eq!(
            panel_refresh::read_config_from_path(&panel_path)
                .unwrap()
                .baseline,
            OdinRefreshRate::Hz60
        );

        // 2. Global Reset from TUNIC Detail page (60Hz -> Auto) MUST also restore 120Hz live.
        let reset_plan = plan_scope_refresh_sync_for_running(
            ProfileScope::Global,
            RefreshTarget::Hz60,
            ProfileScope::Global,
            RefreshTarget::Auto,
            None,
            running_game_has_refresh_override(&store, None),
            ScopeEdit::Reset,
        );
        assert_eq!(
            reset_plan,
            Some(PanelRefreshSyncPlan {
                scope: PanelRefreshScope::Global,
                request: PanelRefreshRequest::Auto,
                apply_hardware: true,
            })
        );

        // 3. Switching back to 120Hz from Home confirms full 120 -> 60 -> 120 live roundtrip.
        assert!(store.update_active(None, |p| p.refresh_target = RefreshTarget::Hz120));
        let plan_120 = plan_refresh_target_sync_for_running(
            store.active_scope(None),
            RefreshTarget::Hz120,
            None,
            running_game_has_refresh_override(&store, None),
        );
        let receipt_120 = panel_store
            .apply_and_persist_with(
                plan_120.scope,
                plan_120.request,
                plan_120.apply_hardware,
                |rate| {
                    applied_rates.push(rate);
                    live.set(Some(rate));
                    Ok(())
                },
                || live.get(),
            )
            .expect("restore 120Hz must succeed");
        assert_eq!(receipt_120.observed_live, Some(OdinRefreshRate::Hz120));
        assert_eq!(applied_rates, vec![OdinRefreshRate::Hz60, OdinRefreshRate::Hz120]);
        assert_eq!(
            panel_refresh::read_config_from_path(&panel_path)
                .unwrap()
                .baseline,
            OdinRefreshRate::Hz120
        );

        // 4. Editing Global while another game (730) is running:
        //    - if 730 follows Global (no per-game refresh override): apply_hardware = true
        //    - if 730 has a per-game 60Hz override: apply_hardware = false (do not clobber 730)
        assert!(!running_game_has_refresh_override(&store, Some(730)));
        assert!(
            plan_refresh_target_sync_for_running(
                ProfileScope::Global,
                RefreshTarget::Hz60,
                Some(730),
                running_game_has_refresh_override(&store, Some(730)),
            )
            .apply_hardware
        );
        assert!(store.set_per_game_enabled(730, true));
        assert!(store.update_active(Some(730), |p| p.refresh_target = RefreshTarget::Hz60));
        assert!(running_game_has_refresh_override(&store, Some(730)));
        assert!(
            !plan_refresh_target_sync_for_running(
                ProfileScope::Global,
                RefreshTarget::Hz120,
                Some(730),
                running_game_has_refresh_override(&store, Some(730)),
            )
            .apply_hardware
        );
    }
}

#[cfg(test)]
mod m28c_qam_profile_back_tests {
    use super::*;
    use crate::bigpicture::{
        focus::{Focus, Place},
        quick_access as qa,
        steam_skin::SpPalette,
        steam_skin_switch::ActiveSkin,
    };
    use egui::{Event, Id, Modifiers, PointerButton, Rangef, RawInput, Rect, Shape};

    #[test]
    fn m28c_basic_advanced_and_in_game_scope_roundtrip_keeps_profile_targets_isolated() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 720.0));
        let theme = ui::Theme::daylight();

        let game_a: AppId = 553420;
        let game_b: AppId = 1091500;
        let mut state = client::State::default();
        state.steam_id = 77;
        state.launch_epoch = 3;
        state.playing = Some(game_a);
        state.playing_revision = 10;

        let mut panel = Panel::default();
        panel.loaded = true;
        panel.observe_app(Some(game_a));
        panel.observe_live_context(LiveProfileContext::from_state(&state));

        // Distinct Global vs Game A vs Game B targets across power, FPS, GPU, scaling, and overlay.
        assert!(panel.store.update_active(None, |p| {
            p.armada_power_profile = Some(PowerProfilePreset::Performance);
            p.fps_limit = FpsLimit::Fps60;
            p.manual_gpu_clock_mhz = Some(501);
            p.scaling_mode = ScalingMode::Fit;
            p.scaling_filter = ScalingFilter::Linear;
            p.overlay_level = OverlayLevel::Fps;
        }));
        assert!(edit_scope(&mut panel.store, Some(game_a), Some(game_a), ScopeEdit::PerGame(true)).0);
        assert!(panel.store.update_active(Some(game_a), |p| {
            p.armada_power_profile = Some(PowerProfilePreset::Eco);
            p.fps_limit = FpsLimit::Fps40;
            p.manual_gpu_clock_mhz = Some(616);
            p.scaling_mode = ScalingMode::Fill;
            p.scaling_filter = ScalingFilter::Fsr;
            p.overlay_level = OverlayLevel::Detailed;
        }));
        assert!(panel.store.set_per_game_enabled(game_b, true));
        assert!(panel.store.update_active(Some(game_b), |p| {
            p.armada_power_profile = Some(PowerProfilePreset::Balanced);
            p.fps_limit = FpsLimit::Fps90;
            p.manual_gpu_clock_mhz = Some(750);
        }));

        // Expand config disclosures (launch help + diagnostics + GPU preview + preset dropdown),
        // then switch Advanced -> Basic -> Advanced while daemon readback reports mismatched Balanced.
        let help_scope = PerfLaunchHelpScope {
            owner: state.steam_id,
            login: state.launch_epoch,
            app: Some(game_a),
            running: Some(game_a),
            revision: state.playing_revision,
            visit: Some(1),
            profile: ProfileScope::PerGame(game_a),
        };
        panel.launch_help.observe(help_scope, 1, true);
        panel.launch_help.toggle(1);
        assert!(panel.launch_help.open);
        panel.steam_diagnostics_open = true;
        assert!(panel.diagnostics_open());

        let paint_header = |panel: &mut Panel, app: Option<AppId>, state: &client::State| {
            let owner = panel.armada_owner(state, app);
            panel.armada.retire();
            armada_fixture_panel_sample(panel, owner, ArmadaPowerTelemetry {
                profile: Some(ArmadaPowerProfile::Balanced),
                gpu_manual: Some(true),
                gpu_clock_mhz: Some(501),
                ..Default::default()
            });
            let mut displayed = ArmadaPowerProfile::Balanced;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut focus = Focus::default();
                focus.begin(ui, None, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip: screen,
                    span: Rangef::new(30.0, 800.0), y: 20.0, s: 1.0,
                    active: true, place: Place::Page, open_style: true,
                };
                let edit = panel.profile_header(&mut rows, Step { item: None, delta: 0 }, app, state, true, false);
                assert!(!edit.changed && !edit.live_edit && edit.apply.is_none());
                displayed = edit.displayed_armada;
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            displayed
        };

        // Advanced -> Basic -> Advanced must keep PerGame(A)'s saved Eco, never letting
        // the daemon's Balanced readback or Global's Performance overwrite the selector.
        assert_eq!(paint_header(&mut panel, Some(game_a), &state), ArmadaPowerProfile::Eco);
        panel.commit_view_mode(false);
        assert!(panel.steam_basic_view());
        assert!(!panel.diagnostics_open());
        assert!(!panel.dismiss_launch_help(), "view switch must immediately retire launch help");
        assert_eq!(paint_header(&mut panel, Some(game_a), &state), ArmadaPowerProfile::Eco,
            "Basic View must keep the active scope's saved preset instead of daemon Balanced");
        panel.commit_view_mode(true);
        assert!(!panel.steam_basic_view());
        assert!(!panel.diagnostics_open(), "a fresh Advanced view must not revive its old controls");
        assert_eq!(paint_header(&mut panel, Some(game_a), &state), ArmadaPowerProfile::Eco);

        // In-game PerGame(A) -> Global -> PerGame(A) roundtrip preserves all independent targets.
        assert!(edit_scope(&mut panel.store, Some(game_a), Some(game_a), ScopeEdit::PerGame(false)).0);
        assert_eq!(panel.store.active_scope(Some(game_a)), ProfileScope::Global);
        assert_eq!(panel.store.active_profile(Some(game_a)).fps_limit, FpsLimit::Fps60);
        assert_eq!(panel.store.active_profile(Some(game_a)).manual_gpu_clock_mhz, Some(501));
        assert_eq!(paint_header(&mut panel, Some(game_a), &state), ArmadaPowerProfile::Performance);
        panel.commit_view_mode(false);
        assert_eq!(paint_header(&mut panel, Some(game_a), &state), ArmadaPowerProfile::Performance);
        panel.commit_view_mode(true);

        // Return to PerGame(A): Game A's saved 40 FPS / 616 MHz / Eco / Fill / FSR / Detailed return intact.
        assert!(edit_scope(&mut panel.store, Some(game_a), Some(game_a), ScopeEdit::PerGame(true)).0);
        let restored_a = panel.store.active_profile(Some(game_a));
        assert_eq!(restored_a.fps_limit, FpsLimit::Fps40);
        assert_eq!(restored_a.manual_gpu_clock_mhz, Some(616));
        assert_eq!(restored_a.scaling_mode, ScalingMode::Fill);
        assert_eq!(restored_a.scaling_filter, ScalingFilter::Fsr);
        assert_eq!(restored_a.overlay_level, OverlayLevel::Detailed);
        assert_eq!(paint_header(&mut panel, Some(game_a), &state), ArmadaPowerProfile::Eco);

        // Switching to Game B, Home, and back to Game A immediately retires launch help and
        // never leaks Game A or Global into Game B (or vice versa).
        panel.launch_help.observe(help_scope, 2, true);
        panel.launch_help.toggle(2);
        assert!(panel.launch_help.open);
        panel.steam_diagnostics_open = true;
        state.playing = Some(game_b);
        state.playing_revision = 11;
        assert!(panel.observe_app(Some(game_b)));
        assert!(!panel.dismiss_launch_help(), "switching games must retire old launch help before Back");
        assert!(!panel.diagnostics_open(), "game B must not expose game A's control rows");
        panel.observe_live_context(LiveProfileContext::from_state(&state));
        assert_eq!(panel.store.active_profile(Some(game_b)).fps_limit, FpsLimit::Fps90);
        assert_eq!(panel.store.active_profile(Some(game_b)).manual_gpu_clock_mhz, Some(750));
        assert_eq!(paint_header(&mut panel, Some(game_b), &state), ArmadaPowerProfile::Balanced);

        // Restart through the real save/readback and editor load receiver. A
        // re-opened drawer projects saved choices, not the mismatched daemon.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(client::perf_profile::PROFILES_FILENAME);
        assert_eq!(save_to_path_verified(&path, &panel.store).unwrap(), panel.store);
        let mut reopened = Panel::default();
        let (tx, rx) = oneshot::channel();
        reopened.pending_load = Some(rx);
        let (stored, status) = open_for_edit(&path).unwrap();
        assert_eq!(status, LoadStatus::Loaded);
        tx.send(Ok((stored, status))).unwrap();
        reopened.poll_store_load();
        assert!(reopened.store_ready());
        for (app, preset, fps) in [
            (None, ArmadaPowerProfile::Performance, FpsLimit::Fps60),
            (Some(game_a), ArmadaPowerProfile::Eco, FpsLimit::Fps40),
            (Some(game_b), ArmadaPowerProfile::Balanced, FpsLimit::Fps90),
        ] {
            let mut restored_state = client::State::default();
            restored_state.steam_id = 77;
            restored_state.launch_epoch = 4;
            restored_state.playing = app;
            restored_state.playing_revision = 12;
            reopened.observe_app(app);
            reopened.observe_live_context(LiveProfileContext::from_state(&restored_state));
            assert_eq!(paint_header(&mut reopened, app, &restored_state), preset);
            assert_eq!(reopened.store.active_profile(app).fps_limit, fps);
        }
        assert_eq!(reopened.store, panel.store, "reading either view must not rewrite persisted choices");

        // Live scope transition GPU/CPU notes must not mistake the previous scope's pre-publish
        // live hardware selection for a deferred next-launch setting.
        assert_eq!(
            gpu_status_note(false, true, true, false, Some(501), Some(Some(616)), false, false, None, false),
            Some(t!("GPU profile selection changed; hardware effect not confirmed.")),
        );
        assert_eq!(
            gpu_status_note(false, true, true, false, None, Some(Some(616)), false, false, None, false),
            Some(t!("GPU profile selection changed; hardware effect not confirmed.")),
        );
        assert_eq!(
            gpu_status_note(false, false, true, false, Some(616), None, false, false, None, false),
            Some(t!("Applies the next time this game starts, if authorized.")),
        );
        assert_eq!(
            gpu_status_note(true, true, false, false, Some(616), Some(Some(616)), false, false, Some(GpuPolicyState::Pending), false),
            Some(t!("GPU clock request unresolved; no repeat write until confirmed.")),
        );
        assert_eq!(
            gpu_status_note(false, true, false, false, Some(616), Some(Some(616)), false, false, Some(GpuPolicyState::ConfirmedTarget), true),
            Some(t!("GPU target confirmed; actual frequency may differ.")),
        );
        assert_eq!(
            cpu_status_note(ProfileScope::PerGame(game_a), true, true, false, Some(false), Some(Some(true)), false),
            Some(t!("CPU profile selection changed; hardware effect not confirmed.")),
        );
        assert_eq!(
            cpu_status_note(ProfileScope::PerGame(game_a), true, true, false, None, Some(Some(true)), false),
            Some(t!("CPU profile selection changed; hardware effect not confirmed.")),
        );
        assert_eq!(
            cpu_status_note(ProfileScope::PerGame(game_a), false, true, false, Some(true), None, false),
            Some(t!("Applies the next time this game starts.")),
        );

        // Invalidate retires expanded disclosures cleanly.
        panel.launch_help.observe(help_scope, 3, true);
        panel.launch_help.toggle(3);
        panel.invalidate();
        assert!(!panel.dismiss_launch_help());
        assert!(!panel.diagnostics_open());
    }

    #[test]
    fn m28c_off_and_paused_sliders_preserve_boundaries_and_never_paint_false_thumb() {
        let limits = finite_fps_limits();
        let fps_id = qa_id("perf-profile-fps-limit");
        let hud_id = qa_id("perf-profile-overlay");
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 1450.0));
        let theme = ui::Theme::daylight();

        for scale in [1.0_f32, 1.25, 1.42, 1.5] {
            // 1. paired_fps_slider: Off vs Paused (rows.active = false) vs Active pointer eviction.
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
            let mut focus = Focus::default();
            focus.current = Some(fps_id);
            let run_fps = |focus: &mut Focus, active: bool, enabled: bool, delta: i32, events: Vec<Event>| {
                let mut next = None;
                let mut bar = None;
                let mut focused_exists = false;
                let mut steppable = false;
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                    focus.begin(ui, None, false);
                    qa::begin_qam_perf_edits(ui.ctx(), Id::new("m28c-fps-pause"), screen,
                        qa::QamPerfEditInput { eligible: active, focus: Some(fps_id), a: false, touch: delta == 0, ..Default::default() });
                    qa::qam_perf_edit_profile(ui.ctx(), ProfileScope::PerGame(42), false, false);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus, clip: screen,
                        span: Rangef::new(40.0, 40.0 + 360.0 * scale), y: 40.0, s: scale,
                        active, place: Place::Page, open_style: true,
                    };
                    next = paired_fps_slider(&mut rows, Step { item: Some(fps_id), delta },
                        &limits, FpsLimit::Fps90, enabled, Some(120_000), None);
                    focused_exists = rows.focus.exists(fps_id);
                    steppable = rows.focus.was_steppable(fps_id);
                    bar = rows.ui.ctx().data(|d| d.get_temp::<qa::QamPerfEditGate>(qa::qam_perf_edit_key()))
                        .and_then(|gate| gate.current.and_then(|frame| frame.fps.map(|paint| paint.bar)));
                    let _ = qa::end_qam_perf_edits(rows.ui.ctx());
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                (next, bar, focused_exists, steppable, out.shapes)
            };

            let (n0, bar, exists, steppable, _) = run_fps(&mut focus, true, true, 0, vec![]);
            assert_eq!(n0, None);
            assert!(exists && steppable);
            let bar = bar.expect("active FPS slider exposes rail travel");
            let pt = pos2(bar.right() - bar.width() * 0.05, bar.center().y);
            let btn = |pressed| Event::PointerButton { pos: pt, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };

            // Press while active, pause on next frame, then release after resuming -> must NOT edit.
            assert_eq!(run_fps(&mut focus, true, true, 0, vec![Event::PointerMoved(pt), btn(true)]).0, None);
            let (n_paused, bar_paused, exists_paused, step_paused, paused_shapes) =
                run_fps(&mut focus, false, true, 1, vec![Event::PointerMoved(pt)]);
            assert_eq!(n_paused, None);
            assert!(bar_paused.is_none());
            assert!(exists_paused, "paused slider retains logical focus for return");
            assert!(!step_paused, "paused slider must not remain steppable");
            assert!(!paused_shapes.iter().any(|draw| matches!(&draw.shape,
                Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_8)),
                "paused slider must not paint an active focus surface");
            assert_eq!(run_fps(&mut focus, true, true, 0, vec![btn(false)]).0, None,
                "release after pause must not consume pre-pause capture");

            // Off state: no focus target, no steppable flag, no thumb circle, no blue fill.
            let (n_off, bar_off, exists_off, step_off, off_shapes) =
                run_fps(&mut focus, true, false, 1, vec![Event::PointerMoved(pt), btn(true), btn(false)]);
            assert_eq!(n_off, None);
            assert!(bar_off.is_none() && !exists_off && !step_off);
            for draw in &off_shapes {
                match &draw.shape {
                    Shape::Circle(_) => panic!("Off FPS slider must never paint a thumb"),
                    Shape::Rect(r) => {
                        assert_ne!(r.fill, SpPalette::BLUE_8);
                        assert_ne!(r.fill, SpPalette::GREYNEUTRAL_8);
                    }
                    _ => {}
                }
            }

            // Fresh settled press+release after returning to active still edits cleanly.
            focus.current = Some(fps_id);
            assert_eq!(run_fps(&mut focus, true, true, 0, vec![]).0, None);
            assert_eq!(run_fps(&mut focus, true, true, 0, vec![Event::PointerMoved(pt), btn(true)]).0, None);
            assert_eq!(run_fps(&mut focus, true, true, 0, vec![btn(false)]).0, Some(FpsLimit::Fps120));

            // 2. steam_overlay_choice: pausing mid-contact immediately revokes pointer capture & focus highlight.
            let mut store = ProfileStore::default();
            store.update_active(Some(42), |p| p.overlay_level = OverlayLevel::Off);
            let mut hud_focus = Focus::default();
            hud_focus.current = Some(hud_id);
            let run_hud = |store: &mut ProfileStore, focus: &mut Focus, active: bool, events: Vec<Event>| {
                let mut changed = false;
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                    focus.begin(ui, None, false);
                    qa::begin_qam_perf_edits(ui.ctx(), Id::new("m28c-hud-pause"), screen,
                        qa::QamPerfEditInput { eligible: active, focus: Some(hud_id), touch: true, ..Default::default() });
                    qa::qam_perf_edit_profile(ui.ctx(), ProfileScope::Global, false, false);
                    let mut rows = DrawerRows {
                        ui, theme: &theme, focus, clip: screen,
                        span: Rangef::new(40.0, 40.0 + 360.0 * scale), y: 40.0, s: scale,
                        active, place: Place::Page, open_style: true,
                    };
                    changed = steam_overlay_choice(&mut rows, Step { item: Some(hud_id), delta: 0 }, store, Some(42));
                    let _ = qa::end_qam_perf_edits(rows.ui.ctx());
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                (changed, out.shapes)
            };
            let right = pos2(40.0 + 340.0 * scale, 40.0 + 44.0 * scale);
            let hbtn = |pressed| Event::PointerButton { pos: right, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            assert!(!run_hud(&mut store, &mut hud_focus, true, vec![]).0);
            assert!(run_hud(&mut store, &mut hud_focus, true, vec![Event::PointerMoved(right), hbtn(true)]).0);
            assert_eq!(store.active_profile(Some(42)).overlay_level, OverlayLevel::Full);
            let (paused_changed, paused_hud_shapes) = run_hud(&mut store, &mut hud_focus, false, vec![Event::PointerMoved(right)]);
            assert!(!paused_changed);
            assert!(!hud_focus.was_steppable(hud_id), "paused overlay slider must not remain steppable");
            assert!(!paused_hud_shapes.iter().any(|draw| matches!(&draw.shape,
                Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_8)),
                "paused overlay slider must not paint active focus highlight");
            let left = pos2(40.0 + 18.0 * scale, 40.0 + 44.0 * scale);
            assert!(!run_hud(&mut store, &mut hud_focus, true, vec![Event::PointerMoved(left),
                Event::PointerButton { pos: left, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]).0,
                "release after pause must not mutate overlay level");
            assert_eq!(store.active_profile(Some(42)).overlay_level, OverlayLevel::Full);

            // 3. Disabled/pending/read-only/unread sliders never paint a thumb circle or blue fill.
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut f = Focus::default();
                f.begin(ui, None, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut f, clip: screen,
                    span: Rangef::new(40.0, 40.0 + 360.0 * scale), y: 20.0, s: scale,
                    active: true, place: Place::Page, open_style: true,
                };
                disabled_steam_perf_slider(&mut rows, t!("Scaling mode"), &QAM_SCALING_MODES.map(scaling_mode_label),
                    qa::PerfUnavailableReason::Native(NativePerfPhase::Pending));
                disabled_steam_perf_slider(&mut rows, t!("Scaling filter"),
                    &ScalingFilter::PRIMARY_FILTERS.map(primary_filter_label),
                    qa::PerfUnavailableReason::ReadOnly);
                assert!(rows.focus.current.is_none());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            for draw in &out.shapes {
                match &draw.shape {
                    Shape::Circle(c) => panic!("disabled/pending slider @ s={scale} painted false thumb at {:?}", c.center),
                    Shape::Rect(r) => assert_ne!(r.fill, SpPalette::BLUE_8),
                    Shape::LineSegment { stroke, .. } => assert_ne!(stroke.color, SpPalette::BLUE_8),
                    _ => {}
                }
            }
        }
    }
}
