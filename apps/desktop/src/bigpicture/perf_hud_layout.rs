//! Stage-2/3 Steam Game Mode Performance Overlay HUD layout & non-interactive painter.
//!
//! Models SteamOS's 5-state performance overlay (`PerfOverlayLevel`, levels 0–4):
//! - Level 0 (`Off`): hidden (no layout, no egui `Area`).
//! - Level 1 (`FpsOnly`): compact corner FPS pill.
//! - Level 2 (`HorizontalBar`): slim top bar with inline frametime sparkline.
//! - Level 3 (`DetailVertical`): vertical corner card with FPS, sparkline, CPU, GPU, and battery.
//! - Level 4 (`FullVertical`): full vertical telemetry card adding RAM/VRAM MiB, frametime stats,
//!   and scanout mode.
//!
//! Key invariants:
//! - Native rendered FPS (`原生 FPS` / `Native FPS`) and optional frame-generation output FPS
//!   (`插帧输出` / `FrameGen Out`) are always kept strictly separate and never merged or substituted.
//! - Missing, `NaN`, infinite, or invalid negative metrics format cleanly as `"--"` without panics.
//! - The `egui` paint helper always uses `Area::interactable(false)` so the HUD never steals
//!   gamepad, keyboard, or pointer input from games or Big Picture UI.

#![allow(dead_code)]

use crate::builtin::settings::FpsCorner;
use egui::{Align2, Color32, CornerRadius, FontId, Id, Order, Pos2, Rect, Shape, Stroke, StrokeKind, Ui, pos2, vec2};
use i18n::Lang;
use std::collections::VecDeque;

/// Fallback token rendered for missing, `NaN`, or non-finite telemetry metrics.
pub(crate) const MISSING_METRIC: &str = "--";

/// Default capacity of the frametime history ring buffer (60 samples).
pub(crate) const DEFAULT_FRAMETIME_CAPACITY: usize = 60;

/// Reference frametime target for 60 FPS (milliseconds).
pub(crate) const TARGET_60FPS_MS: f32 = 16.67;

/// Reference frametime target for 30 FPS (milliseconds).
pub(crate) const TARGET_30FPS_MS: f32 = 33.33;

/// Maximum upper bound for sparkline auto-scaling so single stalls do not flatten normal frames.
const SPARKLINE_MAX_CEIL_MS: f32 = 100.0;

/// Minimum upper bound for sparkline Y-axis scaling.
const SPARKLINE_MIN_CEIL_MS: f32 = TARGET_30FPS_MS;

/// SteamOS 5-state performance overlay level (0 = Off .. 4 = FullVertical).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum PerfOverlayLevel {
    #[default]
    Off = 0,
    FpsOnly = 1,
    HorizontalBar = 2,
    DetailVertical = 3,
    FullVertical = 4,
}

impl PerfOverlayLevel {
    pub(crate) const ALL: [Self; 5] = [
        Self::Off,
        Self::FpsOnly,
        Self::HorizontalBar,
        Self::DetailVertical,
        Self::FullVertical,
    ];

    pub(crate) const fn as_u8(self) -> u8 {
        self as u8
    }

    pub(crate) const fn from_u8(level: u8) -> Self {
        match level {
            0 => Self::Off,
            1 => Self::FpsOnly,
            2 => Self::HorizontalBar,
            3 => Self::DetailVertical,
            _ => Self::FullVertical,
        }
    }

    pub(crate) fn from_profile_level(level: client::perf_profile::OverlayLevel) -> Self {
        match level {
            client::perf_profile::OverlayLevel::Off => Self::Off,
            client::perf_profile::OverlayLevel::Fps => Self::FpsOnly,
            client::perf_profile::OverlayLevel::HorizontalBar => Self::HorizontalBar,
            client::perf_profile::OverlayLevel::Detailed => Self::DetailVertical,
            client::perf_profile::OverlayLevel::Full => Self::FullVertical,
        }
    }

    pub(crate) fn to_profile_level(self) -> client::perf_profile::OverlayLevel {
        match self {
            Self::Off => client::perf_profile::OverlayLevel::Off,
            Self::FpsOnly => client::perf_profile::OverlayLevel::Fps,
            Self::HorizontalBar => client::perf_profile::OverlayLevel::HorizontalBar,
            Self::DetailVertical => client::perf_profile::OverlayLevel::Detailed,
            Self::FullVertical => client::perf_profile::OverlayLevel::Full,
        }
    }

    pub(crate) const fn next(self) -> Self {
        match self {
            Self::Off => Self::FpsOnly,
            Self::FpsOnly => Self::HorizontalBar,
            Self::HorizontalBar => Self::DetailVertical,
            Self::DetailVertical => Self::FullVertical,
            Self::FullVertical => Self::Off,
        }
    }

    pub(crate) const fn prev(self) -> Self {
        match self {
            Self::Off => Self::FullVertical,
            Self::FpsOnly => Self::Off,
            Self::HorizontalBar => Self::FpsOnly,
            Self::DetailVertical => Self::HorizontalBar,
            Self::FullVertical => Self::DetailVertical,
        }
    }

    pub(crate) const fn is_visible(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub(crate) const fn has_sparkline(self) -> bool {
        matches!(self, Self::HorizontalBar | Self::DetailVertical | Self::FullVertical)
    }

    pub(crate) const fn label(self, locale: HudLocale) -> &'static str {
        match (self, locale) {
            (Self::Off, HudLocale::ZhCn) => "关闭",
            (Self::FpsOnly, HudLocale::ZhCn) => "1 级 · 仅帧率",
            (Self::HorizontalBar, HudLocale::ZhCn) => "2 级 · 顶部横条",
            (Self::DetailVertical, HudLocale::ZhCn) => "3 级 · 详细纵览",
            (Self::FullVertical, HudLocale::ZhCn) => "4 级 · 完整遥测",
            (Self::Off, HudLocale::En) => "Off",
            (Self::FpsOnly, HudLocale::En) => "Level 1 · FPS Only",
            (Self::HorizontalBar, HudLocale::En) => "Level 2 · Top Bar",
            (Self::DetailVertical, HudLocale::En) => "Level 3 · Detailed",
            (Self::FullVertical, HudLocale::En) => "Level 4 · Full",
        }
    }
}

/// Corner anchor for Levels 1, 3, and 4 (Level 2 always spans the top edge).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum HudCorner {
    #[default]
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl HudCorner {
    /// Converts an existing desktop/Big Picture `FpsCorner` preference to a `HudCorner`.
    pub(crate) const fn from_fps_corner(corner: FpsCorner) -> Option<Self> {
        match corner {
            FpsCorner::Off => None,
            FpsCorner::TopLeft => Some(Self::TopLeft),
            FpsCorner::TopRight => Some(Self::TopRight),
            FpsCorner::BottomLeft => Some(Self::BottomLeft),
            FpsCorner::BottomRight => Some(Self::BottomRight),
        }
    }
}

/// Explicit locale selector for HUD labels (bilingual zh-CN / en).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum HudLocale {
    #[default]
    En,
    ZhCn,
}

impl HudLocale {
    pub(crate) const fn from_lang(lang: Lang) -> Self {
        match lang {
            Lang::SimplifiedChinese => Self::ZhCn,
            _ => Self::En,
        }
    }

    pub(crate) fn current() -> Self {
        Self::from_lang(i18n::language())
    }
}

/// Semantic tone used to color metric values in the HUD.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum MetricTone {
    #[default]
    Normal,
    Good,
    Warn,
    Accent,
    Muted,
}

impl MetricTone {
    pub(crate) const fn color(self) -> Color32 {
        match self {
            Self::Normal => Color32::from_rgb(232, 238, 245),
            Self::Good => Color32::from_rgb(104, 224, 146),
            Self::Warn => Color32::from_rgb(245, 184, 72),
            Self::Accent => Color32::from_rgb(106, 196, 255),
            Self::Muted => Color32::from_rgb(160, 172, 188),
        }
    }
}

/// Summary statistics over valid frametime samples (in milliseconds).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FrametimeStats {
    pub min_ms: f32,
    pub avg_ms: f32,
    pub max_ms: f32,
}

/// Y-axis bounds used to plot the frametime sparkline safely inside its plot rect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SparklineBounds {
    pub min_ms: f32,
    pub max_ms: f32,
    pub target_60_ms: f32,
    pub target_30_ms: f32,
}

/// Fixed-capacity ring buffer of recent frametime samples (milliseconds) for sparkline rendering.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FrametimeRing {
    samples: VecDeque<f32>,
    capacity: usize,
}

impl Default for FrametimeRing {
    fn default() -> Self {
        Self::new(DEFAULT_FRAMETIME_CAPACITY)
    }
}

impl FrametimeRing {
    pub(crate) fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            samples: VecDeque::with_capacity(cap),
            capacity: cap,
        }
    }

    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }

    pub(crate) fn len(&self) -> usize {
        self.samples.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.samples.clear();
    }

    /// Appends a frametime sample (in ms). Non-finite or non-positive values are ignored.
    pub(crate) fn push(&mut self, frametime_ms: f32) {
        if !frametime_ms.is_finite() || frametime_ms <= 0.0 {
            return;
        }
        if self.samples.len() == self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(frametime_ms);
    }

    pub(crate) fn extend_samples<I: IntoIterator<Item = f32>>(&mut self, iter: I) {
        for ms in iter {
            self.push(ms);
        }
    }

    pub(crate) fn latest(&self) -> Option<f32> {
        self.samples.back().copied()
    }

    pub(crate) fn iter(&self) -> std::collections::vec_deque::Iter<'_, f32> {
        self.samples.iter()
    }

    pub(crate) fn stats(&self) -> Option<FrametimeStats> {
        if self.samples.is_empty() {
            return None;
        }
        let mut min_ms = f32::INFINITY;
        let mut max_ms = 0.0_f32;
        let mut sum = 0.0_f64;
        for &ms in &self.samples {
            min_ms = min_ms.min(ms);
            max_ms = max_ms.max(ms);
            sum += f64::from(ms);
        }
        Some(FrametimeStats {
            min_ms,
            avg_ms: (sum / self.samples.len() as f64) as f32,
            max_ms,
        })
    }

    /// Computes safe Y-axis bounds `[0.0, max_ms]` for plotting the frametime sparkline.
    pub(crate) fn sparkline_bounds(&self) -> SparklineBounds {
        let peak = self
            .samples
            .iter()
            .copied()
            .fold(0.0_f32, f32::max);
        let max_ms = if peak <= 0.0 {
            SPARKLINE_MIN_CEIL_MS
        } else {
            (peak * 1.15).clamp(SPARKLINE_MIN_CEIL_MS, SPARKLINE_MAX_CEIL_MS)
        };
        SparklineBounds {
            min_ms: 0.0,
            max_ms,
            target_60_ms: TARGET_60FPS_MS,
            target_30_ms: TARGET_30FPS_MS,
        }
    }

    /// Maps ring-buffer samples into screen-space points strictly bounded within `plot_rect`.
    pub(crate) fn sparkline_points(&self, plot_rect: Rect) -> Vec<Pos2> {
        if self.samples.is_empty()
            || !plot_rect.is_positive()
            || !plot_rect.min.x.is_finite()
            || !plot_rect.min.y.is_finite()
            || !plot_rect.max.x.is_finite()
            || !plot_rect.max.y.is_finite()
        {
            return Vec::new();
        }
        let bounds = self.sparkline_bounds();
        let span = (bounds.max_ms - bounds.min_ms).max(1.0);
        let n = self.samples.len();
        let mut pts = Vec::with_capacity(n);
        for (idx, &ms) in self.samples.iter().enumerate() {
            let tx = if n == 1 {
                1.0
            } else {
                idx as f32 / (n - 1) as f32
            };
            let ty = ((ms - bounds.min_ms) / span).clamp(0.0, 1.0);
            let x = (plot_rect.left() + tx * plot_rect.width()).clamp(plot_rect.left(), plot_rect.right());
            // Higher frametime draws higher in the plot (toward top edge).
            let y = (plot_rect.bottom() - ty * plot_rect.height()).clamp(plot_rect.top(), plot_rect.bottom());
            pts.push(pos2(x, y));
        }
        pts
    }
}

/// Telemetry snapshot consumed by the Performance Overlay HUD.
///
/// `native_fps` and `framegen_output_fps` are strictly separate fields and are never
/// merged or substituted for one another during formatting.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PerfHudSnapshot {
    /// Native rendered game FPS (before any frame generation).
    pub native_fps: Option<f32>,
    /// Optional frame-generation output FPS (e.g. LSFG-VK), kept strictly separate from `native_fps`.
    pub framegen_output_fps: Option<f32>,
    /// Current frametime in milliseconds.
    pub frametime_ms: Option<f32>,
    /// Recent frametime history ring buffer for the sparkline graph.
    pub frametime_history: FrametimeRing,
    /// CPU utilization percentage (`0.0..=100.0`).
    pub cpu_percent: Option<f32>,
    /// CPU temperature in degrees Celsius.
    pub cpu_temp_c: Option<f32>,
    /// GPU utilization percentage (`0.0..=100.0`).
    pub gpu_percent: Option<f32>,
    /// GPU temperature in degrees Celsius.
    pub gpu_temp_c: Option<f32>,
    /// RAM used in MiB.
    pub ram_used_mib: Option<u32>,
    /// Optional total RAM in MiB.
    pub ram_total_mib: Option<u32>,
    /// VRAM used in MiB.
    pub vram_used_mib: Option<u32>,
    /// Optional total VRAM in MiB.
    pub vram_total_mib: Option<u32>,
    /// Battery charge percentage (`0.0..=100.0`).
    pub battery_percent: Option<f32>,
    /// Instantaneous battery/system draw in watts.
    pub battery_watts: Option<f32>,
    /// Estimated remaining battery time in minutes.
    pub battery_eta_mins: Option<u32>,
    /// Compositor / direct-scanout mode label (e.g. `"Direct Scanout"`, `"Composited"`).
    pub scanout_mode: Option<String>,
}

impl PerfHudSnapshot {
    /// Records a frametime sample into the ring buffer and updates `frametime_ms` when valid.
    pub(crate) fn push_frametime(&mut self, ms: f32) {
        if ms.is_finite() && ms > 0.0 {
            self.frametime_ms = Some(ms);
            self.frametime_history.push(ms);
        }
    }

    pub(crate) fn sanitized_native_fps(&self) -> Option<f32> {
        sanitize_non_negative(self.native_fps, 9999.0)
    }

    pub(crate) fn sanitized_framegen_fps(&self) -> Option<f32> {
        self.framegen_output_fps
            .filter(|v| v.is_finite() && *v > 0.0 && *v <= 9999.0)
    }

    pub(crate) fn sanitized_frametime_ms(&self) -> Option<f32> {
        self.frametime_ms
            .filter(|v| v.is_finite() && *v > 0.0 && *v <= 10_000.0)
            .or_else(|| self.frametime_history.latest())
    }
}

/// A single labeled telemetry segment inside a HUD row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HudSegment {
    pub label: String,
    pub value: String,
    pub tone: MetricTone,
}

impl HudSegment {
    fn new(label: impl Into<String>, value: impl Into<String>, tone: MetricTone) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            tone,
        }
    }

    pub(crate) fn formatted(&self) -> String {
        if self.label.is_empty() {
            self.value.clone()
        } else {
            format!("{} {}", self.label, self.value)
        }
    }
}

/// One visual row in the HUD containing one or more labeled segments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HudRow {
    pub segments: Vec<HudSegment>,
}

impl HudRow {
    fn single(segment: HudSegment) -> Self {
        Self { segments: vec![segment] }
    }

    fn pair(first: HudSegment, second: HudSegment) -> Self {
        Self { segments: vec![first, second] }
    }

    pub(crate) fn joined(&self) -> String {
        self.segments
            .iter()
            .map(HudSegment::formatted)
            .collect::<Vec<_>>()
            .join("  |  ")
    }
}

/// Computed layout geometry and formatted text segments for an active overlay level.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PerfHudLayout {
    pub level: PerfOverlayLevel,
    pub panel_rect: Rect,
    pub content_rect: Rect,
    pub sparkline_rect: Option<Rect>,
    pub rows: Vec<HudRow>,
    pub flat_text: String,
    pub scale: f32,
    pub font_size: f32,
}

fn sanitize_non_negative(value: Option<f32>, max_allowed: f32) -> Option<f32> {
    value.filter(|v| v.is_finite() && *v >= 0.0 && *v <= max_allowed)
}

fn sanitize_temp_c(value: Option<f32>) -> Option<f32> {
    value.filter(|v| v.is_finite() && (-50.0..=200.0).contains(v))
}

pub(crate) fn format_fps(fps: Option<f32>) -> String {
    match sanitize_non_negative(fps, 9999.0) {
        Some(v) => format!("{}", v.round() as u32),
        None => MISSING_METRIC.to_string(),
    }
}

pub(crate) fn format_frametime_ms(ms: Option<f32>) -> String {
    match ms.filter(|v| v.is_finite() && *v > 0.0 && *v <= 10_000.0) {
        Some(v) => format!("{v:.1} ms"),
        None => MISSING_METRIC.to_string(),
    }
}

pub(crate) fn format_percent(pct: Option<f32>) -> String {
    match sanitize_non_negative(pct, 1000.0) {
        Some(v) => format!("{}%", v.clamp(0.0, 100.0).round() as u32),
        None => MISSING_METRIC.to_string(),
    }
}

pub(crate) fn format_temp_c(temp: Option<f32>) -> String {
    match sanitize_temp_c(temp) {
        Some(v) => format!("{}°C", v.round() as i32),
        None => MISSING_METRIC.to_string(),
    }
}

pub(crate) fn format_watts(watts: Option<f32>) -> String {
    match sanitize_non_negative(watts, 500.0) {
        Some(v) => format!("{v:.1}W"),
        None => MISSING_METRIC.to_string(),
    }
}

pub(crate) fn format_eta(mins: Option<u32>, locale: HudLocale) -> String {
    let Some(total_mins) = mins else {
        return MISSING_METRIC.to_string();
    };
    let hours = total_mins / 60;
    let rem = total_mins % 60;
    match (hours, locale) {
        (0, HudLocale::ZhCn) => format!("{rem}分"),
        (0, HudLocale::En) => format!("{rem}m"),
        (h, HudLocale::ZhCn) => format!("{h}小时{rem:02}分"),
        (h, HudLocale::En) => format!("{h}h{rem:02}m"),
    }
}

pub(crate) fn format_memory_mib(used: Option<u32>, total: Option<u32>) -> String {
    match (used, total) {
        (Some(u), Some(t)) if t > 0 => format!("{u}/{t} MiB"),
        (Some(u), _) => format!("{u} MiB"),
        (None, _) => MISSING_METRIC.to_string(),
    }
}

pub(crate) fn format_scanout_mode(mode: Option<&str>) -> String {
    mode.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| MISSING_METRIC.to_string())
}

fn fps_tone(fps: Option<f32>) -> MetricTone {
    match sanitize_non_negative(fps, 9999.0) {
        None => MetricTone::Muted,
        Some(v) if v >= 55.0 => MetricTone::Good,
        Some(v) if v >= 30.0 => MetricTone::Normal,
        Some(_) => MetricTone::Warn,
    }
}

fn temp_tone(temp: Option<f32>) -> MetricTone {
    match sanitize_temp_c(temp) {
        Some(t) if t >= 85.0 => MetricTone::Warn,
        Some(_) => MetricTone::Normal,
        None => MetricTone::Muted,
    }
}

fn battery_tone(pct: Option<f32>) -> MetricTone {
    match sanitize_non_negative(pct, 100.0) {
        Some(p) if p <= 20.0 => MetricTone::Warn,
        Some(_) => MetricTone::Normal,
        None => MetricTone::Muted,
    }
}

struct Labels {
    native_fps: &'static str,
    framegen_fps: &'static str,
    frametime: &'static str,
    ft_range: &'static str,
    cpu: &'static str,
    gpu: &'static str,
    ram: &'static str,
    vram: &'static str,
    battery: &'static str,
    scanout: &'static str,
}

const fn labels_for(locale: HudLocale) -> Labels {
    match locale {
        HudLocale::ZhCn => Labels {
            native_fps: "原生 FPS",
            framegen_fps: "插帧输出",
            frametime: "帧时",
            ft_range: "帧时范围",
            cpu: "CPU",
            gpu: "GPU",
            ram: "RAM",
            vram: "VRAM",
            battery: "电池",
            scanout: "扫描输出",
        },
        HudLocale::En => Labels {
            native_fps: "Native FPS",
            framegen_fps: "FrameGen Out",
            frametime: "FT",
            ft_range: "FT Range",
            cpu: "CPU",
            gpu: "GPU",
            ram: "RAM",
            vram: "VRAM",
            battery: "BAT",
            scanout: "Scanout",
        },
    }
}

fn format_proc_metric(percent: Option<f32>, temp_c: Option<f32>) -> String {
    format!("{} {}", format_percent(percent), format_temp_c(temp_c))
}

fn format_battery_compact(snapshot: &PerfHudSnapshot) -> String {
    format!(
        "{} {}",
        format_percent(snapshot.battery_percent),
        format_watts(snapshot.battery_watts)
    )
}

fn format_battery_full(snapshot: &PerfHudSnapshot, locale: HudLocale) -> String {
    format!(
        "{} {} ({})",
        format_percent(snapshot.battery_percent),
        format_watts(snapshot.battery_watts),
        format_eta(snapshot.battery_eta_mins, locale)
    )
}

fn anchor_corner_rect(viewport: Rect, size: egui::Vec2, margin: f32, corner: HudCorner) -> Rect {
    let avail_w = (viewport.width() - 2.0 * margin).max(1.0);
    let avail_h = (viewport.height() - 2.0 * margin).max(1.0);
    let w = size.x.min(avail_w);
    let h = size.y.min(avail_h);
    let x = match corner {
        HudCorner::TopLeft | HudCorner::BottomLeft => viewport.left() + margin,
        HudCorner::TopRight | HudCorner::BottomRight => (viewport.right() - margin - w).max(viewport.left() + margin),
    };
    let y = match corner {
        HudCorner::TopLeft | HudCorner::TopRight => viewport.top() + margin,
        HudCorner::BottomLeft | HudCorner::BottomRight => (viewport.bottom() - margin - h).max(viewport.top() + margin),
    };
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}

/// Computes the HUD geometry and formatted rows/segments for `level`.
///
/// Returns `None` when `level == PerfOverlayLevel::Off` or when `viewport` has non-positive or
/// non-finite dimensions.
pub(crate) fn compute_perf_hud_layout(
    level: PerfOverlayLevel,
    snapshot: &PerfHudSnapshot,
    viewport: Rect,
    corner: HudCorner,
    locale: HudLocale,
) -> Option<PerfHudLayout> {
    if !level.is_visible()
        || !viewport.is_positive()
        || !viewport.min.x.is_finite()
        || !viewport.min.y.is_finite()
        || !viewport.max.x.is_finite()
        || !viewport.max.y.is_finite()
        || !viewport.width().is_finite()
        || !viewport.height().is_finite()
    {
        return None;
    }

    let l = labels_for(locale);
    let raw_scale = viewport.height() / 1080.0;
    let scale = if raw_scale.is_finite() {
        raw_scale.clamp(0.65, 2.0)
    } else {
        1.0
    };
    let margin = (14.0 * scale).round();
    let pad_x = (12.0 * scale).round();
    let pad_y = (8.0 * scale).round();
    let font_size = (13.5 * scale).round();
    let row_h = (22.0 * scale).round();

    let native_fps = snapshot.sanitized_native_fps();
    let framegen_fps = snapshot.sanitized_framegen_fps();
    let frametime_ms = snapshot.sanitized_frametime_ms();

    let native_seg = HudSegment::new(l.native_fps, format_fps(native_fps), fps_tone(native_fps));
    let framegen_seg = framegen_fps.map(|fg| {
        HudSegment::new(l.framegen_fps, format_fps(Some(fg)), MetricTone::Accent)
    });
    let ft_seg = HudSegment::new(
        l.frametime,
        format_frametime_ms(frametime_ms),
        if frametime_ms.is_some() { MetricTone::Normal } else { MetricTone::Muted },
    );
    let cpu_seg = HudSegment::new(
        l.cpu,
        format_proc_metric(snapshot.cpu_percent, snapshot.cpu_temp_c),
        temp_tone(snapshot.cpu_temp_c),
    );
    let gpu_seg = HudSegment::new(
        l.gpu,
        format_proc_metric(snapshot.gpu_percent, snapshot.gpu_temp_c),
        temp_tone(snapshot.gpu_temp_c),
    );

    let (rows, panel_rect, content_rect, sparkline_rect) = match level {
        PerfOverlayLevel::Off => return None,
        PerfOverlayLevel::FpsOnly => {
            let mut segs = vec![native_seg];
            let width = if let Some(fg) = framegen_seg {
                segs.push(fg);
                (260.0 * scale).round()
            } else {
                (142.0 * scale).round()
            };
            let height = (row_h + 2.0 * pad_y).round();
            let panel = anchor_corner_rect(viewport, vec2(width, height), margin, corner);
            let content = panel.shrink2(vec2(pad_x, pad_y));
            (vec![HudRow { segments: segs }], panel, content, None)
        }
        PerfOverlayLevel::HorizontalBar => {
            let mut segs = vec![native_seg];
            if let Some(fg) = framegen_seg {
                segs.push(fg);
            }
            segs.push(ft_seg);
            segs.push(cpu_seg);
            segs.push(gpu_seg);
            segs.push(HudSegment::new(
                l.battery,
                format_battery_compact(snapshot),
                battery_tone(snapshot.battery_percent),
            ));

            let bar_w = (viewport.width() - 2.0 * margin).max(1.0);
            let bar_h = (36.0 * scale).round().min((viewport.height() - 2.0 * margin).max(1.0));
            let panel = Rect::from_min_size(pos2(viewport.left() + margin, viewport.top() + margin), vec2(bar_w, bar_h));
            let content = panel.shrink2(vec2(pad_x, (pad_y * 0.65).round()));

            let spark_w = (128.0 * scale).min((content.width() * 0.22).max(0.0));
            let spark_rect = if spark_w >= 32.0 && content.height() >= 8.0 {
                Some(Rect::from_min_max(
                    pos2(content.right() - spark_w, content.top()),
                    content.max,
                ))
            } else {
                None
            };
            (vec![HudRow { segments: segs }], panel, content, spark_rect)
        }
        PerfOverlayLevel::DetailVertical => {
            let mut rows = Vec::with_capacity(5);
            rows.push(HudRow::pair(native_seg, ft_seg));
            if let Some(fg) = framegen_seg {
                rows.push(HudRow::single(fg));
            }
            rows.push(HudRow::single(cpu_seg));
            rows.push(HudRow::single(gpu_seg));
            rows.push(HudRow::single(HudSegment::new(
                l.battery,
                format_battery_full(snapshot, locale),
                battery_tone(snapshot.battery_percent),
            )));

            let spark_h = (38.0 * scale).round();
            let spark_gap = (6.0 * scale).round();
            let width = (296.0 * scale).round();
            let height = (2.0 * pad_y + rows.len() as f32 * row_h + spark_gap + spark_h).round();
            let panel = anchor_corner_rect(viewport, vec2(width, height), margin, corner);
            let content = panel.shrink2(vec2(pad_x, pad_y));
            let spark_top = (content.bottom() - spark_h).max(content.top());
            let spark_rect = if content.width() >= 24.0 && content.bottom() - spark_top >= 8.0 {
                Some(Rect::from_min_max(pos2(content.left(), spark_top), content.max))
            } else {
                None
            };
            (rows, panel, content, spark_rect)
        }
        PerfOverlayLevel::FullVertical => {
            let mut rows = Vec::with_capacity(9);
            rows.push(HudRow::pair(native_seg, ft_seg));
            if let Some(fg) = framegen_seg {
                rows.push(HudRow::single(fg));
            }
            let ft_summary = match snapshot.frametime_history.stats() {
                Some(st) => format!("{:.1}/{:.1}/{:.1} ms", st.min_ms, st.avg_ms, st.max_ms),
                None => MISSING_METRIC.to_string(),
            };
            rows.push(HudRow::single(HudSegment::new(
                l.ft_range,
                ft_summary,
                if snapshot.frametime_history.is_empty() {
                    MetricTone::Muted
                } else {
                    MetricTone::Normal
                },
            )));
            rows.push(HudRow::single(cpu_seg));
            rows.push(HudRow::single(gpu_seg));
            rows.push(HudRow::single(HudSegment::new(
                l.ram,
                format_memory_mib(snapshot.ram_used_mib, snapshot.ram_total_mib),
                if snapshot.ram_used_mib.is_some() { MetricTone::Normal } else { MetricTone::Muted },
            )));
            rows.push(HudRow::single(HudSegment::new(
                l.vram,
                format_memory_mib(snapshot.vram_used_mib, snapshot.vram_total_mib),
                if snapshot.vram_used_mib.is_some() { MetricTone::Normal } else { MetricTone::Muted },
            )));
            rows.push(HudRow::single(HudSegment::new(
                l.battery,
                format_battery_full(snapshot, locale),
                battery_tone(snapshot.battery_percent),
            )));
            let scanout_val = format_scanout_mode(snapshot.scanout_mode.as_deref());
            let scanout_tone = if scanout_val == MISSING_METRIC {
                MetricTone::Muted
            } else {
                MetricTone::Accent
            };
            rows.push(HudRow::single(HudSegment::new(l.scanout, scanout_val, scanout_tone)));

            let spark_h = (44.0 * scale).round();
            let spark_gap = (6.0 * scale).round();
            let width = (336.0 * scale).round();
            let height = (2.0 * pad_y + rows.len() as f32 * row_h + spark_gap + spark_h).round();
            let panel = anchor_corner_rect(viewport, vec2(width, height), margin, corner);
            let content = panel.shrink2(vec2(pad_x, pad_y));
            let spark_top = (content.bottom() - spark_h).max(content.top());
            let spark_rect = if content.width() >= 24.0 && content.bottom() - spark_top >= 8.0 {
                Some(Rect::from_min_max(pos2(content.left(), spark_top), content.max))
            } else {
                None
            };
            (rows, panel, content, spark_rect)
        }
    };

    let flat_text = rows
        .iter()
        .map(HudRow::joined)
        .collect::<Vec<_>>()
        .join("\n");

    Some(PerfHudLayout {
        level,
        panel_rect,
        content_rect,
        sparkline_rect,
        rows,
        flat_text,
        scale,
        font_size,
    })
}

/// Paints the Performance Overlay HUD in a strictly non-interactive `egui::Area`.
///
/// Uses `Area::interactable(false)` so the HUD never steals gamepad, keyboard, or pointer input.
pub(crate) fn paint_perf_hud(
    ctx: &egui::Context,
    level: PerfOverlayLevel,
    snapshot: &PerfHudSnapshot,
    corner: HudCorner,
    locale: HudLocale,
) -> Option<PerfHudLayout> {
    let layout = compute_perf_hud_layout(level, snapshot, ctx.content_rect(), corner, locale)?;
    egui::Area::new(Id::unique("bp-perf-hud-overlay"))
        .order(Order::Foreground)
        .interactable(false)
        .fixed_pos(layout.panel_rect.min)
        .default_size(layout.panel_rect.size())
        .constrain(false)
        .fade_in(false)
        .show(ctx, |ui| {
            paint_layout_contents(ui, &layout, snapshot);
        });
    Some(layout)
}

/// Convenience wrapper for [`paint_perf_hud`] using the active `i18n::language()`.
pub(crate) fn paint_perf_hud_current_locale(
    ctx: &egui::Context,
    level: PerfOverlayLevel,
    snapshot: &PerfHudSnapshot,
    corner: HudCorner,
) -> Option<PerfHudLayout> {
    paint_perf_hud(ctx, level, snapshot, corner, HudLocale::current())
}

fn paint_layout_contents(ui: &mut Ui, layout: &PerfHudLayout, snapshot: &PerfHudSnapshot) {
    let scale = if layout.scale.is_finite() {
        layout.scale.clamp(0.5, 3.0)
    } else {
        1.0
    };
    ui.set_min_size(layout.panel_rect.size());
    let p = ui.painter();
    let radius = CornerRadius::same((8.0 * scale).clamp(4.0, 14.0) as u8);
    let bg = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
    let border = Color32::from_rgba_unmultiplied(255, 255, 255, 32);
    p.rect_filled(layout.panel_rect, radius, bg);
    p.rect_stroke(layout.panel_rect, radius, Stroke::new(1.0, border), StrokeKind::Inside);

    let font = FontId::monospace(layout.font_size);
    let label_color = Color32::from_rgb(162, 176, 194);

    if layout.level == PerfOverlayLevel::HorizontalBar {
        let text_right = layout
            .sparkline_rect
            .map(|r| r.left() - 10.0 * layout.scale)
            .unwrap_or(layout.content_rect.right());
        let text_clip = Rect::from_min_max(layout.content_rect.min, pos2(text_right.max(layout.content_rect.left()), layout.content_rect.max.y));
        let clipped = p.with_clip_rect(text_clip);
        if let Some(row) = layout.rows.first() {
            let mut cursor_x = layout.content_rect.left();
            let cy = layout.content_rect.center().y;
            let sep_gap = (14.0 * layout.scale).round();
            for (idx, seg) in row.segments.iter().enumerate() {
                if idx > 0 {
                    let sep_galley = clipped.layout_no_wrap("|".to_string(), font.clone(), Color32::from_white_alpha(55));
                    let sep_w = sep_galley.size().x;
                    clipped.text(
                        pos2(cursor_x, cy),
                        Align2::LEFT_CENTER,
                        "|",
                        font.clone(),
                        Color32::from_white_alpha(55),
                    );
                    cursor_x += sep_w + sep_gap * 0.6;
                }
                let lbl_text = format!("{} ", seg.label);
                let lbl_w = clipped.layout_no_wrap(lbl_text.clone(), font.clone(), label_color).size().x;
                clipped.text(pos2(cursor_x, cy), Align2::LEFT_CENTER, lbl_text, font.clone(), label_color);
                cursor_x += lbl_w;

                let val_color = seg.tone.color();
                let val_w = clipped.layout_no_wrap(seg.value.clone(), font.clone(), val_color).size().x;
                clipped.text(pos2(cursor_x, cy), Align2::LEFT_CENTER, &seg.value, font.clone(), val_color);
                cursor_x += val_w + sep_gap * 0.6;
            }
        }
    } else {
        let row_h = (22.0 * layout.scale).round();
        let clipped = p.with_clip_rect(layout.content_rect);
        for (row_idx, row) in layout.rows.iter().enumerate() {
            let cy = layout.content_rect.top() + row_h * (row_idx as f32 + 0.5);
            if row.segments.len() == 1 {
                let seg = &row.segments[0];
                clipped.text(
                    pos2(layout.content_rect.left(), cy),
                    Align2::LEFT_CENTER,
                    &seg.label,
                    font.clone(),
                    label_color,
                );
                clipped.text(
                    pos2(layout.content_rect.right(), cy),
                    Align2::RIGHT_CENTER,
                    &seg.value,
                    font.clone(),
                    seg.tone.color(),
                );
            } else {
                let mut cursor_x = layout.content_rect.left();
                let gap = (10.0 * layout.scale).round();
                for seg in &row.segments {
                    let lbl_text = format!("{} ", seg.label);
                    let lbl_w = clipped.layout_no_wrap(lbl_text.clone(), font.clone(), label_color).size().x;
                    clipped.text(pos2(cursor_x, cy), Align2::LEFT_CENTER, lbl_text, font.clone(), label_color);
                    cursor_x += lbl_w;

                    let val_color = seg.tone.color();
                    let val_w = clipped.layout_no_wrap(seg.value.clone(), font.clone(), val_color).size().x;
                    clipped.text(pos2(cursor_x, cy), Align2::LEFT_CENTER, &seg.value, font.clone(), val_color);
                    cursor_x += val_w + gap;
                }
            }
        }
    }

    if let Some(plot_rect) = layout.sparkline_rect {
        paint_sparkline(p, plot_rect, &snapshot.frametime_history, layout.scale);
    }
}

fn paint_sparkline(p: &egui::Painter, plot_rect: Rect, history: &FrametimeRing, scale: f32) {
    if !plot_rect.is_positive()
        || !plot_rect.min.x.is_finite()
        || !plot_rect.min.y.is_finite()
        || !plot_rect.max.x.is_finite()
        || !plot_rect.max.y.is_finite()
    {
        return;
    }
    let scale = if scale.is_finite() { scale.clamp(0.5, 3.0) } else { 1.0 };
    let plot_radius = CornerRadius::same((4.0 * scale).clamp(2.0, 6.0) as u8);
    p.rect_filled(plot_rect, plot_radius, Color32::from_rgba_unmultiplied(6, 9, 13, 190));
    p.rect_stroke(
        plot_rect,
        plot_radius,
        Stroke::new(1.0, Color32::from_white_alpha(24)),
        StrokeKind::Inside,
    );

    let bounds = history.sparkline_bounds();
    let span = (bounds.max_ms - bounds.min_ms).max(1.0);
    // Subtle 60 FPS (16.67 ms) reference line.
    if bounds.target_60_ms < bounds.max_ms {
        let ty = ((bounds.target_60_ms - bounds.min_ms) / span).clamp(0.0, 1.0);
        let y = plot_rect.bottom() - ty * plot_rect.height();
        p.line_segment(
            [pos2(plot_rect.left() + 1.0, y), pos2(plot_rect.right() - 1.0, y)],
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(104, 224, 146, 55)),
        );
    }

    let pts = history.sparkline_points(plot_rect.shrink(1.0));
    let line_color = Color32::from_rgb(104, 224, 146);
    if pts.len() >= 2 {
        p.add(Shape::line(pts, Stroke::new((1.5 * scale).clamp(1.0, 2.5), line_color)));
    } else if let Some(&pt) = pts.first() {
        p.circle_filled(pt, (2.0 * scale).clamp(1.5, 3.0), line_color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewport_1080p() -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0))
    }

    fn sample_snapshot() -> PerfHudSnapshot {
        let mut snap = PerfHudSnapshot {
            native_fps: Some(59.6),
            framegen_output_fps: None,
            frametime_ms: Some(16.7),
            frametime_history: FrametimeRing::new(60),
            cpu_percent: Some(42.4),
            cpu_temp_c: Some(67.8),
            gpu_percent: Some(88.2),
            gpu_temp_c: Some(71.3),
            ram_used_mib: Some(6144),
            ram_total_mib: Some(16384),
            vram_used_mib: Some(3072),
            vram_total_mib: Some(8192),
            battery_percent: Some(74.0),
            battery_watts: Some(15.4),
            battery_eta_mins: Some(135),
            scanout_mode: Some("Direct Scanout".to_string()),
        };
        snap.frametime_history.extend_samples([16.4, 16.7, 16.9, 17.1, 16.5]);
        snap
    }

    #[test]
    fn level_enum_transitions_and_labels() {
        assert_eq!(PerfOverlayLevel::from_u8(0), PerfOverlayLevel::Off);
        assert_eq!(PerfOverlayLevel::from_u8(1), PerfOverlayLevel::FpsOnly);
        assert_eq!(PerfOverlayLevel::from_u8(2), PerfOverlayLevel::HorizontalBar);
        assert_eq!(PerfOverlayLevel::from_u8(3), PerfOverlayLevel::DetailVertical);
        assert_eq!(PerfOverlayLevel::from_u8(4), PerfOverlayLevel::FullVertical);
        assert_eq!(PerfOverlayLevel::from_u8(99), PerfOverlayLevel::FullVertical);

        assert_eq!(PerfOverlayLevel::Off.next(), PerfOverlayLevel::FpsOnly);
        assert_eq!(PerfOverlayLevel::FullVertical.next(), PerfOverlayLevel::Off);
        assert_eq!(PerfOverlayLevel::Off.prev(), PerfOverlayLevel::FullVertical);
        assert!(!PerfOverlayLevel::Off.is_visible());
        assert!(PerfOverlayLevel::FpsOnly.is_visible());
        assert!(!PerfOverlayLevel::FpsOnly.has_sparkline());
        assert!(PerfOverlayLevel::HorizontalBar.has_sparkline());
        assert!(PerfOverlayLevel::DetailVertical.has_sparkline());
        assert!(PerfOverlayLevel::FullVertical.has_sparkline());

        for lvl in PerfOverlayLevel::ALL {
            assert!(!lvl.label(HudLocale::ZhCn).is_empty());
            assert!(!lvl.label(HudLocale::En).is_empty());
        }
    }

    #[test]
    fn level_0_returns_none_and_levels_1_to_4_format_cleanly() {
        let snap = sample_snapshot();
        let vp = viewport_1080p();

        assert!(compute_perf_hud_layout(PerfOverlayLevel::Off, &snap, vp, HudCorner::TopLeft, HudLocale::ZhCn).is_none());

        // Level 1: FpsOnly
        let l1 = compute_perf_hud_layout(PerfOverlayLevel::FpsOnly, &snap, vp, HudCorner::TopLeft, HudLocale::ZhCn)
            .expect("level 1 layout");
        assert!(l1.sparkline_rect.is_none());
        assert_eq!(l1.rows.len(), 1);
        assert!(l1.flat_text.contains("原生 FPS 60"), "got: {}", l1.flat_text);
        assert!(!l1.flat_text.contains("插帧输出"));

        // Level 2: HorizontalBar
        let l2 = compute_perf_hud_layout(PerfOverlayLevel::HorizontalBar, &snap, vp, HudCorner::TopLeft, HudLocale::ZhCn)
            .expect("level 2 layout");
        assert!(l2.sparkline_rect.is_some());
        assert_eq!(l2.rows.len(), 1);
        assert!(l2.flat_text.contains("原生 FPS 60"));
        assert!(l2.flat_text.contains("16.7 ms"));
        assert!(l2.flat_text.contains("CPU 42% 68°C"));
        assert!(l2.flat_text.contains("GPU 88% 71°C"));
        assert!(l2.flat_text.contains("74% 15.4W"));

        // Level 3: DetailVertical
        let l3 = compute_perf_hud_layout(PerfOverlayLevel::DetailVertical, &snap, vp, HudCorner::TopRight, HudLocale::En)
            .expect("level 3 layout");
        assert!(l3.sparkline_rect.is_some());
        assert!(l3.flat_text.contains("Native FPS 60"));
        assert!(l3.flat_text.contains("FT 16.7 ms"));
        assert!(l3.flat_text.contains("BAT 74% 15.4W (2h15m)"));
        assert!(!l3.flat_text.contains("VRAM"));

        // Level 4: FullVertical
        let l4 = compute_perf_hud_layout(PerfOverlayLevel::FullVertical, &snap, vp, HudCorner::BottomLeft, HudLocale::ZhCn)
            .expect("level 4 layout");
        assert!(l4.sparkline_rect.is_some());
        assert!(l4.flat_text.contains("原生 FPS 60"));
        assert!(l4.flat_text.contains("RAM 6144/16384 MiB"));
        assert!(l4.flat_text.contains("VRAM 3072/8192 MiB"));
        assert!(l4.flat_text.contains("2小时15分"));
        assert!(l4.flat_text.contains("扫描输出 Direct Scanout"));
    }

    #[test]
    fn native_fps_and_framegen_output_fps_stay_strictly_separate() {
        let vp = viewport_1080p();
        let mut snap = sample_snapshot();
        snap.native_fps = Some(45.0);
        snap.framegen_output_fps = Some(90.0);

        for level in [
            PerfOverlayLevel::FpsOnly,
            PerfOverlayLevel::HorizontalBar,
            PerfOverlayLevel::DetailVertical,
            PerfOverlayLevel::FullVertical,
        ] {
            let zh = compute_perf_hud_layout(level, &snap, vp, HudCorner::TopLeft, HudLocale::ZhCn).unwrap();
            assert!(zh.flat_text.contains("原生 FPS 45"), "level={level:?}, text={}", zh.flat_text);
            assert!(zh.flat_text.contains("插帧输出 90"), "level={level:?}, text={}", zh.flat_text);

            let en = compute_perf_hud_layout(level, &snap, vp, HudCorner::TopLeft, HudLocale::En).unwrap();
            assert!(en.flat_text.contains("Native FPS 45"), "level={level:?}, text={}", en.flat_text);
            assert!(en.flat_text.contains("FrameGen Out 90"), "level={level:?}, text={}", en.flat_text);
        }

        // If native FPS is missing/NaN while framegen FPS is present, framegen MUST NOT fill native FPS.
        snap.native_fps = Some(f32::NAN);
        snap.framegen_output_fps = Some(120.0);
        let l4 = compute_perf_hud_layout(PerfOverlayLevel::FullVertical, &snap, vp, HudCorner::TopLeft, HudLocale::ZhCn)
            .unwrap();
        assert!(l4.flat_text.contains("原生 FPS --"), "text={}", l4.flat_text);
        assert!(l4.flat_text.contains("插帧输出 120"), "text={}", l4.flat_text);
    }

    #[test]
    fn nan_infinite_and_missing_metrics_fallback_to_dash_without_panics() {
        let vp = viewport_1080p();
        let mut bad = PerfHudSnapshot {
            native_fps: Some(f32::NAN),
            framegen_output_fps: Some(f32::INFINITY),
            frametime_ms: Some(f32::NEG_INFINITY),
            frametime_history: FrametimeRing::new(16),
            cpu_percent: Some(-10.0),
            cpu_temp_c: Some(f32::NAN),
            gpu_percent: Some(f32::INFINITY),
            gpu_temp_c: Some(999.0),
            ram_used_mib: None,
            ram_total_mib: Some(16384),
            vram_used_mib: None,
            vram_total_mib: None,
            battery_percent: Some(f32::NAN),
            battery_watts: Some(-5.0),
            battery_eta_mins: None,
            scanout_mode: Some("   ".to_string()),
        };
        // Pushing invalid frametimes must be silently ignored.
        bad.push_frametime(f32::NAN);
        bad.push_frametime(f32::INFINITY);
        bad.push_frametime(-3.0);
        bad.push_frametime(0.0);
        assert!(bad.frametime_history.is_empty());

        let layout = compute_perf_hud_layout(PerfOverlayLevel::FullVertical, &bad, vp, HudCorner::TopLeft, HudLocale::ZhCn)
            .expect("full layout with missing metrics");
        assert!(layout.flat_text.contains("原生 FPS --"));
        assert!(!layout.flat_text.contains("插帧输出"));
        assert!(layout.flat_text.contains("帧时 --"));
        assert!(layout.flat_text.contains("CPU -- --"));
        assert!(layout.flat_text.contains("GPU -- --"));
        assert!(layout.flat_text.contains("RAM --"));
        assert!(layout.flat_text.contains("VRAM --"));
        assert!(layout.flat_text.contains("电池 -- -- (--)"));
        assert!(layout.flat_text.contains("扫描输出 --"));
    }

    #[test]
    fn frametime_ring_eviction_and_sparkline_bounds() {
        let mut ring = FrametimeRing::new(4);
        ring.extend_samples([10.0, 16.0, 20.0, 25.0, 30.0]);
        assert_eq!(ring.len(), 4);
        assert_eq!(ring.iter().copied().collect::<Vec<_>>(), vec![16.0, 20.0, 25.0, 30.0]);

        let bounds = ring.sparkline_bounds();
        assert_eq!(bounds.min_ms, 0.0);
        assert!(bounds.max_ms >= TARGET_30FPS_MS);
        assert!(bounds.max_ms <= SPARKLINE_MAX_CEIL_MS);

        let plot_rect = Rect::from_min_size(pos2(20.0, 100.0), vec2(200.0, 40.0));
        let pts = ring.sparkline_points(plot_rect);
        assert_eq!(pts.len(), 4);
        for pt in &pts {
            assert!(pt.x.is_finite() && pt.y.is_finite());
            assert!(pt.x >= plot_rect.left() && pt.x <= plot_rect.right());
            assert!(pt.y >= plot_rect.top() && pt.y <= plot_rect.bottom());
        }
        // Strictly monotonic X, and higher frametime (30ms) sits higher (smaller y) than 16ms.
        assert!(pts[0].x < pts[3].x);
        assert!(pts[3].y < pts[0].y);

        // Extreme spike (500 ms) is clamped cleanly to plot_rect top edge.
        ring.push(500.0);
        let spike_pts = ring.sparkline_points(plot_rect);
        assert_eq!(spike_pts.last().unwrap().y, plot_rect.top());
    }

    #[test]
    fn layout_geometry_at_1920x1080_stays_in_bounds_and_respects_corners() {
        let vp = viewport_1080p();
        let snap = sample_snapshot();

        // Level 2 HorizontalBar spans top edge cleanly inside 1920x1080.
        let bar = compute_perf_hud_layout(PerfOverlayLevel::HorizontalBar, &snap, vp, HudCorner::BottomRight, HudLocale::En)
            .unwrap();
        assert!(vp.contains_rect(bar.panel_rect));
        assert!(bar.panel_rect.top() <= 20.0);
        assert!(bar.panel_rect.width() > 1800.0);
        let bar_spark = bar.sparkline_rect.expect("bar sparkline");
        assert!(bar.content_rect.contains_rect(bar_spark));

        // Levels 1, 3, 4 anchor cleanly to all 4 corners at 1920x1080.
        for level in [
            PerfOverlayLevel::FpsOnly,
            PerfOverlayLevel::DetailVertical,
            PerfOverlayLevel::FullVertical,
        ] {
            let tl = compute_perf_hud_layout(level, &snap, vp, HudCorner::TopLeft, HudLocale::En).unwrap();
            let tr = compute_perf_hud_layout(level, &snap, vp, HudCorner::TopRight, HudLocale::En).unwrap();
            let bl = compute_perf_hud_layout(level, &snap, vp, HudCorner::BottomLeft, HudLocale::En).unwrap();
            let br = compute_perf_hud_layout(level, &snap, vp, HudCorner::BottomRight, HudLocale::En).unwrap();

            for layout in [&tl, &tr, &bl, &br] {
                assert!(vp.contains_rect(layout.panel_rect), "level={level:?}");
                assert!(layout.panel_rect.contains_rect(layout.content_rect));
                if let Some(sr) = layout.sparkline_rect {
                    assert!(layout.content_rect.contains_rect(sr));
                }
            }
            assert!(tl.panel_rect.right() < tr.panel_rect.left());
            assert!(tl.panel_rect.bottom() < bl.panel_rect.top());
            assert!(tr.panel_rect.bottom() < br.panel_rect.top());
        }
    }

    #[test]
    fn egui_paint_helper_is_non_interactive_and_handles_all_levels() {
        let ctx = egui::Context::default();
        let vp = viewport_1080p();
        let snap = sample_snapshot();

        let mut painted_layout = None;
        let mut under_hovered = false;
        let mut has_shapes = false;
        for _ in 0..2 {
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(vp),
                    events: vec![egui::Event::PointerMoved(pos2(30.0, 30.0))],
                    ..Default::default()
                },
                |ui| {
                    let under_rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 200.0));
                    under_hovered = ui.interact(under_rect, Id::unique("under-hud"), egui::Sense::click()).hovered();
                    assert!(paint_perf_hud(ui.ctx(), PerfOverlayLevel::Off, &snap, HudCorner::TopLeft, HudLocale::ZhCn).is_none());
                    painted_layout = paint_perf_hud(
                        ui.ctx(),
                        PerfOverlayLevel::FullVertical,
                        &snap,
                        HudCorner::TopLeft,
                        HudLocale::ZhCn,
                    );
                },
            );
            has_shapes = !output.shapes.is_empty();
        }

        let layout = painted_layout.expect("painted full HUD layout");
        assert!(layout.panel_rect.contains(pos2(30.0, 30.0)));
        assert!(has_shapes);
        // Area::interactable(false) guarantees the HUD does not steal pointer/keyboard input
        // from underlying controls even after the Foreground Area is registered.
        assert!(under_hovered);
        assert!(!ctx.egui_wants_keyboard_input());
    }

    #[test]
    fn current_locale_helper_renders_levels_0_through_4_with_ring_updates() {
        let ctx = egui::Context::default();
        let vp = viewport_1080p();
        let mut snap = PerfHudSnapshot {
            native_fps: Some(60.0),
            ..Default::default()
        };
        snap.push_frametime(16.6);
        snap.push_frametime(16.8);
        assert_eq!(snap.frametime_history.len(), 2);

        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(vp),
                ..Default::default()
            },
            |ui| {
                for level in PerfOverlayLevel::ALL {
                    let out = paint_perf_hud_current_locale(ui.ctx(), level, &snap, HudCorner::TopRight);
                    assert_eq!(out.is_some(), level.is_visible(), "level={level:?}");
                }
            },
        );
    }

    #[test]
    fn contract_f_five_level_profile_overlay_roundtrip() {
        assert_eq!(PerfOverlayLevel::ALL.len(), 5);
        assert_eq!(client::perf_profile::OverlayLevel::ALL.len(), 5);
        for level in PerfOverlayLevel::ALL {
            let profile_level = level.to_profile_level();
            assert_eq!(PerfOverlayLevel::from_profile_level(profile_level), level);
            assert_eq!(level.as_u8(), profile_level.as_u8());
        }
        for profile_level in client::perf_profile::OverlayLevel::ALL {
            let hud_level = PerfOverlayLevel::from_profile_level(profile_level);
            assert_eq!(hud_level.to_profile_level(), profile_level);
        }
    }

    #[test]
    fn non_finite_or_degenerate_viewports_return_none_safely() {
        let snap = sample_snapshot();
        let bad_viewports = [
            Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(1920.0, 1080.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(f32::INFINITY, 1080.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(0.0, 1080.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, -10.0)),
            Rect::from_min_max(pos2(-f32::MAX, -f32::MAX), pos2(f32::MAX, f32::MAX)),
        ];
        for vp in bad_viewports {
            for level in PerfOverlayLevel::ALL {
                assert!(
                    compute_perf_hud_layout(level, &snap, vp, HudCorner::TopLeft, HudLocale::En).is_none(),
                    "expected None for bad viewport {vp:?} at level {level:?}"
                );
            }
        }
    }
}
