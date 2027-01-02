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
//! - The HUD paints only into a clipped layer, with no area or focusable widget to steal
//!   gamepad, keyboard, or pointer input from games or Big Picture UI.

use crate::bigpicture::system::accessibility::{const_label, label_for};
use crate::builtin::settings::FpsCorner;
use egui::{Align2, Color32, CornerRadius, FontId, Id, LayerId, Order, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2};
use i18n::Lang;
use std::collections::VecDeque;

/// Fallback token rendered for missing, `NaN`, or non-finite telemetry metrics.
pub(crate) const MISSING_METRIC: &str = "--";

/// Default capacity of the frametime history ring buffer (60 samples).
pub(crate) const DEFAULT_FRAMETIME_CAPACITY: usize = 60;

/// Reference frametime target for 120 FPS (milliseconds).
const TARGET_120FPS_MS: f32 = 1000.0 / 120.0;
const FAST_WINDOW_MIN_SAMPLES: usize = 8;

/// Reference frametime target for 60 FPS (milliseconds).
pub(crate) const TARGET_60FPS_MS: f32 = 16.67;

/// Reference frametime target for 30 FPS (milliseconds).
pub(crate) const TARGET_30FPS_MS: f32 = 33.33;

/// Maximum upper bound for sparkline auto-scaling so single stalls do not flatten normal frames.
const SPARKLINE_MAX_CEIL_MS: f32 = 100.0;

/// Minimum upper bound for sparkline Y-axis scaling.
const SPARKLINE_MIN_CEIL_MS: f32 = TARGET_30FPS_MS;

#[path = "perf_hud_layout/level.rs"]
mod level;
pub(crate) use level::PerfOverlayLevel;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) use level::{PassiveHudCadence, PASSIVE_HUD_SAMPLE};

impl PerfOverlayLevel {
    pub(crate) fn from_profile_level(level: client::perf_profile::OverlayLevel) -> Self {
        match level {
            client::perf_profile::OverlayLevel::Off => Self::Off,
            client::perf_profile::OverlayLevel::Fps => Self::FpsOnly,
            client::perf_profile::OverlayLevel::HorizontalBar => Self::HorizontalBar,
            client::perf_profile::OverlayLevel::Detailed => Self::DetailVertical,
            client::perf_profile::OverlayLevel::Full => Self::FullVertical,
        }
    }

    pub(crate) const fn label(self, locale: HudLocale) -> &'static str {
        let lang = locale.lang();
        match self {
            Self::Off => const_label!(lang, t!("Off")),
            Self::FpsOnly => const_label!(lang, t!("Level 1 · FPS Only")),
            Self::HorizontalBar => const_label!(lang, t!("Level 2 · Top Bar")),
            Self::DetailVertical => const_label!(lang, t!("Level 3 · Detailed")),
            Self::FullVertical => const_label!(lang, t!("Level 4 · Full")),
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

/// Per-draw presentation only. A plain corner retains normal metric tones.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HudAppearance {
    pub corner: HudCorner,
    pub fps_high_contrast: bool,
}

impl From<HudCorner> for HudAppearance {
    fn from(corner: HudCorner) -> Self {
        Self { corner, fps_high_contrast: false }
    }
}

pub(crate) const FPS_HIGH_CONTRAST_COLOR: Color32 = Color32::from_rgb(0x4A, 0xFF, 0x4A);

/// Explicit locale selector for HUD labels, independent of the active UI language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum HudLocale {
    #[default]
    En,
    ZhCn,
    Es,
    Fr,
    Ru,
}

impl HudLocale {
    pub(crate) const fn from_lang(lang: Lang) -> Self {
        match lang {
            Lang::English => Self::En,
            Lang::SimplifiedChinese => Self::ZhCn,
            Lang::Spanish => Self::Es,
            Lang::French => Self::Fr,
            Lang::Russian => Self::Ru,
        }
    }

    const fn lang(self) -> Lang {
        match self {
            Self::En => Lang::English,
            Self::ZhCn => Lang::SimplifiedChinese,
            Self::Es => Lang::Spanish,
            Self::Fr => Lang::French,
            Self::Ru => Lang::Russian,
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
    FpsHighContrast,
    Warn,
    Accent,
    Muted,
}

impl MetricTone {
    pub(crate) const fn color(self) -> Color32 {
        match self {
            Self::Normal => Color32::from_rgb(232, 238, 245),
            Self::Good => Color32::from_rgb(104, 224, 146),
            Self::FpsHighContrast => FPS_HIGH_CONTRAST_COLOR,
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
    pub guide_ms: f32,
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

// Drop suspend/restart gaps rather than letting a stale frame distort
// the graph while the numeric HUD correctly reports no sample.
fn valid_frametime(ms: f32) -> bool {
    ms.is_finite() && ms > 0.0 && ms <= 10_000.0
}

impl FrametimeRing {
    pub(crate) fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            samples: VecDeque::with_capacity(cap),
            capacity: cap,
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.samples.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.samples.clear();
    }

    /// Appends a finite positive sample up to ten seconds; ignores wake gaps.
    pub(crate) fn push(&mut self, frametime_ms: f32) {
        if !valid_frametime(frametime_ms) {
            return;
        }
        if self.samples.len() == self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(frametime_ms);
    }

    pub(crate) fn latest(&self) -> Option<f32> {
        self.samples.back().copied()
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
        // A sustained fast window needs a usable vertical range, not the
        // 30 FPS floor that flattens 120 FPS jitter. Switch only once there
        // is enough actual history and keep the normal axis on a stall.
        // These guides are interval references, never a refresh-rate claim.
        let fast = self.samples.len() >= FAST_WINDOW_MIN_SAMPLES && peak <= TARGET_120FPS_MS * 1.5;
        let (ceiling_floor, guide_ms) = if fast {
            (TARGET_60FPS_MS, TARGET_120FPS_MS)
        } else {
            (SPARKLINE_MIN_CEIL_MS, TARGET_60FPS_MS)
        };
        SparklineBounds {
            min_ms: 0.0,
            max_ms: (peak * 1.15).clamp(ceiling_floor, SPARKLINE_MAX_CEIL_MS),
            guide_ms,
        }
    }

    /// Maps ring-buffer samples into screen-space points strictly bounded within `plot_rect`.
    #[cfg(test)]
    pub(crate) fn sparkline_points(&self, plot_rect: Rect) -> Vec<Pos2> {
        self.sparkline_points_with_bounds(plot_rect, self.sparkline_bounds())
    }

    fn sparkline_points_with_bounds(&self, plot_rect: Rect, bounds: SparklineBounds) -> Vec<Pos2> {
        if self.samples.is_empty()
            || !plot_rect.is_positive()
            || !plot_rect.min.x.is_finite()
            || !plot_rect.min.y.is_finite()
            || !plot_rect.max.x.is_finite()
            || !plot_rect.max.y.is_finite()
        {
            return Vec::new();
        }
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

/// Battery terminals and online external input are separate instruments.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PackReadout {
    pub terminal_watts: Option<f32>,
    pub ac_input_watts: Option<f32>,
    // A battery-side estimate of system draw is meaningful only with verified AC offline.
    pub system_power_watts: Option<f32>,
    pub temp_tenths_c: Option<i16>,
    /// Some(true): into the pack; Some(false): out of the pack.
    pub charging: Option<bool>,
}

impl PackReadout {
    pub(crate) fn new(mw: Option<u32>, temp_tenths_c: Option<i16>, charging: Option<bool>, ac: Option<bool>) -> Self {
        let terminal_watts = mw.map(|mw| mw as f32 / 1000.0);
        let system_power_watts = if charging == Some(false) && ac == Some(false) { terminal_watts } else { None };
        Self { terminal_watts, ac_input_watts: None, system_power_watts, temp_tenths_c, charging }
    }

    /// A measured input is a proxy for device power only while the pack is at rest.
    /// Do not promote charger power while a battery is charging, discharging or unknown.
    pub(crate) fn with_ac_input(mut self, mw: Option<u32>, at_rest: bool) -> Self {
        self.ac_input_watts = mw.filter(|&v| (50..=250_000).contains(&v)).map(|v| v as f32 / 1000.0);
        if at_rest && self.charging.is_none() {
            self.system_power_watts = self.ac_input_watts;
        }
        self
    }

    pub(crate) fn text(self) -> Option<String> {
        // A bad preferred value cannot mask a separately valid terminal reading.
        let watts = sanitize_non_negative(self.system_power_watts, 250.0)
            .or_else(|| sanitize_non_negative(self.terminal_watts, 250.0));
        let power = watts.map(|w| {
            let flow = match self.charging { Some(true) => "↑", Some(false) => "↓", None => "" };
            format!("{flow}{}", format_watts(Some(w)))
        });
        let temp = self.temp_tenths_c.filter(|v| (-600..=1500).contains(v))
            .map(|v| format!("{:.1}\u{00a0}°C", f32::from(v) / 10.0));
        match (power, temp) {
            (Some(power), Some(temp)) => Some(format!("{power} · {temp}")),
            (power, temp) => power.or(temp),
        }
    }
}

/// Normalize instantaneous Linux power-supply units at the snapshot boundary.
/// POWER_NOW is µW; µV × µA / 1e12 is W. Never present a moving average as live power.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn instant_supply_mw<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Option<u32> {
    const MAX_UW: u64 = 250_000_000;
    // USB PD EPR can report up to 48 V; keep the original pack sanity range.
    let max_uv = if get("TYPE").is_some_and(ExternalInput::is_external) { 50_000_000 } else { 30_000_000 };
    let voltage = get("VOLTAGE_NOW").and_then(|v| v.parse::<u64>().ok())
        .filter(|uv| (1_000_000..=max_uv).contains(uv));
    let current = get("CURRENT_NOW").and_then(|v| v.parse::<i64>().ok())
        .map(i64::unsigned_abs).filter(|ua| *ua <= 30_000_000);
    let vi = voltage.zip(current).map(|(uv, ua)| uv * ua / 1_000_000)
        .filter(|uw| *uw <= MAX_UW);
    let primary = get("POWER_NOW").map(|v| v.parse::<i64>()).transpose().ok()?
        .map(i64::unsigned_abs).unwrap_or(0);
    // Reject unsigned qcom-battmgr wrap/sentinels, even if another field is present.
    if primary > MAX_UW { return None; }
    if primary > 20_000_000 && vi.is_none()
        && (current == Some(0) || get("STATUS").is_some_and(|s| s.eq_ignore_ascii_case("Full"))) {
        return None;
    }
    let uw = if primary == 0 {
        vi?
    } else if primary > 20_000_000 && vi.is_some_and(|uw| primary > uw * 4) {
        // Some qcom gauges report ~72 W at trickle. Do not substitute a
        // below-resolution signal for this rejected primary.
        vi.filter(|uw| *uw >= 50_000)?
    } else { primary };
    if uw != 0 && uw < 50_000 { return None; }
    u32::try_from((uw + 500) / 1000).ok()
}

/// Select one online supply, never sum charger aliases. Equal-rank disagreement is
/// unknown rather than dependent on sysfs iteration order.
#[cfg(any(test, target_os = "linux"))]
#[derive(Default)]
pub(crate) struct ExternalInput {
    best: Option<(u8, Option<u32>)>,
}

#[cfg(any(test, target_os = "linux"))]
impl ExternalInput {
    pub(crate) fn is_external(kind: &str) -> bool {
        ["USB", "USB_PD", "USB_C", "Mains"].iter().any(|k| kind.eq_ignore_ascii_case(k))
    }

    pub(crate) fn observe<'a>(&mut self, get: impl Fn(&str) -> Option<&'a str>) {
        if get("ONLINE") != Some("1") || !get("TYPE").is_some_and(Self::is_external)
            || get("SCOPE").is_some_and(|s| !s.eq_ignore_ascii_case("System") && !s.eq_ignore_ascii_case("Unknown")) {
            return;
        }
        let Some(name) = get("NAME").filter(|s| !s.is_empty()) else { return; };
        let rank = if name.eq_ignore_ascii_case("qcom-battmgr-usb") { 3 }
            else if ["usb", "ac", "mains"].iter().any(|n| name.eq_ignore_ascii_case(n)) { 2 }
            else { 1 };
        let Some(mw) = instant_supply_mw(get).filter(|&v| v >= 50) else { return; };
        match self.best {
            Some((r, _)) if r > rank => {}
            Some((r, prev)) if r == rank && prev != Some(mw) => self.best = Some((r, None)),
            _ => self.best = Some((rank, Some(mw))),
        }
    }

    pub(crate) fn mw(&self) -> Option<u32> { self.best.and_then(|(_, v)| v) }

    pub(crate) fn needs_fields(kind: &str, row: &str) -> bool {
        if !Self::is_external(kind.trim()) { return false; }
        let field = |key: &str| row.lines().find_map(|line| {
            let (k, v) = line.strip_prefix("POWER_SUPPLY_")?.split_once('=')?;
            (k == key).then_some(v.trim())
        });
        match field("ONLINE") {
            None => true,
            Some("1") => matches!(field("POWER_NOW"), None | Some("0"))
                && (field("CURRENT_NOW").is_none() || field("VOLTAGE_NOW").is_none()),
            _ => false,
        }
    }

    /// Fixed attributes only. Recheck ONLINE so unplugging mid-read cannot publish
    /// stale input. This is a replacement sample, never a mix with an earlier row.
    pub(crate) fn fallback_row(name: &str, kind: &str, mut read: impl FnMut(&str) -> Option<String>) -> Option<String> {
        if !Self::is_external(kind) { return None; }
        let mut row = format!("POWER_SUPPLY_NAME={name}\nPOWER_SUPPLY_TYPE={kind}\n");
        let online = read("online")?;
        match online.trim() {
            "0" => { row.push_str("POWER_SUPPLY_ONLINE=0\n"); return Some(row); }
            "1" => {}
            _ => return None,
        }
        for key in ["scope", "voltage_now", "current_now", "power_now"] {
            if let Some(raw) = read(key) {
                let v = raw.trim();
                if v.is_empty() || v.len() > 32 || v.contains(['\r', '\n']) { return None; }
                row.push_str(&format!("POWER_SUPPLY_{}={v}\n", key.to_ascii_uppercase()));
            }
        }
        if read("online")?.trim() != "1" { return None; }
        row.push_str("POWER_SUPPLY_ONLINE=1\n");
        Some(row)
    }
}

/// A measured SGSR switch is independent of generation, requested scaling, and scanout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct UpscaleReadout {
    pub active: Option<bool>,
    pub render: Option<(u32, u32)>,
    pub output: Option<(u32, u32)>,
}

impl UpscaleReadout {
    pub(crate) fn text(self, lang: i18n::Lang, missing: &str) -> String {
        let Some(active) = self.active else { return missing.to_owned() };
        let state = if active { label_for!(lang, t!("On")) } else { label_for!(lang, t!("Off")) };
        if self.render.is_none() && self.output.is_none() { return state.to_owned(); }
        let size = |v: Option<(u32, u32)>| v.map_or_else(|| MISSING_METRIC.to_owned(), |(w,h)| format!("{w}×{h}"));
        format!("{state} · {} → {}", size(self.render), size(self.output))
    }
}

/// Independent physical tachometer, measured GPU and CPU readings, never targets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HudSensorReadout {
    pub(crate) fan_rpm: Option<u32>,
    pub(crate) gpu_clock_hz: Option<u64>,
    /// Minimum/maximum actual clock samples of every observed online CPU
    /// within one hardware worker window (Hz); no offline core or policy target.
    pub(crate) cpu_clock_hz: Option<(u64, u64)>,
}

fn measured_cpu_clock_text(range: Option<(u64, u64)>) -> Option<String> {
    let (min, max) = range?;
    if min < 1_000_000 || max > 10_000_000_000 || min > max
        || min % 1_000 != 0 || max % 1_000 != 0 {
        return None;
    }
    let label = super::steam_ui::qam::performance::gpu_hz_label;
    if min == max { return Some(label(min)); }
    let low = label(min);
    Some(format!("{}–{}", low.strip_suffix(" MHz")?, label(max)))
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
    /// Counter and physical direct-scanout receipt; neither is inferred from FPS or hook presence.
    pub generated_frames: Option<u64>,
    pub upscale: UpscaleReadout,
    pub direct_scanout: Option<bool>,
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
    /// Optional scoped physical readings (empty is not measured zero).
    pub host_sensors: Option<HudSensorReadout>,
    /// Battery charge percentage (`0.0..=100.0`).
    pub battery_percent: Option<f32>,
    /// Measured pack power, direction and temperature from the same refresh.
    pub pack: PackReadout,
    /// Estimated remaining battery time in minutes.
    pub battery_eta_mins: Option<u32>,
    /// Compositor / direct-scanout mode label (e.g. `"Direct Scanout"`, `"Composited"`).
    pub scanout_mode: Option<String>,
}

impl PerfHudSnapshot {
    /// Records a frametime sample into the ring buffer and updates `frametime_ms` when valid.
    #[cfg(test)]
    pub(crate) fn push_frametime(&mut self, ms: f32) {
        if valid_frametime(ms) {
            self.frametime_ms = Some(ms);
            self.frametime_history.push(ms);
        }
    }

    pub(crate) fn sanitized_native_fps(&self) -> Option<f32> {
        sanitize_non_negative(self.native_fps, 9999.0)
    }

    pub(crate) fn sanitized_framegen_fps(&self) -> Option<f32> {
        // A measured zero is not an absent observation (and never a reason
        // to substitute the other rate).
        sanitize_non_negative(self.framegen_output_fps, 9999.0)
    }

    pub(crate) fn sanitized_frametime_ms(&self) -> Option<f32> {
        // The scalar is the current receipt; the ring is historical. A
        // producer that retires only the current observation must not silently
        // turn a previous sample into the current FT.
        self.frametime_ms.filter(|v| valid_frametime(*v))
    }
}

/// A single labeled telemetry segment inside a HUD row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HudSegment {
    pub label: String,
    pub value: String,
    pub tone: MetricTone,
    text_value: bool,
    gameplay_reading: bool,
    value_width_hint: Option<std::borrow::Cow<'static,str>>,
}

impl HudSegment {
    fn new(label: impl Into<String>, value: impl Into<String>, tone: MetricTone) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            tone,
            text_value: false,
            gameplay_reading: false,
            value_width_hint: None,
        }
    }

    fn stable_value_width(mut self, widest_reading: impl Into<std::borrow::Cow<'static,str>>) -> Self {
        self.value_width_hint = Some(widest_reading.into());
        self
    }

    fn gameplay_reading(mut self) -> Self {
        self.gameplay_reading = true;
        self
    }

    fn text_value(mut self) -> Self {
        self.text_value = true;
        self
    }

    #[cfg(test)]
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

    #[cfg(test)]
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
    pub scale: f32,
    pub font_size: f32,
    row_height: f32,
    text_factor: f32,
    bar_plot_below: bool,
    // History exists independently of whether the first side/corner
    // geometry could fit a plot. Only actual admitted samples set this.
    plot_requested:bool,
}

fn sanitize_non_negative(value: Option<f32>, max_allowed: f32) -> Option<f32> {
    value.filter(|v| v.is_finite() && *v >= 0.0 && *v <= max_allowed)
}

fn sanitize_temp_c(value: Option<f32>) -> Option<f32> {
    value.filter(|v| v.is_finite() && (-50.0..=200.0).contains(v))
}

pub(crate) fn format_fps(fps: Option<f32>) -> String {
    match sanitize_non_negative(fps, 9999.0) {
        // The layer reports milliframes per second. A slow positive sample
        // must remain distinguishable from a measured stop and a missing rate.
        Some(v) if v > 0.0 && v < 0.001 => "<0.001".into(),
        Some(v) if v > 0.0 && v < 1.0 => {
            // Keep the producer's milliframe precision. A computed sub-FPS
            // float must not turn into a wide, effectively unpaintable cell.
            let milli = (v * 1000.0).round().clamp(1.0, 999.0) as u32;
            format!("0.{milli:03}").trim_end_matches('0').to_owned()
        }
        Some(v) => format!("{}", v.round() as u32),
        None => MISSING_METRIC.to_string(),
    }
}

pub(crate) fn format_frametime_ms(ms: Option<f32>) -> String {
    match ms.filter(|v| valid_frametime(*v)) {
        Some(v) => format!("{} ms",format_positive_interval(v)),
        None => MISSING_METRIC.to_string(),
    }
}

// A positive observation below the display precision is not a zero frame
// interval. Reject actual zero at the same original validity boundary.
fn format_positive_interval(ms:f32)->String {
    if ms<0.1 {"<0.1".into()}else{format!("{ms:.1}")}
}

pub(crate) fn format_percent(pct: Option<f32>) -> String {
    match sanitize_non_negative(pct, 100.0) {
        Some(v) => format!("{}%", v.round() as u32),
        None => MISSING_METRIC.to_string(),
    }
}

pub(super) const ODIN_HOST_TEMP_MIN_C: i32 = 1;
pub(super) const ODIN_HOST_TEMP_MAX_C: i32 = 150;

// The display filter is independent of the Linux/ARM64 telemetry collector.
impl super::system::SystemStatus {
    /// CPU/GPU fields are from typed Odin host sensors, not battery values.
    /// Never turn missing/invalid input into zero; the raw collector rejects
    /// the same zero sentinel and out-of-range values before normalizing mC.
    pub(crate) fn valid_hud_host_temperature(value: Option<f32>) -> Option<f32> {
        value.filter(|v| (ODIN_HOST_TEMP_MIN_C as f32..=ODIN_HOST_TEMP_MAX_C as f32).contains(v))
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
        Some(v) => format!("{v:.1}\u{00a0}W"),
        None => MISSING_METRIC.to_string(),
    }
}

pub(crate) fn format_eta(mins: Option<u32>, locale: HudLocale) -> String {
    let Some(total_mins) = mins else {
        return MISSING_METRIC.to_string();
    };
    let hours = total_mins / 60;
    let rem = total_mins % 60;
    let lang = locale.lang();
    if hours == 0 {
        label_for!(lang, t!("{mins}m|hud eta")).replace("{mins}", &rem.to_string())
    } else {
        // Inputs are decimal numbers: neither replacement can introduce another token.
        label_for!(lang, t!("{hours}h{mins}m|hud eta"))
            .replace("{hours}", &hours.to_string())
            .replace("{mins}", &format!("{rem:02}"))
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
    let lang = locale.lang();
    Labels {
        native_fps: const_label!(lang, t!("Native FPS|hud")),
        framegen_fps: const_label!(lang, t!("FrameGen Out|hud")),
        frametime: const_label!(lang, t!("FT|hud")),
        ft_range: const_label!(lang, t!("FT Range|hud")),
        cpu: "CPU",
        gpu: "GPU",
        ram: "RAM",
        vram: "VRAM",
        battery: const_label!(lang, t!("BAT|hud")),
        scanout: const_label!(lang, t!("Scanout|hud")),
    }
}

fn format_proc_metric(percent: Option<f32>, temp_c: Option<f32>) -> String {
    format!("{} {}", format_percent(percent), format_temp_c(temp_c))
}

/// A live projection is indivisible: never pair the current ETA with the
/// snapshot's older direction, percentage or terminal measurement.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct HudBatteryValues {
    pub(crate) percent: Option<f32>,
    pub(crate) pack: PackReadout,
    pub(crate) eta_mins: Option<u32>,
    pub(crate) eta_charging: Option<bool>,
}

impl HudBatteryValues {
    fn from_snapshot(snapshot: &PerfHudSnapshot, pack: PackReadout) -> Self {
        Self { percent: snapshot.battery_percent, pack, eta_mins: snapshot.battery_eta_mins, eta_charging: None }
    }

    fn format_compact(self) -> String {
        let metrics = self.pack.text().unwrap_or_else(|| MISSING_METRIC.to_owned());
        format!("{} {metrics}", format_percent(self.percent))
    }

    fn format_full(self, locale: HudLocale) -> String {
        let flow = match self.eta_charging {
            Some(true) => "↑", Some(false) => "↓", None => "",
        };
        format!("{} ({flow}{})", self.format_compact(), format_eta(self.eta_mins, locale))
    }
}

// Both actual power-flow glyphs are accounted for in the invisible floor.
// This is the admitted power/pack-temperature display envelope, not a
// sampled value or a placeholder printed after withdrawal of a reading.
const BATTERY_VALUE_FLOOR:&str="100% ↑↓250.0\u{00a0}W · 150.0\u{00a0}°C";

fn battery_segment(battery: HudBatteryValues, locale: HudLocale, label: &str, full: bool) -> HudSegment {
    let tone = battery_tone(battery.percent);
    let segment = if full{
        // Measurements above this ordinary ETA floor still win at actual
        // glyph width. Localized hour/minute tokens use the real format.
        let eta=format_eta(Some(battery.eta_mins.unwrap_or(0).max(99*60+59)),locale);
        HudSegment::new(label,battery.format_full(locale),tone)
            .stable_value_width(format!("{BATTERY_VALUE_FLOOR} (↑{eta})"))
    }else{
        HudSegment::new(label,battery.format_compact(),tone)
            .stable_value_width(BATTERY_VALUE_FLOOR)
    };
    segment.gameplay_reading()
}

fn hud_safe_viewport(viewport: Rect, margin: f32) -> Rect {
    let mx = margin.min((viewport.width() - 1.0).max(0.0) * 0.5);
    let my = margin.min((viewport.height() - 1.0).max(0.0) * 0.5);
    viewport.shrink2(vec2(mx, my))
}

fn anchor_corner_rect(viewport: Rect, size: egui::Vec2, margin: f32, corner: HudCorner) -> Rect {
    let safe = hud_safe_viewport(viewport, margin);
    let mx = safe.left() - viewport.left();
    let my = safe.top() - viewport.top();
    let w = size.x.min(viewport.width() - 2.0 * mx);
    let h = size.y.min(viewport.height() - 2.0 * my);
    let x = match corner {
        HudCorner::TopLeft | HudCorner::BottomLeft => viewport.left() + mx,
        HudCorner::TopRight | HudCorner::BottomRight => viewport.right() - mx - w,
    };
    let y = match corner {
        HudCorner::TopLeft | HudCorner::TopRight => viewport.top() + my,
        HudCorner::BottomLeft | HudCorner::BottomRight => viewport.bottom() - my - h,
    };
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}

fn inset_hud_panel(panel: Rect, padding: egui::Vec2) -> Rect {
    panel.shrink2(vec2(
        padding.x.min(panel.width() * 0.25).min((panel.width() - 1.0).max(0.0) * 0.5),
        padding.y.min(panel.height() * 0.25).min((panel.height() - 1.0).max(0.0) * 0.5),
    ))
}

fn vertical_sparkline(content: Rect, rows: usize, scale: f32, text_factor: f32, target_height: f32) -> Option<Rect> {
    let text_height = rows as f32 * (22.0 * scale * text_factor).round();
    let graph_height = (content.height() - text_height - (6.0 * scale).round()).min(target_height);
    (content.width() >= 24.0 && graph_height >= 8.0).then(|| {
        Rect::from_min_max(pos2(content.left(), content.bottom() - graph_height), content.max)
    })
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
    layout_with_pack(level, snapshot, snapshot.pack, viewport, corner, locale,
        HudRates::from_snapshot(snapshot, None), None)
}

fn layout_with_pack(
    level: PerfOverlayLevel,
    snapshot: &PerfHudSnapshot,
    pack: PackReadout,
    viewport: Rect,
    appearance: impl Into<HudAppearance>,
    locale: HudLocale,
    rates: HudRates,
    window_interval_ms: Option<f32>,
) -> Option<PerfHudLayout> {
    let scale = (viewport.height() / 1080.0).clamp(0.65, 2.0);
    layout_with_pack_at_scale(level, snapshot, pack, viewport, appearance, locale, rates, window_interval_ms, scale)
}

fn layout_with_pack_at_scale(
    level: PerfOverlayLevel,
    snapshot: &PerfHudSnapshot,
    pack: PackReadout,
    viewport: Rect,
    appearance: impl Into<HudAppearance>,
    locale: HudLocale,
    rates: HudRates,
    window_interval_ms: Option<f32>,
    scale: f32,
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

    let HudAppearance { corner, fps_high_contrast } = appearance.into();
    let l = labels_for(locale);
    let battery = rates.live_battery.unwrap_or_else(|| HudBatteryValues::from_snapshot(snapshot, pack));
    let margin = (14.0 * scale).round().min(viewport.width().min(viewport.height()) * 0.25);
    let pad_x = (12.0 * scale).round();
    let pad_y = (8.0 * scale).round();
    let font_size = (13.5 * scale).round();
    let row_h = (22.0 * scale).round();

    let native_fps = sanitize_non_negative(rates.native_fps, 9999.0);
    let framegen_fps = sanitize_non_negative(rates.framegen_output_fps, 9999.0);
    // The native layer and waiting/revoked hook scopes can have no admitted
    // intervals. Do not reserve a blank graph at the expense of real units.
    let has_frametime_history = !snapshot.frametime_history.is_empty();

    // Color only an actual native L1 reading. Generated, missing and other
    // levels retain their own tones, including when an obstructed HUD reflows.
    let tone = if fps_high_contrast && level == PerfOverlayLevel::FpsOnly && native_fps.is_some() {
        MetricTone::FpsHighContrast
    } else {
        fps_tone(native_fps)
    };
    let native_seg = HudSegment::new(l.native_fps, format_fps(native_fps), tone)
        .stable_value_width("<0.001").gameplay_reading();
    let framegen_seg = framegen_fps.map(|fg| {
        // Ordinary output can be counted before a producer observes any
        // generated frames. Keep the measured value but make no FG claim.
        let label = if rates.generated_frames.is_some_and(|n| n > 0) {
            l.framegen_fps
        } else {
            label_for!(locale.lang(), t!("Output FPS"))
        };
        let value = format_fps(Some(fg));
        // Some generated-output translations do not include a rate unit.
        if label.contains("FPS") {
            HudSegment::new(label, value, MetricTone::Accent).stable_value_width("<0.001")
        } else {
            HudSegment::new(label, format!("{value} FPS"), MetricTone::Accent)
                .stable_value_width("<0.001 FPS")
        }
    });
    // L1 never paints intervals or host metrics. Build these only on the
    // levels that consume them, including when every sensor is missing.
    let ft_seg = || {
        let frametime_ms = snapshot.sanitized_frametime_ms();
        let estimated = frametime_ms.is_none() && window_interval_ms.is_some();
        let display = format_frametime_ms(frametime_ms.or(window_interval_ms));
        HudSegment::new(
            l.frametime,
            if estimated { format!("≈{display}") } else { display },
            if estimated || frametime_ms.is_some() { MetricTone::Normal } else { MetricTone::Muted },
        )
        .stable_value_width("≈10000.0 ms").gameplay_reading()
    };
    let processor = |label, percent, temp| {
        let temp = super::system::SystemStatus::valid_hud_host_temperature(temp);
        HudSegment::new(label, format_proc_metric(percent, temp), temp_tone(temp))
            .stable_value_width("100% 150°C").gameplay_reading()
    };
    let cpu_seg = || processor(l.cpu, rates.cpu_percent, snapshot.cpu_temp_c);
    let gpu_seg = || processor(l.gpu, rates.gpu_percent, snapshot.gpu_temp_c);
    let sensor_row = || rates.host_sensors.map(|sensors| {
        let fan = sensors.fan_rpm;
        let gpu_clock = sensors.gpu_clock_hz;
        let fan = HudSegment::new(
            label_for!(locale.lang(), t!("Fan speed")),
            fan.map_or_else(|| MISSING_METRIC.to_owned(), |rpm| format!("{rpm} RPM")),
            if fan.is_some() { MetricTone::Normal } else { MetricTone::Muted },
        ).stable_value_width("100000 RPM");
        let clock = HudSegment::new(
            label_for!(locale.lang(), t!("Measured GPU frequency")),
            gpu_clock.map_or_else(|| MISSING_METRIC.to_owned(),
                super::steam_ui::qam::performance::gpu_hz_label),
            if gpu_clock.is_some() { MetricTone::Normal } else { MetricTone::Muted },
        ).stable_value_width("9999.999999 MHz");
        HudRow::pair(fan, clock)
    });

    let cpu_clock_row = || rates.host_sensors.map(|sensors| {
        let value = measured_cpu_clock_text(sensors.cpu_clock_hz);
        let tone = if value.is_some() { MetricTone::Normal } else { MetricTone::Muted };
        HudRow::single(HudSegment::new(
            label_for!(locale.lang(), t!("Measured CPU frequency")),
            value.unwrap_or_else(|| MISSING_METRIC.to_owned()),
            tone,
        ).stable_value_width("9999.999–9999.999 MHz"))
    });

    let counter = || HudSegment::new(label_for!(locale.lang(), t!("Generated frames")),
        rates.generated_frames.map_or_else(|| MISSING_METRIC.to_owned(), |v| v.to_string()),
        if rates.generated_frames.is_some() { MetricTone::Normal } else { MetricTone::Muted })
        .stable_value_width("18446744073709551615");
    let upscale = || HudSegment::new("SGSR", rates.upscale.text(locale.lang(), MISSING_METRIC),
        if rates.upscale.active.is_some() { MetricTone::Normal } else { MetricTone::Muted });
    let scanout = || HudSegment::new(label_for!(locale.lang(), t!("Direct scanout")),
        match rates.direct_scanout { Some(true) => label_for!(locale.lang(), t!("Yes")),
            Some(false) => label_for!(locale.lang(), t!("No")), None => MISSING_METRIC }.to_owned(),
        if rates.direct_scanout.is_some() { MetricTone::Normal } else { MetricTone::Muted });
    let (rows, panel_rect, content_rect, sparkline_rect) = match level {
        PerfOverlayLevel::Off => return None,
        PerfOverlayLevel::FpsOnly => {
            let mut segs = Vec::with_capacity(3);
            segs.push(native_seg);
            if let Some(fg) = framegen_seg { segs.push(fg); }
            // Keep the native-only pill unchanged. When a layer or a plane
            // is measured, show the independent panel state, never infer it.
            if framegen_fps.is_some() || rates.direct_scanout.is_some() {
                segs.push(scanout());
            }
            let width = (match segs.len() { 1 => 142.0, 2 => 288.0, _ => 420.0 } * scale).round();
            let height = (row_h + 2.0 * pad_y).round();
            let panel = anchor_corner_rect(viewport, vec2(width, height), margin, corner);
            let content = inset_hud_panel(panel, vec2(pad_x, pad_y));
            (vec![HudRow { segments: segs }], panel, content, None)
        }
        PerfOverlayLevel::HorizontalBar => {
            let mut segs = Vec::with_capacity(7);
            segs.push(native_seg);
            if let Some(fg) = framegen_seg {
                segs.push(fg);
            }
            if framegen_fps.is_some() || rates.direct_scanout.is_some() {
                segs.push(scanout());
            }
            segs.push(ft_seg());
            segs.push(cpu_seg());
            segs.push(gpu_seg());
            segs.push(battery_segment(battery,locale,l.battery,false));

            let panel = anchor_corner_rect(viewport, vec2(viewport.width(), (36.0 * scale).round()),
                margin, HudCorner::TopLeft);
            let content = inset_hud_panel(panel, vec2(pad_x, (pad_y * 0.65).round()));

            let spark_w = (128.0 * scale).min((content.width() * 0.22).max(0.0));
            let spark_rect = if has_frametime_history && spark_w >= 32.0 && content.height() >= 8.0 {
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
            let mut rows = Vec::with_capacity(8);
            rows.push(HudRow::pair(native_seg, ft_seg()));
            rows.push(HudRow::single(framegen_seg.unwrap_or_else(|| HudSegment::new(
                label_for!(locale.lang(), t!("Output FPS")), MISSING_METRIC.to_owned(), MetricTone::Muted))));
            rows.push(HudRow::single(scanout()));
            rows.push(HudRow::single(counter()));
            rows.push(HudRow::single(upscale()));
            rows.push(HudRow::single(cpu_seg()));
            rows.push(HudRow::single(gpu_seg()));
            rows.extend(cpu_clock_row());
            rows.extend(sensor_row());
            rows.push(HudRow::single(battery_segment(battery,locale,l.battery,true)));

            let spark_h = if has_frametime_history { (38.0 * scale).round() } else { 0.0 };
            let spark_gap = if has_frametime_history { (6.0 * scale).round() } else { 0.0 };
            let width = (296.0 * scale).round();
            let height = (2.0 * pad_y + rows.len() as f32 * row_h + spark_gap + spark_h).round();
            let panel = anchor_corner_rect(viewport, vec2(width, height), margin, corner);
            let content = inset_hud_panel(panel, vec2(pad_x, pad_y));
            let spark_rect = vertical_sparkline(content, rows.len(), scale, 1.0, spark_h);
            (rows, panel, content, spark_rect)
        }
        PerfOverlayLevel::FullVertical => {
            let mut rows = Vec::with_capacity(12);
            rows.push(HudRow::pair(native_seg, ft_seg()));
            rows.push(HudRow::single(framegen_seg.unwrap_or_else(|| HudSegment::new(
                label_for!(locale.lang(), t!("Output FPS")), MISSING_METRIC.to_owned(), MetricTone::Muted))));
            rows.push(HudRow::single(scanout()));
            rows.push(HudRow::single(counter()));
            rows.push(HudRow::single(upscale()));
            let ft_summary = match snapshot.frametime_history.stats() {
                Some(st) => format!("{}/{}/{} ms",format_positive_interval(st.min_ms),
                    format_positive_interval(st.avg_ms),format_positive_interval(st.max_ms)),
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
            ).stable_value_width("10000.0/10000.0/10000.0 ms")));
            rows.push(HudRow::single(cpu_seg()));
            rows.push(HudRow::single(gpu_seg()));
            rows.extend(cpu_clock_row());
            rows.extend(sensor_row());
            rows.push(HudRow::single(HudSegment::new(
                l.ram,
                format_memory_mib(rates.ram_mib.0, rates.ram_mib.1),
                if rates.ram_mib.0.is_some() { MetricTone::Normal } else { MetricTone::Muted },
            )));
            rows.push(HudRow::single(HudSegment::new(
                l.vram,
                format_memory_mib(snapshot.vram_used_mib, snapshot.vram_total_mib),
                if snapshot.vram_used_mib.is_some() { MetricTone::Normal } else { MetricTone::Muted },
            )));
            rows.push(HudRow::single(battery_segment(battery,locale,l.battery,true)));
            let scanout_val = format_scanout_mode(snapshot.scanout_mode.as_deref());
            let scanout_tone = if scanout_val == MISSING_METRIC {
                MetricTone::Muted
            } else {
                MetricTone::Accent
            };
            rows.push(HudRow::single(HudSegment::new(l.scanout, scanout_val, scanout_tone).text_value()));

            let spark_h = if has_frametime_history { (44.0 * scale).round() } else { 0.0 };
            let spark_gap = if has_frametime_history { (6.0 * scale).round() } else { 0.0 };
            let width = (336.0 * scale).round();
            let height = (2.0 * pad_y + rows.len() as f32 * row_h + spark_gap + spark_h).round();
            let panel = anchor_corner_rect(viewport, vec2(width, height), margin, corner);
            let content = inset_hud_panel(panel, vec2(pad_x, pad_y));
            let spark_rect = vertical_sparkline(content, rows.len(), scale, 1.0, spark_h);
            (rows, panel, content, spark_rect)
        }
    };

    let row_height = row_h.min(content_rect.height() / rows.len() as f32);
    Some(PerfHudLayout {
        level,
        panel_rect,
        content_rect,
        sparkline_rect,
        rows,
        scale,
        font_size: font_size * (row_height / row_h),
        row_height,
        text_factor: 1.0,
        bar_plot_below: false,
        plot_requested:level>=PerfOverlayLevel::HorizontalBar&&has_frametime_history,
    })
}

/// Published only by a visible QAM after verifying the producer launch key.
#[derive(Clone, Copy)]
pub(super) struct HudObservation {
    pub launch: (model::AppId, u64),
    pub native_mfps: Option<u32>,
    pub output_mfps: Option<u32>,
    pub generated: Option<u64>,
    pub direct: Option<bool>,
    pub upscale: UpscaleReadout,
}

pub(super) type StampedHud = ((egui::ViewportId, u64, u64), Option<HudObservation>);

pub(super) fn hud_paint_stamp(ctx: &egui::Context) -> (egui::ViewportId, u64, u64) {
    (ctx.viewport_id(), ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr())
}

// Carry extra fields without conflating the standalone sampler with a QAM receipt.
// Only the standalone paint scope can consume this viewport/frame's staged layer data.
pub(super) fn stage_standalone_observation(ctx: &egui::Context, sample: Option<HudObservation>) {
    let stamp = hud_paint_stamp(ctx);
    ctx.data_mut(|d| d.insert_temp(Id::unique("w35-standalone-layer"), (stamp, sample)));
}

pub(super) fn paint_with_staged_observation<R>(ctx: &egui::Context, paint: impl FnOnce() -> R) -> R {
    let stamp = hud_paint_stamp(ctx);
    let active = Id::unique("w35-standalone-paint");
    ctx.data_mut(|d| {
        let staged = Id::unique("w35-standalone-layer");
        let receipt = d.get_temp::<StampedHud>(staged).filter(|(s, _)| *s == stamp).and_then(|(_, v)| v);
        d.remove::<StampedHud>(staged);
        d.insert_temp(active, (stamp, receipt));
    });
    let result = paint();
    ctx.data_mut(|d| d.remove::<StampedHud>(active));
    result
}

pub(super) fn publish_hud_observation(ctx: &egui::Context, sample: Option<HudObservation>) {
    let stamp = hud_paint_stamp(ctx);
    ctx.data_mut(|d| d.insert_temp(Id::unique("w22-scoped-hud"), (stamp, sample)));
}

fn visible_hud_observation(ctx: &egui::Context, active_app: model::AppId) -> Option<HudObservation> {
    let stamp = hud_paint_stamp(ctx);
    let (written, value) = ctx.data(|d| d.get_temp::<StampedHud>(Id::unique("w35-standalone-paint"))
        .or_else(|| d.get_temp::<StampedHud>(Id::unique("w22-scoped-hud"))))?;
    let value = value?;
    // The standalone overlay caller has no launch revision. Never reuse a
    // previous frame's QAM evidence, even when the AppId happens to match.
    (written == stamp && value.launch.0 != 0 && value.launch.1 != 0 && value.launch.0 == active_app)
        .then_some(value)
}

// The passive native layer paints system notices later on its actual root
// UI painter. Scope the HUD to that same paint list so those later notices
// are above it, while the existing Foreground critical banner remains above
// both. Launcher and hook consumers retain their existing foreground layer.
#[derive(Clone, Copy)]
struct NativePassiveHudPaint {
    stamp: (egui::ViewportId, u64, u64),
    layer: LayerId,
    clip: Rect,
    reserved: [Option<Rect>; 2],
}

pub(super) fn with_native_passive_hud_paint<R>(
    ui: &egui::Ui, critical: Option<Rect>, level_hud: Option<Rect>, paint: impl FnOnce() -> R,
) -> R {
    let ctx = ui.ctx();
    let key = Id::unique("w52-native-passive-hud-paint");
    let scope = NativePassiveHudPaint {
        stamp: hud_paint_stamp(ctx),
        layer: ui.painter().layer_id(),
        clip: ui.clip_rect(),
        reserved: [critical, level_hud],
    };
    let previous = ctx.data_mut(|d| {
        let previous = d.get_temp::<NativePassiveHudPaint>(key);
        d.insert_temp(key, scope);
        previous
    });
    struct Restore<'a> {
        ctx: &'a egui::Context,
        key: Id,
        previous: Option<NativePassiveHudPaint>,
    }
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            self.ctx.data_mut(|d| {
                if let Some(previous) = self.previous {
                    d.insert_temp(self.key, previous);
                } else {
                    d.remove::<NativePassiveHudPaint>(self.key);
                }
            });
        }
    }
    let _restore = Restore { ctx, key, previous };
    paint()
}

fn native_passive_hud_paint(ctx: &egui::Context) -> Option<NativePassiveHudPaint> {
    let stamp = hud_paint_stamp(ctx);
    ctx.data(|d| d.get_temp::<NativePassiveHudPaint>(Id::unique("w52-native-passive-hud-paint")))
        .filter(|scope| scope.stamp == stamp)
}

// Move the entire measured panel, its text and graph together, without
// changing scaling/readings. The caller decides what to do if there is no
// clear placement: native notices paint above the HUD, but an interactive
// drawer must never be covered by a foreground HUD.
fn place_hud_away_from(
    layout: &mut PerfHudLayout, viewport: Rect, occupied: [Option<Rect>; 2],
) -> bool {
    let blocked = hud_exclusions(viewport, layout.scale, occupied);
    let clear = |panel: Rect| blocked.iter().flatten()
        .all(|r| !panel.intersect(*r).is_positive());
    let panel = layout.panel_rect;
    if clear(panel) { return true; }
    let size = panel.size();
    // Preserve the original safe inset when moving for a same-pass notice.
    // Otherwise clamping to the raw viewport can put text against a bezel.
    let margin = (14.0 * layout.scale).round().min(viewport.width().min(viewport.height()) * 0.25);
    let safe = hud_safe_viewport(viewport, margin);
    let mut xs = [panel.left(); 5];
    let mut ys = [panel.top(); 5];
    for (i, rect) in blocked.iter().enumerate() {
        if let Some(rect) = rect {
            xs[2 * i + 1] = rect.left() - size.x;
            xs[2 * i + 2] = rect.right();
            ys[2 * i + 1] = rect.top() - size.y;
            ys[2 * i + 2] = rect.bottom();
        }
    }
    let mut best: Option<(f32, egui::Vec2)> = None;
    for x in xs {
        for y in ys {
            let min = pos2(
                x.clamp(safe.left(), (safe.right() - size.x).max(safe.left())),
                y.clamp(safe.top(), (safe.bottom() - size.y).max(safe.top())),
            );
            let delta = min - panel.min;
            let candidate = panel.translate(delta);
            let distance = delta.length_sq();
            if safe.expand(0.001).contains_rect(candidate) && clear(candidate)
                && best.is_none_or(|(old, _)| distance < old)
            {
                best = Some((distance, delta));
            }
        }
    }
    let Some((_, delta)) = best else { return false; };
    layout.panel_rect = panel.translate(delta);
    layout.content_rect = layout.content_rect.translate(delta);
    layout.sparkline_rect = layout.sparkline_rect.map(|r| r.translate(delta));
    true
}

fn hud_exclusions(viewport: Rect, scale: f32, occupied: [Option<Rect>; 2]) -> [Option<Rect>; 2] {
    let gap = (8.0 * scale).round();
    occupied.map(|rect| rect
        .filter(|r| r.is_finite() && r.is_positive())
        .map(|r| r.intersect(viewport))
        .filter(|r| r.is_positive())
        .map(|r| r.expand(gap)))
}

/// Maximal safe rectangles. The four strips deliberately overlap: a good
/// aperture can span a blocker without fitting a disjoint corner partition.
/// Two painted bounds produce at most sixteen rectangles before pruning.
fn hud_free_apertures(safe: Rect, blocked: [Option<Rect>; 2]) -> Vec<Rect> {
    let mut apertures = vec![safe];
    for blocker in blocked.into_iter().flatten() {
        let mut next = Vec::new();
        for rect in apertures {
            let overlap = rect.intersect(blocker);
            let strips = if overlap.is_positive() {
                [
                    Rect::from_min_max(rect.min, pos2(overlap.left(), rect.bottom())),
                    Rect::from_min_max(pos2(overlap.right(), rect.top()), rect.max),
                    Rect::from_min_max(rect.min, pos2(rect.right(), overlap.top())),
                    Rect::from_min_max(pos2(rect.left(), overlap.bottom()), rect.max),
                ]
            } else {
                [rect, Rect::NOTHING, Rect::NOTHING, Rect::NOTHING]
            };
            for strip in strips.into_iter().filter(|r| r.is_positive()) {
                if !next.iter().any(|r: &Rect| r.contains_rect(strip)) {
                    next.retain(|r: &Rect| !strip.contains_rect(*r));
                    next.push(strip);
                }
            }
        }
        apertures = next;
    }
    apertures
}

fn aperture_readings(ctx: &egui::Context, layout: &PerfHudLayout) -> (usize, usize) {
    let clip = hud_text_rect(layout);
    let ppp = ctx.pixels_per_point();
    let guard = hud_raster_guard(ppp);
    let height_per_row = clip.height() / layout.rows.len().max(1) as f32;
    let bar = layout.level == PerfOverlayLevel::HorizontalBar;
    let row_height = if bar { height_per_row } else { layout.row_height.min(height_per_row) };
    let room = vec2(clip.width() - 2.0_f32.max(2.0 * guard), row_height - 2.0 * guard);
    let preferred = layout.font_size.min((0.8 * row_height).floor());
    if preferred < 5.0 || room.x <= 0.0 || room.y <= 0.0 { return (0, 0); }

    let scale = layout.scale;
    let px = 1.0 / ppp.max(0.25);
    ctx.fonts_mut(|fonts| {
        let mut core = 0;
        let mut total = 0;
        for row in &layout.rows {
            let mut measure_row = |size: f32| {
                let mut height = 0.0_f32;
                let font = FontId::monospace(size);
                let ratio = size / preferred;
                let label_gap = ((4.0 * scale).round() * ratio).max(px);
                let group_gap = (((if bar { 14.0 } else { 10.0 }) * scale).round() * ratio).max(px);
                let mut measure = |text: &str, color| {
                    let bounds = hud_galley_bounds(&fonts.layout_no_wrap(text.to_owned(), font.clone(), color));
                    height = height.max(bounds.height());
                    bounds.width()
                };
                let sep = if bar { measure("|", HUD_SEPARATOR_COLOR) } else { 0.0 };
                let mut width = row.segments.len().saturating_sub(1) as f32 * (group_gap + sep);
                for seg in &row.segments {
                    if !seg.label.is_empty() { width += measure(&seg.label, HUD_LABEL_COLOR) + label_gap; }
                    width += measure(&seg.value, seg.tone.color());
                }
                vec2(width, height)
            };
            let size = hud_fit_row_font(preferred, ppp, room, &mut measure_row);
            let ink = measure_row(size);
            if ink.x <= room.x && ink.y <= room.y {
                core += row.segments.iter().filter(|seg| seg.gameplay_reading).count();
                total += row.segments.len();
            }
        }
        (core, total)
    })
}

fn hud_anchor_point(panel: Rect, corner: HudCorner) -> Pos2 {
    match corner {
        HudCorner::TopLeft => panel.left_top(),
        HudCorner::TopRight => panel.right_top(),
        HudCorner::BottomLeft => panel.left_bottom(),
        HudCorner::BottomRight => panel.right_bottom(),
    }
}

fn reflow_hud_in_free_aperture(
    ctx: &egui::Context,
    viewport: Rect,
    menu: [Option<Rect>; 2],
    normal: &PerfHudLayout,
    text_factor: f32,
    corner: HudCorner,
    mut measured_at: impl FnMut(Rect, f32) -> Option<PerfHudLayout>,
) -> Option<PerfHudLayout> {
    let margin = (14.0 * normal.scale).round().min(viewport.width().min(viewport.height()) * 0.25);
    let safe = hud_safe_viewport(viewport, margin);
    let blocked = hud_exclusions(viewport, normal.scale, menu);
    let mut best: Option<((usize, usize, bool), f32, PerfHudLayout)> = None;
    // Reflow can resize the card. Comparing min points rewards a narrower
    // card that moved away from the configured right/bottom edge. Preserve
    // reading quality first, then compare the edges we actually anchor to.
    let anchor = if normal.level == PerfOverlayLevel::HorizontalBar {
        HudCorner::TopLeft
    } else {
        corner
    };
    let desired = hud_anchor_point(normal.panel_rect, anchor);
    for aperture in hud_free_apertures(safe, blocked) {
        // The layout helpers already apply the HUD inset. Restore that
        // breathing space to their measuring viewport without changing scale.
        let budget = aperture.expand(margin);
        let Some(mut candidate) = measured_at(budget, normal.scale) else { continue; };
        apply_hud_text_factor(&mut candidate, budget, corner, text_factor);
        reflow_hud_rows(ctx, &mut candidate, budget, corner);
        if !fit_short_hud_rows(ctx, &mut candidate)
            || !aperture.expand(0.001).contains_rect(candidate.panel_rect)
            || !safe.expand(0.001).contains_rect(candidate.panel_rect)
            || blocked.iter().flatten().any(|r| candidate.panel_rect.intersect(*r).is_positive())
        {
            continue;
        }

        let (core, total) = aperture_readings(ctx, &candidate);
        if core == 0 { continue; }
        let quality = (core, total, candidate.sparkline_rect.is_some());
        let distance = (hud_anchor_point(candidate.panel_rect, anchor) - desired).length_sq();
        if best.as_ref().is_none_or(|(score, old, _)| quality > *score || (quality == *score && distance < *old)) {
            best = Some((quality, distance, candidate));
        }
    }
    best.map(|(_, _, layout)| layout)
}

/// Paints the Performance Overlay HUD without registering an egui input surface.
pub(crate) fn paint_perf_hud(
    ctx: &egui::Context,
    level: PerfOverlayLevel,
    snapshot: &PerfHudSnapshot,
    corner: HudCorner,
    locale: HudLocale,
) -> Option<PerfHudLayout> {
    if !level.is_visible() { return None; }
    let observed = visible_hud_observation(ctx, client::pads::active_game_app_id());
    paint_perf_hud_with_observation(ctx, level, snapshot, corner, locale, observed, false)
}

/// Managed overlay evidence is standalone, scoped to the exact game launch
/// and current paint. Never consume even a same-frame QAM receipt here.
pub(crate) fn paint_perf_hud_for_managed_game(
    ctx: &egui::Context, level: PerfOverlayLevel, snapshot: &PerfHudSnapshot,
    appearance: impl Into<HudAppearance>, launch: (model::AppId, u64),
) -> Option<PerfHudLayout> {
    paint_perf_hud_for_managed_game_avoiding_menu(ctx, level, snapshot, appearance, launch, [None; 2])
}

/// The hook paints its current menu first. Its exact occupied bounds are
/// optional, absolute egui points in this pass; never retain them by title or
/// infer them from render-resolution telemetry.
pub(crate) fn paint_perf_hud_for_managed_game_avoiding_menu(
    ctx: &egui::Context, level: PerfOverlayLevel, snapshot: &PerfHudSnapshot,
    appearance: impl Into<HudAppearance>, launch: (model::AppId, u64), menu: [Option<Rect>; 2],
) -> Option<PerfHudLayout> {
    if !level.is_visible() { return None; }
    let observed = managed_standalone_observation(ctx, launch);
    let managed = launch.0 != 0 && launch.1 != 0;
    paint_perf_hud_with_observation_and_menu(
        ctx, level, snapshot, appearance, HudLocale::current(), observed, managed, menu,
    )
}

fn managed_standalone_observation(
    ctx: &egui::Context, launch: (model::AppId, u64),
) -> Option<HudObservation> {
    let stamp = hud_paint_stamp(ctx);
    let (written, observed) = ctx.data(|d| d.get_temp::<StampedHud>(Id::unique("w35-standalone-paint")))?;
    let observed = observed?;
    (written == stamp && launch.0 != 0 && launch.1 != 0 && observed.launch == launch).then_some(observed)
}

/// Independent scoped frame rates, processor load and RAM. Frame history and
/// long text remain borrowed from the original measured snapshot.
#[derive(Clone, Copy)]
struct HudRates {
    live_battery: Option<HudBatteryValues>,
    native_fps: Option<f32>,
    framegen_output_fps: Option<f32>,
    generated_frames: Option<u64>,
    upscale: UpscaleReadout,
    direct_scanout: Option<bool>,
    cpu_percent: Option<f32>,
    gpu_percent: Option<f32>,
    host_sensors: Option<HudSensorReadout>,
    ram_mib: (Option<u32>, Option<u32>),
}

impl HudRates {
    fn from_snapshot(snapshot: &PerfHudSnapshot, observed: Option<HudObservation>) -> Self {
        if let Some(observed) = observed {
            // With current LSFG output/counter evidence, a missing producer
            // native rate is unknown. The hook counts successful API presents
            // and cannot establish the pre-generation clock of this layer.
            let native_fallback = if observed.output_mfps.is_none() && observed.generated.is_none() {
                snapshot.native_fps
            } else {
                None
            };
            Self {
                native_fps: observed.native_mfps.map(|v| v as f32 / 1000.0).or(native_fallback),
                framegen_output_fps: observed.output_mfps.map(|v| v as f32 / 1000.0),
                generated_frames: observed.generated,
                upscale: observed.upscale,
                direct_scanout: observed.direct,
                cpu_percent: snapshot.cpu_percent,
                gpu_percent: snapshot.gpu_percent,
                host_sensors: snapshot.host_sensors,
                live_battery: None,
                ram_mib: (snapshot.ram_used_mib, snapshot.ram_total_mib),
            }
        } else {
            Self {
                native_fps: snapshot.native_fps,
                framegen_output_fps: snapshot.framegen_output_fps,
                generated_frames: snapshot.generated_frames,
                upscale: snapshot.upscale,
                direct_scanout: snapshot.direct_scanout,
                cpu_percent: snapshot.cpu_percent,
                gpu_percent: snapshot.gpu_percent,
                host_sensors: snapshot.host_sensors,
                live_battery: None,
                ram_mib: (snapshot.ram_used_mib, snapshot.ram_total_mib),
            }
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn with_host_battery(
        mut self, level: PerfOverlayLevel, managed_game: bool, snapshot: &PerfHudSnapshot,
        read: impl FnOnce() -> Option<(HudBatteryValues, std::time::Duration)>,
    ) -> (Self, Option<std::time::Duration>) {
        if level < PerfOverlayLevel::HorizontalBar || snapshot.pack != PackReadout::default()
            || snapshot.battery_eta_mins.is_some() {
            return (self, None);
        }
        let Some((mut battery, remaining)) = read() else { return (self, None) };
        if remaining.is_zero() { return (self, None); }
        if !managed_game || level < PerfOverlayLevel::DetailVertical {
            battery.eta_mins = None;
            battery.eta_charging = None;
        }
        let shown = battery.percent.is_some() || battery.pack.system_power_watts.is_some()
            || battery.pack.terminal_watts.is_some() || battery.pack.temp_tenths_c.is_some()
            || battery.eta_mins.is_some();
        self.live_battery = Some(battery);
        (self, shown.then_some(remaining))
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn with_host_ram(
        mut self,
        level: PerfOverlayLevel,
        managed_game: bool,
        read: impl FnOnce() -> Option<((u32, u32), std::time::Duration)>,
    ) -> (Self, Option<std::time::Duration>) {
        // Never fill only one field: a game observation (even a partial one)
        // cannot be combined with the host's different measurement ticket.
        if !managed_game || level != PerfOverlayLevel::FullVertical || self.ram_mib != (None, None) {
            return (self, None);
        }
        let Some(((used, total), remaining)) = read() else { return (self, None) };
        if remaining.is_zero() {
            return (self, None);
        }
        self.ram_mib = (Some(used), Some(total));
        (self, Some(remaining))
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn with_host_load(mut self, (cpu, gpu): (Option<f64>, Option<f64>)) -> Self {
        // Validate before narrowing to f32; e.g. a value just above 100
        // must not round back into the accepted interval.
        let percent = |v: Option<f64>| v.filter(|v| (0.0..=100.0).contains(v)).map(|v| v as f32);
        self.cpu_percent = sanitize_non_negative(self.cpu_percent, 100.0).or_else(|| percent(cpu));
        self.gpu_percent = sanitize_non_negative(self.gpu_percent, 100.0).or_else(|| percent(gpu));
        self
    }
}

fn window_interval_ms(native_fps: Option<f32>) -> Option<f32> {
    // FPS from a window gives only an average interval estimate. It is
    // display-only, never a measured frame or an entry in the history.
    sanitize_non_negative(native_fps, 9999.0).filter(|fps| *fps > 0.0)
        .map(|fps| 1000.0_f32 / fps).filter(|ms| valid_frametime(*ms))
}

fn paint_perf_hud_with_observation(
    ctx: &egui::Context, level: PerfOverlayLevel, snapshot: &PerfHudSnapshot,
    corner: HudCorner, locale: HudLocale, observed: Option<HudObservation>, managed_game: bool,
) -> Option<PerfHudLayout> {
    paint_perf_hud_with_observation_and_menu(
        ctx, level, snapshot, corner, locale, observed, managed_game, [None; 2],
    )
}

fn paint_perf_hud_with_observation_and_menu(
    ctx: &egui::Context, level: PerfOverlayLevel, snapshot: &PerfHudSnapshot,
    appearance: impl Into<HudAppearance>, locale: HudLocale, observed: Option<HudObservation>, managed_game: bool,
    menu: [Option<Rect>; 2],
) -> Option<PerfHudLayout> {
    if !level.is_visible() { return None; }
    let appearance = appearance.into();
    let corner = appearance.corner;
    let appearance = if managed_game { appearance } else { corner.into() };
    let native = native_passive_hud_paint(ctx);
    let rates = HudRates::from_snapshot(snapshot, observed);
    // Managed game snapshots populate temperature but leave utilization empty.
    // Project the existing physical-host worker's fresh cache for L2-L4, not
    // the launcher, a prior frame, or a device read from the paint thread.
    #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
    let rates = if managed_game && level >= PerfOverlayLevel::HorizontalBar {
        rates.with_host_load(super::system::SystemStatus::cached_host_load())
    } else {
        rates
    };
    // L1 remains FPS-only and L2 keeps its compact CPU/GPU strip. Read the
    // existing physical worker's cache only for the managed detail levels.
    #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
    let rates = if managed_game && level >= PerfOverlayLevel::DetailVertical {
        let live = super::system::SystemStatus::cached_hud_sensors();
        if native.is_none()
            && let Some((readout, remaining)) = live
            && (readout.fan_rpm.is_some() || readout.gpu_clock_hz.is_some()
                || readout.cpu_clock_hz.is_some())
        {
            // The native passive layer already samples while visible. Other
            // consumers withdraw actual values at the original ticket expiry.
            ctx.request_repaint_after(remaining);
        }
        HudRates { host_sensors: Some(live.map(|(readout, _)| readout).unwrap_or_default()), ..rates }
    } else {
        rates
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
    let rates = {
        let (rates, remaining) = rates.with_host_ram(level, managed_game, super::system::SystemStatus::cached_hud_ram);
        if let Some(remaining) = remaining {
            // Withdraw an expired RAM-only value even with no other live
            // sensor or input. This schedules no read and never restamps it.
            ctx.request_repaint_after(remaining);
        }
        rates
    };
    // Hook and passive managed HUD use the same worker receipt. Only repaint
    // at its original expiry; no second lookup, synchronous probe or polling.
    #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
    let rates = {
        let (rates, remaining) = rates.with_host_battery(
            level, managed_game, snapshot, super::system::SystemStatus::latest_hud_pack_readout,
        );
        if let Some(remaining) = remaining { ctx.request_repaint_after(remaining); }
        rates
    };
    // A display-only approximate FT never feeds the L4 range/plot. Actual
    // successful-present data, if available, wins over this scalar estimate.
    let estimate = (managed_game && level != PerfOverlayLevel::FpsOnly)
        .then(|| window_interval_ms(rates.native_fps)).flatten();
    let viewport = native.map_or_else(|| ctx.content_rect(), |scope| ctx.content_rect().intersect(scope.clip));
    let mut layout = layout_with_pack(
        level, snapshot, snapshot.pack,
        viewport, appearance, locale, rates, estimate,
    )?;
    // Use this paint's passive text receipt or real ROOT chrome, not an old
    // viewport or draft. Viewport/DPR scaling remains independent.
    let text_factor = super::level_hud::passive_hud_text_factor(ctx);
    apply_hud_text_factor(&mut layout, viewport, corner, text_factor);
    reflow_hud_rows(ctx, &mut layout, viewport, corner);
    if !fit_short_hud_rows(ctx, &mut layout) { return None; }
    if let Some(scope) = native {
        // Native notices paint above the HUD even if neither fits elsewhere.
        let _ = place_hud_away_from(&mut layout, viewport, scope.reserved);
    }
    if menu.iter().any(Option::is_some) && !place_hud_away_from(&mut layout, viewport, menu) {
        // Whole-panel relocation loses to a bounded reflow only when the
        // current painted controls leave no room for the original geometry.
        // Reuse the same sampled values and never retain a budget across passes.
        layout = reflow_hud_in_free_aperture(
            ctx, viewport, menu, &layout, text_factor, corner, |budget, scale| {
                layout_with_pack_at_scale(level, snapshot, snapshot.pack, budget, appearance, locale,
                    rates, estimate, scale)
            },
        )?;
    }
    // Draw absolute geometry in the current pass. An Area retains sizing
    // across level switches and can hide the first pass of a new HUD behind
    // egui's sizing pass. The paint-only layer neither sizes nor owns input.
    let layer = native.map_or_else(
        || LayerId::new(Order::Foreground, Id::unique("bp-perf-hud-overlay")),
        |scope| scope.layer,
    );
    let painter = ctx.layer_painter(layer).with_clip_rect(viewport.intersect(layout.panel_rect));
    paint_layout_contents(&painter, &layout, snapshot).then_some(layout)
}

/// Inline preview for the covered native QAM. It shares real HUD layout and
/// paint, but has no access to game receipts, estimators, or host measurements.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn paint_qam_layout_preview(
    painter: &Painter, viewport: Rect, level: PerfOverlayLevel, factor: f32, locale: HudLocale,
) -> Option<PerfHudLayout> {
    let snapshot = PerfHudSnapshot {
        host_sensors: Some(HudSensorReadout::default()),
        ..Default::default()
    };
    let corner = HudCorner::TopLeft;
    let mut layout = compute_perf_hud_layout(level, &snapshot, viewport, corner, locale)?;
    apply_hud_text_factor(&mut layout, viewport, corner, factor);
    reflow_hud_rows(painter.ctx(), &mut layout, viewport, corner);
    if !fit_short_hud_rows(painter.ctx(), &mut layout) { return None; }
    let clip = painter.clip_rect().intersect(layout.panel_rect);
    if !clip.is_positive() {
        // Scrolled outside the drawer clip: paint nothing, but preserve the
        // unclipped layout height so following QAM focus rows never jump.
        return Some(layout);
    }
    paint_layout_contents(&painter.with_clip_rect(clip), &layout, &snapshot).then_some(layout)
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

const HUD_LABEL_COLOR: Color32 = Color32::from_rgb(162, 176, 194);
// Const equivalent of Color32::from_white_alpha(55): RGB is already premultiplied.
const HUD_SEPARATOR_COLOR: Color32 = Color32::from_rgba_premultiplied(55, 55, 55, 55);

fn hud_text_rect(layout: &PerfHudLayout) -> Rect {
    let mut text = layout.content_rect;
    if let Some(plot) = layout.sparkline_rect {
        if layout.level == PerfOverlayLevel::HorizontalBar && !layout.bar_plot_below {
            text.max.x = (plot.left() - 10.0 * layout.scale).max(text.left());
        } else {
            text.max.y = (plot.top() - (6.0 * layout.scale).round()).max(text.top());
        }
    }
    text
}

fn apply_hud_text_factor(layout: &mut PerfHudLayout, viewport: Rect, corner: HudCorner, factor: f32) {
    if !factor.is_finite() || factor <= 1.0 { return; }
    let factor = factor.clamp(1.0, 1.5);
    let scale = layout.scale;
    let bar = layout.level == PerfOverlayLevel::HorizontalBar;
    let margin = (14.0 * scale).round().min(viewport.width().min(viewport.height()) * 0.25);
    let padding = layout.content_rect.min - layout.panel_rect.min;
    let prior_plot = layout.sparkline_rect;
    let row_h = (22.0 * scale * factor).round();
    let extra = (row_h - (22.0 * scale).round()) * layout.rows.len() as f32;
    layout.panel_rect = anchor_corner_rect(viewport, layout.panel_rect.size() + vec2(0.0, extra),
        margin, if bar { HudCorner::TopLeft } else { corner });
    layout.content_rect = inset_hud_panel(layout.panel_rect, padding);
    layout.sparkline_rect = prior_plot.and_then(|plot| {
        let content = layout.content_rect;
        if bar {
            let width = plot.width().min(content.width() * 0.22);
            (width >= 32.0 && content.height() >= 8.0)
                .then(|| Rect::from_min_max(pos2(content.right() - width, content.top()), content.max))
        } else {
            vertical_sparkline(content, layout.rows.len(), scale, factor, plot.height())
        }
    });
    layout.text_factor = factor;
    layout.font_size *= factor;
    layout.row_height = row_h.min(hud_text_rect(layout).height() / layout.rows.len().max(1) as f32);
}

// The advance rectangle alone may exclude visible overhang in a localized
// font. Use the exact same ink extent in reflow, allocation and painting.
fn hud_galley_bounds(g: &egui::Galley) -> Rect {
    if g.mesh_bounds.is_finite() && g.mesh_bounds.is_positive() {
        g.rect.union(g.mesh_bounds)
    } else { g.rect }
}

// Actual text still wins for an unusually wide glyph or longer formatted
// value. The hint is only a stable floor for fit, never displayed telemetry.
fn hud_value_width(
    segment: &HudSegment,
    stable: bool,
    measure: &mut impl FnMut(&str, Color32) -> f32,
) -> f32 {
    let color = segment.tone.color();
    if segment.text_value {
        return measure("…", color);
    }
    let actual = measure(&segment.value, color);
    if let Some(hint) = segment.value_width_hint.as_deref().filter(|_| stable) {
        actual.max(measure(hint, color))
    } else {
        actual
    }
}

fn hud_segment_width(
    segment: &HudSegment,
    label_gap: f32,
    stable: bool,
    measure: &mut impl FnMut(&str, Color32) -> f32,
) -> f32 {
    let label = if segment.label.is_empty() {
        0.0
    } else {
        measure(&segment.label, HUD_LABEL_COLOR) + label_gap
    };
    label + hud_value_width(segment, stable, measure)
}

// The tessellator may move a galley origin outward by half a physical
// pixel after we measured its ink. Use the same inset when allocating the
// text and at the true clip edge, including for right-aligned values.
fn hud_raster_guard(pixels_per_point: f32) -> f32 {
    0.5 / pixels_per_point.max(0.25) + 0.001
}

fn hud_fit_row_font(
    preferred: f32,
    pixels_per_point: f32,
    room: egui::Vec2,
    mut ink_size: impl FnMut(f32) -> egui::Vec2,
) -> f32 {
    let mut size = preferred;
    let min_size = preferred.min(5.0);
    let px_step = (1.0 / pixels_per_point.max(0.25)).max(0.25);
    loop {
        let ink = ink_size(size);
        if (ink.x <= room.x && ink.y <= room.y) || size <= min_size {
            return size;
        }
        let ratio = (room.x / ink.x.max(1.0)).min(room.y / ink.y.max(1.0));
        // A ratio very close to one can land on the same hinted face
        // repeatedly. Advance by a real pixel step, then remeasure.
        size = (size * ratio).min(size - px_step).max(min_size);
    }
}

/// Wrap whole readings, not their glyphs or units. Normal-width geometry
/// remains unchanged; narrow viewports grow only by the necessary rows.
fn reflow_hud_rows(ctx: &egui::Context, layout: &mut PerfHudLayout, viewport: Rect, corner: HudCorner) {
    let scale = layout.scale;
    let font = FontId::monospace(layout.font_size);
    let bar = layout.level == PerfOverlayLevel::HorizontalBar;
    let px = 1.0 / ctx.pixels_per_point().max(0.25);
    let label_gap = (4.0 * scale).round().max(px);
    let group_gap = ((if bar { 14.0 } else { 10.0 }) * scale).round().max(px);
    let margin = (14.0 * scale).round().min(viewport.width().min(viewport.height()) * 0.25);
    let padding = layout.content_rect.min - layout.panel_rect.min;
    let had_plot = layout.sparkline_rect.is_some();
    let target_height = ((if layout.level == PerfOverlayLevel::FullVertical { 44.0 } else { 38.0 }) * scale).round();

    // Give an individual complete metric first claim on the available width.
    // A side graph must not force its labels/readings to shrink even when the
    // same viewport can fit them whole. Free-form text still uses ellipsis.
    // Most panels already fit. Measure the longest row alongside the
    // widest metric so fitting rows need no second measurement or rebuild.
    let (widest, longest_row) = ctx.fonts_mut(|fonts| {
        let mut width = |text: &str, color| {
            hud_galley_bounds(&fonts.layout_no_wrap(text.to_owned(), font.clone(), color)).width()
        };
        let separator = if bar { width("|", HUD_SEPARATOR_COLOR) } else { 0.0 };
        let mut widest = 0.0_f32;
        let mut longest = 0.0_f32;
        for row in &layout.rows {
            let mut used = 0.0;
            for (index, seg) in row.segments.iter().enumerate() {
                let size = hud_segment_width(seg, label_gap, true, &mut width);
                widest = widest.max(size);
                if index > 0 { used += group_gap + separator; }
                used += size;
            }
            longest = longest.max(used);
        }
        (widest, longest)
    });
    let gutter = 2.0_f32.max(2.0 * hud_raster_guard(ctx.pixels_per_point()));
    let needed_width = widest + gutter;
    if bar && layout.plot_requested && (!had_plot || longest_row > (hud_text_rect(layout).width() - gutter).max(0.0)) {
        // Lay out the same full-width readings with or without history.
        // The plot can move below those rows, not force them to wrap.
        layout.bar_plot_below = true;
        layout.sparkline_rect = None;
    } else if !bar && needed_width > layout.content_rect.width() {
        let extra = (needed_width - layout.content_rect.width()).ceil();
        layout.panel_rect = anchor_corner_rect(viewport, layout.panel_rect.size() + vec2(extra, 0.0),
            margin, corner);
        layout.content_rect = inset_hud_panel(layout.panel_rect, padding);
        if had_plot {
            layout.sparkline_rect = vertical_sparkline(layout.content_rect,
                layout.rows.len(), scale, layout.text_factor, target_height);
        }
    }

    let room = (hud_text_rect(layout).width() - gutter).max(0.0);
    if !layout.bar_plot_below && (longest_row <= room || layout.rows.iter().all(|r| r.segments.len() <= 1)) {
        if bar {
            // The viewport width is only a measuring envelope. Keep the
            // complete stable row and existing side plot, but don't darken
            // the rest of the game on a normal-width screen.
            let plot_width = layout.sparkline_rect.map_or(0.0, |plot| plot.width() + 10.0 * scale);
            let width = (longest_row + gutter + 2.0 * padding.x + plot_width).ceil();
            if width < layout.panel_rect.width() {
                layout.panel_rect = anchor_corner_rect(
                    viewport, vec2(width, layout.panel_rect.height()), margin, HudCorner::TopLeft,
                );
                layout.content_rect = inset_hud_panel(layout.panel_rect, padding);
                if let Some(plot) = &mut layout.sparkline_rect {
                    *plot = plot.translate(vec2(layout.content_rect.right() - plot.right(), 0.0));
                }
            }
        }
        reclaim_unpainted_plot(layout,viewport,corner);
        return;
    }
    let mut rows = Vec::with_capacity(layout.rows.len());
    let old_rows = layout.rows.len();
    ctx.fonts_mut(|fonts| {
        let mut width = |text: &str, color| {
            hud_galley_bounds(&fonts.layout_no_wrap(text.to_owned(), font.clone(), color)).width()
        };
        // Match the painter's cached galley keys rather than laying out every
        // string again in an unrelated measurement color.
        let sep = if bar { width("|", HUD_SEPARATOR_COLOR) } else { 0.0 };
        for row in std::mem::take(&mut layout.rows) {
            if row.segments.len() < 2 {
                rows.push(row);
                continue;
            }
            let mut segments = Vec::new();
            let mut used = 0.0;
            for seg in row.segments {
                let size = hud_segment_width(&seg, label_gap, true, &mut width);
                if !segments.is_empty() && used + group_gap + sep + size > room {
                    rows.push(HudRow { segments: std::mem::take(&mut segments) });
                    used = 0.0;
                }
                if !segments.is_empty() {
                    used += group_gap + sep;
                }
                segments.push(seg);
                used += size;
            }
            rows.push(HudRow { segments });
        }
    });
    layout.rows = rows;
    if layout.rows.len() == old_rows && !layout.bar_plot_below {
        reclaim_unpainted_plot(layout,viewport,corner);
        return;
    }
    let row_h = (22.0 * scale * layout.text_factor).round();
    let extra = (layout.rows.len() - old_rows) as f32 * row_h;
    let plot_extra = if layout.bar_plot_below { target_height + (6.0 * scale).round() } else { 0.0 };
    layout.panel_rect = anchor_corner_rect(viewport, layout.panel_rect.size() + vec2(0.0, extra + plot_extra),
        margin, if bar { HudCorner::TopLeft } else { corner });
    layout.content_rect = inset_hud_panel(layout.panel_rect, padding);
    let content = layout.content_rect;
    layout.sparkline_rect = match layout.level {
        PerfOverlayLevel::Off | PerfOverlayLevel::FpsOnly => None,
        PerfOverlayLevel::HorizontalBar if layout.bar_plot_below => {
            // On a genuinely short viewport the readings take priority;
            // retain a below-row plot only when the full rows still fit.
            vertical_sparkline(content, layout.rows.len(), scale, layout.text_factor, target_height)
        }
        PerfOverlayLevel::HorizontalBar => layout.sparkline_rect.and_then(|_| {
            let width = (128.0 * scale).min((content.width() * 0.22).max(0.0));
            (width >= 32.0 && content.height() >= 8.0).then(||
                Rect::from_min_max(pos2(content.right() - width, content.top()), content.max))
        }),
        PerfOverlayLevel::DetailVertical | PerfOverlayLevel::FullVertical if had_plot => {
            vertical_sparkline(content, layout.rows.len(), scale, layout.text_factor, target_height)
        }
        PerfOverlayLevel::DetailVertical | PerfOverlayLevel::FullVertical => None,
    };
    layout.row_height = row_h.min(hud_text_rect(layout).height() / layout.rows.len().max(1) as f32);
    reclaim_unpainted_plot(layout,viewport,corner);
}

// A failed plot placement must not leave a graph-sized empty card. Match
// the real text-only height at this scale and row count, with no stale
// panel or history pixels. Actual plot allocation is never shortened here.
fn reclaim_unpainted_plot(layout:&mut PerfHudLayout,viewport:Rect,corner:HudCorner){
    if !layout.plot_requested||layout.sparkline_rect.is_some(){return;}
    let scale=layout.scale;
    let row_h=(22.0*scale*layout.text_factor).round();
    let rows=layout.rows.len().max(1) as f32;
    let bar=layout.level==PerfOverlayLevel::HorizontalBar;
    let text_height=if bar{(36.0*scale).round()+rows*row_h-(22.0*scale).round()}
        else{2.0*(8.0*scale).round()+rows*row_h};
    if text_height<layout.panel_rect.height(){
        let margin=(14.0*scale).round().min(viewport.width().min(viewport.height())*0.25);
        let padding=layout.content_rect.min-layout.panel_rect.min;
        layout.panel_rect=anchor_corner_rect(viewport,vec2(layout.panel_rect.width(),text_height),margin,
            if bar{HudCorner::TopLeft}else{corner});
        layout.content_rect=inset_hud_panel(layout.panel_rect,padding);
    }
    layout.bar_plot_below=false;
    layout.row_height=row_h.min(layout.content_rect.height()/rows);
}

// When a short output cannot show all the readings even at the painter's
// minimum font, preserve whole, ordered rows instead of compressing every
// metric below the paint cutoff. Graphs are optional; admit text first.
fn fit_short_hud_rows(ctx: &egui::Context, layout: &mut PerfHudLayout) -> bool {
    let minimum = 7.0 + 2.0 * hud_raster_guard(ctx.pixels_per_point());
    let capacity = |height: f32| (height / minimum).floor() as usize;
    if layout.rows.len() <= capacity(hud_text_rect(layout).height()) {
        return true;
    }
    layout.sparkline_rect = None;
    layout.bar_plot_below = false;
    let room = capacity(layout.content_rect.height());
    if room == 0 {
        return false;
    }
    if layout.rows.len() > room {
        // The normal full layout keeps its order. Only when the real output
        // can't contain all rows, spend the scarce slots on FPS, FT, CPU,
        // GPU and battery before optional extension rows. Keep each retained
        // row whole and preserve relative order (including split bar rows).
        let gameplay = |row: &HudRow| row.segments.iter().any(|seg| seg.gameplay_reading);
        let mut core = layout.rows.iter().filter(|row| gameplay(row)).count().min(room);
        let mut extra = room - core;
        layout.rows.retain(|row| {
            let remaining = if gameplay(row) { &mut core } else { &mut extra };
            if *remaining == 0 { return false; }
            *remaining -= 1;
            true
        });
    }
    let row_height = (22.0 * layout.scale * layout.text_factor).round();
    layout.row_height = row_height.min(layout.content_rect.height() / layout.rows.len() as f32);
    // The original plan may already have scaled the font for too many rows.
    // Let the painter fit actual glyphs into the newly available row height.
    layout.font_size = (13.5 * layout.scale).round() * layout.text_factor;
    true
}

fn ellipsize_hud_text(
    p: &egui::Painter, text: &str, font: &FontId, color: Color32, width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font.clone(), color, width.max(0.0));
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job)
}

fn paint_hud_galley(p: &egui::Painter, x: f32, y: f32, g: std::sync::Arc<egui::Galley>, color: Color32) {
    let ink = hud_galley_bounds(&g);
    p.galley(pos2(x, y - ink.height() * 0.5) - ink.min.to_vec2(), g, color);
}

fn paint_layout_contents(p: &Painter, layout: &PerfHudLayout, snapshot: &PerfHudSnapshot) -> bool {
    if !p.clip_rect().intersect(layout.panel_rect).is_positive() {
        return false;
    }
    let scale = layout.scale;
    // Retain the same z-order without drawing an empty plate or issuing a
    // draw witness when a very short/narrow output cannot paint a reading.
    let background = p.add(Shape::Noop);
    let outline = p.add(Shape::Noop);
    let mut has_reading = false;

    let bar = layout.level == PerfOverlayLevel::HorizontalBar;
    let label_color = HUD_LABEL_COLOR;
    let sep_color = HUD_SEPARATOR_COLOR;
    let label_gap = (4.0 * scale).round();
    let group_gap = ((if bar { 14.0 } else { 10.0 }) * scale).round();
    let clip = hud_text_rect(layout);
    let ppp = p.pixels_per_point();
    let guard = hud_raster_guard(ppp);
    let text = clip.shrink2(vec2(guard, 0.0));
    let row_h = if bar {
        text.height() / layout.rows.len().max(1) as f32
    } else {
        layout.row_height.min(text.height() / layout.rows.len().max(1) as f32)
    };
    let ink_h = (row_h - 2.0 * guard).max(0.0);
    let width = (clip.width() - 2.0_f32.max(2.0 * guard)).max(0.0);
    let font = FontId::monospace(layout.font_size.min((0.8 * row_h).floor()));
    if text.is_positive() && font.size >= 5.0 && ink_h > 0.0 && width > 0.0 {
        let clipped = p.with_clip_rect(clip);
        for (idx, row) in layout.rows.iter().enumerate() {
            // Leave a physical pixel between independently snapped galleys.
            let px = 1.0 / ppp.max(0.25);
            let row_gaps = |size| {
                let ratio: f32 = size / font.size;
                ((label_gap * ratio).max(px), (group_gap * ratio).max(px))
            };
            let row_ink = |size, stable| {
                let font = FontId::monospace(size);
                let (label_gap, group_gap) = row_gaps(size);
                let mut height = 0.0_f32;
                let mut measure = |text: &str, color| {
                    let bounds = hud_galley_bounds(&clipped.layout_no_wrap(text.to_owned(), font.clone(), color));
                    height = height.max(bounds.height());
                    bounds.width()
                };
                let separator_w = if bar { measure("|", sep_color) } else { 0.0 };
                let width = row.segments.iter().map(|seg| {
                    hud_segment_width(seg, label_gap, stable, &mut measure)
                }).sum::<f32>() + row.segments.len().saturating_sub(1) as f32 * (group_gap + separator_w);
                vec2(width, height)
            };
            // First fit the hint's ink height at the actual DPR. A hinted
            // plateau may make the preferred font a fraction too tall even
            // though the stable columns can fit at the height-safe size.
            // Never sacrifice the real reading just to squeeze in a hint
            // whose width is still impossible at that size.
            let preferred_stable=if row.segments.iter().any(|seg|seg.value_width_hint.is_some()){
                hud_fit_row_font(font.size,ppp,vec2(f32::INFINITY,ink_h),|size|row_ink(size,true))
            }else{font.size};
            let stable_ink=row_ink(preferred_stable,true);
            let stable=stable_ink.x<=width&&stable_ink.y<=ink_h;
            let size=if stable{preferred_stable}else{
                hud_fit_row_font(font.size,ppp,vec2(width,ink_h),|size|row_ink(size,false))
            };
            let (label_gap, group_gap) = row_gaps(size);
            let font = FontId::monospace(size);
            let separator = bar.then(|| clipped.layout_no_wrap("|".to_owned(), font.clone(), sep_color));
            let cy = text.top() + row_h * (idx as f32 + 0.5);
            let sep_width = separator.as_ref().map_or(0.0, |g| hud_galley_bounds(g).width());
            let mut end = None;
            for seg in &row.segments {
                // Reserve group spacing speculatively. A segment that cannot
                // paint its label and complete reading must not advance the
                // row or leave a disconnected separator behind.
                let sep_at = end.map(|x: f32| x + group_gap * 0.5);
                let mut x = end.map_or(text.left(), |x| x + group_gap + sep_width);
                let room = text.right() - x;
                if room <= 0.0 {
                    break;
                }
                let color = seg.tone.color();
                // A free-text value must not take the space needed to identify its row.
                // Measure its label first, then ellipsize only the remaining value cell.
                let text_label = (seg.text_value && !seg.label.is_empty())
                    .then(|| clipped.layout_no_wrap(seg.label.clone(), font.clone(), label_color));
                let value_room = text_label.as_ref().map_or(room, |label| {
                    (room - hud_galley_bounds(label).width() - label_gap).max(0.0)
                });
                if value_room <= 0.0 {
                    continue;
                }
                let mut value = clipped.layout_no_wrap(seg.value.clone(), font.clone(), color);
                if hud_galley_bounds(&value).width() > value_room || hud_galley_bounds(&value).height() > ink_h {
                    // Geometry is not missing telemetry. Free text may elide,
                    // but an impossible numeric fit must omit the entire
                    // metric rather than substitute a fake unknown/partial value.
                    if !seg.text_value { continue; }
                    value = ellipsize_hud_text(&clipped, &seg.value, &font, color, value_room);
                }
                let value_ink = hud_galley_bounds(&value);
                if value_ink.width() > value_room || value_ink.height() > ink_h {
                    continue;
                }
                let width = value_ink.width();
                let value_cell_width = if let Some(hint) = seg.value_width_hint.as_deref().filter(|_| stable) {
                    width.max(hud_galley_bounds(&clipped.layout_no_wrap(hint.to_owned(), font.clone(), color)).width())
                } else {
                    width
                };
                let label_room = (room - value_cell_width - label_gap).max(0.0);
                let label = if let Some(label) = text_label {
                    (hud_galley_bounds(&label).height() <= ink_h).then_some(label)
                } else if label_room > 0.0 {
                    // An abbreviated metric identity can misrepresent a full
                    // numeric reading. Keep the whole label or skip this cell,
                    // leaving the fitting trailing readings available.
                    let label = clipped.layout_no_wrap(seg.label.clone(), font.clone(), label_color);
                    (hud_galley_bounds(&label).width() <= label_room && hud_galley_bounds(&label).height() <= ink_h).then_some(label)
                } else {
                    None
                };
                if !seg.label.is_empty() && label.is_none() {
                    // Do not paint an orphan number whose meaning is hidden.
                    continue;
                }
                if let (Some(at), Some(g)) = (sep_at, &separator) {
                    if hud_galley_bounds(g).height() <= ink_h {
                        paint_hud_galley(&clipped, at, cy, g.clone(), sep_color);
                    }
                }
                if let Some(label) = label {
                    let label_w = hud_galley_bounds(&label).width();
                    paint_hud_galley(&clipped, x, cy, label, label_color);
                    x += label_w + label_gap;
                }
                let value_x = if !bar && row.segments.len() == 1 {
                    text.right() - width
                } else {
                    x + value_cell_width - width
                };
                paint_hud_galley(&clipped, value_x, cy, value, color);
                has_reading = true;
                end = Some(value_x + width);
            }
        }
    }

    let has_plot = layout.sparkline_rect.is_some_and(|plot_rect| {
        paint_sparkline(p, plot_rect, &snapshot.frametime_history, scale)
    });
    if !has_reading && !has_plot {
        return false;
    }
    let radius = CornerRadius::same((8.0 * scale).clamp(4.0, 14.0) as u8);
    let bg = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
    let border = Color32::from_rgba_unmultiplied(255, 255, 255, 32);
    p.set(background, Shape::rect_filled(layout.panel_rect, radius, bg));
    p.set(outline, Shape::rect_stroke(
        layout.panel_rect, radius, Stroke::new(1.0, border), StrokeKind::Inside,
    ));
    true
}

fn paint_sparkline(p: &egui::Painter, plot_rect: Rect, history: &FrametimeRing, scale: f32) -> bool {
    if !plot_rect.is_positive()
        || !plot_rect.min.x.is_finite()
        || !plot_rect.min.y.is_finite()
        || !plot_rect.max.x.is_finite()
        || !plot_rect.max.y.is_finite()
        || !p.clip_rect().intersect(plot_rect).is_positive()
        || history.is_empty()
    {
        return false;
    }
    let scale = if scale.is_finite() { scale.clamp(0.5, 3.0) } else { 1.0 };
    // The clip is a last line of defence, not our drawable centreline box.
    // A fixed one-point inset clipped the first/last sample and the top
    // of an over-ceiling marker. Reserve the largest ink radius and the
    // physical raster fringe before mapping both samples and the guide.
    let p = p.with_clip_rect(plot_rect);
    let line_width = (1.5 * scale).clamp(1.0, 2.5);
    let sample_radius = (2.0 * scale).clamp(1.5, 3.0);
    let peak_radius = (1.8 * scale).clamp(1.5, 3.0);
    let stroke_radius = if history.samples.len() == 1 { sample_radius } else { line_width * 0.5 };
    let inset = (peak_radius.max(stroke_radius) + hud_raster_guard(p.pixels_per_point())).max(1.0);
    let plot = plot_rect.shrink(inset);
    if !plot.is_positive() { return false; }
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
    if bounds.guide_ms < bounds.max_ms {
        let ty = ((bounds.guide_ms - bounds.min_ms) / span).clamp(0.0, 1.0);
        let y = plot.bottom() - ty * plot.height();
        p.line_segment(
            [pos2(plot.left(), y), pos2(plot.right(), y)],
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(104, 224, 146, 55)),
        );
    }

    // Reuse the bounds already used by the target line; avoid a second peak scan.
    let pts = history.sparkline_points_with_bounds(plot, bounds);
    let line_color = Color32::from_rgb(104, 224, 146);
    let clipped_peaks: Vec<_> = history.samples.iter().zip(&pts)
        .filter_map(|(&ms, &point)| (ms > bounds.max_ms).then_some(point)).collect();
    if pts.len() >= 2 {
        p.add(Shape::line(pts, Stroke::new(line_width, line_color)));
    } else if let Some(&pt) = pts.first() {
        p.circle_filled(pt, sample_radius, line_color);
    }
    // Mark true samples beyond the visible ceiling, without changing the
    // bounded axis (which preserves the ordinary frame detail) or raw stats.
    for point in clipped_peaks {
        p.circle_filled(point, peak_radius, Color32::from_rgb(255, 184, 104));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m48r_hud_output_replacement_remeasures_mixed_dpr_and_text_at_bottom() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let focus = Id::unique("m48r-game-focus");
        let bg = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        for level in [PerfOverlayLevel::FpsOnly, PerfOverlayLevel::HorizontalBar,
            PerfOverlayLevel::DetailVertical, PerfOverlayLevel::FullVertical] {
            for corner in [HudCorner::BottomLeft, HudCorner::BottomRight] {
                for (frame, native_ppp, zoom, text_factor, left, top, width, height) in [
                    (0, 1.42, 1.0, 1.5, 9.125, 11.375, 640.0, 400.0),
                    (1, 1.0, 1.5, 1.0, 27.625, 53.875, 730.0, 475.0),
                    (2, 1.25, 1.0, 1.42, 133.125, 17.625, 980.0, 550.0),
                    (3, 1.42, 1.0, 1.0, 9.125, 11.375, 640.0, 400.0),
                ] {
                    let screen = Rect::from_min_size(pos2(left, top), vec2(width, height));
                    // An asymmetric current output safe region; reserve the
                    // bottom edge differently after each simulated replacement.
                    let safe = Rect::from_min_max(screen.min + vec2(3.375, 7.125),
                        screen.max - vec2(17.375, 23.625 + frame as f32 * 4.25));
                    let mut now = sample_snapshot();
                    now.frametime_history.clear();
                    now.frametime_ms = match frame { 0 => Some(16.7), 1 => Some(10000.0),
                        2 => Some(f32::NAN), _ => Some(8.3) };
                    now.native_fps = match frame { 0 => Some(60.0), 1 => Some(120.0),
                        2 => None, _ => Some(72.0) };
                    now.cpu_percent = match frame { 0 => Some(9.0), 1 => Some(100.0),
                        2 => Some(f32::INFINITY), _ => Some(0.0) };
                    now.cpu_temp_c = None;
                    ctx.set_zoom_factor(zoom);
                    let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT)
                        .unwrap().native_pixels_per_point = Some(native_ppp);
                    let mut painted = None;
                    let mut actual_clip = None;
                    let mut output = ctx.run_ui(raw, |ui| {
                        let clip = safe.intersect(ui.ctx().content_rect());
                        ui.set_clip_rect(clip);
                        actual_clip = Some(clip);
                        ui.ctx().memory_mut(|memory| memory.request_focus(focus));
                        super::super::level_hud::publish_native_passive_text_factor(ui.ctx(), text_factor);
                        painted = with_native_passive_hud_paint(ui, None, None, || {
                            paint_perf_hud_with_observation(ui.ctx(), level, &now, corner, HudLocale::En, None, false)
                        });
                        assert_eq!(ui.ctx().memory(|memory| memory.focused()), Some(focus));
                    });
                    textures.finish(&mut output);
                    let ppp = output.pixels_per_point;
                    assert!((ppp - native_ppp * zoom).abs() < 0.001);
                    let layout = painted.expect("current safe region has enough room for the HUD");
                    let clip = actual_clip.unwrap();
                    assert_eq!(layout.text_factor, text_factor);
                    let margin = (14.0 * layout.scale).round();
                    let safe = hud_safe_viewport(clip, margin);
                    assert!(safe.expand(0.002).contains_rect(layout.panel_rect));
                    let anchor = if level == PerfOverlayLevel::HorizontalBar { HudCorner::TopLeft } else { corner };
                    assert!(hud_anchor_point(layout.panel_rect, anchor).distance(hud_anchor_point(safe, anchor)) <= 0.002);
                    let mut plates = 0;
                    let mut values = Vec::new();
                    for part in &output.shapes {
                        match &part.shape {
                            Shape::Rect(rect) if rect.fill == bg => {
                                plates += 1;
                                assert_eq!(part.clip_rect, layout.panel_rect);
                                assert_eq!(rect.rect, layout.panel_rect);
                            }
                            Shape::Text(value) => {
                                let origin = vec2((value.pos.x * ppp).round(), (value.pos.y * ppp).round()) / ppp;
                                let ink = value.galley.mesh_bounds.translate(origin);
                                if ink.is_positive() {
                                    assert!(part.clip_rect.expand(0.002).contains_rect(ink),
                                        "{frame} {level:?} {corner:?} {ink:?} vs {:?}",part.clip_rect);
                                    assert!(safe.expand(0.002).contains_rect(ink));
                                }
                                assert!(!value.galley.elided);
                                values.push(value.galley.text());
                            }
                            _ => {}
                        }
                    }
                    assert_eq!(plates, 1);
                    assert!(values.contains(&["60","120",MISSING_METRIC,"72"][frame]),
                        "missing FPS {frame} {level:?}: {values:?}");
                    if level != PerfOverlayLevel::FpsOnly {
                        assert_eq!(values.contains(&"10000.0 ms"), frame == 1,
                            "stale or missing large interval {frame} {level:?}: {values:?}");
                    }
                }
            }
        }
    }

    fn viewport_1080p() -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0))
    }

    fn flat_text(layout: &PerfHudLayout) -> String {
        layout
            .rows
            .iter()
            .map(HudRow::joined)
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(super) fn sample_snapshot() -> PerfHudSnapshot {
        let mut snap = PerfHudSnapshot {
            native_fps: Some(59.6),
            framegen_output_fps: None,
            generated_frames: None,
            upscale: Default::default(),
            direct_scanout: None,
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
            host_sensors: None,
            battery_percent: Some(74.0),
            pack: PackReadout::new(Some(15_400), Some(342), Some(false), Some(false)),
            battery_eta_mins: Some(135),
            scanout_mode: Some("Direct Scanout".to_string()),
        };
        for ms in [16.4, 16.7, 16.9, 17.1, 16.5] {
            snap.frametime_history.push(ms);
        }
        snap
    }

    #[test]
    fn w42_hud_host_temperature_filters_each_domain_at_its_bounds() {
        let locale = HudLocale::En;
        let labels = labels_for(locale);
        let mut snap = sample_snapshot();
        for (cpu, gpu, shown_cpu, shown_gpu) in [
            (Some(0.999), Some(150.0), None, Some(150.0)),
            (Some(1.0), Some(150.01), Some(1.0), None),
            (Some(f32::NAN), Some(f32::INFINITY), None, None),
            (None, Some(f32::NEG_INFINITY), None, None),
        ] {
            snap.cpu_temp_c = cpu;
            snap.gpu_temp_c = gpu;
            let layout = compute_perf_hud_layout(
                PerfOverlayLevel::FullVertical, &snap, viewport_1080p(), HudCorner::TopLeft, locale,
            ).unwrap();

            for (label, percent, temp) in [
                (labels.cpu, snap.cpu_percent, shown_cpu),
                (labels.gpu, snap.gpu_percent, shown_gpu),
            ] {
                let segment = layout.rows.iter().flat_map(|row| &row.segments)
                    .find(|segment| segment.label == label).unwrap();
                assert_eq!(segment.value, format_proc_metric(percent, temp));
                assert_eq!(segment.tone, temp_tone(temp));
            }
        }
    }

    #[test]
    fn w42_hud_separator_keeps_original_premultiplied_white() {
        assert_eq!(HUD_SEPARATOR_COLOR, Color32::from_white_alpha(55));
        assert_eq!(HUD_SEPARATOR_COLOR.to_array(), [55; 4]);
    }

    #[test]
    fn level_enum_transitions_and_labels() {
        assert!(!PerfOverlayLevel::Off.is_visible());
        assert!(PerfOverlayLevel::FpsOnly.is_visible());
        assert!(PerfOverlayLevel::HorizontalBar.is_visible());
        assert!(PerfOverlayLevel::DetailVertical.is_visible());
        assert!(PerfOverlayLevel::FullVertical.is_visible());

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
        let l1_text = flat_text(&l1);
        assert!(l1.sparkline_rect.is_none());
        assert_eq!(l1.rows.len(), 1);
        assert!(l1_text.contains("原生 FPS 60"), "got: {l1_text}");
        assert!(!l1_text.contains("插帧输出"));

        // Level 2: HorizontalBar
        let l2 = compute_perf_hud_layout(PerfOverlayLevel::HorizontalBar, &snap, vp, HudCorner::TopLeft, HudLocale::ZhCn)
            .expect("level 2 layout");
        let l2_text = flat_text(&l2);
        assert!(l2.sparkline_rect.is_some());
        assert_eq!(l2.rows.len(), 1);
        assert!(l2_text.contains("原生 FPS 60"));
        assert!(l2_text.contains("16.7 ms"));
        assert!(l2_text.contains("CPU 42% 68°C"));
        assert!(l2_text.contains("GPU 88% 71°C"));
        assert!(l2_text.contains("74% ↓15.4\u{00a0}W · 34.2\u{00a0}°C"));

        // Level 3: DetailVertical
        let l3 = compute_perf_hud_layout(PerfOverlayLevel::DetailVertical, &snap, vp, HudCorner::TopRight, HudLocale::En)
            .expect("level 3 layout");
        let l3_text = flat_text(&l3);
        assert!(l3.sparkline_rect.is_some());
        assert!(l3_text.contains("Native FPS 60"));
        assert!(l3_text.contains("FT 16.7 ms"));
        assert!(l3_text.contains("BAT 74% ↓15.4\u{00a0}W · 34.2\u{00a0}°C (2h15m)"));
        assert!(!l3_text.contains("VRAM"));

        // Level 4: FullVertical
        let l4 = compute_perf_hud_layout(PerfOverlayLevel::FullVertical, &snap, vp, HudCorner::BottomLeft, HudLocale::ZhCn)
            .expect("level 4 layout");
        let l4_text = flat_text(&l4);
        assert!(l4.sparkline_rect.is_some());
        assert!(l4_text.contains("原生 FPS 60"));
        assert!(l4_text.contains("RAM 6144/16384 MiB"));
        assert!(l4_text.contains("VRAM 3072/8192 MiB"));
        assert!(l4_text.contains("2小时15分"));
        assert!(l4_text.contains("扫描输出 Direct Scanout"));
    }

    #[test]
    fn watt_and_pack_temperature_render_on_each_extended_hud_only() {
        let mut snap = sample_snapshot();
        snap.pack = PackReadout::new(Some(7_400), Some(321), Some(true), Some(true));
        assert_eq!(snap.pack.system_power_watts, None);
        for level in PerfOverlayLevel::ALL {
            for locale in [HudLocale::En, HudLocale::ZhCn] {
                let output = compute_perf_hud_layout(level, &snap, viewport_1080p(), HudCorner::TopLeft, locale);
                let text = output.as_ref().map(flat_text).unwrap_or_default();
                assert_eq!(text.contains("↑7.4\u{00a0}W · 32.1\u{00a0}°C"), level >= PerfOverlayLevel::HorizontalBar);
            }
        }
    }

    #[test]
    fn all_hud_locales_keep_native_and_generated_readings_separate() {
        use i18n::Lang::*;
        for (lang, native, generated, level2, short, long) in [
            (English, "Native FPS", "FrameGen Out", "Level 2 · Top Bar", "5m", "1h05m"),
            (SimplifiedChinese, "原生 FPS", "插帧输出", "2 级 · 顶部横条", "5分", "1小时05分"),
            (Spanish, "FPS nativos", "Salida con interpolación", "Nivel 2 · Barra superior", "5 min", "1 h 05 min"),
            (French, "FPS natifs", "Sortie après interpolation", "Niveau 2 · Barre supérieure", "5 min", "1 h 05 min"),
            (Russian, "Исходные FPS", "Выходные FPS с генерацией", "Уровень 2 · Верхняя панель", "5 мин", "1 ч 05 мин"),
        ] {
            let locale = HudLocale::from_lang(lang);
            assert_eq!(locale.lang(), lang);
            crate::builtin::with_language(lang, || assert_eq!(HudLocale::current(), locale));
            assert_eq!(PerfOverlayLevel::HorizontalBar.label(locale), level2);
            assert_eq!(format_eta(None, locale), MISSING_METRIC);
            assert_eq!(format_eta(Some(5), locale), short);
            assert_eq!(format_eta(Some(65), locale), long);
            let mut snap = sample_snapshot();
            snap.native_fps = Some(42.0);
            snap.framegen_output_fps = Some(84.0);
            snap.generated_frames = Some(1);
            for level in PerfOverlayLevel::ALL.into_iter().filter(|lvl| lvl.is_visible()) {
                let layout = compute_perf_hud_layout(level, &snap, viewport_1080p(), HudCorner::TopLeft, locale).unwrap();
                let text = flat_text(&layout);
                assert!(text.contains(&format!("{native} 42")) && text.contains(&format!("{generated} 84")), "{text}");
            }
            snap.native_fps = None;
            let layout = compute_perf_hud_layout(PerfOverlayLevel::FullVertical, &snap, viewport_1080p(), HudCorner::TopLeft, locale).unwrap();
            let text = flat_text(&layout);
            assert!(text.contains(&format!("{native} --")) && text.contains(&format!("{generated} 84")), "{text}");
            assert!(!text.contains(&format!("{native} 84")));
        }
    }

    #[test]
    fn m26b_short_hud_keeps_current_readings_across_level_and_launch_changes() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(pos2(3.25, 7.75), vec2(260.0, 62.0));
        let old = HudObservation {
            launch: (7, 3), native_mfps: Some(71_000), output_mfps: None,
            generated: None, direct: None, upscale: Default::default(),
        };
        let next = HudObservation { launch: (7, 4), native_mfps: Some(41_000), ..old };
        for (level, receipt, launch, expected) in [
            (PerfOverlayLevel::FpsOnly, old, old.launch, Some("71")),
            (PerfOverlayLevel::HorizontalBar, old, old.launch, Some("71")),
            (PerfOverlayLevel::DetailVertical, old, old.launch, Some("71")),
            (PerfOverlayLevel::FullVertical, old, old.launch, Some("71")),
            (PerfOverlayLevel::FullVertical, old, next.launch, Some(MISSING_METRIC)),
            (PerfOverlayLevel::FullVertical, next, next.launch, Some("41")),
            (PerfOverlayLevel::Off, next, next.launch, None),
            (PerfOverlayLevel::DetailVertical, next, (0, 0), Some(MISSING_METRIC)),
        ] {
            let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.5);
            let mut output = ctx.run_ui(raw, |ui| {
                let ctx = ui.ctx();
                super::super::level_hud::publish_native_passive_text_factor(ctx, 1.5);
                stage_standalone_observation(ctx, Some(receipt));
                let draw = paint_with_staged_observation(ctx, || {
                    paint_perf_hud_with_observation(
                        ctx, level, &PerfHudSnapshot::default(), HudCorner::TopLeft,
                        HudLocale::En, managed_standalone_observation(ctx, launch),
                        launch.0 != 0 && launch.1 != 0,
                    )
                });
                assert_eq!(draw.is_some(), expected.is_some());
                if let Some(draw) = draw {
                    assert!(viewport.contains_rect(draw.panel_rect));
                    assert!(draw.panel_rect.contains_rect(hud_text_rect(&draw)));
                    assert!(draw.rows[0].joined().contains(expected.unwrap()));
                    if level >= PerfOverlayLevel::DetailVertical {
                        assert!(draw.rows.len() > 1);
                        assert!(draw.sparkline_rect.is_none());
                    }
                }
            });
            textures.finish(&mut output);
            let painted = |candidate| output.shapes.iter().any(|shape| match &shape.shape {
                egui::Shape::Text(text) => text.galley.text() == candidate,
                _ => false,
            });
            assert_eq!(painted("Native FPS"), expected.is_some(), "{level:?}, {launch:?}");
            if let Some(expected) = expected {
                assert!(painted(expected), "{level:?}, {launch:?}");
            }
            assert_eq!(painted("71"), expected == Some("71"));
            assert_eq!(painted("41"), expected == Some("41"));
        }
    }

    #[test]
    fn m28o_live_hud_short_output_preserves_gameplay_rows_and_recovers_full_layout() {
        let ctx = egui::Context::default();
        let mut snap = sample_snapshot();
        snap.framegen_output_fps = Some(119.0);
        snap.generated_frames = Some(96);
        snap.upscale.active = Some(true);
        let labels = labels_for(HudLocale::En);
        for level in [PerfOverlayLevel::DetailVertical, PerfOverlayLevel::FullVertical] {
            let mut original = None;
            for height in [540.0, 79.0, 540.0] {
                let viewport = Rect::from_min_size(pos2(3.25, 7.75), vec2(600.0, height));
                let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.25);
                let mut layout = None;
                let mut output = ctx.run_ui(raw, |ui| {
                    let ctx = ui.ctx();
                    super::super::level_hud::publish_native_passive_text_factor(ctx, 1.25);
                    layout = paint_perf_hud_with_observation(ctx, level, &snap, HudCorner::TopRight,
                        HudLocale::En, None, true);
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                let layout = layout.unwrap();
                let is_short = height < 100.0;
                assert_eq!(layout.sparkline_rect.is_none(), is_short, "{level:?}, {height}");
                assert!(viewport.expand(0.001).contains_rect(layout.panel_rect));
                let some_reading = |want: &str| output.shapes.iter().any(|s|
                    matches!(&s.shape, Shape::Text(t) if t.galley.text() == want));
                for label in [labels.native_fps, labels.frametime, labels.cpu, labels.gpu, labels.battery] {
                    assert!(some_reading(label), "lost {label}: {level:?}, {height}");
                }
                if is_short {
                    assert!(layout.rows.len() < original.as_ref().map_or(0, |(rows, _)| *rows));
                } else if let Some((rows, rect)) = original {
                    assert_eq!((layout.rows.len(), layout.panel_rect), (rows, rect));
                } else {
                    original = Some((layout.rows.len(), layout.panel_rect));
                }
            }
        }
    }

    #[test]
    fn visible_qam_receipt_cannot_bleed_into_other_game_exit_or_later_hud_frame() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut first = ctx.run_ui(egui::RawInput::default(), |ui| {
            let sample = HudObservation { launch: (7, 3), native_mfps: Some(50000), output_mfps: None,
                generated: None, direct: None, upscale: Default::default() };
            publish_hud_observation(ui.ctx(), Some(sample));
            assert_eq!(visible_hud_observation(ui.ctx(), 7).map(|s| s.launch), Some((7, 3)));
            assert!(visible_hud_observation(ui.ctx(), 8).is_none());
            assert!(visible_hud_observation(ui.ctx(), 0).is_none());
        });
        textures.finish(&mut first);
        let mut next = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(visible_hud_observation(ui.ctx(), 7).is_none());
        });
        textures.finish(&mut next);
    }

    #[test]
    fn w35_managed_rate_is_launch_scoped_and_never_enters_the_frame_history() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let launch = (7, 3);
        let receipt = HudObservation {
            launch,
            native_mfps: Some(41_000),
            output_mfps: Some(84_000),
            generated: Some(5),
            direct: None,
            upscale: Default::default(),
        };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport_1080p()), ..Default::default() }, |ui| {
            let ctx = ui.ctx();
            publish_hud_observation(ctx, Some(receipt));
            assert!(managed_standalone_observation(ctx, launch).is_none());
            for level in PerfOverlayLevel::ALL {
                stage_standalone_observation(ctx, Some(receipt));
                paint_with_staged_observation(ctx, || {
                    let observed = managed_standalone_observation(ctx, launch).unwrap();
                    for other in [(7, 4), (8, 3), (7, 0)] {
                        assert!(managed_standalone_observation(ctx, other).is_none());
                    }
                    let snapshot = PerfHudSnapshot::default();
                    let rates = HudRates::from_snapshot(&snapshot, Some(observed));
                    assert_eq!(rates.native_fps, Some(41.0));
                    assert_eq!(rates.framegen_output_fps, Some(84.0));
                    assert_eq!(snapshot.sanitized_frametime_ms(), None);
                    assert!(snapshot.frametime_history.stats().is_none());
                    let draw = paint_perf_hud_with_observation(
                        ctx, level, &PerfHudSnapshot::default(), HudCorner::TopLeft,
                        HudLocale::En, Some(observed), true,
                    );
                    assert_eq!(draw.is_some(), level.is_visible());
                    if let Some(draw) = draw {
                        let text = flat_text(&draw);
                        assert!(text.contains("Native FPS 41"), "{text}");
                        assert_eq!(text.contains("≈24.4 ms"), level != PerfOverlayLevel::FpsOnly, "{text}");
                        if level == PerfOverlayLevel::FullVertical {
                            assert!(text.contains("FT Range --"), "{text}");
                            let mut measured = PerfHudSnapshot::default();
                            measured.push_frametime(8.0);
                            measured.push_frametime(20.0);
                            let direct = HudRates::from_snapshot(&measured, Some(observed));
                            let layout = layout_with_pack(level, &measured, measured.pack, viewport_1080p(),
                                HudCorner::TopLeft, HudLocale::En, direct, window_interval_ms(direct.native_fps)).unwrap();
                            let actual = flat_text(&layout);
                            assert!(actual.contains("FT 20.0 ms"), "{actual}");
                            assert!(actual.contains("FT Range 8.0/14.0/20.0 ms"), "{actual}");
                            assert!(!actual.contains("≈"), "{actual}");
                            assert_eq!(measured.frametime_history.len(), 2);
                        }
                    }
                });
                assert!(managed_standalone_observation(ctx, launch).is_none());
            }
            let missing = HudRates::from_snapshot(&PerfHudSnapshot::default(), Some(HudObservation {
                native_mfps: None, ..receipt
            }));
            assert_eq!(missing.native_fps, None);
            assert!(window_interval_ms(missing.native_fps).is_none());
            let stopped = HudRates::from_snapshot(&PerfHudSnapshot::default(), Some(HudObservation {
                native_mfps: Some(0), ..receipt
            }));
            assert_eq!(stopped.native_fps, Some(0.0));
            assert!(window_interval_ms(stopped.native_fps).is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_lsfg_rotation_hud_keeps_clock_domains_and_notice_bounds_across_off() {
        let mut snap = PerfHudSnapshot {
            native_fps: Some(90.0), // independent hook accepted-present rate
            ..Default::default()
        };
        snap.push_frametime(8.0);
        snap.push_frametime(16.0);
        let base = HudObservation {
            launch: (7, 3),
            native_mfps: None,
            output_mfps: Some(29),
            generated: None,
            direct: Some(false),
            upscale: Default::default(),
        };
        let live = HudObservation {
            native_mfps: Some(41_000), output_mfps: Some(80_000),
            generated: Some(u64::MAX), ..base
        };
        let paused = HudObservation { native_mfps: Some(0), output_mfps: Some(0), ..base };
        let counter_only = HudObservation { output_mfps: None, generated: Some(0), ..base };
        assert_eq!(HudRates::from_snapshot(&snap, Some(counter_only)).native_fps, None);
        assert_eq!(HudRates::from_snapshot(&snap, None).native_fps, Some(90.0));
        for factor in [1.0_f32, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let viewport = Rect::from_min_size(pos2(21.25, 14.5), vec2(930.0, 620.0));
            for level in PerfOverlayLevel::ALL.into_iter().filter(|level| level.is_visible()) {
                for (draw_level, sample, native, output) in [
                    (level, live, "Native FPS 41", "FrameGen Out 80 FPS"),
                    (level, paused, "Native FPS 0", "Output FPS 0"),
                    (PerfOverlayLevel::Off, live, "", ""),
                    (level, base, "Native FPS --", "Output FPS 0.029"),
                ] {
                    let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(factor);
                    let mut out = ctx.run_ui(raw, |ui| {
                        let vp = ui.ctx().content_rect().intersect(ui.clip_rect());
                        crate::shell::set_steam_chrome_footprint(ui.ctx(), vp, factor, None, false);
                        let top = Rect::from_min_size(vp.min, vec2(190.0, 62.0));
                        let bottom = Rect::from_min_max(vp.max - vec2(190.0, 114.0), vp.max);
                        let layout = with_native_passive_hud_paint(ui, Some(top), Some(bottom), || {
                            paint_perf_hud_with_observation(ui.ctx(), draw_level, &snap,
                                HudCorner::BottomRight, HudLocale::En, Some(sample), true)
                        });
                        if !draw_level.is_visible() {
                            assert!(layout.is_none());
                            return;
                        }
                        let layout = layout.unwrap();
                        let text = flat_text(&layout);
                        assert!(text.contains(native) && text.contains(output), "{factor} {draw_level:?} {text}");
                        assert!(!text.contains("Native FPS 90") && !text.contains('≈'), "{text}");
                        assert_eq!(text.contains("FrameGen Out"), sample.generated.is_some());
                        let margin = (14.0 * layout.scale).round().min(vp.width().min(vp.height()) * 0.25);
                        assert!(hud_safe_viewport(vp, margin).expand(0.001).contains_rect(layout.panel_rect));
                        assert!(!top.intersect(layout.panel_rect).is_positive());
                        assert!(!bottom.intersect(layout.panel_rect).is_positive());
                        if draw_level == PerfOverlayLevel::FullVertical {
                            assert!(text.contains("FT Range 8.0/12.0/16.0 ms"), "{text}");
                        }
                    });
                    textures.finish(&mut out);
                    for shape in &out.shapes {
                        if let Shape::Text(text) = &shape.shape {
                            assert!(shape.clip_rect.expand(1.0).contains_rect(text.visual_bounding_rect()));
                        }
                    }
                }
            }
        }
        assert_eq!(snap.frametime_history.len(), 2);
        assert_eq!(snap.sanitized_frametime_ms(), Some(16.0));
    }


    #[test]
    fn w51_receipt_projection_keeps_real_history_and_clears_old_output() {
        let mut snapshot = sample_snapshot();
        snapshot.native_fps = Some(62.0);
        snapshot.framegen_output_fps = Some(120.0);
        snapshot.generated_frames = Some(77);
        snapshot.direct_scanout = Some(true);
        snapshot.frametime_history.clear();
        for ms in [8.0, 500.0, 16.0] { snapshot.push_frametime(ms); }
        let rates = HudRates::from_snapshot(&snapshot, Some(HudObservation {
            launch: (7, 3), native_mfps: None, output_mfps: None, generated: None,
            direct: None, upscale: Default::default(),
        }));
        assert_eq!(rates.native_fps, Some(62.0));
        assert!(rates.framegen_output_fps.is_none() && rates.generated_frames.is_none() && rates.direct_scanout.is_none());
        let layout = layout_with_pack(PerfOverlayLevel::FullVertical, &snapshot, snapshot.pack,
            viewport_1080p(), HudCorner::TopRight, HudLocale::En, rates,
            window_interval_ms(rates.native_fps)).unwrap();
        let text = flat_text(&layout);
        assert!(text.contains("Native FPS 62") && text.contains("Output FPS --"));
        assert!(text.contains("FT 16.0 ms") && text.contains("FT Range 8.0/174.7/500.0 ms"));
        assert!(!text.contains("FrameGen Out 120") && !text.contains("≈"));
        assert_eq!(snapshot.framegen_output_fps, Some(120.0));
        assert_eq!(snapshot.frametime_history.len(), 3);
        assert_eq!(snapshot.frametime_history.stats().unwrap().max_ms, 500.0);
    }

    #[test]
    fn hud_battery_level_gate_keeps_direction_and_expiry_on_the_same_ticket() {
        use std::time::Duration;
        let snapshot = PerfHudSnapshot { battery_percent: Some(91.0), ..Default::default() };
        let base = HudRates::from_snapshot(&snapshot, None);
        for level in [PerfOverlayLevel::Off, PerfOverlayLevel::FpsOnly] {
            let (rates, expiry) = base.with_host_battery(level, true, &snapshot, || panic!("L1 may not read"));
            assert!(rates.live_battery.is_none() && expiry.is_none());
        }
        for (charging, minutes) in [(false, 38), (true, 19)] {
            let battery = HudBatteryValues {
                percent: Some(42.0), pack: PackReadout::new(Some(12_000), Some(315), Some(charging), Some(charging)),
                eta_mins: Some(minutes), eta_charging: Some(charging),
            };
            for level in [PerfOverlayLevel::HorizontalBar, PerfOverlayLevel::DetailVertical, PerfOverlayLevel::FullVertical] {
                let (rates, expiry) = base.with_host_battery(level, true, &snapshot,
                    || Some((battery, Duration::from_secs(3))));
                assert_eq!(expiry, Some(Duration::from_secs(3)));
                for locale in [HudLocale::En, HudLocale::ZhCn] {
                    let layout = layout_with_pack(level, &snapshot, snapshot.pack, viewport_1080p(),
                        HudCorner::TopLeft, locale, rates, None).unwrap();
                    let text = flat_text(&layout);
                    let eta = format!("({}{})", if charging { "↑" } else { "↓" }, format_eta(Some(minutes), locale));
                    assert!(text.contains("42%") && !text.contains("91%") && text.contains("31.5"), "{text}");
                    assert_eq!(text.contains(&eta), level >= PerfOverlayLevel::DetailVertical, "{text}");
                }
            }
        }
        let held = PerfHudSnapshot { pack: PackReadout::new(Some(1200), None, Some(false), Some(false)), ..Default::default() };
        let (rates, expiry) = base.with_host_battery(PerfOverlayLevel::FullVertical, true, &held,
            || panic!("cannot complete a partial snapshot from another ticket"));
        assert!(rates.live_battery.is_none() && expiry.is_none());
        let (rates, expiry) = base.with_host_battery(PerfOverlayLevel::FullVertical, true, &snapshot, || None);
        assert!(rates.live_battery.is_none() && expiry.is_none());
    }

    #[test]
    fn w51_invalid_preferred_power_keeps_valid_terminal_and_temperature() {
        let pack = PackReadout { system_power_watts: Some(f32::NAN),
            terminal_watts: Some(12.5), temp_tenths_c: Some(310), charging: Some(false),
            ..Default::default() };
        let reading = pack.text().unwrap();
        assert!(reading.contains("↓12.5\u{00a0}W") && reading.contains("31.0\u{00a0}°C"), "{reading}");
        let invalid = PackReadout { terminal_watts: Some(-1.0), ..pack };
        assert_eq!(invalid.text().as_deref(), Some("31.0\u{00a0}°C"));
        let measured_zero = PackReadout { system_power_watts: Some(0.0), ..pack };
        assert!(measured_zero.text().unwrap().contains("0.0\u{00a0}W"));
    }

    #[test]
    fn w35_sgsr_is_an_independent_measured_row_in_each_detailed_hud() {
        let mut snap = sample_snapshot();
        snap.upscale = UpscaleReadout { active: Some(true), render: Some((1280,720)), output: Some((1920,1080)) };
        snap.native_fps = Some(41.0);
        for level in [PerfOverlayLevel::DetailVertical, PerfOverlayLevel::FullVertical] {
            let show = |s: &PerfHudSnapshot| flat_text(&compute_perf_hud_layout(level, s, viewport_1080p(), HudCorner::TopLeft, HudLocale::En).unwrap());
            let text = show(&snap);
            for value in ["Native FPS 41", "SGSR On · 1280×720 → 1920×1080", "Output FPS --", "Generated frames --", "Direct scanout --"] {
                assert!(text.contains(value), "{text}");
            }
            assert!(show(&PerfHudSnapshot::default()).contains("SGSR --"));
        }
        assert_eq!(UpscaleReadout { active: Some(false), ..Default::default() }.text(i18n::Lang::English,"--"), "Off");
    }

    #[test]
    fn discarded_qam_or_standalone_pass_does_not_supply_retained_hud() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let launch = (7, 3);
            if ctx.current_pass_index() == 0 {
                let obs = HudObservation { launch, native_mfps: Some(60_000), output_mfps: Some(120_000),
                    generated: Some(5), direct: None, upscale: Default::default() };
                publish_hud_observation(ctx, Some(obs));
                stage_standalone_observation(ctx, Some(obs));
                assert_eq!(visible_hud_observation(ctx, launch.0).unwrap().generated, Some(5));
                ctx.request_discard("synthetic HUD relayout");
            } else {
                assert!(visible_hud_observation(ctx, launch.0).is_none());
                paint_with_staged_observation(ctx, || assert!(managed_standalone_observation(ctx, launch).is_none()));
            }
        });
        textures.finish(&mut out);
        assert_eq!(out.platform_output.num_completed_passes, 2);
    }

    #[test]
    fn w35_standalone_sgsr_receipt_is_consumed_only_inside_its_paint_scope() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut frame_output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            let sample = HudObservation { launch: (7,3), native_mfps: Some(41000), output_mfps: None,
                generated: None, direct: None, upscale: UpscaleReadout { active: Some(true), ..Default::default() } };
            stage_standalone_observation(ctx, Some(sample));
            assert!(visible_hud_observation(ctx, 7).is_none());
            paint_with_staged_observation(ctx, || {
                assert_eq!(visible_hud_observation(ctx, 7).unwrap().upscale.active, Some(true));
                assert!(visible_hud_observation(ctx, 8).is_none());
            });
            assert!(visible_hud_observation(ctx, 7).is_none());
            paint_with_staged_observation(ctx, || assert!(visible_hud_observation(ctx, 7).is_none()));
        });
        textures.finish(&mut frame_output);
    }

    #[test]
    fn detailed_reports_four_separate_metrics_and_never_guesses_direct_or_generated() {
        let mut snap = sample_snapshot();
        snap.native_fps = Some(42.0);
        snap.framegen_output_fps = Some(77.0);
        snap.generated_frames = Some(123);
        snap.direct_scanout = Some(false);
        for level in [PerfOverlayLevel::DetailVertical, PerfOverlayLevel::FullVertical] {
            let show = |snap: &PerfHudSnapshot| flat_text(&compute_perf_hud_layout(level, snap, viewport_1080p(),
                HudCorner::TopLeft, HudLocale::En).unwrap());
            let s = show(&snap);
            for v in ["Native FPS 42", "FrameGen Out 77", "Generated frames 123", "Direct scanout No"] {
                assert!(s.contains(v), "{s}");
            }
            let missing = show(&PerfHudSnapshot { native_fps: Some(42.0), scanout_mode: Some("In-Game Hook".into()),
                ..Default::default() });
            for v in ["Output FPS --", "Generated frames --", "Direct scanout --"] { assert!(missing.contains(v), "{missing}"); }
        }
    }

    #[test]
    fn p06d_05_hud_layout_separates_native_and_generated_rates_without_overlap() {
        let mut snap = sample_snapshot();
        snap.native_fps = Some(41.0);
        snap.framegen_output_fps = Some(0.0);
        assert_eq!(snap.sanitized_framegen_fps(), Some(0.0));
        assert_eq!(snap.sanitized_native_fps(), Some(41.0));
        snap.framegen_output_fps = Some(83.0);
        snap.generated_frames = Some(u64::MAX);
        snap.direct_scanout = Some(true);
        let levels = [PerfOverlayLevel::FpsOnly, PerfOverlayLevel::HorizontalBar,
            PerfOverlayLevel::DetailVertical, PerfOverlayLevel::FullVertical];
        for screen in [vec2(640.0, 360.0), vec2(1280.0, 720.0)] {
            for locale in [HudLocale::En, HudLocale::from_lang(i18n::Lang::French), HudLocale::ZhCn] {
                let l = labels_for(locale);
                let direct = label_for!(locale.lang(), t!("Direct scanout"));
                let yes = label_for!(locale.lang(), t!("Yes"));
                let expected = [l.native_fps, "41", l.framegen_fps, "83 FPS", direct, yes];
                for level in levels {
                    let vp = Rect::from_min_size(Pos2::ZERO, screen);
                    let mut layout = compute_perf_hud_layout(level, &snap, vp, HudCorner::TopLeft, locale).unwrap();
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(vp), ..Default::default() },
                        |ui| {
                            reflow_hud_rows(ui.ctx(), &mut layout, vp, HudCorner::TopLeft);
                            paint_layout_contents(ui.painter(), &layout, &snap);
                        });
                    textures.finish(&mut output);
                    let mut seen = Vec::new();
                    for clipped in &output.shapes {
                        if let Shape::Text(text) = &clipped.shape {
                            let label = text.galley.text().trim();
                            if !expected.contains(&label) { continue; }
                            let rect = Rect::from_min_size(text.pos, text.galley.size());
                            assert!(!text.galley.elided && clipped.clip_rect.expand(1.0).contains_rect(rect),
                                "{level:?}/{locale:?}: clipped {label:?}");
                            if let Some(spark) = layout.sparkline_rect {
                                assert!(!spark.intersect(rect).is_positive(), "plot overlaps {label:?}");
                            }
                            for (_, previous) in &seen {
                                let overlap = rect.intersect(*previous);
                                assert!(overlap.width() <= 1.0 || overlap.height() <= 1.0,
                                    "{level:?}/{locale:?}: overlap at {label:?}");
                            }
                            seen.push((label, rect));
                        }
                    }
                    assert!(expected.iter().all(|wanted| seen.iter().any(|(label, _)| label == wanted)),
                        "{level:?}/{locale:?}: incomplete metric labels/values: {seen:?}");
                }
            }
        }
    }

    #[test]
    fn w38_narrow_scaled_hud_preserves_whole_telemetry_and_bounds() {
        let mut snap = sample_snapshot();
        snap.native_fps = Some(240.0);
        snap.framegen_output_fps = Some(480.0);
        snap.generated_frames = Some(u64::MAX);
        snap.direct_scanout = Some(false);
        snap.scanout_mode = Some("长进程显示名/".repeat(48));
        snap.pack = PackReadout::new(Some(123_456), Some(423), Some(true), Some(true));
        snap.cpu_temp_c = Some(0.0); // invalid host sentinel, not an observed 0°C
        snap.cpu_percent = Some(0.0); // real measured zero load is retained
        snap.gpu_temp_c = Some(73.0);

        for dpi in [1.0, 1.25, 1.42, 1.5] {
            for level in PerfOverlayLevel::ALL.into_iter().filter(|l| l.is_visible()) {
                let vp = Rect::from_min_size(Pos2::ZERO, vec2(480.0, 320.0) / dpi);
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut raw = egui::RawInput { screen_rect: Some(vp), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpi);
                let mut layout = compute_perf_hud_layout(level, &snap, vp, HudCorner::BottomRight, HudLocale::ZhCn).unwrap();
                let mut output = ctx.run_ui(raw, |ui| {
                    reflow_hud_rows(ui.ctx(), &mut layout, vp, HudCorner::BottomRight);
                    paint_layout_contents(ui.painter(), &layout, &snap);
                });
                textures.finish(&mut output);
                assert!(vp.contains_rect(layout.panel_rect), "{dpi} {level:?}");
                let rect = hud_text_rect(&layout);
                let mut rendered = Vec::new();
                let mut long_text_elided = false;
                let mut complete_scanout_label = false;
                let scanout_label = labels_for(HudLocale::ZhCn).scanout;
                for shape in output.shapes {
                    if let Shape::Text(text) = shape.shape {
                        let ink = text.galley.rect.translate(text.pos.to_vec2());
                        assert!(rect.expand(1.0).contains_rect(ink), "{dpi} {level:?} {ink:?}");
                        if let Some(plot) = layout.sparkline_rect {
                            assert!(!plot.intersect(ink).is_positive(), "{dpi} {level:?}");
                        }
                        assert!(!rendered.iter().any(|(_, old): &(String, Rect)| {
                            let overlap = old.intersect(ink);
                            overlap.width() > 1.0 && overlap.height() > 1.0
                        }), "{dpi} {level:?} {ink:?}");
                        if text.galley.text().starts_with("长进程显示名/") {
                            long_text_elided = text.galley.elided;
                        }
                        if text.galley.text() == scanout_label && !text.galley.elided {
                            complete_scanout_label = true;
                        }
                        rendered.push((text.galley.text().to_owned(), ink));
                    }
                }
                let found = |needle: &str| rendered.iter().any(|(text, _)| text.contains(needle));
                assert!(found("240") && found("480"), "{dpi} {level:?} {rendered:?}");
                if level != PerfOverlayLevel::FpsOnly {
                    assert!(found("123.5\u{00a0}W") && found("42.3\u{00a0}°C"),
                        "{dpi} {level:?} {rendered:?}");
                    assert!(found("0% --") && found("73°C") && !found("0°C"),
                        "{dpi} {level:?} {rendered:?}");
                }
                if level == PerfOverlayLevel::FullVertical {
                    assert!(found("18446744073709551615") && long_text_elided, "{dpi} {rendered:?}");
                    assert!(complete_scanout_label, "{dpi} {level:?}: lost scanout label");
                }
                if dpi == 1.5 && level == PerfOverlayLevel::HorizontalBar {
                    assert!(layout.rows.len() > 1, "narrow localized bar must wrap");
                }
            }
        }
    }

    #[test]
    fn output_does_not_claim_generated_frames_and_short_cards_fit_all_rows() {
        let mut snap = sample_snapshot();
        snap.native_fps = Some(100.0);
        snap.framegen_output_fps = Some(200.0);
        snap.battery_eta_mins = Some(19 * 60 + 58);
        for screen in [vec2(300.0, 145.0), vec2(1280.0, 720.0), vec2(1353.0, 761.0)] {
            let viewport = Rect::from_min_size(pos2(23.0, 29.0), screen);
            for level in PerfOverlayLevel::ALL.into_iter().filter(|level| level.is_visible()) {
                for count in [None, Some(0), Some(u64::MAX)] {
                    snap.generated_frames = count;
                    let hud = compute_perf_hud_layout(level, &snap, viewport, HudCorner::BottomRight, HudLocale::En).unwrap();
                    let text = flat_text(&hud);
                    assert!(text.contains("Native FPS 100"), "{text}");
                    assert!(text.contains(if count == Some(u64::MAX) { "FrameGen Out 200" } else { "Output FPS 200" }), "{text}");
                    assert_eq!(text.contains("FrameGen Out"), count == Some(u64::MAX), "{text}");
                    assert!(viewport.contains_rect(hud.panel_rect));
                    assert!(hud.panel_rect.contains_rect(hud.content_rect));
                    let end = hud.content_rect.top() + hud.rows.len() as f32 * hud.row_height;
                    assert!(end <= hud.content_rect.bottom() + 0.001);
                    if level >= PerfOverlayLevel::DetailVertical {
                        if let Some(plot) = hud.sparkline_rect {
                            assert!(plot.top() > end);
                        }
                        if screen.y == 145.0 && level == PerfOverlayLevel::FullVertical {
                            assert!(hud.sparkline_rect.is_none());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w45_lost_frametime_receipt_releases_plot_space_without_claiming_measurement() {
        for dpi in [1.0, 1.25, 1.5] {
            let viewport = Rect::from_min_size(pos2(10.0, 20.0), vec2(480.0, 600.0) / dpi);
            let mut snapshot = sample_snapshot();
            snapshot.native_fps = Some(60.0);
            for level in [
                PerfOverlayLevel::HorizontalBar,
                PerfOverlayLevel::DetailVertical,
                PerfOverlayLevel::FullVertical,
            ] {
                let measured = compute_perf_hud_layout(
                    level, &snapshot, viewport, HudCorner::BottomRight, HudLocale::En,
                ).unwrap();
                assert!(measured.sparkline_rect.is_some());

                // This is the snapshot the production paint receives when the
                // scoped present window disappears, even if FPS is still valid.
                let mut lost = snapshot.clone();
                lost.frametime_ms = None;
                lost.frametime_history.clear();
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpi);
                let mut painted = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    painted = paint_perf_hud_with_observation(
                        ui.ctx(), level, &lost, HudCorner::BottomRight, HudLocale::En, None, true,
                    );
                });
                textures.finish(&mut out);
                let layout = painted.unwrap();
                assert!(layout.sparkline_rect.is_none());
                assert_eq!(hud_text_rect(&layout), layout.content_rect);
                assert_eq!(lost.sanitized_frametime_ms(), None);
                let labels = flat_text(&layout);
                assert!(labels.contains("Native FPS 60") && labels.contains("≈16.7 ms"), "{labels}");
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                    Shape::Text(text) if text.galley.text().contains("\u{00a0}W"))));
                assert_eq!(lost.frametime_history.len(), 0);
                if level != PerfOverlayLevel::HorizontalBar {
                    assert!(layout.panel_rect.height() < measured.panel_rect.height());
                }
            }
            // A fresh next interval admits the real graph again, never the estimate.
            snapshot.frametime_history.clear();
            snapshot.push_frametime(17.0);
            let restored = compute_perf_hud_layout(
                PerfOverlayLevel::FullVertical, &snapshot, viewport, HudCorner::TopLeft, HudLocale::En,
            ).unwrap();
            assert!(restored.sparkline_rect.is_some());
            assert_eq!(snapshot.sanitized_frametime_ms(), Some(17.0));
        }
    }

    #[test]
    fn w38_plot_keeps_arrival_order_and_never_borrows_short_row_space() {
        let mut snap = PerfHudSnapshot::default();
        for sample in [20.0, 8.0, 16.0] {
            snap.push_frametime(sample);
        }
        let narrow = Rect::from_min_size(pos2(40.0, 50.0), vec2(290.0, 148.0));
        let compact = compute_perf_hud_layout(PerfOverlayLevel::FullVertical, &snap, narrow,
            HudCorner::BottomRight, HudLocale::ZhCn).unwrap();
        assert!(narrow.contains_rect(compact.panel_rect));
        assert!(compact.sparkline_rect.is_none(), "text takes priority on a short viewport");
        let full = compute_perf_hud_layout(PerfOverlayLevel::FullVertical, &snap, viewport_1080p(),
            HudCorner::TopLeft, HudLocale::ZhCn).unwrap();
        let points = snap.frametime_history.sparkline_points(full.sparkline_rect.unwrap());
        assert_eq!(points.len(), 3);
        assert!(points.windows(2).all(|pair| pair[0].x < pair[1].x));
        assert!(points[0].y < points[2].y && points[2].y < points[1].y);
    }

    #[test]
    fn native_fps_and_framegen_output_fps_stay_strictly_separate() {
        let vp = viewport_1080p();
        let mut snap = sample_snapshot();
        snap.native_fps = Some(45.0);
        snap.framegen_output_fps = Some(90.0);
        snap.generated_frames = Some(1);

        for level in [
            PerfOverlayLevel::FpsOnly,
            PerfOverlayLevel::HorizontalBar,
            PerfOverlayLevel::DetailVertical,
            PerfOverlayLevel::FullVertical,
        ] {
            let zh = compute_perf_hud_layout(level, &snap, vp, HudCorner::TopLeft, HudLocale::ZhCn).unwrap();
            let zh_text = flat_text(&zh);
            assert!(zh_text.contains("原生 FPS 45"), "level={level:?}, text={zh_text}");
            assert!(zh_text.contains("插帧输出 90"), "level={level:?}, text={zh_text}");

            let en = compute_perf_hud_layout(level, &snap, vp, HudCorner::TopLeft, HudLocale::En).unwrap();
            let en_text = flat_text(&en);
            assert!(en_text.contains("Native FPS 45"), "level={level:?}, text={en_text}");
            assert!(en_text.contains("FrameGen Out 90"), "level={level:?}, text={en_text}");
        }

        // If native FPS is missing/NaN while framegen FPS is present, framegen MUST NOT fill native FPS.
        snap.native_fps = Some(f32::NAN);
        snap.framegen_output_fps = Some(120.0);
        let l4 = compute_perf_hud_layout(PerfOverlayLevel::FullVertical, &snap, vp, HudCorner::TopLeft, HudLocale::ZhCn)
            .unwrap();
        let l4_text = flat_text(&l4);
        assert!(l4_text.contains("原生 FPS --"), "text={l4_text}");
        assert!(l4_text.contains("插帧输出 120"), "text={l4_text}");
    }

    #[test]
    fn w52_host_ram_only_fills_managed_l4_and_does_not_populate_vram() {
        use std::time::Duration;

        let snap = PerfHudSnapshot::default();
        let ttl = Duration::from_secs(9);
        let rates = HudRates::from_snapshot(&snap, None);
        for level in PerfOverlayLevel::ALL {
            if level != PerfOverlayLevel::FullVertical {
                let (unchanged, deadline) = rates.with_host_ram(level, true, || panic!("lower level read RAM"));
                assert_eq!((unchanged.ram_mib, deadline), ((None, None), None));
            }
        }
        let (unmanaged, deadline) = rates.with_host_ram(PerfOverlayLevel::FullVertical, false, || {
            panic!("unmanaged HUD read RAM");
        });
        assert_eq!((unmanaged.ram_mib, deadline), ((None, None), None));
        let (live, deadline) = rates.with_host_ram(PerfOverlayLevel::FullVertical, true, || Some(((0, 16), ttl)));
        assert_eq!(deadline, Some(ttl), "RAM alone must schedule withdrawal");
        let layout = layout_with_pack(PerfOverlayLevel::FullVertical, &snap, snap.pack, viewport_1080p(),
            HudCorner::TopLeft, HudLocale::En, live, None).unwrap();
        let metric = |label: &str| layout.rows.iter().flat_map(|row| &row.segments)
            .find(|segment| segment.label == label).unwrap();
        assert_eq!((metric("RAM").value.as_str(), metric("RAM").tone), ("0/16 MiB", MetricTone::Normal));
        assert_eq!((metric("VRAM").value.as_str(), metric("VRAM").tone), (MISSING_METRIC, MetricTone::Muted));
        assert_eq!((snap.ram_used_mib, snap.ram_total_mib), (None, None));
    }

    #[test]
    fn w52_host_ram_keeps_game_values_and_expires_without_leaving_a_resident_value() {
        use std::time::Duration;

        for (used, total) in [(Some(0), Some(16)), (Some(8), None), (None, Some(16))] {
            let snap = PerfHudSnapshot { ram_used_mib: used, ram_total_mib: total, ..Default::default() };
            let (rates, deadline) = HudRates::from_snapshot(&snap, None).with_host_ram(
                PerfOverlayLevel::FullVertical, true, || panic!("borrowed host data over game data"),
            );
            assert_eq!((rates.ram_mib, deadline), ((used, total), None));
        }
        let snap = PerfHudSnapshot::default();
        let fresh = Duration::from_millis(1);
        for (ticket, expected, tone, expected_deadline) in [
            (Some(((0, 16), fresh)), "0/16 MiB", MetricTone::Normal, Some(fresh)),
            (Some(((0, 16), Duration::ZERO)), MISSING_METRIC, MetricTone::Muted, None),
            (None, MISSING_METRIC, MetricTone::Muted, None),
        ] {
            let (rates, deadline) = HudRates::from_snapshot(&snap, None)
                .with_host_ram(PerfOverlayLevel::FullVertical, true, || ticket);
            assert_eq!(deadline, expected_deadline);
            let layout = layout_with_pack(PerfOverlayLevel::FullVertical, &snap, snap.pack, viewport_1080p(),
                HudCorner::TopLeft, HudLocale::En, rates, None).unwrap();
            let ram = layout.rows.iter().flat_map(|row| &row.segments)
                .find(|metric| metric.label == "RAM").unwrap();
            assert_eq!((ram.value.as_str(), ram.tone), (expected, tone));
        }
    }

    #[test]
    fn nan_infinite_and_missing_metrics_fallback_to_dash_without_panics() {
        let vp = viewport_1080p();
        let mut bad = PerfHudSnapshot {
            native_fps: Some(f32::NAN),
            framegen_output_fps: Some(f32::INFINITY),
            generated_frames: None,
            upscale: Default::default(),
            direct_scanout: None,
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
            host_sensors: None,
            battery_percent: Some(f32::NAN),
            pack: PackReadout { terminal_watts: Some(-5.0), ..Default::default() },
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
        let text = flat_text(&layout);
        assert!(text.contains("原生 FPS --"));
        assert!(!text.contains("插帧输出"));
        assert!(text.contains("帧时 --"));
        assert!(text.contains("CPU -- --"));
        assert!(text.contains("GPU -- --"));
        assert!(text.contains("RAM --"));
        assert!(text.contains("VRAM --"));
        assert!(text.contains("电池 -- -- (--)"));
        assert!(text.contains("扫描输出 --"));
    }

    #[test]
    fn frametime_ring_eviction_and_sparkline_bounds() {
        let mut ring = FrametimeRing::new(4);
        for ms in [10.0, 16.0, 20.0, 25.0, 30.0] {
            ring.push(ms);
        }
        assert_eq!(ring.len(), 4);
        assert_eq!(ring.samples.iter().copied().collect::<Vec<_>>(), vec![16.0, 20.0, 25.0, 30.0]);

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
    fn m25l_fast_graph_retains_actual_samples_and_recovers_after_a_stall() {
        let mut history = FrametimeRing::new(8);
        let fast = [7.6, 8.3, 8.2, 8.9, 7.8, 8.3, 8.0, 8.4];
        for &ms in &fast[..7] {
            history.push(ms);
        }
        assert_eq!(history.sparkline_bounds().guide_ms, TARGET_60FPS_MS);
        history.push(fast[7]);
        let bounds = history.sparkline_bounds();
        assert_eq!(bounds.guide_ms, TARGET_120FPS_MS);
        assert_eq!(bounds.max_ms, TARGET_60FPS_MS);
        let plot = Rect::from_min_size(pos2(13.25, 9.75), vec2(86.0, 24.0));
        let points = history.sparkline_points(plot);
        let variance = points[0].y - points[3].y;
        let normal_axis_variance = (8.9 - 7.6) / TARGET_30FPS_MS * plot.height();
        assert!(variance > 1.9 * normal_axis_variance);
        assert!(points.iter().all(|p| plot.contains(*p)));

        for invalid in [f32::NAN, f32::INFINITY, -1.0, 0.0, 10_001.0] {
            history.push(invalid);
        }
        assert_eq!(history.sparkline_bounds(), bounds);
        assert_eq!(history.latest(), Some(fast[7]));

        history.push(500.0);
        let stalled = history.sparkline_bounds();
        assert_eq!(stalled.max_ms, SPARKLINE_MAX_CEIL_MS);
        assert_eq!(stalled.guide_ms, TARGET_60FPS_MS);
        assert_eq!(history.stats().unwrap().max_ms, 500.0);
        assert_eq!(history.sparkline_points(plot).last().unwrap().y, plot.top());

        for ms in fast {
            history.push(ms);
        }
        assert_eq!(history.sparkline_bounds(), bounds);
        assert_eq!(history.sparkline_points(plot), points);
        history.clear();
        assert_eq!(history.sparkline_bounds().guide_ms, TARGET_60FPS_MS);
        assert!(history.sparkline_points(plot).is_empty());
    }

    #[test]
    fn m25l_rates_are_bounded_without_replacing_missing_native_with_output() {
        assert_eq!(format_fps(Some(f32::MIN_POSITIVE)), "<0.001");
        assert_eq!(format_fps(Some(0.000_99)), "<0.001");
        assert_eq!(format_fps(Some(0.001)), "0.001");
        assert_eq!(format_fps(Some(0.123_456_78)), "0.123");
        assert_eq!(format_fps(Some(0.500_01)), "0.5");
        assert_eq!(format_fps(Some(0.999_99)), "0.999");
        assert_eq!(format_fps(Some(0.0)), "0");
        assert_eq!(format_fps(Some(120.0)), "120");
        assert_eq!(format_fps(Some(1234.0)), "1234");
        assert_eq!(format_fps(Some(f32::NAN)), MISSING_METRIC);

        let snapshot = PerfHudSnapshot {
            native_fps: Some(120.0),
            ..Default::default()
        };
        let receipt = HudObservation {
            launch: (7, 9),
            native_mfps: None,
            output_mfps: Some(1_234_000),
            generated: Some(1),
            direct: None,
            upscale: Default::default(),
        };
        let rates = HudRates::from_snapshot(&snapshot, Some(receipt));
        for level in PerfOverlayLevel::ALL.into_iter().filter(|level| level.is_visible()) {
            let layout = layout_with_pack(
                level, &snapshot, snapshot.pack, viewport_1080p(), HudCorner::TopLeft,
                HudLocale::En, rates, window_interval_ms(rates.native_fps),
            ).unwrap();
            let text = flat_text(&layout);
            assert!(text.contains("Native FPS --"), "{level:?}: {text}");
            assert!(text.contains("FrameGen Out 1234 FPS"), "{level:?}: {text}");
            assert!(layout.sparkline_rect.is_none());
        }
    }

    #[test]
    fn w47_bar_reflows_graph_below_long_reading_without_changing_samples() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut snap = sample_snapshot();
        snap.gpu_percent = Some(100.0);
        snap.gpu_temp_c = Some(150.0);
        snap.frametime_history.clear();
        for ms in [TARGET_60FPS_MS, 120.0, 500.0, 8.0] { snap.push_frametime(ms); }
        let viewport = Rect::from_min_size(pos2(15.0, 20.0), vec2(360.0, 600.0));
        let mut layout = compute_perf_hud_layout(PerfOverlayLevel::HorizontalBar,
            &snap, viewport, HudCorner::TopRight, HudLocale::En).unwrap();
        let mut retained = String::new();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            let before = hud_text_rect(&layout).width();
            let full = layout.content_rect.width();
            let gpu = layout.rows[0].segments.iter_mut().find(|seg| seg.label == "GPU").unwrap();
            // Substitute only the displayed fixture label to model an expanded
            // localized provider name. Use actual measured glyph width.
            let font = FontId::monospace(layout.font_size);
            for n in 1..80 {
                let label = format!("GPU {}", "W".repeat(n));
                let need = ui.painter().layout_no_wrap(label.clone(), font.clone(), HUD_LABEL_COLOR).size().x
                    + (4.0 * layout.scale).round()
                    + ui.painter().layout_no_wrap(gpu.value.clone(), font.clone(), gpu.tone.color()).size().x + 2.0;
                if need > before + 2.0 && need <= full - 2.0 {
                    gpu.label = label.clone(); retained = label; break;
                }
            }
            assert!(!retained.is_empty(), "fixture must fit full width but not the side graph");
            reflow_hud_rows(ui.ctx(), &mut layout, viewport, HudCorner::TopRight);
            assert!(layout.bar_plot_below);
            let graph = layout.sparkline_rect.expect("tall view has room to retain the graph");
            assert!(hud_text_rect(&layout).bottom() < graph.top());
            assert!(viewport.contains_rect(layout.panel_rect));
            assert!(layout.content_rect.contains_rect(graph));
            paint_layout_contents(ui.painter(), &layout, &snap);
        });
        textures.finish(&mut out);
        let text: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
            Shape::Text(g) => Some(g),
            _ => None,
        }).collect();
        assert!(text.iter().any(|g| g.galley.text() == retained && !g.galley.elided));
        assert!(text.iter().any(|g| g.galley.text() == "100% 150°C" && !g.galley.elided));
        let plot = layout.sparkline_rect.unwrap();
        let peaks: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
            Shape::Circle(c) if c.fill == Color32::from_rgb(255, 184, 104) => Some((c.center, shape.clip_rect)),
            _ => None,
        }).collect();
        assert_eq!(peaks.len(), 2);
        assert!(peaks.iter().all(|(p, clip)| plot.contains(*p) && plot.contains_rect(*clip)));
        assert_eq!(snap.frametime_history.stats().unwrap().max_ms, 500.0);
        assert_eq!(snap.frametime_history.latest(), Some(8.0));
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
        let mut textures = crate::test_textures::FrameTextures::default();
        let vp = viewport_1080p();
        let snap = sample_snapshot();

        let mut painted_layout = None;
        let mut under_hovered = false;
        let mut has_shapes = false;
        for _ in 0..2 {
            let mut output = ctx.run_ui(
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
            textures.finish(&mut output);
            has_shapes = !output.shapes.is_empty();
        }

        let layout = painted_layout.expect("painted full HUD layout");
        assert!(layout.panel_rect.contains(pos2(30.0, 30.0)));
        assert!(has_shapes);
        // A paint-only layer leaves the underlying control and keyboard ownership alone.
        assert!(under_hovered);
        assert!(!ctx.egui_wants_keyboard_input());
    }

    #[test]
    fn current_locale_helper_renders_levels_0_through_4_with_ring_updates() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let vp = viewport_1080p();
        let mut snap = PerfHudSnapshot {
            native_fps: Some(60.0),
            ..Default::default()
        };
        snap.push_frametime(16.6);
        snap.push_frametime(16.8);
        assert_eq!(snap.frametime_history.len(), 2);

        let mut frame_output = ctx.run_ui(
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
        textures.finish(&mut frame_output);
    }

    #[test]
    fn w51_hud_slow_receipt_and_sensor_loss_repaint_at_fractional_origins() {
        assert_eq!(format_fps(Some(0.001)), "0.001");
        assert_eq!(format_fps(Some(0.0)), "0");
        assert_eq!(format_fps(None), MISSING_METRIC);
        assert_eq!(format_percent(Some(100.0)), "100%");
        assert_eq!(format_percent(Some(101.0)), MISSING_METRIC);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let receipt = HudObservation {
            launch: (7, 3), native_mfps: Some(250), output_mfps: Some(750),
            generated: None, direct: Some(false), upscale: Default::default(),
        };
        for dpi in [1.0_f32, 1.25, 1.5, 1.42] {
            for level in PerfOverlayLevel::ALL.into_iter().filter(|l| l.is_visible()) {
                for present in [true, false] {
                    let mut snap = PerfHudSnapshot::default();
                    let viewport = if present {
                        snap.push_frametime(4000.0);
                        snap.cpu_percent = Some(101.0);
                        snap.cpu_temp_c = Some(67.0);
                        snap.gpu_percent = Some(0.0);
                        Rect::from_min_size(pos2(-12.25, 7.625), vec2(800.0, 480.0) / dpi)
                    } else {
                        Rect::from_min_size(pos2(9.125, -5.25), vec2(1920.0, 1080.0) / dpi)
                    };
                    let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpi);
                    let mut out = ctx.run_ui(raw, |ui| {
                        let layout = paint_perf_hud_with_observation(ui.ctx(), level, &snap,
                            HudCorner::BottomRight, HudLocale::En, present.then_some(receipt), true).unwrap();
                        assert!(viewport.contains_rect(layout.panel_rect));
                        assert_eq!(layout.sparkline_rect.is_some(), present && level != PerfOverlayLevel::FpsOnly);
                    });
                    textures.finish(&mut out);
                    let texts: Vec<_> = out.shapes.iter().filter_map(|shape| {
                        if let Shape::Text(text) = &shape.shape {
                            let ink = text.galley.rect.translate(text.pos.to_vec2());
                            assert!(shape.clip_rect.expand(1.0).contains_rect(ink), "{level:?} {dpi} {ink:?}");
                            Some(text.galley.text())
                        } else { None }
                    }).collect();
                    assert_eq!(texts.contains(&"0.25"), present, "{texts:?}");
                    assert_eq!(texts.contains(&"0.75"), present, "{texts:?}");
                    if level != PerfOverlayLevel::FpsOnly {
                        assert_eq!(texts.contains(&"4000.0 ms"), present, "{texts:?}");
                        for (label, measured) in [("CPU", "-- 67°C"), ("GPU", "0% --")] {
                            let expected = if present { measured } else { "-- --" };
                            assert!(texts.windows(2).any(|pair| pair == [label, expected]), "{texts:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w52_mix_hud_reserves_rate_and_processor_cells_across_sample_loss() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for factor in [1.0_f32, 1.25, 1.42, 1.5] {
            for level in PerfOverlayLevel::ALL.into_iter().filter(|level| level.is_visible()) {
                let viewport = Rect::from_min_size(pos2(9.25, 12.5), vec2(780.0, 480.0) / factor);
                let mut previous = None::<Vec<f32>>;
                for complete in [true, false, true] {
                    let mut snap = sample_snapshot();
                    snap.native_fps = complete.then_some(120.0);
                    snap.framegen_output_fps = Some(if complete { 240.0 } else { 0.0 });
                    snap.generated_frames = Some(1);
                    snap.frametime_ms = complete.then_some(8.3);
                    snap.cpu_percent = complete.then_some(100.0);
                    snap.gpu_percent = complete.then_some(0.0);
                    snap.cpu_temp_c = complete.then_some(150.0);
                    snap.gpu_temp_c = complete.then_some(68.0);
                    let mut output = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(viewport), ..Default::default()
                    }, |ui| {
                        crate::shell::set_steam_chrome_footprint(ui.ctx(), viewport, factor, None, false);
                        let _ = paint_perf_hud_with_observation(ui.ctx(), level, &snap,
                            HudCorner::TopRight, HudLocale::En, None, false);
                    });
                    textures.finish(&mut output);
                    let texts: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                        Shape::Text(text) => {
                            let ink = text.visual_bounding_rect();
                            assert!(shape.clip_rect.expand(1.0).contains_rect(ink), "{level:?} {ink:?}");
                            Some((text.galley.text(), ink))
                        }
                        _ => None,
                    }).collect();
                    let find = |name| texts.iter().find(|(text, _)| *text == name).map(|(_, rect)| *rect);
                    assert!(find(if complete { "240 FPS" } else { "0 FPS" }).is_some(), "{level:?} {texts:?}");
                    let mut columns = vec![find("FrameGen Out").unwrap().left()];
                    if level != PerfOverlayLevel::FpsOnly {
                        assert!(find(if complete { "100% 150°C" } else { "-- --" }).is_some());
                        assert!(find(if complete { "0% 68°C" } else { "-- --" }).is_some());
                        columns.extend([find("CPU").unwrap().left(), find("GPU").unwrap().left()]);
                    }
                    if let Some(prev) = &previous {
                        assert!(prev.iter().zip(&columns).all(|(a, b)| (a - b).abs() < 0.01),
                            "{level:?} at {factor}: {prev:?} -> {columns:?}");
                    }
                    previous = Some(columns);
                }
            }
        }
    }

    #[test]
    fn w52_dynamic_hud_power_withdrawal_keeps_real_cells_and_chart_at_dpr(){
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for ppp in [1.0_f32,1.25,1.42,1.5,2.0] {
            let viewport=Rect::from_min_size(pos2(10.125,7.625),vec2(1100.,900.)/ppp);
            for locale in [HudLocale::En,HudLocale::ZhCn,HudLocale::Fr,HudLocale::Ru]{
                for level in [PerfOverlayLevel::HorizontalBar,PerfOverlayLevel::DetailVertical,PerfOverlayLevel::FullVertical]{
                    let mut previous=None;
                    for pack in [PackReadout::new(Some(250_000),Some(1500),Some(false),Some(false)),
                        PackReadout::new(Some(0),Some(0),Some(false),Some(false)),PackReadout::default(),
                        PackReadout::new(Some(250_000),Some(1500),Some(false),Some(false))]{
                        let mut snap=sample_snapshot();
                        snap.native_fps=Some(0.0);
                        snap.cpu_percent=Some(0.0);
                        snap.gpu_percent=None;
                        snap.battery_percent=Some(100.0);
                        snap.battery_eta_mins=Some(135);
                        snap.pack=pack;
                        snap.frametime_history.clear();
                        for ms in [0.04,16.7,10_000.0]{snap.push_frametime(ms);}
                        snap.host_sensors=Some(HudSensorReadout{
                            gpu_clock_hz:Some(3_456_789_123),..Default::default()});
                        let mut raw=egui::RawInput{screen_rect:Some(viewport),..Default::default()};
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(ppp);
                        let mut layout=None;
                        let mut out=ctx.run_ui(raw,|ui|{
                            super::super::level_hud::publish_native_passive_text_factor(ui.ctx(),1.5);
                            layout=paint_perf_hud_with_observation(ui.ctx(),level,&snap,HudCorner::BottomRight,locale,None,false);
                        });
                        textures.finish(&mut out);
                        let layout=layout.unwrap();
                        assert!(viewport.expand(0.01).contains_rect(layout.panel_rect));
                        let rows=layout.rows.iter().map(|row|row.segments.iter().map(|seg|seg.label.clone()).collect::<Vec<_>>()).collect::<Vec<_>>();
                        let geometry=(layout.panel_rect,layout.sparkline_rect,rows);
                        if let Some(prior)=&previous{assert_eq!(prior,&geometry,"{level:?} {locale:?} {ppp}");}
                        previous=Some(geometry);
                        let battery=HudBatteryValues::from_snapshot(&snap,pack);
                        let expected=if level==PerfOverlayLevel::HorizontalBar{battery.format_compact()}
                            else{battery.format_full(locale)};
                        let mut ink=Vec::new();
                        let mut painted=Vec::new();
                        for shape in &out.shapes {
                            let Shape::Text(t)=&shape.shape else{continue;};
                            let origin=vec2((t.pos.x*ppp).round(),(t.pos.y*ppp).round())/ppp;
                            let bounds=t.galley.mesh_bounds.translate(origin);
                            if bounds.is_positive(){
                                assert!(shape.clip_rect.expand(0.002).contains_rect(bounds),"{level:?} {locale:?} {ppp}: {}",t.galley.text());
                                assert!(ink.iter().all(|old:&Rect|!old.shrink(0.002).intersect(bounds).is_positive()));
                                if let Some(plot)=layout.sparkline_rect{assert!(!plot.intersect(bounds).is_positive());}
                                ink.push(bounds);
                                painted.push(t.galley.text());
                            }
                        }
                        assert!(painted.contains(&expected.as_str()),"{level:?} {locale:?} {ppp} {painted:?}");
                        let whole=|value:&str|out.shapes.iter().any(|shape|matches!(&shape.shape,
                            Shape::Text(text) if text.galley.text()==value&&!text.galley.elided));
                        assert!(whole(&expected)&&whole("0")&&whole("0% 68°C")&&whole("-- 71°C"));
                        assert!(whole("10000.0 ms"));
                        assert_eq!(whole("3456.789123 MHz"),level>=PerfOverlayLevel::DetailVertical);
                        if pack==PackReadout::default(){assert!(!expected.contains("\u{00a0}W"));}
                    }
                }
            }
        }
    }

    #[test]
    fn w52_dynamic_hud_narrow_bar_moves_real_plot_below_and_reclaims_failed_plot(){
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut sample=sample_snapshot();
        sample.frametime_history.clear();
        for ms in [TARGET_60FPS_MS,8.0,1000.0]{sample.push_frametime(ms);}
        for ppp in [1.0_f32,1.42,1.5,2.0]{
            let viewport=Rect::from_min_size(pos2(13.25,9.75),vec2(142.0,640.0));
            // The legacy side graph cannot attain 32 points here, but the
            // actual full-width region below the measured rows is available.
            let initial=compute_perf_hud_layout(PerfOverlayLevel::HorizontalBar,&sample,viewport,HudCorner::TopLeft,HudLocale::En).unwrap();
            assert!(initial.sparkline_rect.is_none()&&initial.plot_requested);
            let mut render=|snapshot:&PerfHudSnapshot,vp:Rect|{
                let mut raw=egui::RawInput{screen_rect:Some(vp),..Default::default()};
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(ppp);
                let mut layout=None;
                let mut output=ctx.run_ui(raw,|ui|{
                    layout=paint_perf_hud_with_observation(ui.ctx(),PerfOverlayLevel::HorizontalBar,
                        snapshot,HudCorner::TopLeft,HudLocale::En,None,false);
                });
                textures.finish(&mut output);
                (layout.unwrap(),output)
            };
            let (shown,out)=render(&sample,viewport);
            let plot=shown.sparkline_rect.expect("narrow but tall viewport fits a real below-row chart");
            assert!(shown.bar_plot_below&&shown.content_rect.contains_rect(plot));
            assert!(!hud_text_rect(&shown).intersect(plot).is_positive());
            let inner=plot.shrink(1.0);
            let bounds=sample.frametime_history.sparkline_bounds();
            let pts=sample.frametime_history.sparkline_points(inner);
            let expected_y=inner.bottom()-(bounds.guide_ms-bounds.min_ms)/(bounds.max_ms-bounds.min_ms)*inner.height();
            assert!((pts[0].y-expected_y).abs()<0.001);
            assert_eq!(pts[2].y,inner.top());
            let peaks=out.shapes.iter().filter(|shape|
                matches!(&shape.shape,Shape::Circle(c) if c.fill==Color32::from_rgb(255,184,104)&&plot.contains(c.center))).count();
            assert_eq!(peaks,1);
            let mut absent=sample.clone();
            absent.frametime_history.clear();
            let (text_only,_)=render(&absent,viewport);
            let margin=(14.0*text_only.scale).round();
            let short=Rect::from_min_size(viewport.min,vec2(viewport.width(),text_only.panel_rect.height()+2.0*margin+4.0));
            let (short_history,_)=render(&sample,short);
            let (short_absent,_)=render(&absent,short);
            assert!(short_history.sparkline_rect.is_none()&&!short_history.bar_plot_below);
            assert_eq!(short_history.panel_rect,short_absent.panel_rect,"no phantom chart height");
            assert_eq!(short_history.rows,short_absent.rows);
            assert_eq!(sample.frametime_history.latest(),Some(1000.0));
        }
    }

    #[test]
    fn w52_dynamic_hud_true_zero_and_positive_subprecision_are_not_unknown_or_fake_zero(){
        assert_eq!(format_frametime_ms(Some(0.0)),MISSING_METRIC);
        assert_eq!(format_frametime_ms(None),MISSING_METRIC);
        assert_eq!(format_frametime_ms(Some(0.04)),"<0.1 ms");
        assert_eq!(format_frametime_ms(Some(10_000.0)),"10000.0 ms");
        let mut snap=PerfHudSnapshot{native_fps:Some(0.0),framegen_output_fps:Some(0.0),
            gpu_percent:Some(0.0),frametime_ms:Some(0.0),pack:PackReadout::new(Some(0),None,Some(false),Some(false)),
            ..Default::default()};
        snap.frametime_history.push(0.0);
        let level=PerfOverlayLevel::FullVertical;
        let absent=compute_perf_hud_layout(level,&snap,viewport_1080p(),HudCorner::TopLeft,HudLocale::En).unwrap();
        let labels=flat_text(&absent);
        assert!(labels.contains("Native FPS 0")&&labels.contains("Output FPS 0")&&labels.contains("GPU 0% --"));
        assert!(labels.contains("FT --")&&labels.contains("FT Range --")&&labels.contains("0.0\u{00a0}W"));
        assert!(absent.sparkline_rect.is_none());
        snap.push_frametime(0.04);
        let actual=compute_perf_hud_layout(level,&snap,viewport_1080p(),HudCorner::TopLeft,HudLocale::En).unwrap();
        assert!(flat_text(&actual).contains("FT <0.1 ms"));
        assert!(flat_text(&actual).contains("FT Range <0.1/<0.1/<0.1 ms"));
        assert_eq!(snap.frametime_history.stats().unwrap().min_ms,0.04);
    }

    #[test]
    fn w52_hud_measured_sensors_keep_zero_and_exact_units_on_first_reopen() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for factor in [0.85_f32, 1.0, 1.25, 1.42, 1.5] {
            let viewport = Rect::from_min_size(pos2(9.25, 12.5), vec2(480.0, 420.0) / factor);
            for (level, fan, clock, expected_fan, expected_clock) in [
                (PerfOverlayLevel::DetailVertical, Some(100_000), Some(501_125_000), Some("100000 RPM"), Some("501.125 MHz")),
                (PerfOverlayLevel::Off, Some(100_000), Some(501_125_000), None, None),
                (PerfOverlayLevel::FullVertical, None, None, Some(MISSING_METRIC), Some(MISSING_METRIC)),
                (PerfOverlayLevel::DetailVertical, Some(0), Some(0), Some("0 RPM"), Some("0 MHz")),
                (PerfOverlayLevel::FullVertical, None, Some(913_333_333), Some(MISSING_METRIC), Some("913.333333 MHz")),
                (PerfOverlayLevel::FpsOnly, Some(0), Some(0), None, None),
                (PerfOverlayLevel::HorizontalBar, Some(0), Some(0), None, None),
            ] {
                let mut snap = sample_snapshot();
                snap.host_sensors = Some(HudSensorReadout {
                    fan_rpm: fan, gpu_clock_hz: clock, cpu_clock_hz: None,
                });
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(viewport), ..Default::default()
                }, |ui| {
                    crate::shell::set_steam_chrome_footprint(ui.ctx(), viewport, factor, None, false);
                    let _ = paint_perf_hud_with_observation(
                        ui.ctx(), level, &snap, HudCorner::TopRight, HudLocale::En, None, true,
                    );
                });
                textures.finish(&mut output);
                let texts: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                    Shape::Text(text) => {
                        let ink = text.visual_bounding_rect();
                        assert!(shape.clip_rect.expand(1.0).contains_rect(ink), "{level:?} {ink:?}");
                        Some(text.galley.text())
                    }
                    _ => None,
                }).collect();
                let readout = |label| texts.iter().position(|&text| text == label)
                    .and_then(|index| texts.get(index + 1).copied());
                assert_eq!(readout("Fan speed"), expected_fan, "{level:?} {factor}: {texts:?}");
                assert_eq!(readout("Measured GPU frequency"), expected_clock, "{level:?} {factor}: {texts:?}");
                if fan != Some(100_000) || level < PerfOverlayLevel::DetailVertical {
                    assert!(!texts.contains(&"100000 RPM"), "{texts:?}");
                }
            }
        }
    }

    #[test]
    fn w52_hud_dpr_fit_crosses_a_hinted_plateau_and_fits_height() {
        let size = hud_fit_row_font(12.0, 1.42, vec2(99.9, 12.0), |s| {
            vec2(if s >= 11.35 { 100.0 } else { 94.0 }, 11.0)
        });
        assert!((11.29..11.35).contains(&size), "{size}");

        let size = hud_fit_row_font(12.0, 1.5, vec2(100.0, 10.5), |s| vec2(70.0, s + 1.0));
        assert!((8.5..=9.5).contains(&size), "{size}");
        assert_eq!(hud_fit_row_font(12.0, 1.5, vec2(1.0, 1.0), |_| vec2(30.0, 20.0)), 5.0);
    }

    #[test]
    fn w52_hud_dpr_snapped_ink_preserves_real_extremes_beside_low_battery_notice() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut snap = sample_snapshot();
        snap.push_frametime(10_000.0);
        snap.cpu_temp_c = None;
        snap.gpu_temp_c = None;
        snap.host_sensors = Some(HudSensorReadout {
            gpu_clock_hz: Some(3_456_789_123), ..Default::default()
        });
        snap.battery_percent = Some(7.0);

        for ppp in [1.0_f32, 1.25, 1.42, 1.5] {
            let viewport = Rect::from_min_size(pos2(9.125, 7.625), vec2(1000.0, 800.0) / ppp);
            for locale in [HudLocale::En, HudLocale::ZhCn, HudLocale::Es, HudLocale::Fr, HudLocale::Ru] {
                for level in PerfOverlayLevel::ALL.into_iter().filter(|v| v.is_visible()) {
                    let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                    let mut out = ctx.run_ui(raw, |ui| {
                        let vp = ui.ctx().content_rect().intersect(ui.clip_rect());
                        let critical = Rect::from_min_size(vp.min + vec2(3.5, 4.25), vec2(270.0, 34.0));
                        let level_notice = Rect::from_min_size(critical.left_bottom() + vec2(0.0, 4.0), vec2(170.0, 28.0));
                        let footer = Rect::from_min_max(pos2(vp.left(), vp.bottom() - 20.0), vp.max);
                        crate::shell::set_steam_chrome_footprint(ui.ctx(), footer, 1.5, None, false);
                        let layout = with_native_passive_hud_paint(ui, Some(critical), Some(level_notice), || {
                            paint_perf_hud_with_observation(ui.ctx(), level, &snap, HudCorner::TopLeft,
                                locale, None, false).unwrap()
                        });
                        assert!(vp.expand(0.001).contains_rect(layout.panel_rect));
                        assert!(!layout.panel_rect.intersect(critical).is_positive());
                        assert!(!layout.panel_rect.intersect(level_notice).is_positive());
                        let (label, fan) = (label_for!(locale.lang(), t!("Fan speed")), MISSING_METRIC);
                        if level >= PerfOverlayLevel::DetailVertical {
                            assert!(layout.rows.iter().flat_map(|r| &r.segments)
                                .any(|seg| seg.label == label && seg.value == fan && seg.tone == MetricTone::Muted));
                        }
                        if let Some(plot) = layout.sparkline_rect {
                            assert!(!hud_text_rect(&layout).intersect(plot).is_positive());
                        }
                    });
                    textures.finish(&mut out);
                    assert!((out.pixels_per_point - ppp).abs() < 0.001);
                    let mut painted = Vec::<(&str, Rect)>::new();
                    for shape in &out.shapes {
                        let Shape::Text(t) = &shape.shape else { continue };
                        let ppp = out.pixels_per_point;
                        let origin = vec2((t.pos.x * ppp).round(), (t.pos.y * ppp).round()) / ppp;
                        let ink = t.galley.mesh_bounds.translate(origin);
                        if ink.is_positive() {
                            assert!(shape.clip_rect.expand(0.002).contains_rect(ink),
                                "{level:?} {locale:?} {ppp}: {:?}", t.galley.text());
                            assert!(painted.iter().all(|(_, prev)| !prev.shrink(0.002).intersect(ink).is_positive()),
                                "{level:?} {locale:?} {ppp}: {:?}", t.galley.text());
                            painted.push((t.galley.text(), ink));
                        }
                    }
                    let has = |needle| painted.iter().any(|(text, _)| *text == needle);
                    assert!(has("60"));
                    assert_eq!(has("10000.0 ms"), level != PerfOverlayLevel::FpsOnly);
                    assert_eq!(has("3456.789123 MHz"), level >= PerfOverlayLevel::DetailVertical);
                    if level != PerfOverlayLevel::FpsOnly {
                        assert!(has("42% --") && has("88% --"));
                        assert!(painted.iter().any(|(text, _)| text.starts_with("7% ")));
                    }
                }
            }
        }
    }

    #[test]
    fn w52_hud_cpu_frequency_is_measured_range_only_in_detailed_levels() {
        for bad in [None, Some((0, 1_000_000)), Some((4_000_000, 3_000_000)),
            Some((1_000_000, 10_000_001_000)), Some((1_000_001, 3_000_000))] {
            assert!(measured_cpu_clock_text(bad).is_none());
        }
        assert_eq!(measured_cpu_clock_text(Some((1_200_125_000, 1_200_125_000))).as_deref(),
            Some("1200.125 MHz"));
        assert_eq!(measured_cpu_clock_text(Some((300_000_000, 3_456_789_000))).as_deref(),
            Some("300–3456.789 MHz"));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for factor in [0.85_f32, 1.0, 1.25, 1.42, 1.5] {
            let viewport = Rect::from_min_size(pos2(9.25, 12.5), vec2(480.0, 420.0) / factor);
            for (level, clock, expected) in [
                (PerfOverlayLevel::DetailVertical, Some((300_000_000, 3_456_789_000)), Some("300–3456.789 MHz")),
                (PerfOverlayLevel::Off, Some((300_000_000, 3_456_789_000)), None),
                (PerfOverlayLevel::FullVertical, None, Some(MISSING_METRIC)),
                (PerfOverlayLevel::DetailVertical, Some((1_200_125_000, 1_200_125_000)), Some("1200.125 MHz")),
                (PerfOverlayLevel::HorizontalBar, Some((300_000_000, 3_456_789_000)), None),
                (PerfOverlayLevel::FpsOnly, Some((300_000_000, 3_456_789_000)), None),
                (PerfOverlayLevel::FullVertical, Some((300_000_000, 3_456_789_000)), Some("300–3456.789 MHz")),
            ] {
                let mut snapshot = sample_snapshot();
                snapshot.host_sensors = Some(HudSensorReadout {
                    cpu_clock_hz: clock, ..HudSensorReadout::default()
                });
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(viewport), ..Default::default()
                }, |ui| {
                    crate::shell::set_steam_chrome_footprint(ui.ctx(), viewport, factor, None, false);
                    let _ = paint_perf_hud_with_observation(
                        ui.ctx(), level, &snapshot, HudCorner::TopRight, HudLocale::En, None, true,
                    );
                });
                textures.finish(&mut output);
                let texts: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                    Shape::Text(text) => {
                        let ink = text.visual_bounding_rect();
                        assert!(shape.clip_rect.expand(1.0).contains_rect(ink), "{level:?} {ink:?}");
                        Some(text.galley.text())
                    }
                    _ => None,
                }).collect();
                let shown = texts.iter().position(|&text| text == "Measured CPU frequency")
                    .and_then(|index| texts.get(index + 1).copied());
                assert_eq!(shown, expected, "{factor} {level:?}: {texts:?}");
                if expected != Some("300–3456.789 MHz") {
                    assert!(!texts.contains(&"300–3456.789 MHz"), "{texts:?}");
                }
            }
        }
    }

    #[test]
    fn w52_mix_hud_side_plot_defers_to_same_full_width_rows() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(pos2(10.0, 12.0), vec2(430.0, 270.0));
        let mut snapshot = sample_snapshot();
        snapshot.framegen_output_fps = Some(203.0);
        snapshot.generated_frames = Some(1);
        snapshot.direct_scanout = Some(false);
        let mut previous = None;
        for has_history in [true, false] {
            if !has_history {
                snapshot.frametime_history.clear();
            }
            let mut layout = None;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(viewport), ..Default::default()
            }, |ui| {
                crate::shell::set_steam_chrome_footprint(ui.ctx(), viewport, 1.5, None, false);
                layout = paint_perf_hud_with_observation(ui.ctx(), PerfOverlayLevel::HorizontalBar,
                    &snapshot, HudCorner::TopLeft, HudLocale::En, None, false);
            });
            textures.finish(&mut output);
            let layout = layout.unwrap();
            if has_history {
                assert!(layout.bar_plot_below);
                let plot = layout.sparkline_rect.unwrap();
                assert!(hud_text_rect(&layout).bottom() < plot.top());
            } else {
                assert!(layout.sparkline_rect.is_none());
                assert_eq!(previous.as_ref(), Some(&layout.rows));
            }
            previous = Some(layout.rows);
        }
    }

    #[test]
    fn w52_managed_host_load_projects_each_current_domain_without_stale_fallback() {
        let snapshot = PerfHudSnapshot {
            cpu_temp_c: Some(67.0),
            ..Default::default()
        };
        let layout = |level, cache| {
            let rates = HudRates::from_snapshot(&snapshot, None).with_host_load(cache);
            layout_with_pack(level, &snapshot, snapshot.pack, viewport_1080p(),
                HudCorner::TopLeft, HudLocale::En, rates, None).unwrap()
        };
        for level in [PerfOverlayLevel::HorizontalBar, PerfOverlayLevel::DetailVertical,
            PerfOverlayLevel::FullVertical] {
            let fresh = flat_text(&layout(level, (Some(0.0), Some(82.0))));
            assert!(fresh.contains("Native FPS --"), "{fresh}");
            assert!(fresh.contains("CPU 0% 67°C") && fresh.contains("GPU 82% --"), "{fresh}");

            let partial = flat_text(&layout(level, (Some(f64::NAN), Some(100.0))));
            assert!(partial.contains("CPU -- 67°C") && partial.contains("GPU 100% --"), "{partial}");

            let lost = flat_text(&layout(level, (None, None)));
            assert!(lost.contains("CPU -- 67°C") && lost.contains("GPU -- --"), "{lost}");
            assert!(!lost.contains("82%"), "{lost}");
        }
        let l1 = flat_text(&layout(PerfOverlayLevel::FpsOnly, (Some(17.0), Some(82.0))));
        assert!(!l1.contains("CPU") && !l1.contains("GPU"), "{l1}");

        let supplied = PerfHudSnapshot { cpu_percent: Some(46.0), ..Default::default() };
        let rates = HudRates::from_snapshot(&supplied, None).with_host_load((Some(17.0), Some(100.000_000_1)));
        assert_eq!((rates.cpu_percent, rates.gpu_percent), (Some(46.0), None));
        assert_eq!(snapshot.cpu_percent, None);
        assert_eq!(snapshot.gpu_percent, None);
    }

    #[test]
    fn w52_current_interval_loss_preserves_history_without_relabeling_old_sample() {
        let mut snap=PerfHudSnapshot::default();
        snap.native_fps=Some(120.0);
        snap.push_frametime(8.3);
        assert_eq!(snap.sanitized_frametime_ms(),Some(8.3));
        for current in [None,Some(f32::NAN),Some(60_000.0)] {
            snap.frametime_ms=current;
            assert_eq!(snap.sanitized_frametime_ms(),None);
            let layout=compute_perf_hud_layout(PerfOverlayLevel::FullVertical,&snap,
                viewport_1080p(),HudCorner::TopLeft,HudLocale::En).unwrap();
            let text=flat_text(&layout);
            assert!(text.contains("Native FPS 120") && text.contains("FT --"));
            assert!(text.contains("FT Range 8.3/8.3/8.3 ms"));
            assert!(layout.sparkline_rect.is_some());
        }
        assert_eq!(snap.frametime_history.latest(),Some(8.3));
        assert_eq!(snap.frametime_history.len(),1);
    }


    #[test]
    fn m25d_hook_hud_bypasses_actual_menu_and_does_not_retain_its_bounds() {
        use super::super::steam_skin_overlay::{InGameOverlaySpec, paint_ingame_overlay_drawer};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let fill = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        for (physical, ppp, origin) in [
            (vec2(1920.0, 1080.0), 1.5, pos2(17.0, 23.0)),
            (vec2(640.0, 360.0), 1.25, pos2(3.25, 8.5)),
            (vec2(180.0, 100.0), 1.0, pos2(0.0, 0.0)),
        ] {
            let viewport = Rect::from_min_size(origin, physical / ppp);
            for level in [
                PerfOverlayLevel::FullVertical,
                PerfOverlayLevel::FpsOnly,
                PerfOverlayLevel::HorizontalBar,
                PerfOverlayLevel::DetailVertical,
                PerfOverlayLevel::Off,
                PerfOverlayLevel::FullVertical,
            ] {
                let mut snap = sample_snapshot();
                if level <= PerfOverlayLevel::HorizontalBar {
                    snap.native_fps = None;
                    snap.frametime_ms = None;
                }
                let mut visible_without_menu = None;
                for show_menu in [false, true, false] {
                    let mut raw = egui::RawInput {
                        screen_rect: Some(viewport),
                        ..Default::default()
                    };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap()
                        .native_pixels_per_point = Some(ppp);
                    let mut reserved = [None; 2];
                    let mut hud = None;
                    let mut out = ctx.run_ui(raw, |ui| {
                        super::super::level_hud::publish_native_passive_text_factor(ui.ctx(), 1.5);
                        let bounds = ui.ctx().content_rect().intersect(ui.clip_rect());
                        let menu = if show_menu {
                            let strip = Rect::from_min_max(bounds.min, pos2(bounds.right(), bounds.top() + 42.0));
                            ui.painter().rect_filled(strip, 0, Color32::BLUE);
                            let drawer_vp = Rect::from_min_max(strip.left_bottom(), bounds.max);
                            let spec = InGameOverlaySpec::new(
                                "Un jeu avec un titre volontairement long".to_owned(), "1:03".to_owned(),
                            );
                            let layout = paint_ingame_overlay_drawer(ui.painter(), drawer_vp, &spec);
                            [Some(strip), Some(layout.panel_rect.intersect(ui.painter().clip_rect()))]
                        } else {
                            [None; 2]
                        };
                        reserved = menu;
                        hud = paint_perf_hud_with_observation_and_menu(
                            ui.ctx(), level, &snap, HudCorner::TopLeft, HudLocale::Fr, None, false, menu,
                        ).map(|layout| layout.panel_rect);
                        if let Some(panel) = hud {
                            assert!(bounds.expand(0.001).contains_rect(panel));
                            for control in menu.into_iter().flatten() {
                                assert!(!panel.intersect(control).is_positive());
                            }
                        }
                    });
                    textures.finish(&mut out);
                    let drawn: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                        Shape::Rect(r) if r.fill == fill => Some(r.rect),
                        _ => None,
                    }).collect();
                    assert_eq!(drawn.as_slice(), hud.as_slice());
                    if level == PerfOverlayLevel::Off {
                        assert!(hud.is_none());
                    } else if !show_menu {
                        if let Some(baseline) = visible_without_menu {
                            assert_eq!(hud, Some(baseline));
                        } else {
                            visible_without_menu = hud;
                            assert!(hud.is_some());
                        }
                    } else {
                        assert!(reserved.into_iter().flatten()
                            .any(|menu| visible_without_menu.unwrap().intersect(menu).is_positive()));
                        if physical.x == 1920.0 && level != PerfOverlayLevel::HorizontalBar {
                            assert!(hud.is_some(), "normal-size viewport has room for {level:?}");
                        } else if physical.x == 180.0 {
                            assert!(hud.is_none(), "drawer fills the narrow viewport");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn m27r_managed_hud_drawer_turnover_restores_the_panel_and_never_owns_touch() {
        use super::super::steam_skin_overlay::{InGameOverlaySpec, paint_ingame_overlay_drawer};
        use super::super::steam_ui::{
            chrome::footer_height,
            qam::{
                panel_paint::{compute_steam_qam_layout, paint_qam_shell},
                rail::compute_calibrated_qam_layout,
            },
        };

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let snap = sample_snapshot();
        let fill = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        let corner = HudCorner::TopRight;
        let launch = (42, 7);
        // A confirmed manual text factor is independent of the native output
        // scale; the Auto pass receives no manual text-factor receipt.
        for (ppp, text_factor, text_pct) in [
            (1.0, Some(1.0), 100),
            (1.5, Some(1.5), 150),
            (1.42, None, 100),
        ] {
            for physical in [vec2(1440.0, 1080.0), vec2(1080.0, 1440.0)] {
                let viewport = Rect::from_min_size(pos2(7.25, 11.5), physical / ppp);
                for level in PerfOverlayLevel::ALL.into_iter().filter(|level| level.is_visible()) {
                    let mut baseline = None;
                    for (step, drawer) in [0, 1, 2, 1, 0, 0, 0].into_iter().enumerate() {
                        let mut raw = egui::RawInput {
                            screen_rect: Some(viewport),
                            ..Default::default()
                        };
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap()
                            .native_pixels_per_point = Some(ppp);
                        if matches!(step, 5 | 6) {
                            let point = baseline.as_ref().map(Rect::center).unwrap();
                            let pressed = step == 5;
                            raw.events.extend([
                                egui::Event::Touch {
                                    device_id: egui::TouchDeviceId(1), id: egui::TouchId(2),
                                    phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                                    pos: point, force: None,
                                },
                                egui::Event::PointerMoved(point),
                                egui::Event::PointerButton {
                                    pos: point, button: egui::PointerButton::Primary, pressed,
                                    modifiers: egui::Modifiers::NONE,
                                },
                            ]);
                        }
                        let mut panel = None;
                        let mut clicked = false;
                        let mut out = ctx.run_ui(raw, |ui| {
                            let bounds = ui.ctx().content_rect().intersect(ui.clip_rect());
                            // Exercise actual activation beneath HUD paint, not
                            // only hover or absence of a named Area.
                            clicked = ui.interact(bounds, Id::unique("m27r-hud-underlay"),
                                egui::Sense::click()).clicked();
                            if let Some(factor) = text_factor {
                                super::super::level_hud::publish_native_passive_text_factor(ui.ctx(), factor);
                            }
                            let occupied = match drawer {
                                1 => {
                                    // The native QAM calibrates its logical width from
                                    // output and text settings; DPR is not that scale.
                                    // These non-1920x1080 outputs use the standard shell
                                    // and reserve the global in-game footer strip.
                                    let (live, scale) = compute_calibrated_qam_layout(
                                        bounds, 1.90 / ppp, ui.ctx().pixels_per_point(),
                                        text_pct, false, 1.0, true,
                                    );
                                    let footer_h = footer_height(bounds, scale);
                                    let qam = compute_steam_qam_layout(
                                        bounds, 0.0, footer_h, scale, 1.0, true,
                                    );
                                    let visible = live.visible_panel().intersect(ui.clip_rect());
                                    assert!(footer_h > 0.0 && visible.bottom() < bounds.bottom());
                                    assert_eq!(qam.panel_rect.intersect(qam.bounds).intersect(ui.clip_rect()), visible);
                                    paint_qam_shell(ui.painter(), &qam, scale);
                                    let footer = Rect::from_min_max(
                                        pos2(bounds.left(), live.bounds.bottom()), bounds.max,
                                    ).intersect(ui.clip_rect());
                                    assert!(footer.is_positive());
                                    [Some(visible), Some(footer)]
                                }
                                2 => {
                                    let strip = Rect::from_min_max(bounds.min,
                                        pos2(bounds.right(), bounds.top() + 42.0));
                                    ui.painter().rect_filled(strip, 0, Color32::BLUE);
                                    let region = Rect::from_min_max(strip.left_bottom(), bounds.max);
                                    let spec = InGameOverlaySpec::new("Synthetic game".to_owned(), "1:03".to_owned());
                                    let left = paint_ingame_overlay_drawer(ui.painter(), region, &spec);
                                    [Some(strip), Some(left.panel_rect.intersect(region))]
                                }
                                _ => [None; 2],
                            };
                            let painted = paint_perf_hud_for_managed_game_avoiding_menu(
                                ui.ctx(), level, &snap, corner, launch, occupied,
                            );
                            if let Some(layout) = painted {
                                assert!(bounds.expand(0.001).contains_rect(layout.panel_rect));
                                assert!(occupied.into_iter().flatten().all(|r|
                                    !r.intersect(layout.panel_rect).is_positive()));
                                assert_eq!(layout.text_factor, text_factor.unwrap_or(1.0));
                                assert_eq!(layout.level, level);
                                assert!(layout.rows.iter().flat_map(|row| &row.segments).any(|segment| segment.value == format_fps(snap.native_fps)));
                                panel = Some(layout.panel_rect);
                            }
                        });
                        textures.finish(&mut out);
                        let plates: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                            Shape::Rect(r) if r.fill == fill => Some((r.rect, s.clip_rect)),
                            _ => None,
                        }).collect();
                        assert_eq!(plates, panel.into_iter().map(|r| (r, r)).collect::<Vec<_>>());
                        if step == 0 {
                            assert!(panel.is_some());
                            baseline = panel;
                        } else if drawer == 0 {
                            assert_eq!(panel, baseline, "closed drawer must release its exact prior budget");
                        } else if drawer == 1 && level == PerfOverlayLevel::FpsOnly {
                            assert!(panel.is_some() && panel != baseline, "right QAM leaves a safe side for L1");
                        }
                        assert_eq!(clicked, step == 6, "one release activates the underlying target");
                    }
                }
            }
        }
    }

    #[test]
    fn m28li_managed_hud_first_frame_narrow_wide_drawer_clip_and_footer_guard() {
        use super::super::steam_ui::{
            chrome::footer_height,
            qam::{
                panel_paint::{compute_steam_qam_layout, paint_qam_shell},
                rail::compute_calibrated_qam_layout,
            },
        };

        let snap = sample_snapshot();
        let fill = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        let corner = HudCorner::BottomRight;
        let level = PerfOverlayLevel::FpsOnly;
        let launch = (42, 7);

        // Counterexample on a narrow output: omitting the global footer strip
        // lets a BottomRight L1 pill slip into the reserved 44pt footer band,
        // while supplying both the calibrated QAM panel and its footer hides
        // the HUD cleanly with zero empty plate or leaked text.
        {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let viewport = Rect::from_min_size(pos2(7.25, 11.5), vec2(360.0, 240.0));
            let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.0);
            let mut out = ctx.run_ui(raw, |ui| {
                let bounds = ui.ctx().content_rect().intersect(ui.clip_rect());
                super::super::level_hud::publish_native_passive_text_factor(ui.ctx(), 1.0);
                let (live, scale) = compute_calibrated_qam_layout(
                    bounds, 1.90, ui.ctx().pixels_per_point(), 100, false, 1.0, true,
                );
                let footer_h = footer_height(bounds, scale);
                let calibrated = compute_steam_qam_layout(bounds, 0.0, footer_h, scale, 1.0, true);
                let uncalibrated = compute_steam_qam_layout(bounds, 0.0, 0.0, scale, 1.0, true);
                let visible = live.visible_panel().intersect(ui.clip_rect());
                let footer = Rect::from_min_max(pos2(bounds.left(), live.bounds.bottom()), bounds.max)
                    .intersect(ui.clip_rect());
                assert!(footer_h > 0.0 && footer.is_positive());
                assert_eq!(calibrated.panel_rect.intersect(calibrated.bounds).intersect(ui.clip_rect()), visible);
                assert!(uncalibrated.panel_rect.intersect(uncalibrated.bounds).bottom() > visible.bottom() + 1.0);

                let leaked = paint_perf_hud_for_managed_game_avoiding_menu(
                    ui.ctx(), level, &snap, corner, launch, [Some(visible), None],
                ).expect("unprotected footer band admits a BottomRight L1 pill");
                assert!(leaked.panel_rect.intersect(footer).is_positive());
            });
            textures.finish(&mut out);
        }

        for (ppp, text_factor, text_pct) in [
            (1.0_f32, Some(1.0_f32), 100_u8),
            (1.5, Some(1.5), 150),
            (1.42, None, 100),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let narrow = vec2(360.0, 240.0);
            let wide = vec2(1440.0, 1080.0);
            let mut displaced = None;
            let mut restored = None;
            let mut wide_qam = None;
            let mut wide_footer = None;
            let steps = [
                (narrow, true),
                (wide, true),
                (wide, false),
                (wide, false),
                (wide, false),
                (narrow, false),
                (wide, false),
            ];
            for (step, (physical, drawer_open)) in steps.into_iter().enumerate() {
                let viewport = Rect::from_min_size(pos2(7.25, 11.5), physical / ppp);
                let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                if matches!(step, 3 | 4) {
                    let point = restored.as_ref().map(Rect::center).unwrap();
                    let pressed = step == 3;
                    raw.events.extend([
                        egui::Event::Touch {
                            device_id: egui::TouchDeviceId(1), id: egui::TouchId(3),
                            phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                            pos: point, force: None,
                        },
                        egui::Event::PointerMoved(point),
                        egui::Event::PointerButton {
                            pos: point, button: egui::PointerButton::Primary, pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ]);
                }
                let mut panel = None;
                let mut clicked = false;
                let mut step_bounds = Rect::NOTHING;
                let mut out = ctx.run_ui(raw, |ui| {
                    let bounds = ui.ctx().content_rect().intersect(ui.clip_rect());
                    step_bounds = bounds;
                    clicked = ui.interact(bounds, Id::unique("m28li-hud-underlay"), egui::Sense::click()).clicked();
                    if let Some(factor) = text_factor {
                        super::super::level_hud::publish_native_passive_text_factor(ui.ctx(), factor);
                    }
                    let occupied = if drawer_open {
                        let (live, scale) = compute_calibrated_qam_layout(
                            bounds, 1.90 / ppp, ui.ctx().pixels_per_point(),
                            text_pct, false, 1.0, true,
                        );
                        let footer_h = footer_height(bounds, scale);
                        let qam = compute_steam_qam_layout(bounds, 0.0, footer_h, scale, 1.0, true);
                        let uncalibrated = compute_steam_qam_layout(bounds, 0.0, 0.0, scale, 1.0, true);
                        let visible = live.visible_panel().intersect(ui.clip_rect());
                        let footer = Rect::from_min_max(pos2(bounds.left(), live.bounds.bottom()), bounds.max)
                            .intersect(ui.clip_rect());
                        assert!(footer_h > 0.0 && footer.is_positive());
                        assert_eq!(qam.panel_rect.intersect(qam.bounds).intersect(ui.clip_rect()), visible);
                        assert!(uncalibrated.panel_rect.intersect(uncalibrated.bounds).bottom() > visible.bottom() + 1.0);
                        paint_qam_shell(ui.painter(), &qam, scale);
                        if step == 1 {
                            wide_qam = Some(visible);
                            wide_footer = Some(footer);
                        }
                        [Some(visible), Some(footer)]
                    } else {
                        [None; 2]
                    };
                    let painted = paint_perf_hud_for_managed_game_avoiding_menu(
                        ui.ctx(), level, &snap, corner, launch, occupied,
                    );
                    if let Some(layout) = painted {
                        assert!(bounds.expand(0.001).contains_rect(layout.panel_rect));
                        assert!(occupied.into_iter().flatten().all(|r| !r.intersect(layout.panel_rect).is_positive()));
                        assert_eq!(layout.text_factor, text_factor.unwrap_or(1.0));
                        panel = Some(layout.panel_rect);
                    }
                });
                textures.finish(&mut out);
                let plates: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                    Shape::Rect(r) if r.fill == fill => Some((r.rect, s.clip_rect)),
                    _ => None,
                }).collect();
                assert_eq!(plates, panel.into_iter().map(|r| (r, r)).collect::<Vec<_>>());
                match step {
                    0 => {
                        assert!(panel.is_none(), "narrow first frame with QAM + footer must suppress HUD");
                        assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(_))));
                    }
                    1 => {
                        let rect = panel.expect("wide frame with QAM + footer places BottomRight L1 clear");
                        assert!(rect.right() <= wide_qam.unwrap().left());
                        assert!(rect.bottom() <= wide_footer.unwrap().top());
                        displaced = Some(rect);
                    }
                    2 => {
                        let rect = panel.expect("first pass after drawer removal must restore BottomRight L1");
                        assert_ne!(Some(rect), displaced);
                        assert!(rect.right() > wide_qam.unwrap().left());
                        assert!(rect.bottom() > wide_footer.unwrap().top());
                        let mut saw_fps = false;
                        for shape in &out.shapes {
                            let Shape::Text(t) = &shape.shape else { continue };
                            assert!(rect.expand(0.001).contains_rect(shape.clip_rect));
                            let origin = vec2((t.pos.x * ppp).round(), (t.pos.y * ppp).round()) / ppp;
                            let ink = t.galley.mesh_bounds.translate(origin);
                            if ink.is_positive() {
                                assert!(shape.clip_rect.expand(0.002).contains_rect(ink));
                            }
                            if t.galley.text() == "60" {
                                saw_fps = true;
                            }
                        }
                        assert!(saw_fps, "restored first pass must paint the real FPS text inside its clip");
                        restored = Some(rect);
                    }
                    3 | 4 => assert_eq!(panel, restored),
                    5 => {
                        let rect = panel.expect("narrow frame without drawer renders L1 inside bounds");
                        assert!(step_bounds.expand(0.001).contains_rect(rect));
                        assert_ne!(Some(rect), restored);
                    }
                    6 => assert_eq!(panel, restored, "wide return must restore exact panel and clip"),
                    _ => unreachable!(),
                }
                assert_eq!(clicked, step == 4, "restored HUD must never own touch");
            }
        }
    }

    #[test]
    fn m33i_hud_aperture_exact_guidedrawer_budget_and_impossible_guard() {
        let viewport = Rect::from_min_size(pos2(7.25, 11.5), vec2(760.0, 500.0));
        let scale = 0.65;
        let safe = hud_safe_viewport(viewport, 9.0);
        let strip = Rect::from_min_max(viewport.min, pos2(viewport.right(), viewport.top() + 76.0));
        let drawer = Rect::from_min_max(
            strip.left_bottom(),
            pos2(viewport.left() + 320.0, viewport.bottom()),
        );
        let occupied = hud_exclusions(viewport, scale, [Some(strip), Some(drawer)]);
        let expected = Rect::from_min_max(
            pos2(drawer.right() + 5.0, strip.bottom() + 5.0),
            safe.max,
        );
        assert_eq!(hud_free_apertures(safe, occupied), vec![expected]);
        assert!(hud_free_apertures(safe, hud_exclusions(viewport, scale, [Some(viewport), None])).is_empty());
        assert_eq!(hud_free_apertures(safe, hud_exclusions(viewport, scale, [None; 2])), vec![safe]);
    }

    #[test]
    fn m33i_hud_aperture_overlapping_rectangles_have_no_gaps_or_obstruction() {
        let safe = Rect::from_min_max(pos2(10.0, 10.0), pos2(42.0, 34.0));
        for dx in [-4.0, 0.0, 7.0, 20.0] {
            for dy in [-9.0, 0.0, 5.0, 16.0] {
                let blocked = [
                    Some(Rect::from_min_max(pos2(4.0, 16.0), pos2(28.0, 29.0))),
                    Some(Rect::from_min_size(pos2(28.0 + dx, 15.0 + dy), vec2(12.0, 7.0))),
                ];
                let apertures = hud_free_apertures(safe, blocked);
                assert!(apertures.len() <= 16);
                for rect in &apertures {
                    assert!(safe.contains_rect(*rect));
                    assert!(blocked.into_iter().flatten().all(|b| !rect.intersect(b).is_positive()));
                }
                for x in 10..42 {
                    for y in 10..34 {
                        let p = pos2(x as f32 + 0.5, y as f32 + 0.5);
                        assert_eq!(
                            apertures.iter().any(|r| r.contains(p)),
                            blocked.into_iter().flatten().all(|b| !b.contains(p)),
                            "free-point disagreement at {p:?}, {blocked:?}",
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn m32p_managed_l2_real_drawer_free_aperture_preserves_readings() {
        use super::super::steam_skin_overlay::{InGameOverlaySpec, paint_ingame_overlay_drawer};

        use PerfOverlayLevel::{DetailVertical, FpsOnly, FullVertical, HorizontalBar, Off};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut measured = sample_snapshot();
        measured.framegen_output_fps = Some(99.7);
        measured.generated_frames = Some(12);
        measured.direct_scanout = Some(false);
        let unknown = PerfHudSnapshot::default();
        let corner = HudCorner::TopRight;
        let fill = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        let plot_fill = Color32::from_rgba_unmultiplied(6, 9, 13, 190);
        let strip_height = 76.0; // Native managed top_strip reservation.

        for (ppp, text_factor, locale) in [
            (1.0, 1.0, HudLocale::En),
            (1.42, 1.5, HudLocale::Fr),
            (1.5, 1.5, HudLocale::Ru),
            (1.42, 1.5, HudLocale::ZhCn),
            (1.5, 1.5, HudLocale::Es),
        ] {
            let width = if text_factor > 1.0 { 760.0 } else { 900.0 };
            let viewport = Rect::from_min_size(pos2(7.25, 11.5), vec2(width, 500.0));
            let (mut full, mut horizontal) = (None, None);
            let mut full_text = Vec::new();
            let mut saw_fallback = false;
            for (step, (level, drawer, missing)) in [
                (FullVertical, false, false),
                (HorizontalBar, false, false),
                (FullVertical, true, false),
                (HorizontalBar, true, false),
                (HorizontalBar, true, true),
                (DetailVertical, true, false),
                (FpsOnly, true, false),
                (Off, true, false),
                (FullVertical, false, false),
                (HorizontalBar, false, false),
                (HorizontalBar, false, false),
                (HorizontalBar, false, false),
            ].into_iter().enumerate() {
                let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                if step >= 10 {
                    let point = horizontal.as_ref().map(|l: &PerfHudLayout| l.panel_rect.center()).unwrap();
                    let pressed = step == 10;
                    raw.events.extend([
                        egui::Event::Touch {
                            device_id: egui::TouchDeviceId(1), id: egui::TouchId(2),
                            phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                            pos: point, force: None,
                        },
                        egui::Event::PointerMoved(point),
                        egui::Event::PointerButton {
                            pos: point, button: egui::PointerButton::Primary, pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ]);
                }
                let snapshot = if missing { &unknown } else { &measured };
                let mut shown = None;
                let mut occupied = [None; 2];
                let mut independent = None;
                let mut relocated_full = None;
                let mut clicked = false;
                let mut out = ctx.run_ui(raw, |ui| {
                    let bounds = ui.ctx().content_rect().intersect(ui.clip_rect());
                    clicked = ui.interact(bounds, Id::unique("m32p-hud-underlay"), egui::Sense::click()).clicked();
                    super::super::level_hud::publish_native_passive_text_factor(ui.ctx(), text_factor);
                    if drawer {
                        // Match the m27r managed fixture: paint the top
                        // reservation and the real Guide drawer, not a mock
                        // panel or the fully covered scrim.
                        let strip = Rect::from_min_max(bounds.min, pos2(bounds.right(), bounds.top() + strip_height));
                        ui.painter().rect_filled(strip, 0, Color32::BLUE);
                        let region = Rect::from_min_max(strip.left_bottom(), bounds.max);
                        let spec = InGameOverlaySpec::new("Synthetic game".to_owned(), "1:03".to_owned());
                        let left = paint_ingame_overlay_drawer(ui.painter(), region, &spec).panel_rect.intersect(region);
                        occupied = [Some(strip), Some(left)];
                        if level == HorizontalBar && !missing {
                            if let Some(normal) = &horizontal {
                                let mut before = normal.clone();
                                relocated_full = Some(place_hud_away_from(&mut before, bounds, occupied));
                                let margin = (14.0 * normal.scale).round();
                                let gap = (8.0 * normal.scale).round();
                                let right = Rect::from_min_max(
                                    pos2(left.right() + gap, strip.bottom() + gap),
                                    bounds.max - vec2(margin, margin),
                                );
                                let budget = right.expand(margin);
                                let rates = HudRates::from_snapshot(snapshot, None);
                                if let Some(mut narrow) = layout_with_pack_at_scale(
                                    level, snapshot, snapshot.pack, budget, corner, locale,
                                    rates, window_interval_ms(rates.native_fps), normal.scale,
                                ) {
                                    apply_hud_text_factor(&mut narrow, budget, corner, text_factor);
                                    reflow_hud_rows(ui.ctx(), &mut narrow, budget, corner);
                                    independent = Some((right, narrow));
                                }
                            }
                        }
                    }
                    // The exact implementation used by the managed entry,
                    // with the locale explicit and no global language mutation.
                    shown = paint_perf_hud_with_observation_and_menu(
                        ui.ctx(), level, snapshot, corner, locale, None, true, occupied,
                    );
                });
                textures.finish(&mut out);

                let plates: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                    Shape::Rect(r) if r.fill == fill => Some((r.rect, s.clip_rect)),
                    _ => None,
                }).collect();
                assert_eq!(plates, shown.iter().map(|l| (l.panel_rect, l.panel_rect)).collect::<Vec<_>>());
                assert_eq!(clicked, step == 11, "the HUD never consumes a tap");
                if level == Off {
                    assert!(shown.is_none());
                    continue;
                }
                let layout = shown.expect("this fixture leaves a usable aperture");
                let text_clip = hud_text_rect(&layout);
                let mut painted = Vec::new();
                for shape in &out.shapes {
                    if shape.clip_rect != text_clip { continue; }
                    if let Shape::Text(text) = &shape.shape {
                        if text.galley.text() == "|" { continue; }
                        assert!(text_clip.expand(0.001).contains_rect(text.visual_bounding_rect()));
                        assert!(layout.panel_rect.contains_rect(shape.clip_rect));
                        painted.push(text.galley.text().to_owned());
                    }
                }
                assert!(occupied.into_iter().flatten().all(|r| !r.intersect(layout.panel_rect).is_positive()));
                match step {
                    0 => { full = Some(layout.clone()); full_text = painted.clone(); }
                    1 => horizontal = Some(layout.clone()),
                    8 => {
                        assert_eq!(Some(&layout), full.as_ref());
                        assert_eq!(painted, full_text);
                    }
                    9..=11 => assert_eq!(Some(&layout), horizontal.as_ref()),
                    _ => {}
                }
                if missing {
                    assert!(painted.iter().any(|text| text == MISSING_METRIC));
                    assert!(layout.sparkline_rect.is_none());
                    assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r) if r.fill == plot_fill)));
                }
                if let Some((right, narrow)) = independent {
                    assert!(right.expand(0.001).contains_rect(narrow.panel_rect));
                    if relocated_full == Some(false) {
                        saw_fallback = true;
                        assert!(right.expand(0.001).contains_rect(layout.panel_rect));
                        assert!(layout.rows.len() > 1);
                        assert_eq!(layout.scale, horizontal.as_ref().unwrap().scale);
                        assert_eq!(layout.text_factor, text_factor);
                    }
                    let plot = layout.sparkline_rect.expect("admitted history must paint in viable space");
                    assert!(layout.panel_rect.contains_rect(plot) && !text_clip.intersect(plot).is_positive());
                    assert!(out.shapes.iter().any(|s| matches!(&s.shape,
                        Shape::Path(path) if s.clip_rect == plot && path.points.len() == 5
                            && path.points.iter().all(|p| plot.contains(*p)))));
                    let mut expected = Vec::new();
                    for segment in horizontal.as_ref().unwrap().rows.iter().flat_map(|r| &r.segments) {
                        if !segment.label.is_empty() { expected.push(segment.label.clone()); }
                        expected.push(segment.value.clone());
                    }
                    painted.sort();
                    expected.sort();
                    assert_eq!(painted, expected, "all complete original label/value galleys are present");
                }
            }
            if text_factor == 1.5 {
                assert!(saw_fallback, "the translated whole envelope does not fit this scaled drawer");
            }
        }
    }

    #[test]
    fn m27r_managed_hud_impossible_width_has_no_empty_plate_and_recovers_next_pass() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let snapshot = PerfHudSnapshot { native_fps: Some(60.0), ..Default::default() };
        let fill = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        for level in PerfOverlayLevel::ALL.into_iter().filter(|level| level.is_visible()) {
            let mut baseline = None;
            for width in [960.0, 8.0, 960.0] {
                let viewport = Rect::from_min_size(pos2(5.25, 9.5), vec2(width, 240.0));
                let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap()
                    .native_pixels_per_point = Some(1.5);
                let mut panel = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    super::super::level_hud::publish_native_passive_text_factor(ui.ctx(), 1.5);
                    panel = paint_perf_hud_for_managed_game(
                        ui.ctx(), level, &snapshot, HudCorner::TopLeft, (42, 7),
                    ).map(|layout| layout.panel_rect);
                });
                textures.finish(&mut out);
                let plates: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                    Shape::Rect(r) if r.fill == fill => Some(r.rect),
                    _ => None,
                }).collect();
                assert_eq!(plates.as_slice(), panel.as_slice());
                if width == 8.0 {
                    assert!(panel.is_none());
                    assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(_))));
                } else if baseline.is_none() {
                    assert!(panel.is_some());
                    baseline = panel;
                } else {
                    assert_eq!(panel, baseline);
                }
            }
        }
    }

    #[test]
    fn w52_relocated_scaled_hud_respects_real_safe_margin_and_ink() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport=Rect::from_min_size(pos2(21.25,14.5),vec2(900.0,620.0));
        let mut snap=sample_snapshot(); snap.native_fps=Some(120.0);
        let mut raw=egui::RawInput{screen_rect:Some(viewport),..Default::default()};
        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(1.5);
        let mut out=ctx.run_ui(raw,|ui| {
            let vp=ui.ctx().content_rect().intersect(ui.clip_rect());
            let original=compute_perf_hud_layout(PerfOverlayLevel::FullVertical,&snap,vp,
                HudCorner::TopLeft,HudLocale::En).unwrap();
            let mut expected=original.clone();
            apply_hud_text_factor(&mut expected,vp,HudCorner::TopLeft,1.5);
            assert!(expected.font_size>original.font_size && expected.panel_rect.height()>original.panel_rect.height());
            let footer=Rect::from_min_max(pos2(vp.left(),vp.bottom()-20.0),vp.max);
            crate::shell::set_steam_chrome_footprint(ui.ctx(),footer,1.5,None,false);
            let blocking=Rect::from_min_size(vp.min,vec2(260.0,200.0));
            let draw=with_native_passive_hud_paint(ui,Some(blocking),None,|| {
                paint_perf_hud_with_observation(ui.ctx(),PerfOverlayLevel::FullVertical,&snap,
                    HudCorner::TopLeft,HudLocale::En,None,false).unwrap()
            });
            let safe=hud_safe_viewport(vp,(14.0*draw.scale).round().min(vp.width().min(vp.height())*0.25));
            assert_eq!(draw.text_factor,1.5);
            assert!(safe.expand(0.001).contains_rect(draw.panel_rect));
            assert!(!draw.panel_rect.intersect(blocking).is_positive());
            assert!(draw.panel_rect.contains_rect(draw.content_rect));
        });
        textures.finish(&mut out);
        let texts:Vec<_>=out.shapes.iter().filter_map(|shape|match &shape.shape {
            Shape::Text(t)=>{
                assert!(shape.clip_rect.expand(0.51).contains_rect(t.visual_bounding_rect()));
                Some(t.galley.text())
            },_=>None
        }).collect();
        assert!(texts.contains(&"120"));
    }

    #[test]
    fn w52_native_passive_hud_keeps_actual_notice_geometry_and_paint_priority() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let snap = sample_snapshot();
        let hud_fill = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        let critical_fill = Color32::from_rgb(199, 31, 17);
        let notice_fill = Color32::from_rgb(22, 77, 188);
        for tight in [false, true] {
            let size = if tight { vec2(240.0, 180.0) } else { vec2(640.0, 420.0) };
            let screen = Rect::from_min_size(pos2(0.0, 0.0), size);
            let mut placed = None;
            let mut critical = None;
            let mut notice = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let viewport = ui.ctx().content_rect().intersect(ui.clip_rect());
                let blocked = if tight { viewport.shrink(2.0) }
                    else { Rect::from_min_size(viewport.min, vec2(245.0, 120.0)) };
                let hardware = (!tight).then(|| Rect::from_min_size(blocked.left_bottom(), vec2(240.0, 60.0)));
                let notice_rect = Rect::from_min_size(viewport.min + vec2(20.0, 20.0), vec2(64.0, 30.0));
                critical = Some(blocked);
                notice = Some(notice_rect);
                // Same order as the native passive entry: critical foreground
                // first, HUD on root layer, then real system notice on that layer.
                ui.ctx().layer_painter(LayerId::new(Order::Foreground, Id::unique("synthetic-critical")))
                    .rect_filled(blocked, 0, critical_fill);
                let layout = with_native_passive_hud_paint(ui, Some(blocked), hardware, || {
                    paint_perf_hud_with_observation(ui.ctx(), PerfOverlayLevel::FullVertical, &snap,
                        HudCorner::TopLeft, HudLocale::En, None, true).unwrap()
                });
                assert!(native_passive_hud_paint(ui.ctx()).is_none());
                assert!(viewport.contains_rect(layout.panel_rect));
                assert!(layout.panel_rect.contains_rect(layout.content_rect));
                if let Some(plot) = layout.sparkline_rect {
                    assert!(layout.content_rect.contains_rect(plot));
                }
                if tight {
                    assert!(layout.panel_rect.intersect(blocked).is_positive());
                } else {
                    assert!(!layout.panel_rect.intersect(blocked).is_positive());
                    assert!(!layout.panel_rect.intersect(hardware.unwrap()).is_positive());
                }
                placed = Some(layout.panel_rect);
                ui.painter().rect_filled(notice_rect, 0, notice_fill);
            });
            textures.finish(&mut out);
            let find = |color, rect| out.shapes.iter().position(|s| {
                matches!(&s.shape, Shape::Rect(r) if r.fill == color && r.rect == rect)
            }).expect("actual painted mesh");
            let hud_z = find(hud_fill, placed.unwrap());
            let notice_z = find(notice_fill, notice.unwrap());
            let critical_z = find(critical_fill, critical.unwrap());
            assert!(hud_z < notice_z && notice_z < critical_z,
                "system and critical notices must be above the passive HUD even without spare geometry");
        }
    }

    #[test]
    fn m45x_managed_hud_quick_switch_restart_withdraws_old_ink_and_passes_input() {
        use PerfOverlayLevel::{DetailVertical, FpsOnly, FullVertical, Off};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let a = (42, 7);
        let restarted = (42, 8); // Same title, but a different game launch.
        let previous = HudObservation {
            launch: a, native_mfps: Some(173_000), output_mfps: Some(287_000),
            generated: Some(937), direct: None, upscale: UpscaleReadout::default(),
        };
        let native_only = HudObservation { output_mfps: None, generated: None, ..previous };
        let fresh = HudObservation {
            launch: restarted, native_mfps: Some(61_000), output_mfps: None,
            generated: None, ..previous
        };
        let mut old_snapshot = PerfHudSnapshot::default();
        for ms in [9.0, 27.0, 92.0] { old_snapshot.push_frametime(ms); }
        let no_samples = PerfHudSnapshot::default();
        let wide = vec2(960.0, 540.0);
        let narrow = vec2(335.0, 180.0);
        let point = pos2(32.0, 24.0);
        let input_rect = Rect::from_min_size(pos2(22.0, 18.0), vec2(110.0, 42.0));
        let input_id = Id::unique("m45x-hud-underlying-input");
        let fill = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        let mut clicks = 0;
        let mut full_width = None;

        // 4 -> 1 -> Off -> 3 on the same running game, then a same-title
        // process restart. The outgoing receipt is deliberately still offered
        // on a fresh paint; paint code must not treat it as evidence for B.
        for (i, (level, launch, staged, size, ppp, tiny, expected, pointer)) in [
            (FullVertical, a, Some(previous), wide, 1.0, false, Some("173"), None),
            (FpsOnly, a, Some(native_only), wide, 1.0, false, Some("173"), Some(true)),
            (Off, a, Some(previous), wide, 1.0, false, None, None),
            (DetailVertical, a, None, narrow, 1.42, false, Some("--"), Some(false)),
            (DetailVertical, restarted, Some(previous), narrow, 1.42, false, Some("--"), None),
            (DetailVertical, restarted, Some(fresh), narrow, 1.42, true, None, None),
            (DetailVertical, restarted, Some(fresh), narrow, 1.42, false, Some("61"), None),
            (DetailVertical, restarted, None, narrow, 1.42, false, Some("--"), None),
        ].into_iter().enumerate() {
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            let mut raw = egui::RawInput {
                screen_rect: Some(screen), time: Some(i as f64 * 0.01), ..Default::default()
            };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
            raw.events.push(egui::Event::PointerMoved(point));
            if let Some(pressed) = pointer {
                raw.events.push(egui::Event::PointerButton {
                    pos: point, button: egui::PointerButton::Primary, pressed,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut layout = None;
            let mut clicked = false;
            let snapshot = if i < 3 { &old_snapshot } else { &no_samples };
            let mut out = ctx.run_ui(raw, |ui| {
                clicked = ui.interact(input_rect, input_id, egui::Sense::click()).clicked();
                if tiny {
                    ui.set_clip_rect(Rect::from_min_size(Pos2::ZERO, vec2(8.0, 8.0)));
                }
                super::super::level_hud::publish_native_passive_text_factor(ui.ctx(), ppp.min(1.5));
                stage_standalone_observation(ui.ctx(), staged);
                layout = with_native_passive_hud_paint(ui, None, None, || {
                    paint_with_staged_observation(ui.ctx(), || {
                        paint_perf_hud_for_managed_game(ui.ctx(), level, snapshot, HudCorner::TopLeft, launch)
                    })
                });
            });
            clicks += usize::from(clicked);
            textures.with_frame(&mut out, |_, out| {
                let plates: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                    Shape::Rect(r) if r.fill == fill => Some((r.rect, s.clip_rect)),
                    _ => None,
                }).collect();
                let text: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                    Shape::Text(t) => Some((t.galley.text(), t.visual_bounding_rect(), s.clip_rect)),
                    _ => None,
                }).collect();
                let Some(expected) = expected else {
                    assert!(layout.is_none() && plates.is_empty() && text.is_empty(), "frame {i}");
                    return;
                };
                let view = layout.as_ref().expect("current nonempty HUD frame");
                assert_eq!(view.level, level);
                assert_eq!(plates, [(view.panel_rect, view.panel_rect)], "frame {i}");
                assert!(screen.expand(0.01).contains_rect(view.panel_rect), "frame {i}");
                assert!(text.iter().any(|(value, _, _)| *value == expected), "frame {i}: {text:?}");
                assert!(text.iter().all(|(_, ink, clip)| clip.expand(0.15).contains_rect(*ink)
                    && view.panel_rect.expand(0.15).contains_rect(*ink)), "frame {i}: {text:?}");
                if i == 0 {
                    full_width = Some(view.panel_rect.width());
                    assert!(view.sparkline_rect.is_some());
                    assert!(view.panel_rect.contains(point), "pointer under visible HUD");
                    assert!(text.iter().any(|(value, _, _)| *value == "287 FPS"));
                } else if i == 1 {
                    assert!(view.panel_rect.width() < full_width.unwrap());
                    assert!(view.panel_rect.contains(point), "press starts under the visible pill");
                    assert!(!text.iter().any(|(value, _, _)| *value == "287 FPS"));
                } else if i >= 3 {
                    assert!(view.sparkline_rect.is_none(), "no outgoing launch's plot: frame {i}");
                    assert!(!text.iter().any(|(value, _, _)| ["173", "287 FPS", "937", "92.0 ms"].contains(value)),
                        "outgoing reading in frame {i}: {text:?}");
                }
                let meshes = ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                assert!(meshes.iter().any(|p| p.clip_rect == view.panel_rect
                    && matches!(&p.primitive, egui::epaint::Primitive::Mesh(m)
                        if m.vertices.iter().any(|v| v.color == fill))), "frame {i} plate mesh");
            });
            assert_eq!(clicks, usize::from(i >= 3), "underlying click must deliver exactly once, frame {i}");
        }
    }

    #[test]
    fn m57l_reattach_consumes_only_current_launch_receipt_across_small_view_and_off() {
        use std::time::Duration;
        // Local cadence instances exercise the actual cost policy only. The
        // native owner decides when a target ends and allocates its policy.
        let mut outgoing = level::PassiveHudCadence::default();
        outgoing.observe(Duration::from_millis(40));
        outgoing.observe(Duration::from_millis(4));
        assert_eq!(outgoing.interval(), Duration::from_millis(500));
        let mut incoming = level::PassiveHudCadence::default();
        assert_eq!(incoming.interval(), level::PASSIVE_HUD_SAMPLE);
        incoming.observe(Duration::from_millis(4));
        assert_eq!(incoming.interval(), level::PASSIVE_HUD_SAMPLE);
        // The new target's cheap sample must neither inherit nor clear A's debt.
        assert_eq!(outgoing.interval(), Duration::from_millis(500));
        outgoing.observe(Duration::from_millis(4));
        assert_eq!(outgoing.interval(), level::PASSIVE_HUD_SAMPLE);

        let a = (42, 71);
        let b = (42, 72); // same game, different launch
        let c = (43, 73);
        let observation = |launch, mfps| HudObservation {
            launch, native_mfps: Some(mfps), output_mfps: None,
            generated: None, direct: None, upscale: UpscaleReadout::default(),
        };
        let old = observation(a, 173_000);
        let fresh = observation(b, 61_000);
        let foreign = observation(c, 37_000);
        let snapshot = sample_snapshot();
        let missing = PerfHudSnapshot::default();
        let plate = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        for level in PerfOverlayLevel::ALL.into_iter().filter(|l| l.is_visible()) {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            for (step, (launch, requested, staged, ppp, size, expected)) in [
                (a, level, Some(old), 1.0, vec2(960.0, 540.0), Some("173")),
                (a, PerfOverlayLevel::Off, Some(old), 1.0, vec2(960.0, 540.0), None),
                // Off did not consume the preceding frame's staging. The
                // reattached same-AppId launch must not inherit that receipt.
                (a, level, None, 1.5, vec2(480.0, 270.0), Some(MISSING_METRIC)),
                // Same AppId and launch also needs an independent observation after a gap.
                (b, level, None, 1.5, vec2(480.0, 270.0), Some(MISSING_METRIC)),
                // Even a current-frame receipt for A does not belong to B.
                (b, level, Some(old), 1.5, vec2(480.0, 270.0), Some(MISSING_METRIC)),
                (b, level, Some(fresh), 1.5, vec2(480.0, 270.0), Some("61")),
                // One-shot receipt cannot stand in for a later observation.
                (b, level, None, 1.5, vec2(480.0, 270.0), Some(MISSING_METRIC)),
                (c, level, Some(fresh), 1.0, vec2(960.0, 540.0), Some(MISSING_METRIC)),
                (c, level, Some(foreign), 1.0, vec2(960.0, 540.0), Some("37")),
                (c, PerfOverlayLevel::Off, None, 1.0, vec2(960.0, 540.0), None),
            ].into_iter().enumerate() {
                let screen = Rect::from_min_size(pos2(0.0, 0.0), size);
                let mut raw = egui::RawInput { screen_rect: Some(screen),
                    time: Some(1.0 + step as f64 * 0.25), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                let mut layout = None;
                let mut viewport = Rect::NOTHING;
                let mut out = ctx.run_ui(raw, |ui| {
                    let ctx = ui.ctx();
                    viewport = ctx.content_rect().intersect(ui.clip_rect());
                    super::super::level_hud::publish_native_passive_text_factor(ctx, 1.0);
                    if let Some(receipt) = staged {
                        stage_standalone_observation(ctx, Some(receipt));
                    }
                    layout = if requested == PerfOverlayLevel::Off {
                        // Exercise the explicit off path without consuming
                        // the staging slot across the no-paint frame.
                        paint_perf_hud_for_managed_game(ctx, requested, &missing, HudCorner::BottomRight, launch)
                    } else {
                        with_native_passive_hud_paint(ui, None, None, || {
                            paint_with_staged_observation(ctx, || {
                                paint_perf_hud_for_managed_game(ctx, requested,
                                    if step == 0 { &snapshot } else { &missing },
                                    HudCorner::BottomRight, launch)
                            })
                        })
                    };
                });
                textures.with_frame(&mut out, |_, out| {
                    let plates: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                        Shape::Rect(r) if r.fill == plate => Some((r.rect, shape.clip_rect)),
                        _ => None,
                    }).collect();
                    let ink: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                        Shape::Text(t) => Some(t.galley.text()), _ => None,
                    }).collect();
                    let Some(want) = expected else {
                        assert!(layout.is_none() && plates.is_empty() && ink.is_empty());
                        return;
                    };
                    let panel = layout.as_ref().expect("visible level fits the current positive viewport");
                    assert_eq!(panel.level, requested);
                    assert!(viewport.expand(0.002).contains_rect(panel.panel_rect));
                    assert_eq!(plates, [(panel.panel_rect, panel.panel_rect)]);
                    assert!(ink.contains(&want), "launch {launch:?} step {step} level {level:?}: {ink:?}");
                    if step != 0 {
                        assert!(!ink.contains(&"173"));
                        if launch == c { assert!(!ink.contains(&"61")); }
                        assert!(panel.sparkline_rect.is_none(), "outgoing frame history cannot appear in a new target's empty snapshot");
                    }
                    let meshes = ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                    assert!(meshes.iter().any(|p| p.clip_rect == panel.panel_rect
                        && matches!(&p.primitive, egui::epaint::Primitive::Mesh(m)
                        if m.vertices.iter().any(|v| v.color == plate))));
                });
            }
        }
    }

    #[test]
    fn m42b_managed_hud_rolling_level_clip_off_and_foreign_reopen() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let a = (42, 7);
        let b = (42, 8); // Same AppId; the outgoing launch still has no authority.
        let a_snapshot = sample_snapshot();
        let fill = Color32::from_rgba_unmultiplied(12, 16, 22, 212);

        let mut a_full = None;
        for (level, launch, receipt, clipped, expected) in [
            (PerfOverlayLevel::FpsOnly, a, (a, 173_000), false, Some("173")),
            (PerfOverlayLevel::FullVertical, a, (a, 173_000), false, Some("173")),
            (PerfOverlayLevel::FullVertical, a, (a, 173_000), true, None),
            (PerfOverlayLevel::FullVertical, a, (a, 173_000), false, Some("173")),
            (PerfOverlayLevel::Off, a, (a, 173_000), false, None),
            (PerfOverlayLevel::FullVertical, b, (a, 173_000), false, Some("--")),
            (PerfOverlayLevel::FullVertical, b, (b, 61_000), false, Some("61")),
        ] {
            let snapshot = if launch == a {
                &a_snapshot
            } else {
                // The new target has no retained successful-present samples.
                &PerfHudSnapshot::default()
            };
            let mut layout = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    if clipped {
                        let clip = Rect::from_min_size(ui.clip_rect().min, vec2(8.0, 8.0));
                        ui.set_clip_rect(clip);
                    }
                    stage_standalone_observation(ui.ctx(), Some(HudObservation {
                        launch: receipt.0,
                        native_mfps: Some(receipt.1),
                        output_mfps: None,
                        generated: None,
                        direct: None,
                        upscale: UpscaleReadout::default(),
                    }));
                    layout = with_native_passive_hud_paint(ui, None, None, || {
                        paint_with_staged_observation(ui.ctx(), || {
                            paint_perf_hud_for_managed_game(
                                ui.ctx(), level, snapshot, HudCorner::TopLeft, launch,
                            )
                        })
                    });
                },
            );
            textures.with_frame(&mut out, |_, out| {
                let plates: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    Shape::Rect(r) if r.fill == fill => Some((r.rect, shape.clip_rect)),
                    _ => None,
                }).collect();
                let meshes = ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                let fill_meshes: Vec<_> = meshes.iter().filter(|primitive| {
                    matches!(&primitive.primitive, egui::epaint::Primitive::Mesh(mesh)
                        if mesh.vertices.iter().any(|v| v.color == fill))
                }).collect();
                let Some(expected) = expected else {
                    assert!(layout.is_none());
                    assert!(plates.is_empty() && fill_meshes.is_empty());
                    assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(_))));
                    return;
                };
                let layout = layout.as_ref().expect("qualified current HUD paint");
                assert_eq!(layout.level, level);
                assert_eq!(plates, [(layout.panel_rect, layout.panel_rect)]);
                assert!(fill_meshes.iter().any(|p| p.clip_rect == layout.panel_rect));
                let text: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    Shape::Text(t) => Some(t.galley.text()),
                    _ => None,
                }).collect();
                assert!(text.contains(&expected), "expected {expected:?}, actual {text:?}");
                if launch == b {
                    assert!(!text.contains(&"173"));
                    assert!(layout.sparkline_rect.is_none(), "no outgoing target's plot");
                } else if level == PerfOverlayLevel::FullVertical {
                    let plot = layout.sparkline_rect.expect("real A history still has a plot");
                    if let Some(prior) = a_full {
                        assert_eq!((layout.panel_rect, plot), prior);
                    } else {
                        a_full = Some((layout.panel_rect, plot));
                    }
                }
            });
        }
    }

    #[test]
    fn w52_passive_hud_uses_current_confirmed_scale_and_current_metrics() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for ppp in [1.0_f32, 1.5] {
            let viewport = Rect::from_min_size(pos2(7.125, 13.625), vec2(1440.0, 900.0) / ppp);
            for (factor, clock, ft, expect_clock) in [
                (Some(1.0), Some((1_200_125_000, 1_200_125_000)), Some(16.0), "1200.125 MHz"),
                (Some(1.5), Some((300_000_000, 3_456_789_000)), Some(10_000.0), "300–3456.789 MHz"),
                (None, None, Some(f32::INFINITY), MISSING_METRIC),
                (Some(1.0), None, None, MISSING_METRIC),
            ] {
                let mut snap = sample_snapshot();
                snap.host_sensors = Some(HudSensorReadout { cpu_clock_hz: clock, ..Default::default() });
                snap.frametime_ms = ft;
                let valid_ft = ft.filter(|v| valid_frametime(*v));
                let expect_ft = format_frametime_ms(valid_ft);
                for level in PerfOverlayLevel::ALL.into_iter().filter(|l| l.is_visible()) {
                    let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                    let mut out = ctx.run_ui(raw, |ui| {
                        let vp = ui.ctx().content_rect().intersect(ui.clip_rect());
                        if let Some(factor) = factor {
                            super::super::level_hud::publish_native_passive_text_factor(ui.ctx(), factor);
                        }
                        assert!(crate::shell::steam_footer_safe_rect(ui.ctx()).is_none());
                        let layout = with_native_passive_hud_paint(ui, None, None, || {
                            paint_perf_hud_with_observation(ui.ctx(), level, &snap, HudCorner::TopRight,
                                HudLocale::En, None, false).unwrap()
                        });
                        let ordinary = compute_perf_hud_layout(level, &snap, vp, HudCorner::TopRight,
                            HudLocale::En).unwrap();
                        assert_eq!(layout.text_factor, factor.unwrap_or(1.0));
                        assert_eq!(layout.font_size, ordinary.font_size * factor.unwrap_or(1.0));
                        assert!(vp.expand(0.001).contains_rect(layout.panel_rect));
                        let values = |label| layout.rows.iter().flat_map(|row| &row.segments)
                            .find(|seg| seg.label == label).map(|seg| seg.value.as_str());
                        assert_eq!(values("Measured CPU frequency"),
                            (level >= PerfOverlayLevel::DetailVertical).then_some(expect_clock));
                        assert_eq!(values(labels_for(HudLocale::En).frametime),
                            (level != PerfOverlayLevel::FpsOnly).then_some(expect_ft.as_str()));
                    });
                    textures.finish(&mut out);
                    assert!((out.pixels_per_point - ppp).abs() < 0.001);
                    let mut ink = Vec::new();
                    for shape in &out.shapes {
                        let Shape::Text(t) = &shape.shape else { continue };
                        let origin = vec2((t.pos.x * ppp).round(), (t.pos.y * ppp).round()) / ppp;
                        let bounds = t.galley.mesh_bounds.translate(origin);
                        if bounds.is_positive() {
                            assert!(shape.clip_rect.expand(0.002).contains_rect(bounds));
                            assert!(ink.iter().all(|other: &Rect| !other.shrink(0.002).intersect(bounds).is_positive()));
                            ink.push(bounds);
                        }
                    }
                    assert!(!ink.is_empty());
                }
            }
        }
    }

    #[test]
    fn w52_compact_fitted_row_does_not_draw_a_separator_for_an_omitted_reading() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let snap = sample_snapshot();
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 240.0));
        for ppp in [1.0_f32, 1.5] {
            let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
            let mut out = ctx.run_ui(raw, |ui| {
                let mut layout = compute_perf_hud_layout(PerfOverlayLevel::HorizontalBar, &snap,
                    viewport, HudCorner::TopLeft, HudLocale::En).unwrap();
                layout.panel_rect = Rect::from_min_size(pos2(7.25, 9.75), vec2(66.0, 42.0));
                layout.content_rect = layout.panel_rect.shrink(3.0);
                layout.sparkline_rect = None;
                layout.rows = vec![HudRow { segments: vec![
                    HudSegment::new("FPS", "60", MetricTone::Normal),
                    HudSegment::new("Clock", "9999.999–9999.999 MHz", MetricTone::Normal),
                    HudSegment::new("UnidentifiableVeryLongMetricLabel", "7", MetricTone::Normal),
                    HudSegment::new("CPU", "8%", MetricTone::Normal),
                ] }];
                paint_layout_contents(ui.painter(), &layout, &snap);
            });
            textures.finish(&mut out);
            let texts: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                Shape::Text(t) => Some(t.galley.text()),
                _ => None,
            }).collect();
            assert_eq!(texts, ["FPS", "60", "|", "CPU", "8%"]);
        }
    }

    #[test]
    fn w52_hud_compact_bar_releases_unused_width_and_keeps_the_real_plot() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(pos2(7.25, 9.75), vec2(1920.0, 1080.0));
        let mut sample = sample_snapshot();
        sample.native_fps = Some(1234.0);
        sample.framegen_output_fps = None;
        sample.direct_scanout = None;
        sample.cpu_percent = Some(100.0);
        sample.ram_used_mib = Some(9876);
        sample.ram_total_mib = Some(9999);
        sample.pack = PackReadout::new(Some(17_500), Some(356), Some(false), Some(false));
        sample.frametime_history.clear();
        for duration in [8.0, 16.7, 37.0] {
            sample.push_frametime(duration);
        }
        for (ppp, factor) in [(1.0, 1.0), (1.42, 1.0), (1.5, 1.5)] {
            let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
            let mut out = ctx.run_ui(raw, |ui| {
                super::super::level_hud::publish_native_passive_text_factor(ui.ctx(), factor);
                let paint = |snapshot, level| paint_perf_hud_with_observation(
                    ui.ctx(), level, snapshot, HudCorner::TopLeft, HudLocale::En, None, false,
                ).unwrap();
                let bar = paint(&sample, PerfOverlayLevel::HorizontalBar);
                assert_eq!(bar.rows.len(), 1);
                assert!(bar.panel_rect.width() < viewport.width() * 0.85);
                let plot = bar.sparkline_rect.expect("keep the measured side plot");
                assert!(!bar.bar_plot_below);
                assert!(bar.content_rect.expand(0.001).contains_rect(plot));
                assert!(hud_text_rect(&bar).right() < plot.left());
                let text = flat_text(&bar);
                assert!(text.contains("1234") && text.contains("17.5") && text.contains("100%"));
                let full = paint(&sample, PerfOverlayLevel::FullVertical);
                assert!(flat_text(&full).contains("9876/9999 MiB"));

                let unknown = PerfHudSnapshot::default();
                let withdrawn = paint(&unknown, PerfOverlayLevel::HorizontalBar);
                assert!(withdrawn.sparkline_rect.is_none());
                assert!(withdrawn.panel_rect.width() < bar.panel_rect.width());
                let text = flat_text(&withdrawn);
                assert!(!text.contains("1234") && !text.contains("17.5"));
                assert!(text.contains(MISSING_METRIC));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m26s_real_sparkline_endpoint_ink_fits_at_fractional_dpr() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let peak = Color32::from_rgb(255, 184, 104);
        let trace = Color32::from_rgb(104, 224, 146);
        for ppp in [1.0_f32, 1.25, 1.42, 1.5] {
            for scale in [0.65_f32, 1.0, 2.0] {
                for samples in [vec![10_000.0], vec![10_000.0, 8.0, 9.0, 10_000.0]] {
                    let plot = Rect::from_min_size(pos2(19.375, 24.625), vec2(82.0, 8.0));
                    let mut history = FrametimeRing::default();
                    for &ms in &samples { history.push(ms); }
                    let mut raw = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(200.0, 120.0))),
                        ..Default::default()
                    };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                    let mut out = ctx.run_ui(raw, |ui| {
                        assert!(paint_sparkline(ui.painter(), plot, &history, scale));
                    });
                    textures.finish(&mut out);
                    assert!((out.pixels_per_point - ppp).abs() < 0.001);
                    let raster = 0.5 / ppp;
                    let mut peaks = 0;
                    let mut dots = 0;
                    let mut traces = 0;
                    for clipped in &out.shapes {
                        match &clipped.shape {
                            Shape::Circle(c) if c.fill == peak || c.fill == trace => {
                                let ink = Rect::from_center_size(c.center, vec2(1.0, 1.0) * (2.0 * (c.radius + raster)));
                                assert!(plot.expand(0.001).contains_rect(ink), "{ppp} {scale} {ink:?}");
                                assert!(clipped.clip_rect.expand(0.001).contains_rect(ink));
                                if c.fill == peak { peaks += 1; } else { dots += 1; }
                            }
                            Shape::Path(path) if path.points.len() == samples.len() => {
                                let radius = path.stroke.width * 0.5 + raster;
                                let inner = plot.shrink(radius).expand(0.001);
                                assert!(path.points.iter().all(|point| inner.contains(*point)));
                                assert_eq!(path.points.len(), samples.len());
                                assert!(path.points.windows(2).all(|p| p[0].x < p[1].x));
                                traces += 1;
                            }
                            _ => {}
                        }
                    }
                    assert_eq!((peaks, dots, traces),
                        if samples.len() == 1 { (1, 1, 0) } else { (2, 0, 1) });
                    assert_eq!(history.latest(), samples.last().copied());
                }
            }
        }
    }

    #[test]
    fn m26s_safe_frame_with_long_reading_low_battery_and_focused_menu() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let focus = Id::new("m26s-menu-existing-focus");
        let mut snap = sample_snapshot();
        snap.native_fps = Some(240.0);
        snap.generated_frames = Some(u64::MAX);
        snap.battery_percent = Some(7.0);
        snap.scanout_mode = Some("Unusually long process-name / ".repeat(40));
        snap.push_frametime(10_000.0);
        for (ppp, factor) in [(1.0, Some(1.0)), (1.25, Some(1.25)), (1.5, Some(1.5)), (1.42, None)] {
            for level in PerfOverlayLevel::ALL.into_iter().filter(|l| l.is_visible()) {
                let viewport = Rect::from_min_size(pos2(8.375, 13.625), vec2(1320.0, 900.0) / ppp);
                let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                let mut actual = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    let frame = ui.ctx().content_rect();
                    let menu = Rect::from_min_size(frame.min, vec2(frame.width(), 42.5));
                    if let Some(factor) = factor {
                        super::super::level_hud::publish_native_passive_text_factor(ui.ctx(), factor);
                    }
                    ui.ctx().memory_mut(|m| m.request_focus(focus));
                    let layout = paint_perf_hud_with_observation_and_menu(
                        ui.ctx(), level, &snap, HudCorner::TopRight, HudLocale::En, None, false, [Some(menu), None],
                    ).unwrap();
                    assert_eq!(ui.ctx().memory(|m| m.focused()), Some(focus));
                    assert_eq!(layout.text_factor, factor.unwrap_or(1.0));
                    assert!(frame.expand(0.001).contains_rect(layout.panel_rect));
                    assert!(!layout.panel_rect.intersect(menu).is_positive());
                    assert_eq!(layout.sparkline_rect.is_some(), level != PerfOverlayLevel::FpsOnly);
                    actual = Some(layout);
                });
                textures.finish(&mut out);
                let layout = actual.unwrap();
                let mut texts = Vec::new();
                for clipped in &out.shapes {
                    let Shape::Text(t) = &clipped.shape else { continue; };
                    let origin = vec2((t.pos.x * ppp).round(), (t.pos.y * ppp).round()) / ppp;
                    let ink = t.galley.mesh_bounds.translate(origin);
                    if ink.is_positive() {
                        assert!(clipped.clip_rect.expand(0.002).contains_rect(ink));
                        assert!(layout.sparkline_rect.is_none_or(|plot| !ink.intersect(plot).is_positive()));
                    }
                    texts.push((t.galley.text(), t.galley.elided));
                }
                assert!(texts.contains(&("240", false)));
                if level != PerfOverlayLevel::FpsOnly {
                    assert!(texts.iter().any(|(text, elided)| text.starts_with("7% ") && !elided));
                    assert!(texts.contains(&("10000.0 ms", false)));
                }
                if level == PerfOverlayLevel::FullVertical {
                    assert!(texts.contains(&("18446744073709551615", false)));
                    assert!(texts.iter().any(|(text, elided)| text.starts_with("Unusually long") && *elided));
                }
            }
        }
    }

    #[test]
    fn m43f_floating_hud_reflow_retains_right_edge_on_equal_readings() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(7.375, 13.625), vec2(222.0, 390.0));
        let hud_bg = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        for (ppp, factor) in [(1.42, 1.0), (1.5, 1.5)] {
            for corner in [HudCorner::TopRight, HudCorner::BottomRight] {
                let mut unblocked = None;
                for (fps, blocked) in [(Some(120.0), false), (Some(120.0), true),
                    (None, true), (Some(120.0), false)]
                {
                    let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                    let mut painted = None;
                    let mut out = ctx.run_ui(raw, |ui| {
                        let viewport = ui.ctx().content_rect();
                        let menu = blocked.then(|| Rect::from_min_max(
                            pos2(viewport.left() + 111.0, viewport.top()),
                            pos2(viewport.left() + 123.0, viewport.bottom()),
                        ));
                        super::super::level_hud::publish_native_passive_text_factor(ui.ctx(), factor);
                        painted = paint_perf_hud_with_observation_and_menu(
                            ui.ctx(), PerfOverlayLevel::FpsOnly, &PerfHudSnapshot {
                                native_fps: fps, direct_scanout: Some(true), ..Default::default()
                            }, corner, HudLocale::En, None, false, [menu, None],
                        ).map(|layout| (viewport, menu, layout));
                    });
                    textures.finish(&mut out);

                    let (viewport, menu, layout) = painted.expect("a complete FPS reading fits");
                    let panel = layout.panel_rect;
                    let safe = hud_safe_viewport(viewport, (14.0 * layout.scale).round());
                    assert!(safe.expand(0.002).contains_rect(panel));
                    assert!(match corner {
                        HudCorner::TopRight => (panel.top() - safe.top()).abs() < 0.002,
                        HudCorner::BottomRight => (panel.bottom() - safe.bottom()).abs() < 0.002,
                        _ => unreachable!(),
                    });
                    if let Some(menu) = menu {
                        assert!(panel.left() >= menu.right()
                            && (panel.right() - safe.right()).abs() < 0.002,
                            "equal readings must keep the right edge: {panel:?} vs {menu:?}");
                    } else if let Some(previous) = unblocked {
                        assert_eq!(panel, previous, "removing obstruction restores exact geometry");
                    } else {
                        unblocked = Some(panel);
                    }
                    assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r)
                        if r.fill == hud_bg && r.rect == panel && s.clip_rect == panel)));
                    let expected = if fps.is_some() { "120" } else { MISSING_METRIC };
                    assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t)
                        if t.galley.text() == expected && !t.galley.elided
                            && s.clip_rect.expand(0.5).contains_rect(t.visual_bounding_rect()))));
                }
            }
        }
    }

    #[test]
    fn w52_hud_inline_qam_preview_draws_only_current_level_and_no_measurements() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let pane = Rect::from_min_size(pos2(811.25, 83.5), vec2(414.0, 600.0));
        let background = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        for (ppp, factor) in [(1.0, 1.0), (1.42, 1.0), (1.5, 1.5)] {
            for level in [PerfOverlayLevel::FullVertical, PerfOverlayLevel::FpsOnly,
                PerfOverlayLevel::DetailVertical, PerfOverlayLevel::HorizontalBar, PerfOverlayLevel::Off]
            {
                let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                let mut expected_panel = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    // Even an injected unrelated producer stamp cannot enter the preview.
                    publish_hud_observation(ui.ctx(), Some(HudObservation {
                        launch: (42, 7), native_mfps: Some(1_234_000), output_mfps: Some(2_468_000),
                        generated: Some(9876), direct: Some(true), upscale: UpscaleReadout::default(),
                    }));
                    let preview = paint_qam_layout_preview(ui.painter(), pane, level, factor, HudLocale::En);
                    assert_eq!(preview.is_some(), level.is_visible());
                    if let Some(layout) = preview {
                        assert_eq!(layout.level, level);
                        assert_eq!(layout.text_factor, factor);
                        assert!(pane.contains_rect(layout.panel_rect));
                        assert!(layout.sparkline_rect.is_none() && !layout.plot_requested);
                        assert!(layout.rows.iter().flat_map(|row| &row.segments).all(|s|
                            !s.value.chars().any(|c| c.is_ascii_digit())));
                        expected_panel = Some(layout.panel_rect);
                    }
                });
                textures.finish(&mut out);
                let panels: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                    Shape::Rect(r) if r.fill == background => Some((r.rect, s.clip_rect)),
                    _ => None,
                }).collect();
                assert_eq!(panels, expected_panel.into_iter().map(|r| (r, r)).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn m27v_qam_inline_preview_preserves_scroll_height_offscreen_and_skips_narrow_plate() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let pane = Rect::from_min_size(pos2(811.25, 83.5), vec2(414.0, 600.0));
        let narrow_pane = Rect::from_min_size(pos2(811.25, 83.5), vec2(8.0, 240.0));
        let background = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        for level in PerfOverlayLevel::ALL.into_iter().filter(|level| level.is_visible()) {
            let mut visible_rect = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                visible_rect = paint_qam_layout_preview(ui.painter(), pane, level, 1.0, HudLocale::En)
                    .map(|layout| layout.panel_rect);
            });
            textures.finish(&mut out);
            let visible_rect = visible_rect.expect("visible QAM preview layout");
            let offscreen_clip = Rect::from_min_size(
                pos2(pane.left(), visible_rect.bottom() + 20.0),
                vec2(pane.width(), 40.0),
            );
            assert!(!offscreen_clip.intersect(visible_rect).is_positive());

            let mut offscreen_rect = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                let clipped = ui.painter().with_clip_rect(offscreen_clip);
                offscreen_rect = paint_qam_layout_preview(&clipped, pane, level, 1.0, HudLocale::En)
                    .map(|layout| layout.panel_rect);
            });
            textures.finish(&mut out);
            assert_eq!(offscreen_rect, Some(visible_rect),
                "scrolled-off QAM preview must preserve row geometry without painting");
            assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r) if r.fill == background)));
            assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(_))));

            let mut narrow_rect = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                narrow_rect = paint_qam_layout_preview(ui.painter(), narrow_pane, level, 1.0, HudLocale::En)
                    .map(|layout| layout.panel_rect);
            });
            textures.finish(&mut out);
            assert!(narrow_rect.is_none(), "impossible narrow preview must not report a drawn panel");
            assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r) if r.fill == background)));
            assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(_))));
        }
    }

    #[test]
    fn w41_hud_level_switch_paints_on_the_first_pass_and_leaves_no_old_panel() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let snap = sample_snapshot();
        let background = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        let steps = [
            (PerfOverlayLevel::FpsOnly, HudCorner::TopLeft),
            (PerfOverlayLevel::FpsOnly, HudCorner::BottomRight),
            (PerfOverlayLevel::HorizontalBar, HudCorner::BottomRight),
            (PerfOverlayLevel::FullVertical, HudCorner::TopRight),
            (PerfOverlayLevel::DetailVertical, HudCorner::BottomLeft),
            (PerfOverlayLevel::FpsOnly, HudCorner::TopLeft),
            (PerfOverlayLevel::Off, HudCorner::BottomRight),
            (PerfOverlayLevel::FullVertical, HudCorner::BottomRight),
        ];
        for scale in [1.0_f32, 1.25, 1.42, 1.5] {
            let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0 / scale, 800.0 / scale));
            for (level, corner) in steps {
                let mut panel = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(viewport), ..Default::default()
                }, |ui| {
                    panel = paint_perf_hud_with_observation(ui.ctx(), level, &snap,
                        corner, HudLocale::En, None, false).map(|layout| layout.panel_rect);
                });
                textures.finish(&mut out);
                let painted: Vec<_> = out.shapes.iter().filter_map(|shape| {
                    match &shape.shape {
                        egui::Shape::Rect(rect) if rect.fill == background => Some((rect.rect, shape.clip_rect)),
                        _ => None,
                    }
                }).collect();
                assert_eq!(panel.is_some(), level.is_visible());
                if let Some(panel) = panel {
                    assert_eq!(painted, vec![(panel, panel)]);
                    assert!(viewport.contains_rect(panel));
                    let corner = if level == PerfOverlayLevel::HorizontalBar { HudCorner::TopLeft } else { corner };
                    match corner {
                        HudCorner::TopLeft => assert!(panel.left() < viewport.center().x && panel.top() < viewport.center().y),
                        HudCorner::TopRight => assert!(panel.right() > viewport.center().x && panel.top() < viewport.center().y),
                        HudCorner::BottomLeft => assert!(panel.left() < viewport.center().x && panel.bottom() > viewport.center().y),
                        HudCorner::BottomRight => assert!(panel.right() > viewport.center().x && panel.bottom() > viewport.center().y),
                    }
                } else {
                    assert!(painted.is_empty());
                }
            }
        }
    }

    #[test]
    fn w52_live_hud_runtime_scale_level_and_missing_snapshot_replace_old_panel() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let snap = sample_snapshot();
        let missing = PerfHudSnapshot::default();
        let background = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        let steps = [
            (PerfOverlayLevel::FullVertical, 1.0_f32, 1.0_f32, &snap),
            (PerfOverlayLevel::HorizontalBar, 1.5, 1.5, &snap),
            (PerfOverlayLevel::DetailVertical, 1.25, 1.25, &missing),
            (PerfOverlayLevel::FpsOnly, 1.5, 1.5, &missing),
            (PerfOverlayLevel::Off, 1.5, 1.5, &missing),
            (PerfOverlayLevel::FullVertical, 1.0, 1.0, &snap),
        ];
        for (level, ppp, factor, snapshot) in steps {
            let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1280.0 / ppp, 800.0 / ppp));
            let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
            let mut layout = None;
            let mut out = ctx.run_ui(raw, |ui| {
                super::super::level_hud::publish_native_passive_text_factor(ui.ctx(), factor);
                layout = paint_perf_hud_with_observation(ui.ctx(), level, snapshot,
                    HudCorner::TopRight, HudLocale::En, None, false);
            });
            textures.finish(&mut out);
            let painted: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                Shape::Rect(rect) if rect.fill == background => Some((rect.rect, shape.clip_rect)),
                _ => None,
            }).collect();
            assert_eq!(layout.is_some(), level.is_visible());
            if let Some(layout) = layout {
                assert_eq!(painted, vec![(layout.panel_rect, layout.panel_rect)]);
                assert!(viewport.contains_rect(layout.panel_rect));
                if snapshot.native_fps.is_none() {
                    assert!(flat_text(&layout).contains(MISSING_METRIC));
                    assert!(!flat_text(&layout).contains("59.6"));
                }
            } else {
                assert!(painted.is_empty());
            }
        }
    }

    #[test]
    fn contract_f_five_level_profile_overlay_roundtrip() {
        assert_eq!(PerfOverlayLevel::ALL.len(), 5);
        assert_eq!(client::perf_profile::OverlayLevel::ALL.len(), 5);
        for (profile_level, expected_hud) in client::perf_profile::OverlayLevel::ALL
            .into_iter()
            .zip(PerfOverlayLevel::ALL)
        {
            let hud_level = PerfOverlayLevel::from_profile_level(profile_level);
            assert_eq!(hud_level, expected_hud);
            assert_eq!(hud_level as u8, profile_level.as_u8());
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

    #[test]
    fn m49s_qam_live_levels_keep_whole_current_ink_and_underlay_contact() {
        use PerfOverlayLevel::{DetailVertical, FpsOnly, FullVertical, HorizontalBar, Off};
        let bg = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
        let focus = Id::unique("m49s-hud-underlay");
        let corner = HudCorner::BottomRight;
        for (locale, dpr, zoom) in [(HudLocale::En, 1.42, 1.0),
            (HudLocale::Fr, 1.0, 1.5), (HudLocale::Es, 1.25, 1.0)]
        {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(pos2(4.125, 7.625), vec2(415.0, 455.0));
            let inset = Rect::from_min_max(screen.min + vec2(11.5, 9.25),
                screen.max - vec2(47.375, 23.5));
            let button = Rect::from_min_size(inset.min + vec2(17.0, 15.0), vec2(24.0, 20.0));
            let point = button.center();
            let mut clicks = 0;
            let mut old_four = None;
            for (frame, (level, factor, rate, interval, cpu_temp, contact)) in [
                (FullVertical, 1.0, Some(0.0005), Some(10_000.0), Some(137.0), None),
                (HorizontalBar, 1.5, Some(9999.0), Some(9999.0), None, Some(true)),
                (DetailVertical, 1.42, Some(0.0), Some(8.3), None, Some(false)),
                (FpsOnly, 1.5, None, None, Some(137.0), None),
                (Off, 1.5, Some(9999.0), Some(9999.0), Some(137.0), None),
                (FullVertical, 1.0, Some(0.0005), Some(10_000.0), None, None),
            ].into_iter().enumerate() {
                ctx.set_zoom_factor(zoom);
                let mut raw = egui::RawInput {
                    screen_rect: Some(screen), time: Some(frame as f64 * 0.02), ..Default::default()
                };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                if let Some(pressed) = contact {
                    raw.events.push(egui::Event::PointerMoved(point));
                    raw.events.push(egui::Event::PointerButton {
                        pos: point, button: egui::PointerButton::Primary, pressed,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                let mut snap = sample_snapshot();
                snap.native_fps = rate;
                snap.framegen_output_fps = Some(1234.0);
                snap.generated_frames = Some(7);
                snap.cpu_percent = Some(83.0);
                snap.cpu_temp_c = cpu_temp;
                snap.gpu_percent = Some(0.0);
                snap.gpu_temp_c = Some(71.0);
                snap.frametime_history.clear();
                if level == HorizontalBar || level >= DetailVertical {
                    for interval in [0.04, 8.333, 10_000.0] { snap.push_frametime(interval); }
                }
                snap.frametime_ms = interval;
                let mut layout = None;
                let mut clicked = false;
                let mut focused = None;
                let mut current_safe = Rect::NOTHING;
                let mut output = ctx.run_ui(raw, |ui| {
                    current_safe = inset.intersect(ui.ctx().content_rect());
                    ui.set_clip_rect(current_safe);
                    clicked = ui.interact(button, focus, egui::Sense::click()).clicked();
                    ui.ctx().memory_mut(|m| m.request_focus(focus));
                    super::super::level_hud::publish_native_passive_text_factor(ui.ctx(), factor);
                    layout = with_native_passive_hud_paint(ui, None, None, || {
                        paint_perf_hud(ui.ctx(), level, &snap, corner, locale)
                    });
                    focused = ui.ctx().memory(|m| m.focused());
                });
                textures.finish(&mut output);
                assert_eq!(focused, Some(focus), "{locale:?} at frame {frame}");
                clicks += usize::from(clicked);
                assert_eq!(clicked, frame == 2, "{locale:?} at frame {frame}");
                let plates: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                    Shape::Rect(rect) if rect.fill == bg => Some((rect.rect, shape.clip_rect)),
                    _ => None,
                }).collect();
                let text: Vec<_> = output.shapes.iter().filter_map(|shape| {
                    let Shape::Text(t) = &shape.shape else { return None; };
                    let ppp = output.pixels_per_point;
                    let origin = vec2((t.pos.x * ppp).round(), (t.pos.y * ppp).round()) / ppp;
                    let ink = t.galley.mesh_bounds.translate(origin);
                    ink.is_positive().then_some((t.galley.text(), t.galley.elided, ink, shape.clip_rect))
                }).collect();
                if level == Off {
                    assert!(layout.is_none() && plates.is_empty() && text.is_empty());
                    continue;
                }
                let layout = layout.expect("visible current level in the narrow safe aperture");
                assert_eq!((layout.level, layout.text_factor), (level, factor));
                assert_eq!(plates, [(layout.panel_rect, layout.panel_rect)]);
                assert!(current_safe.contains_rect(layout.panel_rect));
                let expected_top_left = level == HorizontalBar;
                let safe = hud_safe_viewport(current_safe, (14.0 * layout.scale).round());
                let anchor = if expected_top_left { HudCorner::TopLeft } else { corner };
                assert!(hud_anchor_point(layout.panel_rect, anchor)
                    .distance(hud_anchor_point(safe, anchor)) < 0.002);
                if frame == 1 {
                    assert!(layout.panel_rect.contains(point), "the down lands under actual HUD");
                    assert!(layout.rows.len() > 1, "narrow actual bar reflows into multiple rows");
                }
                for (idx, (actual, _, ink, clip)) in text.iter().enumerate() {
                    assert!(clip.expand(0.002).contains_rect(*ink)
                        && layout.panel_rect.contains_rect(*ink), "{locale:?} frame {frame} {actual} {ink:?}");
                    assert!(text[..idx].iter().all(|(_, _, prior, _)| {
                        !prior.shrink(0.002).intersect(*ink).is_positive()
                    }), "{locale:?} frame {frame} overlapping {actual}");
                    if let Some(plot) = layout.sparkline_rect {
                        assert!(!plot.intersect(*ink).is_positive(), "plot covers {actual}");
                    }
                }
                let whole = |value: &str| text.iter().any(|(t, ellipsis, _, _)| *t == value && !*ellipsis);
                let paired = |label: &str, value: &str| text.windows(2).any(|pair| {
                    pair[0].0 == label && !pair[0].1 && pair[1].0 == value && !pair[1].1
                });
                let labels = labels_for(locale);
                let output_rate = if labels.framegen_fps.contains("FPS") { "1234" } else { "1234 FPS" };
                assert!(paired(labels.framegen_fps, output_rate),
                    "independent measured output {locale:?} frame {frame} {text:?}");
                assert!(paired(labels.native_fps,
                    ["<0.001", "9999", "0", MISSING_METRIC, "", "<0.001"][frame]));
                assert_eq!(whole("RAM"), level == FullVertical);
                assert_eq!(whole("VRAM"), level == FullVertical);
                assert_eq!(whole("0% 71°C"), level != FpsOnly);
                assert_eq!(whole("83% 137°C"), frame == 0);
                assert_eq!(whole("83% --"), level != FpsOnly && frame != 0);
                if level != FpsOnly {
                    assert!(whole(["10000.0 ms", "9999.0 ms", "8.3 ms", "", "", "10000.0 ms"][frame]));
                    let cpu = text.iter().find(|(name, _, _, _)| *name == "CPU").unwrap().2;
                    let gpu = text.iter().find(|(name, _, _, _)| *name == "GPU").unwrap().2;
                    if frame == 0 { old_four = Some((layout.panel_rect, cpu.left(), gpu.left())); }
                    if frame == 5 {
                        assert_eq!(old_four, Some((layout.panel_rect, cpu.left(), gpu.left())),
                            "restored level keeps columns despite a withdrawn temperature");
                    }
                } else {
                    assert!(!whole("10000.0 ms") && !whole("9999.0 ms") && !whole("8.3 ms"));
                    assert!(!whole("CPU") && !whole("GPU") && layout.sparkline_rect.is_none());
                }
            }
            assert_eq!(clicks, 1, "{locale:?}");
        }
    }
}

#[cfg(test)]
mod w21_hud_tests {
    use super::*;
    use super::tests::sample_snapshot;
    #[test]
    fn wake_gap_does_not_become_a_frame_or_infer_generated_fps() {
        let mut sample = PerfHudSnapshot::default();
        sample.push_frametime(16.0);
        sample.push_frametime(60_000.0);
        assert_eq!(sample.frametime_history.latest(), Some(16.0));
        assert_eq!(sample.sanitized_frametime_ms(), Some(16.0));
        assert_eq!(sample.sanitized_native_fps(), None);
        assert_eq!(sample.sanitized_framegen_fps(), None);
    }

    #[test]
    fn m55e_digit_transition_keeps_order_and_ink() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for size in [vec2(1920.0, 1080.0), vec2(1280.0, 720.0)] {
        let viewport = Rect::from_min_size(pos2(9.375, 7.625), size);
        let corner = HudCorner::TopRight;
        for ppp in [1.0_f32, 1.42, 1.5] {
            for factor in [1.0_f32, 1.25, 1.5] {
                for level in PerfOverlayLevel::ALL.into_iter().filter(|l| l.is_visible()) {
                    let mut first_panel = None;
                    for (sample_index, (fps, fps_text, interval, ft_text)) in [
                        (Some(9.0), "9", Some(9.94), "9.9 ms"),
                        (Some(99.0), "99", Some(99.96), "100.0 ms"),
                        (Some(9999.0), "9999", Some(10_000.0), "10000.0 ms"),
                        (None, "--", None, "--"),
                        (Some(0.0005), "<0.001", Some(0.04), "<0.1 ms"),
                        (Some(9.0), "9", Some(9.94), "9.9 ms"),
                    ].into_iter().enumerate() {
                        let mut sample = sample_snapshot();
                        sample.native_fps = fps;
                        sample.framegen_output_fps = Some(123.0);
                        sample.generated_frames = Some(1234);
                        sample.direct_scanout = Some(true);
                        sample.frametime_ms = interval;
                        // A missing current interval is not a missing history.
                        // Keep actual prior samples in the ring without relabeling them.
                        let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                        let mut expected = Vec::<String>::new();
                        let mut panel = Rect::NOTHING;
                        let mut text_rect = Rect::NOTHING;
                        let mut out = ctx.run_ui(raw, |ui| {
                            let mut layout = compute_perf_hud_layout(level, &sample, viewport, corner, HudLocale::En).unwrap();
                            apply_hud_text_factor(&mut layout, viewport, corner, factor);
                            assert!((layout.text_factor - factor).abs() < 0.001);
                            reflow_hud_rows(ui.ctx(), &mut layout, viewport, corner);
                            assert!(fit_short_hud_rows(ui.ctx(), &mut layout));
                            let safe = hud_safe_viewport(viewport, (14.0 * layout.scale).round());
                            assert!(safe.expand(0.002).contains_rect(layout.panel_rect));
                            if level != PerfOverlayLevel::HorizontalBar {
                                assert!((layout.panel_rect.right() - safe.right()).abs() <= 0.002,
                                    "{level:?}: right edge drift");
                            }
                            panel = layout.panel_rect;
                            text_rect = hud_text_rect(&layout);
                            assert!(panel.contains_rect(text_rect));
                            if let Some(plot) = layout.sparkline_rect {
                                assert!(!plot.intersect(text_rect).is_positive());
                            }
                            for row in &layout.rows {
                                for seg in &row.segments {
                                    if !seg.label.is_empty() { expected.push(seg.label.clone()); }
                                    expected.push(seg.value.clone());
                                }
                            }
                            assert!(expected.windows(2).any(|p| p[0] == "Native FPS" && p[1] == fps_text));
                            assert!(expected.windows(2).any(|p| p[0] == "FrameGen Out" && p[1] == "123 FPS"));
                            let index = |label: &str| expected.iter().position(|v| v == label).unwrap();
                            assert!(index("Native FPS") < index("FrameGen Out"));
                            if level != PerfOverlayLevel::FpsOnly {
                                assert!(expected.windows(2).any(|p| p[0] == "FT" && p[1] == ft_text));
                                assert!(index("Native FPS") < index("FT") && index("FT") < index("CPU") && index("CPU") < index("GPU"));
                                if level == PerfOverlayLevel::HorizontalBar { assert!(index("FrameGen Out") < index("FT")); }
                                else { assert!(index("FT") < index("FrameGen Out")); }
                            }
                            assert!(paint_layout_contents(&ui.painter().with_clip_rect(panel), &layout, &sample));
                        });
                        textures.finish(&mut out);
                        if sample_index == 0 { first_panel = Some(panel); }
                        if sample_index == 5 { assert_eq!(first_panel, Some(panel), "restored reading restores exact geometry"); }
                        assert!((out.pixels_per_point - ppp).abs() < 0.001);
                        let mut actual = Vec::new();
                        let mut painted = Vec::<Rect>::new();
                        for shape in &out.shapes {
                            let Shape::Text(t) = &shape.shape else { continue };
                            let origin = vec2((t.pos.x * ppp).round(), (t.pos.y * ppp).round()) / ppp;
                            let ink = t.galley.mesh_bounds.translate(origin);
                            if ink.is_positive() {
                                assert!(shape.clip_rect.expand(0.002).contains_rect(ink)
                                    && text_rect.expand(0.002).contains_rect(ink)
                                    && panel.expand(0.002).contains_rect(ink),
                                    "{level:?} {ppp} {factor}: {:?} {ink:?}", t.galley.text());
                                assert!(painted.iter().all(|prev| !prev.shrink(0.002).intersect(ink).is_positive()),
                                    "{level:?} {ppp} {factor}: overlapping {:?}", t.galley.text());
                                painted.push(ink);
                            }
                            assert!(!t.galley.elided, "complete numeric reading");
                            if t.galley.text() != "|" { actual.push(t.galley.text().to_owned()); }
                        }
                        assert_eq!(actual, expected, "{level:?} {ppp} {factor} {fps_text} {ft_text}");
                    }
                }
            }
        }
        }
    }

}
