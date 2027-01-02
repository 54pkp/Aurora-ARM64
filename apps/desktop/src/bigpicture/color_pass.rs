//! 2-Tier Odin 3 Display Color Grading & Night Mode Viewport Pass.
//!
//! Verified Odin 3 (`msm_dpu` CRTC 257) hardware & compositor constraints:
//! - `msm_dpu` CRTC 257 exposes hardware `CTM` (3x3 signed s31.32 fixed-point),
//!   `DEGAMMA_LUT` (256 entries), and `DPU_3D_LUT`, and does NOT expose `GAMMA_LUT`.
//! - Under `aurora-sway`, Sway holds DRM Master, so Aurora cannot issue direct
//!   KMS `CTM` property ioctls without failing with `EACCES`/`EBUSY`.
//! - Therefore Aurora uses a 2-Tier SDR color pipeline:
//!   - **Tier 1** (Gamescope / CTM-capable compositor): exact 3x3 row-major CTM
//!     encoded in Linux `struct drm_color_ctm` s31.32 sign-magnitude format.
//!   - **Tier 2** (Universal live fallback under Sway): strictly click-through
//!     (`egui::LayerId::new(egui::Order::Foreground, ...)` via `ctx.layer_painter`,
//!     zero pointer/focus capture) viewport tint overlay so dragging Display
//!     sliders gives instant real-time visual feedback with zero DRM Master errors.
//! - **Mandatory HDR Guard**: Whenever `hdr_or_auto_hdr_active` is `true`, BOTH
//!   tiers bypass SDR CTM/Night Mode cleanly (`ColorPassPlan::BypassedForHdr`) and
//!   never mutate `AutoHdrSettings`, `DXVK_HDR`, `PROTON_ENABLE_HDR`, or
//!   `ENABLE_HDR_WSI`.

use super::system::accessibility::{
    ColorblindFilterMode, DEFAULT_COLORBLIND_STRENGTH, clamp_colorblind_strength, const_label,
};
use egui::{Color32, CornerRadius, Id, LayerId, Order, Rect, Stroke, StrokeKind, Ui, pos2, vec2};
use serde::{Deserialize, Serialize};
use i18n::t;
use std::sync::atomic::{AtomicBool, Ordering};

mod advanced_night;
pub(crate) use advanced_night::{
    advanced_night_applied, advanced_night_available, advanced_night_sample,
    paint_root_color_pass, retire_root_night, with_advanced_night,
};

/// Process-wide protection latch, not a report of display signaling or a
/// claim about currently applied mapping. Unknown managed output is protected.
static LIVE_OUTPUT_HDR_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Process-wide live fullscreen DRM direct-scanout state reported by compositor feedback.
static LIVE_DIRECT_SCANOUT_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Process-wide compositor hardware-CTM capability override (e.g. Gamescope / tests).
static LIVE_COMPOSITOR_SUPPORTS_CTM: AtomicBool = AtomicBool::new(false);

/// This eligibility is deliberately narrower than raw monitor HDR support.
/// Configuration is a requested target, not a measured panel peak.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn dsi_hdr_650_available(
    configured: bool, connector: Option<&str>, internal_only: bool,
    output_hdr: Option<bool>, matching_plane: bool,
) -> bool {
    configured && connector == Some("DSI-1") && internal_only
        && output_hdr == Some(true) && matching_plane
}

/// Sets the serialized output protection veto (including unknown/mapped HDR).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn set_live_output_hdr_active(active: bool) {
    LIVE_OUTPUT_HDR_ACTIVE.store(active, Ordering::Release);
}

/// Returns the output protection veto, not evidence of an actual HDR mode.
pub(crate) fn live_output_hdr_active() -> bool {
    LIVE_OUTPUT_HDR_ACTIVE.load(Ordering::Acquire)
}

/// Updates whether fullscreen DRM direct scanout is currently active on the display.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn set_live_direct_scanout_active(active: bool) {
    LIVE_DIRECT_SCANOUT_ACTIVE.store(active, Ordering::Release);
}

/// Returns `true` when fullscreen DRM direct scanout is currently active.
pub(crate) fn live_direct_scanout_active() -> bool {
    LIVE_DIRECT_SCANOUT_ACTIVE.load(Ordering::Acquire)
}

/// Read the shared Sway broker for the captured wake. An observation from a
/// retired wake is not evidence of the current output, on either UI surface.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn scoped_color_feedback_for_wake(
    wake: u64,
) -> Option<crate::odin_sway::feedback::LiveDisplayFeedback> {
    let receipt = crate::odin_sway::feedback::live_display_feedback(wake);
    (crate::odin_resume::recovery::global_wake_epoch() == wake).then_some(receipt)
}

/// Applied output mapping evidence is independent of the compositor's raw
/// HDR image-description/signaling flag. Legacy has no applied DSI receipt;
/// Unconfirmed means one is required but not currently proven.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OutputColorMapping {
    #[default]
    Legacy,
    Unconfirmed,
    NativePq,
    StandardPq,
    Auto,
}

impl OutputColorMapping {
    pub(crate) fn protects_sdr(self) -> bool { self != Self::Legacy }

    pub(crate) fn confirmed_hdr(self) -> bool {
        matches!(self, Self::NativePq | Self::StandardPq | Self::Auto)
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::NativePq => format!("{} PQ", t!("Native")),
            Self::StandardPq => "HDR10 (PQ)".to_owned(),
            Self::Auto => format!("{} HDR", t!("Auto")),
            Self::Legacy | Self::Unconfirmed => t!("Unknown").to_owned(),
        }
    }
}

/// Same accepted broker observation for the UI readout, plan and final paint.
/// Keep raw `hdr` for signaling consumers; it is not a mapping or policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ColorOutputObservation {
    pub(crate) managed: bool,
    pub(crate) hdr: Option<bool>,
    pub(crate) direct_scanout: Option<bool>,
    pub(crate) mapping: OutputColorMapping,
}

impl ColorOutputObservation {
    pub(crate) fn hdr_protected(self, independent: bool, unmanaged_legacy: bool) -> bool {
        independent || self.mapping.protects_sdr()
            || if self.managed { self.hdr != Some(false) } else { unmanaged_legacy }
    }

    pub(crate) fn mapping_unconfirmed(self) -> bool {
        self.mapping == OutputColorMapping::Unconfirmed
            || self.managed && self.hdr.is_none() && !self.mapping.confirmed_hdr()
    }

    pub(crate) fn signaling_label(self) -> &'static str {
        match self.hdr {
            Some(true) => t!("HDR on"),
            Some(false) => t!("SDR"),
            None => t!("Unknown"),
        }
    }

    pub(crate) fn signaling_readout(self) -> String {
        format!("{} · {}", t!("HDR signaling"), self.signaling_label())
    }

    pub(crate) fn mapping_readout(self) -> String {
        format!("{} · {}", t!("Applied color mapping"), self.mapping.label())
    }
}

/// Stable parts of the broker's observed output readback. An output flip is
/// not a lease and does not prove which application pixels were presented.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ColorOutputIdentity {
    node: u64,
    activation: u64,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn color_output_identity(sample: &crate::odin_sway::feedback::LiveDisplayFeedback) -> Option<ColorOutputIdentity> {
    sample.output_flip.map(|flip| ColorOutputIdentity {
        node: flip.output_node,
        activation: flip.activation,
    })
}

/// Overrides compositor hardware-CTM support in tests.
#[cfg(test)]
pub(crate) fn set_live_compositor_supports_ctm(supported: bool) {
    LIVE_COMPOSITOR_SUPPORTS_CTM.store(supported, Ordering::Release);
}

/// Returns `true` when the active compositor has explicitly confirmed Tier-1
/// hardware DRM CTM support via `LIVE_COMPOSITOR_SUPPORTS_CTM`.
///
/// Until a live CTM IPC sender is wired, `GAMESCOPE_WAYLAND_DISPLAY` alone
/// must not claim Tier-1 support so color adjustments honestly fall back to
/// Tier 2 instead of being dropped as a silent no-op.
pub(crate) fn live_compositor_supports_ctm() -> bool {
    LIVE_COMPOSITOR_SUPPORTS_CTM.load(Ordering::Acquire)
}

/// Minimum allowed vibrancy multiplier (desaturated).
pub const VIBRANCY_MIN: f32 = 0.5;
/// Maximum allowed vibrancy multiplier (vivid).
pub const VIBRANCY_MAX: f32 = 2.0;
/// Neutral vibrancy multiplier (identity).
pub const VIBRANCY_DEFAULT: f32 = 1.0;
const BOOSTED_VIBRANCY: f32 = 1.15;
const SRGB_VIBRANCY: f32 = 0.85;

/// Equal spacing keeps the painted fraction and a pointer pick inverses.
/// Both built-in presets lie between the former 0.10 steps.
pub(crate) const DISPLAY_VIBRANCY_STEPS: [f32; 31] = [
    0.50, 0.55, 0.60, 0.65, 0.70, 0.75, 0.80, SRGB_VIBRANCY, 0.90, 0.95,
    1.00, 1.05, 1.10, BOOSTED_VIBRANCY, 1.20, 1.25, 1.30, 1.35, 1.40, 1.45,
    1.50, 1.55, 1.60, 1.65, 1.70, 1.75, 1.80, 1.85, 1.90, 1.95, 2.00,
];


/// Minimum allowed color temperature in Kelvin (warm / Night Mode target).
pub const TEMPERATURE_MIN_K: u32 = 2700;
/// Maximum allowed color temperature in Kelvin (cool daylight).
pub const TEMPERATURE_MAX_K: u32 = 9300;
/// Neutral D65 white point in Kelvin (identity).
pub const TEMPERATURE_DEFAULT_K: u32 = 6500;

/// Canonical UI color temperature notches shared by Settings and Quick Access (`2700..=9300 K`).
pub(crate) const DISPLAY_TEMP_STEPS_K: [u32; 14] = [
    2700, 3500, 4000, 4500, 5000, 5500, 6000, 6500, 7000, 7500, 8000, 8500, 9000, 9300,
];

/// Minimum allowed Night Mode strength.
pub const NIGHT_MODE_STRENGTH_MIN: f32 = 0.0;
/// Maximum allowed Night Mode strength.
pub const NIGHT_MODE_STRENGTH_MAX: f32 = 1.0;

/// Defensive clamp bound for each CTM entry before DRM s31.32 encoding.
const CTM_ENTRY_CLAMP: f32 = 4.0;

/// Hard upper bound on Tier 2 viewport overlay alpha (~37.6% opacity).
/// Guarantees Night Mode or extreme warmth tint can never black out or
/// obscure the screen, even if a caller supplies an out-of-range alpha.
pub const MAX_TIER2_TINT_ALPHA: u8 = 96;

/// Hard upper bound on Tier 2 cool-temperature tint alpha (~18.8% opacity).
const MAX_TIER2_COOL_ALPHA: u8 = 48;

/// Strict 3x3 identity color transformation matrix.
pub const IDENTITY_CTM: [[f32; 3]; 3] = [
    [1.0, 0.0, 0.0],
    [0.0, 1.0, 0.0],
    [0.0, 0.0, 1.0],
];

/// Rec.709 / sRGB linear luminance weights (sum = 1.0).
const LUMA_R: f32 = 0.2126;
const LUMA_G: f32 = 0.7152;
const LUMA_B: f32 = 0.0722;

/// Wide-gamut OLED to sRGB-like gamut compression matrix (row sums = 1.0,
/// preserves D65 neutral white `[1, 1, 1]`).
const SRGB_CLAMP_CTM: [[f32; 3]; 3] = [
    [0.88, 0.10, 0.02],
    [0.04, 0.92, 0.04],
    [0.02, 0.06, 0.92],
];

/// Machado (2009) / Brettel 3x3 Protanopia (red-weak) CTM (row sums = 1.0).
const PROTANOPIA_CTM: [[f32; 3]; 3] = [
    [0.152_286, 1.052_583, -0.204_868],
    [0.114_503, 0.786_281, 0.099_216],
    [-0.003_882, -0.048_116, 1.051_998],
];

/// Machado (2009) / Brettel 3x3 Deuteranopia (green-weak) CTM (row sums = 1.0).
const DEUTERANOPIA_CTM: [[f32; 3]; 3] = [
    [0.367_322, 0.860_646, -0.227_968],
    [0.280_085, 0.672_501, 0.047_413],
    [-0.011_820, 0.042_940, 0.968_881],
];

/// Machado (2009) / Brettel 3x3 Tritanopia (blue-yellow) CTM (row sums = 1.0).
const TRITANOPIA_CTM: [[f32; 3]; 3] = [
    [1.255_528, -0.076_749, -0.178_779],
    [-0.078_411, 0.930_809, 0.147_602],
    [0.004_733, 0.691_367, 0.303_900],
];

/// Display gamut profile selector for Odin 3 OLED panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ColorGamutProfile {
    /// Native panel gamut (identity matrix).
    #[default]
    Native,
    /// Clamped toward standard sRGB gamut to reduce OLED oversaturation.
    Srgb,
    /// Mild chroma boost while preserving neutral white balance.
    Boosted,
}

/// Steam Deck Game Mode display color presets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ColorPreset {
    /// Native panel gamut (neutral identity pass-through).
    #[default]
    Native,
    /// Calibrated sRGB target (restrained saturation on wide-gamut OLED panels).
    Srgb,
    /// Vivid / boosted saturation preset.
    Boosted,
    /// User-defined vibrancy and color temperature sliders.
    Custom,
}

impl ColorPreset {
    /// All presets in Game Mode UI order.
    pub(crate) const ALL: [Self; 4] = [Self::Native, Self::Srgb, Self::Boosted, Self::Custom];

    pub(crate) const fn label_zh(self) -> &'static str {
        self.label_for_lang(i18n::Lang::SimplifiedChinese)
    }

    pub(crate) const fn label_en(self) -> &'static str {
        self.label_for_lang(i18n::Lang::English)
    }

    /// Preserve explicit-language and const behavior for legacy callers.
    pub(crate) const fn label_for_lang(self, lang: i18n::Lang) -> &'static str {
        match self {
            Self::Native => const_label!(lang, t!("Native|color preset")),
            Self::Srgb => const_label!(lang, t!("sRGB|color preset")),
            Self::Boosted => const_label!(lang, t!("Boosted|color preset")),
            Self::Custom => const_label!(lang, t!("Custom")),
        }
    }

    /// Default `(vibrancy, temperature_k)` pair for built-in presets, or `None` for `Custom`.
    pub(crate) const fn default_params(self) -> Option<(f32, u32)> {
        match self {
            Self::Native => Some((VIBRANCY_DEFAULT, TEMPERATURE_DEFAULT_K)),
            Self::Srgb => Some((SRGB_VIBRANCY, TEMPERATURE_DEFAULT_K)),
            Self::Boosted => Some((BOOSTED_VIBRANCY, TEMPERATURE_DEFAULT_K)),
            Self::Custom => None,
        }
    }
}

/// Clamp vibrancy to `0.5..=2.0`, treating non-finite values as `VIBRANCY_DEFAULT`.
pub(crate) fn clamp_vibrancy(vibrancy: f32) -> f32 {
    if !vibrancy.is_finite() {
        return VIBRANCY_DEFAULT;
    }
    vibrancy.clamp(VIBRANCY_MIN, VIBRANCY_MAX)
}

/// Clamp color temperature in Kelvin to `2700..=9300 K`.
pub(crate) fn clamp_temperature_k(temperature_k: u32) -> u32 {
    temperature_k.clamp(TEMPERATURE_MIN_K, TEMPERATURE_MAX_K)
}

/// Persistent Steam Game Mode display color adjustment settings (`display-color.json`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct DisplayColorSettings {
    pub(crate) preset: ColorPreset,
    /// Continuous vibrancy / saturation multiplier (`0.5..=2.0`, default `1.0`).
    pub(crate) vibrancy: f32,
    /// White-point color temperature in Kelvin (`2700..=9300`, default `6500`).
    pub(crate) temperature_k: u32,
    // Optional on disk: old Custom records carry their values in the active
    // fields, so they can seed this memory without a migration write.
    #[serde(skip_serializing_if = "Option::is_none")]
    custom_vibrancy: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    custom_temperature_k: Option<u32>,
}

impl Default for DisplayColorSettings {
    fn default() -> Self {
        Self {
            preset: ColorPreset::Native,
            vibrancy: VIBRANCY_DEFAULT,
            temperature_k: TEMPERATURE_DEFAULT_K,
            custom_vibrancy: None,
            custom_temperature_k: None,
        }
    }
}

impl DisplayColorSettings {
    /// Clamp vibrancy and temperature into valid bounds (recovering from NaN/Inf).
    pub(crate) fn sanitized(self) -> Self {
        Self {
            preset: self.preset,
            vibrancy: clamp_vibrancy(self.vibrancy),
            temperature_k: clamp_temperature_k(self.temperature_k),
            custom_vibrancy: self.custom_vibrancy.map(clamp_vibrancy),
            custom_temperature_k: self.custom_temperature_k.map(clamp_temperature_k),
        }
    }

    /// Built-in gamut profiles ignore the stored vibrancy multiplier. Older
    /// Boosted receipts carry 1.25, but the profile has always used 1.15.
    /// Keep the original receipt intact for conflict checks and night-only edits.
    pub(crate) fn for_controls(self) -> Self {
        let mut shown = self.sanitized();
        shown.vibrancy = match self.preset {
            ColorPreset::Boosted => BOOSTED_VIBRANCY,
            ColorPreset::Srgb => SRGB_VIBRANCY,
            ColorPreset::Native | ColorPreset::Custom => shown.vibrancy,
        };
        shown
    }

    pub(crate) fn vibrancy_index(self) -> usize {
        let value = self.for_controls().vibrancy;
        DISPLAY_VIBRANCY_STEPS.iter().enumerate()
            .min_by(|(_, a), (_, b)| (*a - value).abs().total_cmp(&(*b - value).abs()))
            .map_or(0, |(idx, _)| idx)
    }

    fn remember_custom(&mut self) {
        self.custom_vibrancy = Some(clamp_vibrancy(self.vibrancy));
        self.custom_temperature_k = Some(clamp_temperature_k(self.temperature_k));
    }

    /// Built-in presets change the active parameters without discarding Custom.
    pub(crate) fn apply_preset(&mut self, preset: ColorPreset) {
        if preset == self.preset { return; }
        if self.preset == ColorPreset::Custom {
            self.remember_custom();
        }
        let previous = self.for_controls();
        self.preset = preset;
        if let Some((vib, temp)) = preset.default_params() {
            self.vibrancy = vib;
            self.temperature_k = temp;
        } else {
            self.vibrancy = clamp_vibrancy(self.custom_vibrancy.unwrap_or(previous.vibrancy));
            self.temperature_k = clamp_temperature_k(self.custom_temperature_k.unwrap_or(self.temperature_k));
            self.remember_custom();
        }
    }

    /// Change only Custom vibrancy, keeping the remembered Custom temperature.
    pub(crate) fn set_vibrancy(&mut self, vibrancy: f32) {
        self.apply_preset(ColorPreset::Custom);
        self.vibrancy = clamp_vibrancy(vibrancy);
        self.remember_custom();
    }

    /// Change only Custom temperature, keeping the remembered Custom vibrancy.
    pub(crate) fn set_temperature_k(&mut self, temperature_k: u32) {
        self.apply_preset(ColorPreset::Custom);
        self.temperature_k = clamp_temperature_k(temperature_k);
        self.remember_custom();
    }

    /// Reset all adjustments to default (`Native`, `1.0`, `6500 K`), restoring the exact identity CTM.
    pub(crate) fn reset_to_default(&mut self) {
        *self = Self::default();
    }
}

/// Strict Auto-HDR / HDR preservation guard.
///
/// When HDR or Auto-HDR is active on the output, software CTM adjustments must
/// never silently overwrite hardware HDR LUTs or tone-mapping pipelines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct HdrColorGuard {
    /// True when the active display output is currently scanning out HDR.
    pub(crate) hdr_active: bool,
    /// True when Auto-HDR / inverse tone-mapping is active on the session.
    pub(crate) auto_hdr_active: bool,
}

impl HdrColorGuard {
    /// Guard state for a standard SDR output (color adjustments permitted).
    #[cfg(test)]
    pub(crate) const SDR: Self = Self {
        hdr_active: false,
        auto_hdr_active: false,
    };

    /// Guard state when native HDR output is active.
    pub(crate) const HDR_ACTIVE: Self = Self {
        hdr_active: true,
        auto_hdr_active: false,
    };

    /// Guard state when Auto-HDR is active.
    pub(crate) const AUTO_HDR_ACTIVE: Self = Self {
        hdr_active: false,
        auto_hdr_active: true,
    };

    /// Returns `true` when hardware HDR LUTs must be protected from overwrite.
    pub(crate) const fn is_hdr_protected(&self) -> bool {
        self.hdr_active || self.auto_hdr_active
    }

    const fn notice_kind(&self) -> Option<HdrNotice> {
        if self.hdr_active {
            Some(HdrNotice::Native)
        } else if self.auto_hdr_active {
            Some(HdrNotice::Auto)
        } else {
            None
        }
    }

    /// Legacy tuple, always Chinese first and English second, independent of UI language.
    pub(crate) const fn localized_notice(&self) -> Option<(&'static str, &'static str)> {
        match self.notice_kind() {
            Some(notice) => Some((notice.label(i18n::Lang::SimplifiedChinese), notice.label(i18n::Lang::English))),
            None => None,
        }
    }

    pub(crate) const fn notice_for_lang(&self, lang: i18n::Lang) -> Option<&'static str> {
        match self.notice_kind() {
            Some(notice) => Some(notice.label(lang)),
            None => None,
        }
    }
}

#[derive(Clone, Copy)]
enum HdrNotice {
    Native,
    Auto,
}

impl HdrNotice {
    const fn label(self, lang: i18n::Lang) -> &'static str {
        match self {
            Self::Native => const_label!(lang, t!("HDR is active; display color adjustment is paused to preserve hardware HDR LUTs (using identity matrix).")),
            Self::Auto => const_label!(lang, t!("Auto-HDR is active; display color adjustment is paused to preserve hardware HDR LUTs (using identity matrix).")),
        }
    }
}

/// Stateful controller pairing [`DisplayColorSettings`] with [`HdrColorGuard`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct DisplayColorEngine {
    pub(crate) settings: DisplayColorSettings,
    pub(crate) hdr_guard: HdrColorGuard,
}

impl DisplayColorEngine {
    /// Reset color settings to default (`Native`, `1.0`, `6500 K`), restoring exact identity CTM.
    pub(crate) fn reset_to_default(&mut self) {
        self.settings.reset_to_default();
    }

    /// Convert current settings + Night Mode state into [`DisplayColorParams`]
    /// without double-scaling built-in gamut presets (`Srgb` / `Boosted`).
    pub(crate) fn to_pass_params(
        &self,
        night_mode_enabled: bool,
        night_mode_strength: f32,
    ) -> DisplayColorParams {
        // Fail closed even for consumers using this conversion without
        // the final renderer guard. Never mutate preferences or hardware.
        if self.hdr_guard.is_hdr_protected() {
            return DisplayColorParams::default();
        }
        let s = self.settings.sanitized();
        let (color_profile, vibrancy) = match s.preset {
            ColorPreset::Srgb => (ColorGamutProfile::Srgb, VIBRANCY_DEFAULT),
            ColorPreset::Boosted => (ColorGamutProfile::Boosted, VIBRANCY_DEFAULT),
            ColorPreset::Native | ColorPreset::Custom => (ColorGamutProfile::Native, s.vibrancy),
        };
        DisplayColorParams {
            vibrancy,
            temperature_k: s.temperature_k,
            night_mode_enabled,
            night_mode_strength,
            color_profile,
            colorblind_mode: ColorblindFilterMode::None,
            colorblind_strength: DEFAULT_COLORBLIND_STRENGTH,
        }
        .sanitized()
    }
}

/// User-facing SDR display color grading and Night Mode parameters.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayColorParams {
    /// Chroma/saturation multiplier, clamped to `0.5..=2.0` (default `1.0`).
    pub vibrancy: f32,
    /// White-point color temperature in Kelvin, clamped to `2700..=9300` (default `6500`).
    pub temperature_k: u32,
    /// Whether Night Mode warm blue-light reduction is enabled.
    pub night_mode_enabled: bool,
    /// Night Mode warmth blend strength, clamped to `0.0..=1.0` (default `0.0`).
    pub night_mode_strength: f32,
    /// Target display color gamut profile (default `Native`).
    pub color_profile: ColorGamutProfile,
    /// Colorblindness compensation filter mode (default `None`).
    pub colorblind_mode: ColorblindFilterMode,
    /// Colorblindness compensation strength in `0.0..=1.0` (default `1.0`).
    pub colorblind_strength: f32,
}

impl Default for DisplayColorParams {
    fn default() -> Self {
        Self {
            vibrancy: VIBRANCY_DEFAULT,
            temperature_k: TEMPERATURE_DEFAULT_K,
            night_mode_enabled: false,
            night_mode_strength: NIGHT_MODE_STRENGTH_MIN,
            color_profile: ColorGamutProfile::Native,
            colorblind_mode: ColorblindFilterMode::None,
            colorblind_strength: DEFAULT_COLORBLIND_STRENGTH,
        }
    }
}

/// A neutral night leaves the independently configured daytime white point intact.
const fn confirmed_night_white_point(day: u32, target: u32, active: bool) -> u32 {
    if !active || target >= TEMPERATURE_DEFAULT_K || day <= target { return day; }
    if target < TEMPERATURE_MIN_K { TEMPERATURE_MIN_K } else { target }
}

impl DisplayColorParams {
    /// Resolve the confirmed basic target once, before either SDR tier samples it.
    /// Advanced curves separately receive the original unmodified daytime inputs.
    pub(crate) fn with_confirmed_night_target(self, kelvin: u16) -> Self {
        let mut p = self.sanitized();
        p.temperature_k = confirmed_night_white_point(p.temperature_k, u32::from(kelvin),
            p.night_mode_enabled && p.night_mode_strength > 0.0);
        p.night_mode_enabled = false;
        p.night_mode_strength = 0.0;
        p
    }

    /// Attach a colorblind filter mode and strength (`0.0..=1.0`), returning sanitized params.
    pub fn with_colorblind(mut self, mode: ColorblindFilterMode, strength: f32) -> Self {
        self.colorblind_mode = mode;
        self.colorblind_strength = clamp_colorblind_strength(strength);
        self.sanitized()
    }

    /// Returns a copy with all fields clamped to their documented safe ranges,
    /// replacing non-finite floats with their safe defaults.
    pub fn sanitized(&self) -> Self {
        let vibrancy = if self.vibrancy.is_finite() {
            self.vibrancy.clamp(VIBRANCY_MIN, VIBRANCY_MAX)
        } else {
            VIBRANCY_DEFAULT
        };
        let temperature_k = self.temperature_k.clamp(TEMPERATURE_MIN_K, TEMPERATURE_MAX_K);
        let night_mode_strength = if self.night_mode_strength.is_finite() {
            let clamped = self
                .night_mode_strength
                .clamp(NIGHT_MODE_STRENGTH_MIN, NIGHT_MODE_STRENGTH_MAX);
            if clamped == 0.0 { 0.0 } else { clamped }
        } else {
            NIGHT_MODE_STRENGTH_MIN
        };
        let colorblind_strength = clamp_colorblind_strength(self.colorblind_strength);
        Self {
            vibrancy,
            temperature_k,
            night_mode_enabled: self.night_mode_enabled,
            night_mode_strength,
            color_profile: self.color_profile,
            colorblind_mode: self.colorblind_mode,
            colorblind_strength,
        }
    }

    /// Returns `true` when sanitized parameters represent a no-op identity transform.
    pub fn is_identity(&self) -> bool {
        let p = self.sanitized();
        p.color_profile == ColorGamutProfile::Native
            && (p.vibrancy - VIBRANCY_DEFAULT).abs() <= 1e-4
            && p.temperature_k == TEMPERATURE_DEFAULT_K
            && (!p.night_mode_enabled || p.night_mode_strength <= 1e-4)
            && (p.colorblind_mode == ColorblindFilterMode::None || p.colorblind_strength <= 1e-4)
    }
}

/// Resolved execution plan for the 2-Tier SDR color pipeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ColorPassPlan {
    /// Parameters are at neutral defaults; no CTM or viewport pass needed.
    Identity,
    /// HDR or Auto-HDR is active; SDR CTM and Tier 2 overlay are strictly bypassed.
    BypassedForHdr,
    /// Direct scanout is active without hardware CTM; Tier 2 viewport overlay is
    /// bypassed so it never forces GPU composition over a fullscreen game.
    BypassedForDirectScanout,
    /// Tier 1: Hardware 3x3 CTM encoded as 9 row-major Linux DRM s31.32 `u64` values.
    Tier1DrmCtm {
        matrix_s31_32: [u64; 9],
    },
    /// Tier 2: Non-interactable egui foreground viewport tint fallback under Sway.
    Tier2ViewportOverlay {
        /// Unmultiplied `[R, G, B, A]` tint color (`A <= MAX_TIER2_TINT_ALPHA`).
        tint_rgba: [u8; 4],
        night: Option<advanced_night::NightPass>,
        /// Effective saturation hint combining `vibrancy` and `color_profile`.
        #[cfg(test)]
        saturation_hint: f32,
    },
}

impl ColorPassPlan {
    /// Returns `true` when this plan performs zero Tier-2 viewport overlay painting
    /// (preserving DRM primary-plane direct scanout when neutral, HDR, or scanout-bypassed).
    pub const fn is_noop(&self) -> bool {
        match *self {
            Self::Identity | Self::BypassedForHdr | Self::BypassedForDirectScanout => true,
            Self::Tier1DrmCtm { .. } => true,
            Self::Tier2ViewportOverlay {
                tint_rgba: [_, _, _, a],
                night,
                ..
            } => a == 0 && night.is_none(),
        }
    }
}

/// Computes the effective color temperature in Kelvin after applying Night Mode.
fn effective_temperature_k(params: &DisplayColorParams) -> f32 {
    let p = params.sanitized();
    let base = p.temperature_k as f32;
    if p.night_mode_enabled && p.night_mode_strength > 0.0 {
        let target = TEMPERATURE_MIN_K as f32;
        let blended = base + (target - base) * p.night_mode_strength;
        if blended.is_finite() {
            blended.min(base).clamp(TEMPERATURE_MIN_K as f32, TEMPERATURE_MAX_K as f32)
        } else {
            base
        }
    } else {
        base
    }
}

/// Tanner Helland blackbody approximation returning normalized linear-ish RGB in `[0.0, 1.0]`.
fn kelvin_to_rgb_raw(kelvin: f32) -> [f32; 3] {
    let safe_k = if kelvin.is_finite() {
        kelvin
    } else {
        TEMPERATURE_DEFAULT_K as f32
    };
    let temp = (safe_k / 100.0).clamp(10.0, 400.0);

    let r = if temp <= 66.0 {
        255.0
    } else {
        (329.698_73 * (temp - 60.0).powf(-0.133_204_76)).clamp(0.0, 255.0)
    };

    let g = if temp <= 66.0 {
        (99.470_8 * temp.ln() - 161.119_57).clamp(0.0, 255.0)
    } else {
        (288.122_16 * (temp - 60.0).powf(-0.075_514_85)).clamp(0.0, 255.0)
    };

    let b = if temp >= 66.0 {
        255.0
    } else if temp <= 19.0 {
        0.0
    } else {
        (138.517_73 * (temp - 10.0).ln() - 305.044_8).clamp(0.0, 255.0)
    };

    [r / 255.0, g / 255.0, b / 255.0]
}

/// Computes white-balance RGB gains normalized so 6500K is exact `[1.0, 1.0, 1.0]`
/// and the brightest channel is `1.0` (never clips SDR highlights).
fn white_balance_gains(kelvin: f32) -> [f32; 3] {
    if !kelvin.is_finite() || (kelvin - TEMPERATURE_DEFAULT_K as f32).abs() <= 1e-2 {
        return [1.0, 1.0, 1.0];
    }
    let raw = kelvin_to_rgb_raw(kelvin);
    let d65 = kelvin_to_rgb_raw(TEMPERATURE_DEFAULT_K as f32);
    let rel = [
        raw[0] / d65[0].max(1e-6),
        raw[1] / d65[1].max(1e-6),
        raw[2] / d65[2].max(1e-6),
    ];
    let peak = rel[0].max(rel[1]).max(rel[2]).max(1e-6);
    if !peak.is_finite() {
        return [1.0, 1.0, 1.0];
    }
    [
        (rel[0] / peak).clamp(0.0, 1.0),
        (rel[1] / peak).clamp(0.0, 1.0),
        (rel[2] / peak).clamp(0.0, 1.0),
    ]
}

/// Rec.709 luminance-preserving saturation matrix (exact identity at `s == 1.0`).
fn saturation_matrix(s: f32) -> [[f32; 3]; 3] {
    if !s.is_finite() || (s - 1.0).abs() <= 1e-6 {
        return IDENTITY_CTM;
    }
    let inv = 1.0 - s;
    let r = inv * LUMA_R;
    let g = inv * LUMA_G;
    let b = inv * LUMA_B;
    [
        [r + s, g, b],
        [r, g + s, b],
        [r, g, b + s],
    ]
}

/// Multiplies two row-major 3x3 matrices: `a * b`, guarding against non-finite entries.
fn mat3_mul(a: [[f32; 3]; 3], b: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let mut out = [[0.0f32; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            let v = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
            out[i][j] = if v.is_finite() {
                v.clamp(-CTM_ENTRY_CLAMP, CTM_ENTRY_CLAMP)
            } else {
                IDENTITY_CTM[i][j]
            };
        }
    }
    out
}

/// Computes a 3x3 Brettel/Machado colorblindness CTM blended with `IDENTITY_CTM`
/// by `strength` (`0.0..=1.0`). Returns exact `IDENTITY_CTM` for `None` or `strength <= 0`.
pub fn colorblind_ctm_3x3(mode: ColorblindFilterMode, strength: f32) -> [[f32; 3]; 3] {
    let s = clamp_colorblind_strength(strength);
    let target = match mode {
        ColorblindFilterMode::None => return IDENTITY_CTM,
        ColorblindFilterMode::Protanopia => PROTANOPIA_CTM,
        ColorblindFilterMode::Deuteranopia => DEUTERANOPIA_CTM,
        ColorblindFilterMode::Tritanopia => TRITANOPIA_CTM,
    };
    if s <= 1e-6 {
        return IDENTITY_CTM;
    }
    if (s - 1.0).abs() <= 1e-6 {
        return target;
    }
    let inv = 1.0 - s;
    let mut out = IDENTITY_CTM;
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = IDENTITY_CTM[i][j] * inv + target[i][j] * s;
        }
    }
    out
}

/// Computes the 3x3 row-major SDR Color Transformation Matrix (CTM).
///
/// Guaranteed to return strict `IDENTITY_CTM` when `params` are at default
/// (`ColorGamutProfile::Native`, `vibrancy = 1.0`, `temperature_k = 6500`,
/// `night_mode_enabled = false`, `colorblind_mode = None`).
pub fn compute_ctm_3x3(params: &DisplayColorParams) -> [[f32; 3]; 3] {
    let p = params.sanitized();
    if p.is_identity() {
        return IDENTITY_CTM;
    }

    let profile_m = match p.color_profile {
        ColorGamutProfile::Native => IDENTITY_CTM,
        ColorGamutProfile::Srgb => SRGB_CLAMP_CTM,
        ColorGamutProfile::Boosted => saturation_matrix(BOOSTED_VIBRANCY),
    };

    let sat_m = saturation_matrix(p.vibrancy);
    let gains = white_balance_gains(effective_temperature_k(&p));
    let wb_m = [
        [gains[0], 0.0, 0.0],
        [0.0, gains[1], 0.0],
        [0.0, 0.0, gains[2]],
    ];
    let cb_m = colorblind_ctm_3x3(p.colorblind_mode, p.colorblind_strength);

    mat3_mul(cb_m, mat3_mul(wb_m, mat3_mul(sat_m, profile_m)))
}

/// Encodes a floating-point CTM coefficient into Linux `struct drm_color_ctm`
/// s31.32 **sign-magnitude** fixed-point format (`u64`):
/// - Bit 63: sign bit (`1` if negative, `0` if non-negative).
/// - Bits 62..0: unsigned 31.32 fixed-point magnitude (`round(|v| * 2^32)`).
///
/// Non-finite `NaN` encodes to `0`. Signed `-0.0` normalizes to `0` (no stray sign bit).
pub fn encode_drm_s31_32(v: f32) -> u64 {
    const SIGN_BIT: u64 = 1u64 << 63;
    const MAX_MAGNITUDE: u64 = SIGN_BIT - 1;
    const SCALE: f64 = (1u64 << 32) as f64;

    if v.is_nan() {
        return 0;
    }
    let negative = v.is_sign_negative();
    let mag_f = (f64::from(v.abs()) * SCALE).round();
    let mag: u64 = if !mag_f.is_finite() || mag_f >= SIGN_BIT as f64 {
        MAX_MAGNITUDE
    } else {
        mag_f as u64
    };
    if mag == 0 {
        return 0;
    }
    if negative { SIGN_BIT | mag } else { mag }
}

/// Encodes a 3x3 row-major CTM into the 9-element row-major Linux DRM s31.32 array.
pub fn encode_ctm_s31_32(ctm: &[[f32; 3]; 3]) -> [u64; 9] {
    [
        encode_drm_s31_32(ctm[0][0]),
        encode_drm_s31_32(ctm[0][1]),
        encode_drm_s31_32(ctm[0][2]),
        encode_drm_s31_32(ctm[1][0]),
        encode_drm_s31_32(ctm[1][1]),
        encode_drm_s31_32(ctm[1][2]),
        encode_drm_s31_32(ctm[2][0]),
        encode_drm_s31_32(ctm[2][1]),
        encode_drm_s31_32(ctm[2][2]),
    ]
}

/// Evaluates the 2-Tier SDR display color pipeline.
///
/// Enforces the mandatory HDR guard first: when `hdr_or_auto_hdr_active` is `true`,
/// returns `ColorPassPlan::BypassedForHdr` regardless of compositor capabilities
/// or Night Mode state.
#[cfg(test)]
pub fn evaluate_color_pipeline(
    params: &DisplayColorParams,
    hdr_or_auto_hdr_active: bool,
    compositor_supports_ctm: bool,
) -> ColorPassPlan {
    evaluate_color_pipeline_for_scanout(params, hdr_or_auto_hdr_active, compositor_supports_ctm, false)
}

/// Evaluates the 2-Tier SDR display color pipeline with direct-scanout awareness.
///
/// When `direct_scanout_active` is `true` and the compositor does not support
/// hardware CTM, Tier 2 viewport tinting is cleanly bypassed
/// (`ColorPassPlan::BypassedForDirectScanout`) so it never forces GPU composition.
pub fn evaluate_color_pipeline_for_scanout(
    params: &DisplayColorParams,
    hdr_or_auto_hdr_active: bool,
    compositor_supports_ctm: bool,
    direct_scanout_active: bool,
) -> ColorPassPlan {
    // MANDATORY HDR GUARD: never apply SDR CTM or Night Mode overlay while HDR/Auto-HDR is active.
    if hdr_or_auto_hdr_active {
        return ColorPassPlan::BypassedForHdr;
    }

    let p = params.sanitized();
    if p.is_identity() {
        return ColorPassPlan::Identity;
    }

    if compositor_supports_ctm {
        let ctm = compute_ctm_3x3(&p);
        return ColorPassPlan::Tier1DrmCtm {
            matrix_s31_32: encode_ctm_s31_32(&ctm),
        };
    }
    if direct_scanout_active && !compositor_supports_ctm {
        return ColorPassPlan::BypassedForDirectScanout;
    }

    #[cfg(test)]
    let saturation_hint = {
        let profile_sat = match p.color_profile {
            ColorGamutProfile::Native => 1.0,
            ColorGamutProfile::Srgb => SRGB_VIBRANCY,
            ColorGamutProfile::Boosted => BOOSTED_VIBRANCY,
        };
        (p.vibrancy * profile_sat).clamp(0.4, 2.0)
    };

    let eff_k = effective_temperature_k(&p);
    let neutral_k = TEMPERATURE_DEFAULT_K as f32;
    let mut tint_rgba = if eff_k < neutral_k {
        let warmth = ((neutral_k - eff_k) / (neutral_k - TEMPERATURE_MIN_K as f32)).clamp(0.0, 1.0);
        let alpha = (warmth * f32::from(MAX_TIER2_TINT_ALPHA))
            .round()
            .clamp(0.0, f32::from(MAX_TIER2_TINT_ALPHA)) as u8;
        // Warm amber tint that gently shifts deeper as warmth approaches 1.0.
        let g = (176.0 - 36.0 * warmth).round().clamp(0.0, 255.0) as u8;
        let b = (92.0 - 52.0 * warmth).round().clamp(0.0, 255.0) as u8;
        [255, g, b, alpha]
    } else if eff_k > neutral_k {
        let coolness = ((eff_k - neutral_k) / (TEMPERATURE_MAX_K as f32 - neutral_k)).clamp(0.0, 1.0);
        let alpha = (coolness * f32::from(MAX_TIER2_COOL_ALPHA))
            .round()
            .clamp(0.0, f32::from(MAX_TIER2_TINT_ALPHA)) as u8;
        [140, 195, 255, alpha]
    } else {
        [0, 0, 0, 0]
    };

    if p.colorblind_mode != ColorblindFilterMode::None && p.colorblind_strength > 1e-4 {
        let cb_rgb: [u8; 3] = match p.colorblind_mode {
            ColorblindFilterMode::Protanopia => [110, 210, 255],
            ColorblindFilterMode::Deuteranopia => [225, 130, 255],
            ColorblindFilterMode::Tritanopia => [255, 190, 110],
            ColorblindFilterMode::None => [0, 0, 0],
        };
        let cb_alpha = (p.colorblind_strength * 42.0)
            .round()
            .clamp(1.0, f32::from(MAX_TIER2_TINT_ALPHA)) as u8;
        if tint_rgba[3] == 0 {
            tint_rgba = [cb_rgb[0], cb_rgb[1], cb_rgb[2], cb_alpha];
        } else {
            let a0 = f32::from(tint_rgba[3]);
            let a1 = f32::from(cb_alpha);
            let total = (a0 + a1).max(1.0);
            let r = ((f32::from(tint_rgba[0]) * a0 + f32::from(cb_rgb[0]) * a1) / total).round() as u8;
            let g = ((f32::from(tint_rgba[1]) * a0 + f32::from(cb_rgb[1]) * a1) / total).round() as u8;
            let b = ((f32::from(tint_rgba[2]) * a0 + f32::from(cb_rgb[2]) * a1) / total).round() as u8;
            let a = (tint_rgba[3].saturating_add(cb_alpha / 2)).min(MAX_TIER2_TINT_ALPHA);
            tint_rgba = [r, g, b, a];
        }
    }

    ColorPassPlan::Tier2ViewportOverlay {
        tint_rgba,
        night: None,
        #[cfg(test)]
        saturation_hint,
    }
}

fn rect_is_finite(r: Rect) -> bool {
    r.min.x.is_finite() && r.min.y.is_finite() && r.max.x.is_finite() && r.max.y.is_finite()
}

// Compositor feedback may change after the plan was built (notably on wake).
// The drawing boundary therefore gets a final veto; this never submits CTM or
// requests composition for a DPU direct-scanout frame.
mod tint_guard {
    pub(super) fn visible_alpha(
        alpha: u8,
        max: u8,
        live_hdr: bool,
        direct_scanout: bool,
    ) -> Option<u8> {
        (!live_hdr && !direct_scanout && alpha != 0 && max != 0).then_some(alpha.min(max))
    }
    pub(super) type ScopedOutput = super::ColorOutputObservation;

    pub(super) fn visible_alpha_for_output(
        alpha: u8,
        max: u8,
        observation: Option<ScopedOutput>,
        hdr_latched: bool,
        direct_latched: bool,
    ) -> Option<u8> {
        let observation = observation?;
        visible_alpha(
            alpha,
            max,
            hdr_latched || observation.hdr_protected(false, false),
            direct_latched || (observation.managed && observation.direct_scanout != Some(false)),
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn stale_sdr_overlay_is_vetoed_if_hdr_or_direct_scanout_started_on_resume() {
            for hdr in [false, true] {
                for dpu in [false, true] {
                    let a = visible_alpha(220, 96, hdr, dpu);
                    assert_eq!(a, (!hdr && !dpu).then_some(96));
                }
            }
            assert_eq!(visible_alpha(0, 96, false, false), None);
            assert_eq!(visible_alpha(42, 96, false, false), Some(42));
        }
    }
}

fn live_tier2_alpha(alpha: u8) -> Option<u8> {
    // Hardware CTM owns SDR color grading whenever enabled; never stack a
    // Tier-2 viewport tint on top if CTM activated after the plan was built.
    if live_compositor_supports_ctm() {
        return None;
    }
    // A clear latch is not a current readback. The plan can outlive an
    // accepted Sway receipt by even one paint, without a new OUTPUT event
    // publishing a veto. Re-read the same expiring broker as the QAM readout.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (wake, observation) = {
        let wake = crate::odin_resume::recovery::global_wake_epoch();
        let observation = scoped_color_feedback_for_wake(wake).map(|sample| sample.color_observation());
        (wake, observation)
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let observation = Some(tint_guard::ScopedOutput::default());

    // Preserve the serialized event veto, even with a valid receipt on hand.
    let safe_alpha = tint_guard::visible_alpha_for_output(
        alpha,
        MAX_TIER2_TINT_ALPHA,
        observation,
        live_output_hdr_active(),
        live_direct_scanout_active(),
    );
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if crate::odin_resume::recovery::global_wake_epoch() != wake {
        return None;
    }
    (!live_compositor_supports_ctm()).then_some(safe_alpha?)
}

fn claim_tier2_pass_once(ctx: &egui::Context, viewport: egui::ViewportId, pass: u64) -> bool {
    let key = Id::unique(("bp-tier2-color-pass-finished", viewport));
    ctx.data_mut(|d| {
        if d.get_temp::<u64>(key) == Some(pass) {
            return false;
        }
        d.insert_temp(key, pass);
        true
    })
}

/// Paints the Tier 2 universal live viewport color tint on a strictly
/// click-through `Order::Foreground` layer (`ctx.layer_painter`, zero pointer
/// hit-testing or focus capture).
///
/// Does nothing for `Identity`, `BypassedForHdr`, `BypassedForDirectScanout`,
/// `Tier1DrmCtm`, or zero alpha.
pub fn paint_tier2_color_pass(ctx: &egui::Context, plan: &ColorPassPlan) {
    paint_tier2_color_pass_checked(ctx, plan, live_tier2_alpha);
}

fn paint_tier2_color_pass_checked(
    ctx: &egui::Context,
    plan: &ColorPassPlan,
    check_alpha: impl FnOnce(u8) -> Option<u8>,
) {
    if let ColorPassPlan::Tier1DrmCtm { matrix_s31_32 } = *plan {
        // Tier 1 hardware CTM is applied by the compositor; Tier 2 overlay stays inactive.
        let _ = matrix_s31_32;
        return;
    }
    if plan.is_noop() || ctx.will_discard() {
        return;
    }
    let ColorPassPlan::Tier2ViewportOverlay { tint_rgba: [r, g, b, a], .. } = *plan else {
        return;
    };
    if a == 0 {
        return;
    }
    let screen = ctx.content_rect();
    if !rect_is_finite(screen) || screen.width() <= 0.0 || screen.height() <= 0.0 {
        return;
    }

    let Some(safe_alpha) = check_alpha(a) else {
        return;
    };
    let viewport = ctx.viewport_id();
    if !claim_tier2_pass_once(ctx, viewport, ctx.cumulative_pass_nr()) {
        return;
    }
    let layer_id = LayerId::new(
        Order::Foreground,
        Id::unique(("bp-tier2-color-pass", viewport)),
    );
    let painter = ctx.layer_painter(layer_id);
    painter.rect_filled(
        screen,
        0.0,
        Color32::from_rgba_unmultiplied(r, g, b, safe_alpha),
    );
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) mod native_drawer {
    use super::*;
    use crate::bigpicture::steam_skin::SpPalette;
    use egui::{Context, emath::TSTransform, epaint::ClippedShape};

    #[derive(Clone, Copy)]
    pub(in crate::bigpicture) enum Side {
        Guide,
        Qam,
    }

    /// Safety and visible tint of the retained drawable. Do not key on the
    /// flip serial or an advanced plan this painter cannot consume.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(in crate::bigpicture) struct PaintOutput {
        wake: u64,
        evidence: Option<tint_guard::ScopedOutput>,
        output: Option<ColorOutputIdentity>,
        ctm: bool,
        hdr_latched: bool,
        direct_latched: bool,
        tint: Option<Color32>,
    }

    impl PaintOutput {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub(in crate::bigpicture) fn capture() -> Self {
            let wake = crate::odin_resume::recovery::global_wake_epoch();
            let sample = scoped_color_feedback_for_wake(wake);
            let evidence = sample.map(|sample| sample.color_observation());
            let output = sample.as_ref().and_then(color_output_identity);
            Self {
                wake,
                evidence,
                output,
                ctm: live_compositor_supports_ctm(),
                hdr_latched: live_output_hdr_active(),
                direct_latched: live_direct_scanout_active(),
                tint: None,
            }
        }

        pub(in crate::bigpicture) fn with_plan(mut self, plan: &ColorPassPlan) -> Self {
            // Capture is admitted only for a live native peer. Compare the
            // actual quantized tint the panel could paint, not knob values.
            self.tint = self.visible_tint(plan, true);
            self
        }

        fn visible_tint(&self, plan: &ColorPassPlan, current_native_peer: bool) -> Option<Color32> {
            placement_alpha(
                plan, current_native_peer, self.evidence, self.ctm, self.hdr_latched, self.direct_latched,
            )
        }

        pub(in crate::bigpicture) fn observe(last: &mut Option<Self>, current: Option<Self>) -> bool {
            std::mem::replace(last, current) != current
        }
    }

    /// A single-use same-pass range of actual drawer paint, not open state, a
    /// guessed drawer width, or an old paint receipt.
    pub(in crate::bigpicture) struct PaintStart {
        layer: LayerId,
        viewport: egui::ViewportId,
        pass: u64,
        first: usize,
        side: Side,
    }

    impl PaintStart {
        pub(in crate::bigpicture) fn begin(ui: &Ui, side: Side) -> Option<Self> {
            let ctx = ui.ctx();
            let layer = ui.layer_id();
            if !ui.is_visible()
                || ui.is_sizing_pass()
                || ui.opacity() != 1.0
                || ctx.layer_transform_to_global(layer).unwrap_or_default() != TSTransform::IDENTITY
            {
                return None;
            }
            Some(Self {
                layer,
                viewport: ctx.viewport_id(),
                pass: ctx.cumulative_pass_nr(),
                first: ctx.graphics(|g| g.get(layer).map_or(0, |list| list.next_idx().0)),
                side,
            })
        }

        pub(in crate::bigpicture) fn finish(self, ui: &Ui, band: Rect) -> Option<PaintedPanel> {
            let ctx = ui.ctx();
            if self.layer != ui.layer_id()
                || self.viewport != ctx.viewport_id()
                || self.pass != ctx.cumulative_pass_nr()
                || ctx.will_discard()
                || !ui.is_visible()
                || ui.is_sizing_pass()
                || ui.opacity() != 1.0
                || ctx
                    .layer_transform_to_global(self.layer)
                    .unwrap_or_default()
                    != TSTransform::IDENTITY
            {
                return None;
            }
            let areas = ctx.graphics(|g| {
                let list = g.get(self.layer)?;
                if list
                    .all_entries()
                    .skip(self.first)
                    .any(|entry| has_callback(&entry.shape))
                {
                    return None;
                }
                opaque_panel(self.side, band, list.all_entries().skip(self.first))
            })?;
            let ppp = ctx.pixels_per_point();
            if !ppp.is_finite() || ppp <= 0.0 {
                return None;
            }
            // Egui feathers solid edges. Inset *each* authored plate by a
            // physical pixel; a QAM rail/content seam is not an opaque bridge.
            let areas = areas.inset(ppp.recip(), ui.clip_rect())?;
            Some(PaintedPanel {
                layer: self.layer,
                viewport: self.viewport,
                pass: self.pass,
                areas,
            })
        }
    }

    fn has_callback(shape: &egui::Shape) -> bool {
        match shape {
            egui::Shape::Callback(_) => true,
            egui::Shape::Vec(children) => children.iter().any(has_callback),
            _ => false,
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    struct OpaqueAreas {
        first: Rect,
        second: Option<Rect>,
    }

    impl OpaqueAreas {
        fn inset(self, pixel: f32, clip: Rect) -> Option<Self> {
            let inset = |rect: Rect| {
                let inner = rect.shrink(pixel);
                (inner.is_positive() && clip.contains_rect(inner)).then_some(inner)
            };
            Some(Self {
                first: inset(self.first)?,
                second: match self.second {
                    // A proved second plate can be too narrow to have any
                    // safe interior yet. Do not blank the already-visible rail.
                    Some(second) if !second.shrink(pixel).is_positive() => None,
                    Some(second) => Some(inset(second)?),
                    None => None,
                },
            })
        }
    }

    fn opaque_panel<'a>(
        side: Side,
        band: Rect,
        shapes: impl Iterator<Item = &'a ClippedShape>,
    ) -> Option<OpaqueAreas> {
        if !rect_is_finite(band) || !band.is_positive() {
            return None;
        }
        let backing = shapes.filter_map(|entry| {
            let egui::Shape::Rect(rect) = &entry.shape else {
                return None;
            };
            if entry.transform_after_tessellation != TSTransform::IDENTITY
                || !rect_is_finite(entry.clip_rect)
                || !rect_is_finite(rect.rect)
                || rect.corner_radius != CornerRadius::ZERO
                || rect.fill != SpPalette::GREYNEUTRAL_2
                || rect.brush.is_some()
                || !rect.stroke.is_empty()
                || rect.blur_width != 0.0
                || rect.rect.top() != band.top()
                || rect.rect.bottom() != band.bottom()
            {
                return None;
            }
            if !rect.rect.is_positive() {
                return None;
            }
            let aperture = rect.rect.intersect(band);
            let clipped = aperture.intersect(entry.clip_rect);
            // Authorize clipping by the screen edge, not an arbitrary
            // narrower clip, a missing vertical strip, or a guessed width.
            let visible = if aperture.is_positive() {
                (clipped == aperture).then_some(Some(clipped))
            } else if matches!(side, Side::Qam)
                && rect.rect.left() >= band.right()
                && entry.clip_rect.top() <= band.top()
                && entry.clip_rect.bottom() >= band.bottom()
            {
                // Both raw QAM plates can be emitted before the content
                // has entered. Its matching rail may already be visible.
                Some(None)
            } else {
                None
            };
            // Count malformed backing candidates too; dropping one could
            // turn an ambiguous list into a seemingly valid lone/pair plate.
            Some((rect.rect, visible))
        });
        // The Guide's moving left edge can be outside the aperture.
        // Its inset same-color seam does not constitute a second backing.
        let mut backing = backing.filter(|(raw, _)| match side {
            Side::Guide => raw.left() <= band.left(),
            Side::Qam => true,
        });
        let (raw, first) = backing.next()?;
        match side {
            Side::Guide => (raw.right() < band.right()
                && raw.width() < band.width()
                && backing.next().is_none())
            .then_some(OpaqueAreas {
                first: first.flatten()?,
                second: None,
            }),
            Side::Qam => {
                let (raw_other, second) = backing.next()?;
                if backing.next().is_some() {
                    return None;
                }
                let ((left_raw, left), (right_raw, right)) = if raw.left() < raw_other.left() {
                    ((raw, first), (raw_other, second))
                } else {
                    ((raw_other, second), (raw, first))
                };
                // Match the real moving pair before clipping; separate
                // plates still cannot bridge or paint the AA seam.
                (left_raw.left() > band.left()
                    && left_raw.right() == right_raw.left()
                    && right_raw.right() >= band.right()
                    && right_raw.right() - left_raw.left() < band.width())
                .then_some(OpaqueAreas {
                    first: left.flatten()?,
                    second: right?,
                })
            }
        }
    }

    pub(in crate::bigpicture) struct PaintedPanel {
        layer: LayerId,
        viewport: egui::ViewportId,
        pass: u64,
        areas: OpaqueAreas,
    }

    fn placement_alpha(
        plan: &ColorPassPlan,
        current_native_peer: bool,
        observation: Option<tint_guard::ScopedOutput>,
        ctm: bool,
        hdr_latched: bool,
        direct_latched: bool,
    ) -> Option<Color32> {
        let ColorPassPlan::Tier2ViewportOverlay {
            tint_rgba: [r, g, b, a],
            ..
        } = *plan
        else {
            return None;
        };
        if !current_native_peer || ctm {
            return None;
        }
        let observation = observation.filter(|o| o.managed)?;
        let alpha = tint_guard::visible_alpha_for_output(
            a,
            MAX_TIER2_TINT_ALPHA,
            Some(observation),
            hdr_latched,
            direct_latched,
        )?;
        Some(Color32::from_rgba_unmultiplied(r, g, b, alpha))
    }

    impl PaintedPanel {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub(in crate::bigpicture) fn paint(
            self,
            ui: &Ui,
            plan: &ColorPassPlan,
            before: PaintOutput,
            current_native_peer: bool,
        ) {
            self.paint_observed(ui, plan, before, PaintOutput::capture(), current_native_peer, || {
                // Clear process latches do not identify an output or prove its SDR mapping.
                // The passive broker can retire/rebind in the same wake after placement.
                let latest = PaintOutput::capture();
                (crate::odin_resume::recovery::global_wake_epoch() == latest.wake).then_some(latest)
            });
        }

        fn paint_observed(
            self, ui: &Ui, plan: &ColorPassPlan, before: PaintOutput, current: PaintOutput,
            current_native_peer: bool, final_sample: impl FnOnce() -> Option<PaintOutput>,
        ) {
            // The canonical ROOT plan itself can start a new broker ticket.
            // A newly pending, revoked or changed observation must not color
            // this pass using the previous output decision. Re-enter via the
            // existing native frame waker; do not start a separate poller.
            if current != (PaintOutput { tint: None, ..before }) {
                ui.ctx().request_repaint();
                return;
            }
            let Some(tint) = current.visible_tint(plan, current_native_peer) else {
                return;
            };
            if final_sample() == Some(current) {
                self.paint_checked(ui, tint);
            } else {
                ui.ctx().request_repaint();
            }
        }

        fn paint_checked(self, ui: &Ui, tint: Color32) {
            let ctx: &Context = ui.ctx();
            if self.layer != ui.layer_id()
                || self.viewport != ctx.viewport_id()
                || self.pass != ctx.cumulative_pass_nr()
                || ctx.will_discard()
            {
                return;
            }
            if !claim_tier2_pass_once(ctx, self.viewport, self.pass) {
                return;
            }
            // Neither a new focusable widget nor a global foreground layer:
            // later footer/HUD/toast paint stays independent of this panel.
            let mut mesh = egui::Mesh::default();
            mesh.add_colored_rect(self.areas.first, tint);
            let clip = if let Some(second) = self.areas.second {
                mesh.add_colored_rect(second, tint);
                self.areas.first.union(second)
            } else {
                self.areas.first
            };
            ui.painter().with_clip_rect(clip).add(mesh);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn band() -> Rect {
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1000.0))
        }

        fn strip(left: f32, right: f32) -> Rect {
            Rect::from_min_max(pos2(left, band().top()), pos2(right, band().bottom()))
        }

        fn plate(rect: Rect, color: Color32) -> ClippedShape {
            ClippedShape::new(
                band(),
                egui::Shape::rect_filled(rect, CornerRadius::ZERO, color),
            )
        }

        fn known_composited_sdr() -> tint_guard::ScopedOutput {
            tint_guard::ScopedOutput {
                managed: true,
                hdr: Some(false),
                direct_scanout: Some(false),
                ..Default::default()
            }
        }

        #[test]
        fn w48_retained_drawable_repaints_on_revocation_and_fresh_coverage() {
            let known = known_composited_sdr();
            let output = ColorOutputIdentity { node: 10, activation: 100 };
            let sdr = PaintOutput {
                wake: 7,
                evidence: Some(known),
                output: Some(output),
                ctm: false,
                hdr_latched: false,
                direct_latched: false,
                tint: None,
            };
            let warm = evaluate_color_pipeline_for_scanout(
                &DisplayColorParams { temperature_k: 4100, ..Default::default() },
                false, false, false,
            );
            let tinted = sdr.with_plan(&warm);
            assert!(tinted.tint.is_some());
            let different_output = PaintOutput {
                output: Some(ColorOutputIdentity { node: 11, activation: 101 }),
                ..sdr
            };
            let new_activation = PaintOutput {
                output: Some(ColorOutputIdentity { activation: 102, ..output }),
                ..sdr
            };
            let no_output_identity = PaintOutput { output: None, ..sdr };
            let expired = PaintOutput {
                evidence: Some(tint_guard::ScopedOutput { hdr: None, direct_scanout: None, ..known }),
                ..no_output_identity
            };
            let hdr = PaintOutput {
                evidence: Some(tint_guard::ScopedOutput { hdr: Some(true), ..known }),
                ..sdr
            };
            let mapped = |mapping| PaintOutput {
                evidence: Some(tint_guard::ScopedOutput { mapping, ..known }), ..sdr
            };
            let native = mapped(OutputColorMapping::NativePq);
            let auto = mapped(OutputColorMapping::Auto);
            let unconfirmed = mapped(OutputColorMapping::Unconfirmed);
            let ctm_active = PaintOutput { ctm: true, ..sdr };
            let hdr_latched = PaintOutput { hdr_latched: true, ..sdr };
            let direct_latched = PaintOutput { direct_latched: true, ..sdr };
            let resumed = PaintOutput { wake: 8, ..sdr };
            let mut last = None;
            for (next, changed) in [
                (Some(sdr), true),
                (Some(sdr), false), // equivalent fresh broker evidence
                (Some(tinted), true),
                (Some(tinted), false), // fresh evidence + identical visible tint
                (Some(ctm_active.with_plan(&warm)), true), // hardware CTM drops old tint
                (Some(ctm_active), false),
                (Some(tinted), true), // fresh SDR redraw restores it
                (Some(sdr), true),    // a confirmed neutral plan must erase it too
                (Some(ctm_active), true),
                (Some(ctm_active), false),
                (Some(hdr_latched), true),
                (Some(direct_latched), true),
                (Some(sdr), true),
                (Some(native), true), // same output and raw false, mapping changed
                (Some(native), false),
                (Some(auto), true),
                (Some(unconfirmed), true), // expired mapping retires the drawable
                (Some(sdr), true), // actual composed exit permits fresh repaint
                (Some(different_output), true), // equal SDR flags/wake, different output
                (Some(new_activation), true), // same physical node after reactivation
                (Some(no_output_identity), true),
                (Some(no_output_identity), false), // no identity is not a new flip
                (Some(sdr), true),
                (Some(expired), true),
                (Some(expired), false),
                (Some(hdr), true),
                (Some(sdr), true),
                (Some(resumed), true), // same mode, different wake
                (None, true),         // lost current drawer authorization
                (None, false),
            ] {
                assert_eq!(PaintOutput::observe(&mut last, next), changed);
                assert_eq!(last, next);
            }
        }

        const FRACTIONAL_DRAWER_PPP: f32 = 1.42;

        fn fractional_drawer_screen() -> Rect {
            Rect::from_min_max(
                pos2(0.0, 0.0),
                pos2(1920.0 / FRACTIONAL_DRAWER_PPP, 1080.0 / FRACTIONAL_DRAWER_PPP),
            )
        }

        fn fractional_drawer_input(screen: Rect, time: f64) -> egui::RawInput {
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                ..Default::default()
            };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point =
                Some(FRACTIONAL_DRAWER_PPP);
            raw
        }

        #[test]
        fn w53_native_drawer_rejects_unproved_full_height_at_fractional_dpr() {
            let screen = fractional_drawer_screen();
            let ctx = Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut observed = None;
            let mut output = ctx.run_ui(fractional_drawer_input(screen, 1.0), |ui| {
                let start = PaintStart::begin(ui, Side::Guide);
                let plate = Rect::from_min_max(
                    screen.min,
                    pos2(480.0 / FRACTIONAL_DRAWER_PPP, screen.bottom()),
                );
                ui.painter().rect_filled(plate, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
                // The old fixture asserted a bottom beyond egui's actual
                // root clip. Do not let that unsupported backing claim tint.
                let panel = start.map(|start| start.finish(ui, screen));
                observed = panel.as_ref().map(|panel| (ui.clip_rect(), panel.is_some()));
                if let Some(Some(panel)) = panel {
                    panel.paint_checked(ui, Color32::from_rgba_unmultiplied(255, 176, 92, 24));
                }
            });
            textures.finish(&mut output);
            let (clip, accepted) = observed.expect("visible root paint starts");
            assert!(clip.bottom() < screen.bottom());
            assert!(!accepted, "a raw viewport must not replace a proved drawer band");
            assert!(output.shapes.iter().all(|entry| !matches!(entry.shape, egui::Shape::Mesh(_))));
        }

        #[test]
        fn w53_native_drawer_dirties_when_night_or_color_plan_changes_across_idle_frames() {
            use crate::bigpicture::steam_ui::{main_menu, qam::rail};

            let plan = |params| evaluate_color_pipeline_for_scanout(&params, false, false, false);
            let base = DisplayColorParams::default();
            let neutral = plan(base);
            let night = plan(DisplayColorParams {
                night_mode_enabled: true, night_mode_strength: 0.38, ..base
            });
            let warmer_night = plan(DisplayColorParams {
                night_mode_enabled: true, night_mode_strength: 0.83, ..base
            });
            let cool = plan(DisplayColorParams { temperature_k: 8500, ..base });
            let sdr = PaintOutput {
                wake: 7, evidence: Some(known_composited_sdr()),
                output: Some(ColorOutputIdentity { node: 10, activation: 100 }),
                ctm: false, hdr_latched: false, direct_latched: false, tint: None,
            };
            assert_ne!(sdr.with_plan(&night).tint, sdr.with_plan(&warmer_night).tint);

            let hdr = PaintOutput { hdr_latched: true, ..sdr };
            let ctm = PaintOutput { ctm: true, ..sdr };
            let direct = PaintOutput { direct_latched: true, ..sdr };
            let screen = fractional_drawer_screen();
            let guide = main_menu::compute_main_menu_layout(screen, 1.0, true);
            let (qam, _) = rail::compute_calibrated_qam_layout(
                screen, 1.0, FRACTIONAL_DRAWER_PPP, 100, false, 1.0, true,
            );
            // Native drawers paint their body above the footer, not to the
            // unrounded RawInput screen edge. Match both production bands
            // and the QAM's shared rail/content seam, without widening a clip.
            let guide_plate = Rect::from_min_max(
                guide.bounds.min,
                pos2(guide.bounds.left() + guide.width, guide.bounds.bottom()),
            );
            for (side, band) in [(Side::Guide, guide.bounds), (Side::Qam, qam.bounds)] {
                let ctx = Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut last = None;
                let mut retained = None;
                for (frame, (output, plan, dirty, visible)) in [
                    (sdr, neutral, true, false),
                    (sdr, night, true, true),
                    (sdr, night, false, true),
                    (sdr, warmer_night, true, true),
                    (sdr, neutral, true, false),
                    (sdr, neutral, false, false),
                    (sdr, cool, true, true),
                    (hdr, cool, true, false),
                    (hdr, night, false, false),
                    (ctm, cool, true, false),
                    (ctm, warmer_night, false, false),
                    (direct, warmer_night, true, false),
                    (sdr, warmer_night, true, true),
                ].into_iter().enumerate() {
                    let current = output.with_plan(&plan);
                    assert_eq!(PaintOutput::observe(&mut last, Some(current)), dirty);
                    assert_eq!(current.tint.is_some(), visible);
                    if !dirty {
                        assert_eq!(retained, current.tint);
                        continue;
                    }

                    let raw = fractional_drawer_input(screen, (frame + 1) as f64);
                    let mut accepted = (false, false);
                    let mut rendered = ctx.run_ui(raw, |ui| {
                        let start = PaintStart::begin(ui, side);
                        let duplicate = PaintStart::begin(ui, side);
                        let shell = SpPalette::GREYNEUTRAL_2;
                        match side {
                            Side::Guide => {
                                ui.painter().with_clip_rect(band)
                                    .rect_filled(guide_plate, CornerRadius::ZERO, shell);
                            }
                            Side::Qam => {
                                let p = ui.painter().with_clip_rect(qam.visible_panel());
                                p.rect_filled(qam.content_pane, CornerRadius::ZERO, shell);
                                p.rect_filled(qam.rail_rect, CornerRadius::ZERO, shell);
                            }
                        }
                        let first = start.and_then(|start| start.finish(ui, band));
                        let second = duplicate.and_then(|start| start.finish(ui, band));
                        accepted = (first.is_some(), second.is_some());
                        if let Some(tint) = current.tint {
                            for panel in [first, second].into_iter().flatten() {
                                panel.paint_checked(ui, tint);
                            }
                        }
                    });
                    textures.finish(&mut rendered);
                    assert!((rendered.pixels_per_point - FRACTIONAL_DRAWER_PPP).abs() < 0.001);
                    assert_eq!(accepted, (true, true), "drawer body must be proved in frame {frame}");
                    let colors: Vec<_> = rendered.shapes.iter().filter_map(|shape| {
                        let egui::Shape::Mesh(mesh) = &shape.shape else { return None; };
                        let color = mesh.vertices.first().unwrap().color;
                        assert!(mesh.vertices.iter().all(|v| v.color == color));
                        Some(color)
                    }).collect();
                    assert_eq!(colors, current.tint.into_iter().collect::<Vec<_>>());
                    retained = colors.first().copied();
                }
            }
        }

        #[test]
        fn m48k_native_grade_rechecks_the_output_at_mesh_emission() {
            let first = PaintOutput {
                wake: 7, evidence: Some(known_composited_sdr()),
                output: Some(ColorOutputIdentity { node: 3, activation: 1 }),
                ctm: false, hdr_latched: false, direct_latched: false, tint: None,
            };
            let next = PaintOutput {
                output: Some(ColorOutputIdentity { node: 3, activation: 2 }), ..first
            };
            let mapped = PaintOutput { evidence: Some(ColorOutputObservation {
                mapping: OutputColorMapping::NativePq, ..known_composited_sdr()
            }), ..next };
            let warm = evaluate_color_pipeline_for_scanout(
                &DisplayColorParams { night_mode_enabled: true, night_mode_strength: 0.75,
                    ..Default::default() }, false, false, false,
            );
            let zero = evaluate_color_pipeline_for_scanout(&DisplayColorParams {
                night_mode_enabled: true, night_mode_strength: 0.0, ..Default::default()
            }, false, false, false);
            let ctx = Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            for (i, (at_placement, last, plan, graded)) in [
                (first, Some(first), warm, true),
                (first, Some(next), warm, false), // identical flags; same connector reactivated
                (next, Some(mapped), warm, false), // HDR mapping before protection latch changed
                (next, Some(PaintOutput { evidence: None, ..next }), warm, false),
                (next, None, warm, false), // wake changed during the last sample
                (mapped, Some(next), warm, false), // don't upgrade an earlier protected placement
                (next, Some(next), zero, false),
                (next, Some(next), warm, true), // fresh SDR/strength, exactly one tint
            ].into_iter().enumerate() {
                let side = if i % 2 == 0 { Side::Guide } else { Side::Qam };
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(band()),
                    ..Default::default() }, |ui| {
                    let starts = [0, 1].map(|_| PaintStart::begin(ui, side).unwrap());
                    let shell = SpPalette::GREYNEUTRAL_2;
                    match side {
                        Side::Guide => { ui.painter().rect_filled(strip(0., 480.), 0, shell); }
                        Side::Qam => {
                            ui.painter().rect_filled(strip(1260., 1328.), 0, shell);
                            ui.painter().rect_filled(strip(1328., 1920.), 0, shell);
                        }
                    }
                    for start in starts {
                        start.finish(ui, band()).unwrap().paint_observed(ui, &plan,
                            at_placement.with_plan(&plan), at_placement, true, || last);
                    }
                });
                textures.with_frame(&mut out, |_, out| {
                    let meshes = out.shapes.iter().filter_map(|s| match &s.shape {
                        egui::Shape::Mesh(m) => Some(m), _ => None,
                    }).collect::<Vec<_>>();
                    assert_eq!(meshes.len(), usize::from(graded), "frame {i}");
                    if graded {
                        let tint = at_placement.with_plan(&plan).tint.unwrap();
                        assert!(meshes[0].vertices.iter().all(|v| v.color == tint));
                    }
                });
            }
        }

        #[test]
        fn m45e_alternating_drawers_reject_stale_hdr_exit_and_grade_once_on_fresh_sdr() {
            let mut engine = DisplayColorEngine::default();
            engine.settings.apply_preset(ColorPreset::Srgb);
            let params = engine.to_pass_params(true, 0.65);
            let plan = |hdr, ctm, direct| evaluate_color_pipeline_for_scanout(&params, hdr, ctm, direct);
            let sdr = PaintOutput {
                wake: 7, evidence: Some(known_composited_sdr()),
                output: Some(ColorOutputIdentity { node: 10, activation: 1 }),
                ctm: false, hdr_latched: false, direct_latched: false, tint: None,
            };
            let hdr = PaintOutput {
                evidence: Some(ColorOutputObservation { hdr: Some(true), direct_scanout: Some(true),
                    mapping: OutputColorMapping::NativePq, ..known_composited_sdr() }),
                hdr_latched: true, direct_latched: true, ..sdr
            };
            let after = PaintOutput { output: Some(ColorOutputIdentity { node: 10, activation: 2 }), ..sdr };
            let direct = PaintOutput { direct_latched: true, ..after };
            let ctm = PaintOutput { ctm: true, ..after };
            let warm = plan(false, false, false);
            let ColorPassPlan::Tier2ViewportOverlay { tint_rgba: [r, g, b, a], .. } = warm
                else { panic!("the confirmed SDR preset must produce a visible tint") };
            assert_ne!(a, 0);
            let tint = Color32::from_rgba_unmultiplied(r, g, b, a);
            let ctx = Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut observed = None;
            let shell = SpPalette::GREYNEUTRAL_2;
            // One real retained ctx alternates left/right; the output can change after
            // observe/begin but before finish/paint, even back to identical SDR flags.
            for (i, (before, current, grade, final_ok, dirty, graded)) in [
                (sdr, sdr, warm, true, true, true),
                (sdr, hdr, warm, true, false, false),
                (hdr, hdr, plan(true, false, true), true, true, false),
                (hdr, after, plan(true, false, true), true, false, false),
                (sdr, after, warm, true, true, false),
                (after, direct, warm, true, true, false),
                (after, ctm, warm, true, false, false),
                (after, after, warm, false, false, false),
                (after, after, warm, true, false, true),
                (after, after, warm, true, false, true),
            ].into_iter().enumerate() {
                let before = before.with_plan(&grade);
                assert_eq!(PaintOutput::observe(&mut observed, Some(before)), dirty, "observe {i}");
                let side = if i % 2 == 0 { Side::Guide } else { Side::Qam };
                let (sample, outside) = match side {
                    Side::Guide => (pos2(220.0, 350.0), pos2(1450.0, 350.0)),
                    Side::Qam => (pos2(1450.0, 350.0), pos2(220.0, 350.0)),
                };
                let patch = Rect::from_center_size(sample, vec2(30.0, 30.0));
                let swatch = Color32::from_rgb(57, 103, 141);
                let mut output = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(band()), time: Some(i as f64 + 1.0), ..Default::default() },
                    |ui| {
                        let start = PaintStart::begin(ui, side).unwrap();
                        let repeat = PaintStart::begin(ui, side).unwrap();
                        match side {
                            Side::Guide => { ui.painter().rect_filled(strip(0.0, 480.0), 0, shell); }
                            Side::Qam => {
                                ui.painter().rect_filled(strip(1260.0, 1328.0), 0, shell);
                                ui.painter().rect_filled(strip(1328.0, 1920.0), 0, shell);
                            }
                        }
                        ui.painter().rect_filled(patch, 0, swatch);
                        for start in [start, repeat] {
                            start.finish(ui, band()).unwrap().paint_observed(
                                ui, &grade, before, current, true, || final_ok.then_some(current),
                            );
                        }
                    },
                );
                textures.with_frame(&mut output, |frame, output| {
                    assert!(output.shapes.iter().any(|e| matches!(&e.shape, egui::Shape::Rect(r)
                        if r.rect == patch && r.fill == swatch && r.brush.is_none())));
                    let meshes = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                    // The probes lie strictly inside flat, white-texel triangles, away
                    // from AA edges and shared diagonals. Blend in actual draw order.
                    let pixel_at = |p: egui::Pos2| {
                        let mut pixel = Color32::TRANSPARENT;
                        for clipped in meshes.iter().filter(|m| m.clip_rect.contains(p)) {
                            let egui::epaint::Primitive::Mesh(m) = &clipped.primitive else {
                                panic!("unexpected paint callback in solid fixture");
                            };
                            for ids in m.indices.chunks_exact(3) {
                                let [a, b, c] = [ids[0], ids[1], ids[2]].map(|j| m.vertices[j as usize]);
                                let signs = [(a, b), (b, c), (c, a)].map(|(v, w)|
                                    (w.pos - v.pos).rot90().dot(p - v.pos));
                                if signs.iter().all(|v| *v > 0.0) || signs.iter().all(|v| *v < 0.0) {
                                    let white = egui::epaint::WHITE_UV;
                                    assert!([a, b, c].iter().all(|v| v.color == a.color && v.uv == white));
                                    assert_eq!(frame.image(m.texture_id).unwrap().pixels[0], Color32::WHITE);
                                    pixel = pixel.blend(a.color);
                                }
                            }
                        }
                        pixel
                    };
                    // Exact sRGBA on both the neutral plate and chromatic UI swatch
                    // detects luma and chroma drift, including a doubled application.
                    for (offset, source) in [(vec2(2.25, 1.75), swatch), (vec2(37.375, 10.875), shell)] {
                        assert_eq!(pixel_at(sample + offset),
                            if graded { source.blend(tint) } else { source }, "frame {i}, {source:?}");
                    }
                    assert_eq!(pixel_at(outside), Color32::TRANSPARENT, "game pixels outside the drawer");
                });
            }
        }

        #[test]
        fn m29d_native_drawer_and_viewport_pass_share_single_pass_latch_without_double_tint() {
            let screen = band();
            let shell = SpPalette::GREYNEUTRAL_2;
            let warm = DisplayColorParams {
                temperature_k: 4200,
                night_mode_enabled: true,
                night_mode_strength: 0.6,
                ..Default::default()
            };
            let plan = evaluate_color_pipeline_for_scanout(&warm, false, false, false);
            let tint = placement_alpha(&plan, true, Some(known_composited_sdr()), false, false, false)
                .expect("valid SDR night tint");

            // Case 1: Native drawer paints first -> viewport tint in the same pass must not stack.
            let ctx = Context::default();
            let mut drawer_first = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    let start = PaintStart::begin(ui, Side::Guide).unwrap();
                    ui.painter().rect_filled(strip(0.0, 480.0), CornerRadius::ZERO, shell);
                    let panel = start.finish(ui, screen).unwrap();
                    panel.paint_checked(ui, tint);
                    paint_tier2_color_pass_checked(ui.ctx(), &plan, |a| Some(a.min(MAX_TIER2_TINT_ALPHA)));
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut drawer_first);
            let mesh_count = drawer_first.shapes.iter()
                .filter(|s| matches!(s.shape, egui::Shape::Mesh(_))).count();
            let viewport_tints = drawer_first.shapes.iter().filter(|s| {
                matches!(&s.shape, egui::Shape::Rect(r) if r.rect == screen && r.fill != Color32::TRANSPARENT)
            }).count();
            assert_eq!(mesh_count, 1);
            assert_eq!(viewport_tints, 0);

            // Case 2: Next pass, viewport tint paints first -> native drawer in the same pass must not stack.
            let mut viewport_first = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(2.0), ..Default::default() },
                |ui| {
                    paint_tier2_color_pass_checked(ui.ctx(), &plan, |a| Some(a.min(MAX_TIER2_TINT_ALPHA)));
                    let start = PaintStart::begin(ui, Side::Guide).unwrap();
                    ui.painter().rect_filled(strip(0.0, 480.0), CornerRadius::ZERO, shell);
                    let panel = start.finish(ui, screen).unwrap();
                    panel.paint_checked(ui, tint);
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut viewport_first);
            let mesh_count = viewport_first.shapes.iter()
                .filter(|s| matches!(s.shape, egui::Shape::Mesh(_))).count();
            let viewport_tints = viewport_first.shapes.iter().filter(|s| {
                matches!(&s.shape, egui::Shape::Rect(r) if r.rect == screen && r.fill != Color32::TRANSPARENT)
            }).count();
            assert_eq!(viewport_tints, 1);
            assert_eq!(mesh_count, 0);
        }

        #[test]
        fn w46_native_drawer_tints_same_color_on_both_and_only_once() {
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1080.0));
            let shell = SpPalette::GREYNEUTRAL_2;
            let mask = Color32::from_black_alpha(178);
            let footer = Rect::from_min_max(pos2(0.0, band().bottom()), screen.max);
            // Exercise cool manual white, warm manual white, and scheduled
            // Night Mode plans independently of which native drawer was used.
            let base = DisplayColorParams::default();
            for params in [
                DisplayColorParams {
                    temperature_k: 8000,
                    ..base
                },
                DisplayColorParams {
                    temperature_k: 4400,
                    ..base
                },
                DisplayColorParams {
                    night_mode_enabled: true,
                    night_mode_strength: 0.6,
                    ..base
                },
            ] {
                let plan = evaluate_color_pipeline_for_scanout(&params, false, false, false);
                let expected_color = placement_alpha(
                    &plan,
                    true,
                    Some(known_composited_sdr()),
                    false,
                    false,
                    false,
                )
                .expect("not neutral");
                let mut colors = Vec::new();
                for (side, bounds) in [
                    (Side::Guide, strip(0.0, 480.0)),
                    (Side::Qam, strip(1260.0, 1920.0)),
                ] {
                    let ctx = Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let mut output = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(screen),
                            ..Default::default()
                        },
                        |ui| {
                            let first = PaintStart::begin(ui, side).unwrap();
                            let duplicate = PaintStart::begin(ui, side).unwrap();
                            let p = ui.painter();
                            match side {
                                Side::Guide => {
                                    p.rect_filled(band(), CornerRadius::ZERO, mask);
                                    p.rect_filled(bounds, CornerRadius::ZERO, shell);
                                    p.rect_filled(strip(478.0, 480.0), CornerRadius::ZERO, shell);
                                }
                                Side::Qam => {
                                    p.rect_filled(strip(1260.0, 1328.0), CornerRadius::ZERO, shell);
                                    p.rect_filled(strip(1328.0, 1920.0), CornerRadius::ZERO, shell);
                                }
                            }
                            let first = first.finish(ui, band()).unwrap();
                            let duplicate = duplicate.finish(ui, band()).unwrap();
                            first.paint_checked(ui, expected_color);
                            duplicate.paint_checked(ui, expected_color);
                            p.rect_filled(footer, CornerRadius::ZERO, mask);
                        },
                    );
                    textures.finish(&mut output);
                    let meshes: Vec<_> = output
                        .shapes
                        .iter()
                        .filter_map(|shape| {
                            let egui::Shape::Mesh(mesh) = &shape.shape else {
                                return None;
                            };
                            Some((shape.clip_rect, mesh))
                        })
                        .collect();
                    assert_eq!(meshes.len(), 1);
                    let pixel = output.pixels_per_point.recip();
                    let expected_parts = match side {
                        Side::Guide => vec![bounds.shrink(pixel)],
                        Side::Qam => vec![
                            strip(1260.0, 1328.0).shrink(pixel),
                            strip(1328.0, 1920.0).shrink(pixel),
                        ],
                    };
                    let expected_clip = expected_parts[0].union(*expected_parts.last().unwrap());
                    assert_eq!(meshes[0].0, expected_clip);
                    let mesh = meshes[0].1;
                    assert_eq!(mesh.vertices.len(), 4 * expected_parts.len());
                    // No triangle crosses the rail/content AA seam.
                    for (index, part) in expected_parts.iter().enumerate() {
                        assert!(
                            mesh.vertices[4 * index..4 * index + 4]
                                .iter()
                                .all(|v| part.contains(v.pos) && v.color == expected_color)
                        );
                        assert!(
                            mesh.indices[6 * index..6 * index + 6]
                                .iter()
                                .all(|&i| (4 * index..4 * index + 4).contains(&(i as usize)))
                        );
                    }
                    colors.push(meshes[0].1.vertices[0].color);
                    assert!(matches!(
                        &output.shapes.last().unwrap().shape,
                        egui::Shape::Rect(r) if r.rect == footer && r.fill == mask
                    ));
                }
                assert_eq!(colors[0], colors[1]);
            }
        }

        #[test]
        fn w46_native_drawer_rejects_missing_partial_or_ambiguous_backings() {
            let shell = SpPalette::GREYNEUTRAL_2;
            let mask = plate(band(), Color32::from_black_alpha(178));
            let only_mask = [mask.clone()];
            assert_eq!(opaque_panel(Side::Guide, band(), only_mask.iter()), None);
            assert_eq!(opaque_panel(Side::Qam, band(), only_mask.iter()), None);
            let whole_game = [plate(band(), shell)];
            assert_eq!(opaque_panel(Side::Guide, band(), whole_game.iter()), None);
            assert_eq!(opaque_panel(Side::Qam, band(), whole_game.iter()), None);
            let qam_rail = plate(strip(1260.0, 1328.0), shell);
            let surfaces = [qam_rail.clone()];
            assert_eq!(opaque_panel(Side::Qam, band(), surfaces.iter()), None);
            let gap = [qam_rail.clone(), plate(strip(1329.0, 1920.0), shell)];
            assert_eq!(opaque_panel(Side::Qam, band(), gap.iter()), None);
            let mut clipped = plate(strip(1328.0, 1920.0), shell);
            clipped.clip_rect = clipped.clip_rect.shrink(1.0);
            assert_eq!(
                opaque_panel(Side::Qam, band(), [qam_rail, clipped].iter()),
                None
            );
            let a = plate(strip(0.0, 480.0), shell);
            let b = plate(strip(0.0, 500.0), shell);
            assert_eq!(opaque_panel(Side::Guide, band(), [a, b].iter()), None);
        }

        #[test]
        fn m26j_same_output_colors_real_sliding_plate_clip_once() {
            let b = band();
            let shell = SpPalette::GREYNEUTRAL_2;
            let mask = Color32::from_black_alpha(178);
            let tint = placement_alpha(
                &evaluate_color_pipeline_for_scanout(&DisplayColorParams {
                    night_mode_enabled: true,
                    night_mode_strength: 0.6,
                    ..Default::default()
                }, false, false, false),
                true, Some(known_composited_sdr()), false, false, false,
            ).expect("valid SDR night tint");
            for ppp in [1.0_f32, 1.25, 1.5] {
                let ctx = Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                for (frame, (side, visible_width)) in [
                    (Side::Guide, 178.0), (Side::Qam, 44.0),
                    (Side::Qam, 68.5), (Side::Qam, 280.0), (Side::Guide, 68.0),
                ].into_iter().enumerate() {
                    let mut output = ctx.run_ui(egui::RawInput {
                        time: Some(frame as f64 + 1.0),
                        screen_rect: Some(b),
                        ..Default::default()
                    }, |ui| {
                        let a = PaintStart::begin(ui, side).unwrap();
                        let duplicate = PaintStart::begin(ui, side).unwrap();
                        let painter = ui.painter();
                        painter.rect_filled(b, CornerRadius::ZERO, mask);
                        let (raw, other) = match side {
                            Side::Guide => (strip(visible_width - 480.0, visible_width), None),
                            Side::Qam => {
                                let x = b.right() - visible_width;
                                (strip(x, x + 68.0), Some(strip(x + 68.0, x + 660.0)))
                            }
                        };
                        let actual_clip = raw.union(other.unwrap_or(raw)).intersect(b);
                        let visible = painter.with_clip_rect(actual_clip);
                        if let Some(other) = other {
                            visible.rect_filled(other, CornerRadius::ZERO, shell);
                        }
                        visible.rect_filled(raw, CornerRadius::ZERO, shell);
                        let a = a.finish(ui, b).expect("actual edge clipping is witnessed");
                        let duplicate = duplicate.finish(ui, b).unwrap();
                        let pixel = ctx.pixels_per_point().recip();
                        assert_eq!(a.areas.first, raw.intersect(b).shrink(pixel));
                        assert_eq!(a.areas.second, other.map(|part| part.intersect(b).shrink(pixel))
                            .filter(|part| part.is_positive()));
                        let at_scale = OpaqueAreas {
                            first: raw.intersect(b),
                            second: other.map(|part| part.intersect(b))
                                .filter(|part| part.is_positive()),
                        }.inset(ppp.recip(), b).unwrap();
                        assert!(actual_clip.contains_rect(at_scale.first));
                        if let Some(part) = at_scale.second {
                            assert!(actual_clip.contains_rect(part));
                            assert!(at_scale.first.right() < part.left());
                        }
                        a.paint_checked(ui, tint);
                        duplicate.paint_checked(ui, tint);
                    });
                    textures.finish(&mut output);
                    let meshes: Vec<_> = output.shapes.iter().filter_map(|entry| match &entry.shape {
                        egui::Shape::Mesh(mesh) => Some((entry.clip_rect, mesh)),
                        _ => None,
                    }).collect();
                    assert_eq!(meshes.len(), 1);
                    let full_masks = output.shapes.iter().filter(|entry|
                        matches!(&entry.shape, egui::Shape::Rect(r) if r.rect == b && r.fill == mask)
                    ).count();
                    assert_eq!(full_masks, 1);
                    assert!(meshes[0].1.vertices.iter().all(|v| v.color == tint));
                }
            }
        }

        #[test]
        fn w46_native_drawer_needs_same_pass_and_no_opaque_callback_guess() {
            let ctx = Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = band();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let start = PaintStart::begin(ui, Side::Guide).unwrap();
                    let mut stale = PaintStart::begin(ui, Side::Guide).unwrap();
                    stale.pass = stale.pass.wrapping_add(1);
                    ui.painter().rect_filled(
                        strip(0.0, 480.0),
                        CornerRadius::ZERO,
                        SpPalette::GREYNEUTRAL_2,
                    );
                    assert!(stale.finish(ui, screen).is_none());
                    // Foreign GL paint can alter the alpha behind our mesh.
                    ui.painter().add(egui::Shape::Callback(egui::PaintCallback {
                        rect: strip(0.0, 480.0),
                        callback: std::sync::Arc::new(()),
                    }));
                    assert!(start.finish(ui, screen).is_none());
                },
            );
            textures.finish(&mut output);
            assert!(
                output
                    .shapes
                    .iter()
                    .all(|s| !matches!(s.shape, egui::Shape::Mesh(_)))
            );
        }

        #[test]
        fn m50p_discarded_drawer_grade_does_not_own_retained_scope() {
            let warm = evaluate_color_pipeline_for_scanout(
                &DisplayColorParams { temperature_k: 4200, ..Default::default() },
                false, false, false,
            );
            let cool = evaluate_color_pipeline_for_scanout(
                &DisplayColorParams { temperature_k: 8500, ..Default::default() },
                false, false, false,
            );
            let exact_tint = |plan: ColorPassPlan| {
                let ColorPassPlan::Tier2ViewportOverlay { tint_rgba: [r, g, b, a], .. } = plan
                    else { panic!("non-neutral SDR plan must offer a visible tint") };
                assert_ne!(a, 0);
                Color32::from_rgba_unmultiplied(r, g, b, a)
            };
            assert_ne!(exact_tint(warm), exact_tint(cool));
            let ctx = Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let shell = SpPalette::GREYNEUTRAL_2;
            let swatch = Color32::from_rgb(57, 103, 141);
            let sdr = PaintOutput {
                wake: 9, evidence: Some(known_composited_sdr()),
                output: Some(ColorOutputIdentity { node: 10, activation: 21 }),
                ctm: false, hdr_latched: false, direct_latched: false, tint: None,
            };
            // Each frame genuinely discards a previously painted pass. The
            // retained pass changes side/plan, loses the native peer (cover),
            // then regains it. No hardware or OSK host is invoked in this fixture.
            for (i, (retained_side, retained_plan, peer)) in [
                (Side::Qam, cool, true),
                (Side::Guide, warm, false),
                (Side::Guide, warm, true),
            ].into_iter().enumerate() {
                let mut passes = Vec::new();
                let mut accepted = Vec::new();
                let mut output = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(band()),
                        time: Some(i as f64 + 1.0), ..Default::default() },
                    |ui| {
                        let discarded = ui.ctx().current_pass_index() == 0;
                        let side = if discarded {
                            match retained_side { Side::Guide => Side::Qam, Side::Qam => Side::Guide }
                        } else { retained_side };
                        let plan = if discarded {
                            if retained_plan == warm { cool } else { warm }
                        } else { retained_plan };
                        passes.push((ui.ctx().cumulative_frame_nr(), ui.ctx().cumulative_pass_nr()));
                        let starts = [PaintStart::begin(ui, side), PaintStart::begin(ui, side)];
                        let sample = match side {
                            Side::Guide => {
                                ui.painter().rect_filled(strip(0., 480.), 0, shell);
                                pos2(220., 350.)
                            }
                            Side::Qam => {
                                ui.painter().rect_filled(strip(1260., 1328.), 0, shell);
                                ui.painter().rect_filled(strip(1328., 1920.), 0, shell);
                                pos2(1450., 350.)
                            }
                        };
                        ui.painter().rect_filled(Rect::from_center_size(sample, vec2(30., 30.)), 0, swatch);
                        let panels = starts.map(|start| start.and_then(|start| start.finish(ui, band())));
                        accepted.push(panels.iter().filter(|p| p.is_some()).count());
                        for panel in panels.into_iter().flatten() {
                            panel.paint_observed(ui, &plan, sdr.with_plan(&plan), sdr,
                                discarded || peer, || Some(sdr));
                        }
                        if discarded || peer {
                            // A second painter with its own shape still shares
                            // the real pass claim, including after late discard.
                            paint_tier2_color_pass_checked(ui.ctx(), &plan, |a| Some(a.min(MAX_TIER2_TINT_ALPHA)));
                        }
                        if discarded { ui.ctx().request_discard("replace provisional drawer grade"); }
                    },
                );
                textures.with_frame(&mut output, |frame, out| {
                    assert_eq!(passes.len(), 2, "genuine two-pass replay");
                    assert_eq!(passes[0].0, passes[1].0, "same frame, distinct passes");
                    assert_ne!(passes[0].1, passes[1].1);
                    assert_eq!(accepted, vec![2, 2], "both drawer plates proved on each pass");
                    let meshes = out.shapes.iter().filter_map(|shape| match &shape.shape {
                        egui::Shape::Mesh(mesh) => Some(mesh),
                        _ => None,
                    }).collect::<Vec<_>>();
                    assert_eq!(meshes.len(), usize::from(peer), "retained grade only: frame {i}");
                    let tint = exact_tint(retained_plan);
                    if peer {
                        assert!(meshes[0].vertices.iter().all(|v| v.color == tint));
                    }
                    assert!(!out.shapes.iter().any(|shape|
                        matches!(&shape.shape, egui::Shape::Rect(r) if r.rect == band() && r.fill != Color32::TRANSPARENT)),
                        "no second viewport tint");
                    let primitives = ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                    let pixel_at = |p: egui::Pos2| {
                        let mut pixel = Color32::TRANSPARENT;
                        for clipped in primitives.iter().filter(|m| m.clip_rect.contains(p)) {
                            let egui::epaint::Primitive::Mesh(m) = &clipped.primitive else {
                                panic!("solid software fixture must not contain a callback");
                            };
                            for ids in m.indices.chunks_exact(3) {
                                let [a, b, c] = [ids[0], ids[1], ids[2]].map(|j| m.vertices[j as usize]);
                                let signs = [(a, b), (b, c), (c, a)].map(|(v, w)|
                                    (w.pos - v.pos).rot90().dot(p - v.pos));
                                if signs.iter().all(|v| *v > 0.0) || signs.iter().all(|v| *v < 0.0) {
                                    let white = egui::epaint::WHITE_UV;
                                    assert!([a, b, c].iter().all(|v| v.color == a.color && v.uv == white));
                                    assert_eq!(frame.image(m.texture_id).unwrap().pixels[0], Color32::WHITE);
                                    pixel = pixel.blend(a.color);
                                }
                            }
                        }
                        pixel
                    };
                    let (sample, outside) = match retained_side {
                        Side::Guide => (pos2(220., 350.), pos2(1450., 350.)),
                        Side::Qam => (pos2(1450., 350.), pos2(220., 350.)),
                    };
                    for (offset, source) in [(vec2(2.25, 1.75), swatch), (vec2(37.375, 10.875), shell)] {
                        assert_eq!(pixel_at(sample + offset), if peer { source.blend(tint) } else { source },
                            "exact premultiplied blend on retained frame {i}");
                    }
                    assert_eq!(pixel_at(outside), Color32::TRANSPARENT, "no tint on old drawer or game");
                });
            }
        }

        #[test]
        fn w46_native_drawer_preserves_identity_ctm_and_all_output_vetoes() {
            let warm = DisplayColorParams {
                temperature_k: 4200,
                ..DisplayColorParams::default()
            };
            let plan = evaluate_color_pipeline_for_scanout(&warm, false, false, false);
            let known = known_composited_sdr();
            let gate = |peer, evidence, ctm, hdr, direct| {
                placement_alpha(&plan, peer, evidence, ctm, hdr, direct)
            };
            assert!(gate(true, Some(known), false, false, false).is_some());
            assert_eq!(gate(false, Some(known), false, false, false), None);
            // Missing scope includes old-wake, wrong connection or expired receipt.
            assert_eq!(gate(true, None, false, false, false), None);
            assert_eq!(
                gate(
                    true,
                    Some(tint_guard::ScopedOutput {
                        managed: false,
                        ..known
                    }),
                    false,
                    false,
                    false
                ),
                None
            );
            for mapping in [OutputColorMapping::NativePq, OutputColorMapping::StandardPq,
                OutputColorMapping::Auto, OutputColorMapping::Unconfirmed] {
                assert_eq!(gate(true, Some(tint_guard::ScopedOutput { mapping, ..known }),
                    false, false, false), None);
            }
            assert!(gate(true, Some(known), false, false, false).is_some());
            for mode in [Some(true), None] {
                assert_eq!(
                    gate(
                        true,
                        Some(tint_guard::ScopedOutput { hdr: mode, ..known }),
                        false,
                        false,
                        false
                    ),
                    None
                );
                assert_eq!(
                    gate(
                        true,
                        Some(tint_guard::ScopedOutput {
                            direct_scanout: mode,
                            ..known
                        }),
                        false,
                        false,
                        false
                    ),
                    None
                );
            }
            assert_eq!(gate(true, Some(known), true, false, false), None);
            assert_eq!(gate(true, Some(known), false, true, false), None);
            assert_eq!(gate(true, Some(known), false, false, true), None);
            for plan in [
                ColorPassPlan::Identity,
                ColorPassPlan::BypassedForHdr,
                ColorPassPlan::BypassedForDirectScanout,
                ColorPassPlan::Tier1DrmCtm {
                    matrix_s31_32: [0; 9],
                },
            ] {
                assert_eq!(
                    placement_alpha(&plan, true, Some(known), false, false, false),
                    None
                );
            }
        }
    }
}

/// Applies a 3x3 CTM to an 8-bit sRGB triplet for live preview swatches.
/// If any matrix entry is non-finite, returns `rgb` unchanged (identity fallback).
pub fn apply_ctm_to_srgb(ctm: &[[f32; 3]; 3], rgb: [u8; 3]) -> [u8; 3] {
    if ctm.iter().flatten().any(|v| !v.is_finite()) {
        return rgb;
    }
    let r = f32::from(rgb[0]) / 255.0;
    let g = f32::from(rgb[1]) / 255.0;
    let b = f32::from(rgb[2]) / 255.0;

    let out_r = (ctm[0][0] * r + ctm[0][1] * g + ctm[0][2] * b).clamp(0.0, 1.0);
    let out_g = (ctm[1][0] * r + ctm[1][1] * g + ctm[1][2] * b).clamp(0.0, 1.0);
    let out_b = (ctm[2][0] * r + ctm[2][1] * g + ctm[2][2] * b).clamp(0.0, 1.0);

    [
        (out_r * 255.0).round() as u8,
        (out_g * 255.0).round() as u8,
        (out_b * 255.0).round() as u8,
    ]
}

/// Reference swatches for `Settings -> Display` live preview (Red, Green, Blue,
/// Warm Skin/Amber, Sky Cyan, Neutral White).
const PREVIEW_SWATCHES_RGB: [[u8; 3]; 6] = [
    [220, 64, 64],
    [68, 196, 96],
    [64, 132, 232],
    [232, 168, 112],
    [84, 200, 224],
    [235, 238, 242],
];

/// Paints a non-interactive row of live color preview swatches for `Settings -> Display`.
///
/// When `hdr_or_auto_hdr_active` is `true`, swatches render unmodified to reflect
/// the mandatory HDR bypass invariant.
pub fn paint_color_preview_swatches(
    ui: &mut Ui,
    rect: Rect,
    params: &DisplayColorParams,
    hdr_or_auto_hdr_active: bool,
) {
    if !rect_is_finite(rect) || rect.width() <= 4.0 || rect.height() <= 4.0 {
        return;
    }

    let ctm = if hdr_or_auto_hdr_active {
        IDENTITY_CTM
    } else {
        compute_ctm_3x3(params)
    };

    let count = PREVIEW_SWATCHES_RGB.len();
    let gap = 6.0f32.min(rect.width() * 0.04);
    let swatch_w = ((rect.width() - gap * (count as f32 - 1.0)) / count as f32).max(2.0);
    let rounding = CornerRadius::same(4);
    let border = Stroke::new(1.0, Color32::from_white_alpha(48));
    let painter = ui.painter();

    for (i, base_rgb) in PREVIEW_SWATCHES_RGB.iter().enumerate() {
        let [r, g, b] = apply_ctm_to_srgb(&ctm, *base_rgb);
        let x = rect.left() + i as f32 * (swatch_w + gap);
        let swatch_rect = Rect::from_min_size(pos2(x, rect.top()), vec2(swatch_w, rect.height()));
        painter.rect_filled(swatch_rect, rounding, Color32::from_rgb(r, g, b));
        painter.rect_stroke(swatch_rect, rounding, border, StrokeKind::Inside);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_params_produce_strict_identity_ctm_and_plan() {
        let params = DisplayColorParams::default();
        assert_eq!(params.vibrancy, 1.0);
        assert_eq!(params.temperature_k, 6500);
        assert!(!params.night_mode_enabled);
        assert_eq!(params.color_profile, ColorGamutProfile::Native);
        assert!(params.is_identity());

        let ctm = compute_ctm_3x3(&params);
        assert_eq!(ctm, IDENTITY_CTM);

        assert_eq!(
            evaluate_color_pipeline(&params, false, true),
            ColorPassPlan::Identity
        );
        assert_eq!(
            evaluate_color_pipeline(&params, false, false),
            ColorPassPlan::Identity
        );
    }

    #[test]
    fn encode_drm_s31_32_positive_negative_and_edge_cases() {
        // +0.0 and -0.0 both normalize to 0 (no stray sign bit).
        assert_eq!(encode_drm_s31_32(0.0), 0x0000_0000_0000_0000);
        assert_eq!(encode_drm_s31_32(-0.0), 0x0000_0000_0000_0000);

        // +1.0 -> 1 << 32
        assert_eq!(encode_drm_s31_32(1.0), 0x0000_0001_0000_0000);

        // -0.5 -> sign bit 63 set + 0.5 * 2^32 (1 << 31)
        assert_eq!(encode_drm_s31_32(-0.5), 0x8000_0000_8000_0000);

        // -1.0 -> sign bit 63 set + (1 << 32)
        assert_eq!(encode_drm_s31_32(-1.0), 0x8000_0001_0000_0000);

        // +0.25 and -2.5
        assert_eq!(encode_drm_s31_32(0.25), 1u64 << 30);
        assert_eq!(
            encode_drm_s31_32(-2.5),
            (1u64 << 63) | (2u64 << 32) | (1u64 << 31)
        );

        // Non-finite handling
        assert_eq!(encode_drm_s31_32(f32::NAN), 0);
        assert_eq!(encode_drm_s31_32(f32::INFINITY), 0x7FFF_FFFF_FFFF_FFFF);
        assert_eq!(encode_drm_s31_32(f32::NEG_INFINITY), 0xFFFF_FFFF_FFFF_FFFF);
    }

    #[test]
    fn dsi_experiment_requires_config_real_output_and_matching_luts() {
        let eligible = |gate, output, cap| dsi_hdr_650_available(
            gate, Some("DSI-1"), true, output, cap);
        assert!(!eligible(false, Some(true), true));
        assert!(!eligible(true, None, true));
        assert!(!eligible(true, Some(false), true));
        assert!(!eligible(true, Some(true), false));
        assert!(eligible(true, Some(true), true));
        assert!(!dsi_hdr_650_available(true, Some("DP-1"), true, Some(true), true));
        assert!(!dsi_hdr_650_available(true, Some("DSI-1"), false, Some(true), true));
    }

    #[test]
    fn hdr_bypass_invariant_blocks_both_tiers() {
        let aggressive = DisplayColorParams {
            vibrancy: 1.5,
            temperature_k: 2700,
            night_mode_enabled: true,
            night_mode_strength: 1.0,
            color_profile: ColorGamutProfile::Boosted,
            ..Default::default()
        };

        assert_eq!(
            evaluate_color_pipeline(&aggressive, true, true),
            ColorPassPlan::BypassedForHdr
        );
        assert_eq!(
            evaluate_color_pipeline(&aggressive, true, false),
            ColorPassPlan::BypassedForHdr
        );
        // Even default params explicitly report BypassedForHdr when HDR is active.
        assert_eq!(
            evaluate_color_pipeline(&DisplayColorParams::default(), true, false),
            ColorPassPlan::BypassedForHdr
        );
    }

    #[test]
    fn night_mode_warmth_tint_alpha_safety_cap_never_blacks_out_screen() {
        let max_night = DisplayColorParams {
            vibrancy: 1.0,
            temperature_k: TEMPERATURE_MIN_K,
            night_mode_enabled: true,
            night_mode_strength: 1.0,
            color_profile: ColorGamutProfile::Native,
            ..Default::default()
        };

        let plan = evaluate_color_pipeline(&max_night, false, false);
        match plan {
            ColorPassPlan::Tier2ViewportOverlay {
                tint_rgba: [r, g, b, a],
                ..
            } => {
                assert!(r > g && g > b, "Night Mode tint must be warm amber, got [{r}, {g}, {b}]");
                assert!(a > 0, "Night Mode tint must be visible");
                assert!(
                    a <= MAX_TIER2_TINT_ALPHA,
                    "Tint alpha {a} exceeded safety cap {MAX_TIER2_TINT_ALPHA}"
                );
            }
            other => panic!("expected Tier2ViewportOverlay, got {other:?}"),
        }

        // Defense-in-depth: even a manually forged 255-alpha plan is capped during painting.
        let forged = ColorPassPlan::Tier2ViewportOverlay {
            tint_rgba: [255, 140, 40, 255],
            night: None,
            saturation_hint: 1.0,
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 720.0));
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                paint_tier2_color_pass(ui.ctx(), &forged);
            },
        );
        textures.finish(&mut output);
        let filled: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill != Color32::TRANSPARENT => Some((r.rect, r.fill)),
                _ => None,
            })
            .collect();
        assert_eq!(filled.len(), 1);
        assert_eq!(filled[0].0, screen);
        assert_eq!(filled[0].1.a(), MAX_TIER2_TINT_ALPHA);
    }

    #[test]
    fn tier1_ctm_dispatch_and_warm_channel_ordering() {
        let warm = DisplayColorParams {
            vibrancy: 1.2,
            temperature_k: 3500,
            night_mode_enabled: false,
            night_mode_strength: 0.0,
            color_profile: ColorGamutProfile::Native,
            ..Default::default()
        };

        let ctm = compute_ctm_3x3(&warm);
        assert!(ctm[0][0] > ctm[1][1] && ctm[1][1] > ctm[2][2]);

        let plan = evaluate_color_pipeline(&warm, false, true);
        match plan {
            ColorPassPlan::Tier1DrmCtm { matrix_s31_32 } => {
                assert_eq!(matrix_s31_32, encode_ctm_s31_32(&ctm));
                // Off-diagonal negative terms when vibrancy > 1.0 must set sign bit 63.
                assert_ne!(matrix_s31_32[1] & (1u64 << 63), 0);
            }
            other => panic!("expected Tier1DrmCtm, got {other:?}"),
        }
    }

    #[test]
    fn paint_tier2_is_noop_when_bypassed_or_identity() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 480.0));
        for plan in [
            ColorPassPlan::Identity,
            ColorPassPlan::BypassedForHdr,
            ColorPassPlan::Tier1DrmCtm {
                matrix_s31_32: encode_ctm_s31_32(&IDENTITY_CTM),
            },
        ] {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    paint_tier2_color_pass(ui.ctx(), &plan);
                },
            );
            textures.finish(&mut output);
            assert!(output.shapes.is_empty(), "plan {plan:?} should emit zero shapes");
        }
    }

    #[test]
    fn w45_color_paint_revalidates_managed_output_after_the_plan() {
        use tint_guard::{ScopedOutput, visible_alpha_for_output};

        let params = DisplayColorParams {
            temperature_k: 4000,
            night_mode_enabled: true,
            night_mode_strength: 0.6,
            ..Default::default()
        };
        let plan = evaluate_color_pipeline_for_scanout(&params, false, false, false);
        let ColorPassPlan::Tier2ViewportOverlay { tint_rgba: [_, _, _, alpha], .. } = plan else {
            panic!("expected SDR tint");
        };
        let sdr = ScopedOutput { managed: true, hdr: Some(false), direct_scanout: Some(false), ..Default::default() };
        let expired = ScopedOutput { managed: true, hdr: None, direct_scanout: None, ..Default::default() };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 480.0));
        for (output, hdr_latched, direct_latched, expected) in [
            (Some(sdr), false, false, Some(alpha)),
            (Some(expired), false, false, None),
            (Some(ScopedOutput { direct_scanout: None, ..sdr }), false, false, None),
            (Some(ScopedOutput { hdr: Some(true), ..sdr }), false, false, None),
            (Some(ScopedOutput { mapping: OutputColorMapping::NativePq, ..sdr }), false, false, None),
            (Some(ScopedOutput { mapping: OutputColorMapping::Auto, ..sdr }), false, false, None),
            (Some(ScopedOutput { hdr: Some(true), mapping: OutputColorMapping::StandardPq, ..sdr }), false, false, None),
            (Some(ScopedOutput { mapping: OutputColorMapping::Unconfirmed, ..sdr }), false, false, None),
            (Some(ScopedOutput { direct_scanout: Some(true), ..sdr }), false, false, None),
            (None, false, false, None), // wake changed between plan and paint
            (Some(sdr), true, false, None), // native OUTPUT revoke still has veto
            (Some(sdr), false, true, None),
            (Some(sdr), false, false, Some(alpha)), // fresh same parameters resume once
        ] {
            let mut frame = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_tier2_color_pass_checked(ui.ctx(), &plan, |a| {
                    visible_alpha_for_output(a, MAX_TIER2_TINT_ALPHA, output, hdr_latched, direct_latched)
                }),
            );
            textures.finish(&mut frame);
            let fills: Vec<_> = frame.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.fill != Color32::TRANSPARENT => {
                    assert_eq!(rect.rect, screen);
                    Some(rect.fill.a())
                }
                _ => None,
            }).collect();
            assert_eq!(fills, expected.into_iter().collect::<Vec<_>>());
        }
    }

    #[test]
    fn w45_unmanaged_fixtures_keep_legacy_veto_and_alpha_cap() {
        use tint_guard::{ScopedOutput, visible_alpha_for_output};

        let fixture = Some(ScopedOutput::default());
        assert_eq!(visible_alpha_for_output(255, MAX_TIER2_TINT_ALPHA, fixture, false, false), Some(MAX_TIER2_TINT_ALPHA));
        assert_eq!(visible_alpha_for_output(255, MAX_TIER2_TINT_ALPHA, fixture, true, false), None);
        assert_eq!(visible_alpha_for_output(255, MAX_TIER2_TINT_ALPHA, fixture, false, true), None);
        assert_eq!(visible_alpha_for_output(0, MAX_TIER2_TINT_ALPHA, fixture, false, false), None);
    }

    #[test]
    fn paint_color_preview_swatches_emits_six_swatches() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(600.0, 200.0));
        let strip = Rect::from_min_size(pos2(20.0, 20.0), vec2(300.0, 28.0));
        let params = DisplayColorParams {
            night_mode_enabled: true,
            night_mode_strength: 0.7,
            ..Default::default()
        };
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                paint_color_preview_swatches(ui, strip, &params, false);
            },
        );
        textures.finish(&mut output);
        let filled_count = output
            .shapes
            .iter()
            .filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill != Color32::TRANSPARENT))
            .count();
        assert_eq!(filled_count, PREVIEW_SWATCHES_RGB.len());
    }

    #[test]
    fn params_sanitization_clamps_out_of_range_and_nan() {
        let dirty = DisplayColorParams {
            vibrancy: f32::NAN,
            temperature_k: 500,
            night_mode_enabled: true,
            night_mode_strength: 9.0,
            color_profile: ColorGamutProfile::Srgb,
            colorblind_mode: ColorblindFilterMode::Deuteranopia,
            colorblind_strength: f32::NAN,
        };
        let clean = dirty.sanitized();
        assert_eq!(clean.vibrancy, VIBRANCY_DEFAULT);
        assert_eq!(clean.temperature_k, TEMPERATURE_MIN_K);
        assert_eq!(clean.night_mode_strength, NIGHT_MODE_STRENGTH_MAX);
        assert_eq!(clean.color_profile, ColorGamutProfile::Srgb);
        assert_eq!(clean.colorblind_mode, ColorblindFilterMode::Deuteranopia);
        assert_eq!(clean.colorblind_strength, 0.0);
    }

    #[test]
    fn serde_round_trip_and_default_deserialization() {
        let cases = [
            DisplayColorParams::default(),
            DisplayColorParams {
                vibrancy: 1.35,
                temperature_k: 4200,
                night_mode_enabled: true,
                night_mode_strength: 0.65,
                color_profile: ColorGamutProfile::Srgb,
                ..Default::default()
            },
            DisplayColorParams {
                vibrancy: 0.75,
                temperature_k: 8500,
                night_mode_enabled: false,
                night_mode_strength: 0.2,
                color_profile: ColorGamutProfile::Boosted,
                colorblind_mode: ColorblindFilterMode::Tritanopia,
                colorblind_strength: 0.8,
            },
        ];

        for original in cases {
            let json = serde_json::to_string(&original).expect("serialize DisplayColorParams");
            let decoded: DisplayColorParams =
                serde_json::from_str(&json).expect("deserialize DisplayColorParams");
            assert_eq!(decoded, original);
        }

        let from_empty: DisplayColorParams =
            serde_json::from_str("{}").expect("empty object should use defaults");
        assert_eq!(from_empty, DisplayColorParams::default());
    }

    #[test]
    fn w40_custom_color_round_trips_through_builtins_and_another_slider() {
        let mut color: DisplayColorSettings = serde_json::from_str(
            r#"{"preset":"custom","vibrancy":1.7,"temperature_k":4300}"#,
        ).unwrap();
        color.apply_preset(ColorPreset::Srgb);
        color.apply_preset(ColorPreset::Boosted);
        assert_eq!(color.temperature_k, TEMPERATURE_DEFAULT_K);
        let mut reopened: DisplayColorSettings =
            serde_json::from_slice(&serde_json::to_vec(&color).unwrap()).unwrap();
        reopened.apply_preset(ColorPreset::Custom);
        assert_eq!((reopened.vibrancy, reopened.temperature_k), (1.7, 4300));
        reopened.apply_preset(ColorPreset::Native);
        reopened.set_temperature_k(4800);
        assert_eq!((reopened.vibrancy, reopened.temperature_k), (1.7, 4800));
        reopened.apply_preset(ColorPreset::Boosted);
        reopened.set_vibrancy(1.4);
        assert_eq!((reopened.vibrancy, reopened.temperature_k), (1.4, 4800));
        assert_eq!(reopened.preset, ColorPreset::Custom);
    }

    #[test]
    fn w52_legacy_boosted_uses_the_existing_profile_once_before_and_after_a_temp_edit() {
        let mut engine = DisplayColorEngine::default();
        engine.settings = serde_json::from_str(
            r#"{"preset":"boosted","vibrancy":1.25,"temperature_k":6500}"#,
        ).unwrap();
        let params = engine.to_pass_params(false, 0.0);
        assert_eq!(params.vibrancy, 1.0);
        assert_eq!(compute_ctm_3x3(&params), saturation_matrix(1.15));
        assert_eq!(engine.settings.for_controls().vibrancy, 1.15);
        engine.settings.set_temperature_k(6000);
        let edited = engine.to_pass_params(false, 0.0);
        assert_eq!(edited.color_profile, ColorGamutProfile::Native);
        assert_eq!((edited.vibrancy, edited.temperature_k), (1.15, 6000));
        engine.hdr_guard = HdrColorGuard::HDR_ACTIVE;
        assert_eq!(engine.to_pass_params(false, 0.0), DisplayColorParams::default());
        engine.hdr_guard = HdrColorGuard::SDR;
        assert_eq!(engine.to_pass_params(false, 0.0), edited);
    }

    #[test]
    fn color_preset_to_pass_params_avoids_double_scaling() {
        let mut engine = DisplayColorEngine::default();

        // Native -> Native profile, neutral 1.0 vibrancy, strict identity CTM.
        let native_params = engine.to_pass_params(false, 0.0);
        assert_eq!(native_params.color_profile, ColorGamutProfile::Native);
        assert_eq!(native_params.vibrancy, VIBRANCY_DEFAULT);
        assert_eq!(compute_ctm_3x3(&native_params), IDENTITY_CTM);

        // sRGB preset -> ColorGamutProfile::Srgb with neutral 1.0 vibrancy (no 0.85 double-scaling).
        engine.settings.apply_preset(ColorPreset::Srgb);
        assert_eq!(engine.settings.preset, ColorPreset::Srgb);
        let srgb_params = engine.to_pass_params(false, 0.0);
        assert_eq!(srgb_params.color_profile, ColorGamutProfile::Srgb);
        assert_eq!(srgb_params.vibrancy, VIBRANCY_DEFAULT);
        assert_eq!(compute_ctm_3x3(&srgb_params), SRGB_CLAMP_CTM);

        // Boosted preset -> ColorGamutProfile::Boosted with neutral 1.0 vibrancy (no 1.15 double-scaling).
        engine.settings.apply_preset(ColorPreset::Boosted);
        assert_eq!(engine.settings.preset, ColorPreset::Boosted);
        let boosted_params = engine.to_pass_params(false, 0.0);
        assert_eq!(boosted_params.color_profile, ColorGamutProfile::Boosted);
        assert_eq!(boosted_params.vibrancy, VIBRANCY_DEFAULT);
        assert_eq!(compute_ctm_3x3(&boosted_params), saturation_matrix(1.15));

        // Custom preset -> Native profile with full user vibrancy up to 2.0 and full 2700..=9300K range.
        engine.settings.set_vibrancy(1.85);
        engine.settings.set_temperature_k(2700);
        assert_eq!(engine.settings.preset, ColorPreset::Custom);
        let custom_params = engine.to_pass_params(false, 0.0);
        assert_eq!(custom_params.color_profile, ColorGamutProfile::Native);
        assert!((custom_params.vibrancy - 1.85).abs() < 1e-6);
        assert_eq!(custom_params.temperature_k, 2700);

        engine.reset_to_default();
        assert_eq!(engine.settings, DisplayColorSettings::default());
        assert_eq!(compute_ctm_3x3(&engine.to_pass_params(false, 0.0)), IDENTITY_CTM);
    }

    #[test]
    fn explicit_color_text_is_independent_of_ui_language_and_native_hdr_takes_priority() {
        const BOTH: HdrColorGuard = HdrColorGuard { hdr_active: true, auto_hdr_active: true };
        crate::builtin::with_language(i18n::Lang::English, || {
            for (lang, native, hdr_start, auto_start) in [
                (i18n::Lang::Spanish, "Nativo", "HDR está activo.", "Auto-HDR está activo."),
                (i18n::Lang::French, "Natif", "Le HDR est actif.", "L’Auto-HDR est actif."),
                (i18n::Lang::Russian, "Исходный", "HDR активен.", "Auto-HDR активен."),
            ] {
                assert_eq!(ColorPreset::Native.label_for_lang(lang), native);
                assert!(BOTH.notice_for_lang(lang).unwrap().starts_with(hdr_start));
                assert!(HdrColorGuard::AUTO_HDR_ACTIVE.notice_for_lang(lang).unwrap().starts_with(auto_start));
                assert_eq!(BOTH.notice_for_lang(lang), HdrColorGuard::HDR_ACTIVE.notice_for_lang(lang));
                assert_eq!(HdrColorGuard::SDR.notice_for_lang(lang), None);
            }
            let (zh, en) = BOTH.localized_notice().unwrap();
            assert!(zh.starts_with("HDR 已启用"));
            assert!(en.starts_with("HDR is active;"));
        });
    }

    #[test]
    fn selectable_color_presets_and_hdr_notice_match_the_active_catalog() {
        for (lang, boosted) in [
            (i18n::Lang::English, "Boosted"),
            (i18n::Lang::French, "Vif"),
            (i18n::Lang::Spanish, "Vívido"),
            (i18n::Lang::Russian, "Насыщенный"),
            (i18n::Lang::SimplifiedChinese, "鲜艳"),
        ] {
            crate::builtin::with_language(lang, || {
                for (preset, key) in [
                    (ColorPreset::Native, "Native|color preset"),
                    (ColorPreset::Srgb, "sRGB|color preset"),
                    (ColorPreset::Boosted, "Boosted|color preset"),
                    (ColorPreset::Custom, "Custom"),
                ] {
                    let shown = preset.label_for_lang(lang);
                    assert_eq!(shown, i18n::tr(key));
                    if preset == ColorPreset::Boosted { assert_eq!(shown, boosted); }
                }
                for (guard, key) in [
                    (HdrColorGuard::HDR_ACTIVE, "HDR is active; display color adjustment is paused to preserve hardware HDR LUTs (using identity matrix)."),
                    (HdrColorGuard::AUTO_HDR_ACTIVE, "Auto-HDR is active; display color adjustment is paused to preserve hardware HDR LUTs (using identity matrix)."),
                ] {
                    assert_eq!(guard.notice_for_lang(lang), Some(i18n::tr(key)));
                }
                assert!(HdrColorGuard::SDR.localized_notice().is_none());
            });
        }
    }

    #[test]
    fn display_color_settings_unified_bounds_and_serde_compat() {
        assert_eq!(ColorPreset::Native.label_zh(), "原生色域");
        assert_eq!(ColorPreset::Srgb.label_zh(), "sRGB 标准");
        assert_eq!(ColorPreset::Boosted.label_zh(), "鲜艳");
        assert_eq!(ColorPreset::Custom.label_zh(), "自定义");

        // Backward-compatible display-color.json deserialization + clamping to unified bounds.
        let dirty_json = r#"{"preset":"custom","vibrancy":99.0,"temperature_k":1200}"#;
        let dirty: DisplayColorSettings =
            serde_json::from_str(dirty_json).expect("deserialize DisplayColorSettings");
        let clean = dirty.sanitized();
        assert_eq!(clean.vibrancy, VIBRANCY_MAX);
        assert_eq!(clean.temperature_k, TEMPERATURE_MIN_K);

        let cool_json = r#"{"preset":"custom","vibrancy":-1.0,"temperature_k":15000}"#;
        let cool: DisplayColorSettings =
            serde_json::from_str(cool_json).expect("deserialize cool DisplayColorSettings");
        let clean_cool = cool.sanitized();
        assert_eq!(clean_cool.vibrancy, VIBRANCY_MIN);
        assert_eq!(clean_cool.temperature_k, TEMPERATURE_MAX_K);

        assert_eq!(clamp_vibrancy(f32::NAN), VIBRANCY_DEFAULT);
        assert_eq!(clamp_vibrancy(f32::INFINITY), VIBRANCY_DEFAULT);
        assert_eq!(clamp_temperature_k(9300), 9300);
        assert_eq!(clamp_temperature_k(2700), 2700);

        assert!(!HdrColorGuard::SDR.is_hdr_protected());
        assert!(HdrColorGuard::SDR.localized_notice().is_none());
        // Production's confirmed mapping notice selects these distinct guards.
        assert!(HdrColorGuard::HDR_ACTIVE.hdr_active);
        assert!(!HdrColorGuard::HDR_ACTIVE.auto_hdr_active);
        assert!(!HdrColorGuard::AUTO_HDR_ACTIVE.hdr_active);
        assert!(HdrColorGuard::AUTO_HDR_ACTIVE.auto_hdr_active);
        assert!(HdrColorGuard::HDR_ACTIVE.is_hdr_protected());
        assert!(HdrColorGuard::HDR_ACTIVE.localized_notice().is_some());
        assert!(HdrColorGuard::AUTO_HDR_ACTIVE.is_hdr_protected());
        assert!(HdrColorGuard::AUTO_HDR_ACTIVE.localized_notice().is_some());
    }

    #[test]
    fn apply_ctm_to_srgb_and_tier2_nan_guards() {
        let nan_ctm = [
            [f32::NAN, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        assert_eq!(apply_ctm_to_srgb(&nan_ctm, [120, 80, 40]), [120, 80, 40]);

        let inf_ctm = [
            [f32::INFINITY, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        assert_eq!(apply_ctm_to_srgb(&inf_ctm, [12, 34, 56]), [12, 34, 56]);

        // Non-finite params still produce finite CTM and valid Tier 2 plan.
        let dirty = DisplayColorParams {
            vibrancy: f32::INFINITY,
            temperature_k: 99_999,
            night_mode_enabled: true,
            night_mode_strength: f32::NAN,
            color_profile: ColorGamutProfile::Boosted,
            ..Default::default()
        };
        let ctm = compute_ctm_3x3(&dirty);
        assert!(ctm.iter().flatten().all(|v| v.is_finite()));
        assert!(matches!(
            evaluate_color_pipeline(&dirty, false, false),
            ColorPassPlan::Tier2ViewportOverlay { tint_rgba: [_, _, _, a], saturation_hint, .. }
                if a <= MAX_TIER2_TINT_ALPHA && saturation_hint.is_finite()
        ));
    }

    #[test]
    fn direct_scanout_bypasses_tier2_overlay_and_stays_noop() {
        let warm = DisplayColorParams {
            vibrancy: 1.2,
            temperature_k: 4500,
            night_mode_enabled: true,
            night_mode_strength: 0.7,
            color_profile: ColorGamutProfile::Boosted,
            ..Default::default()
        };
        let bypassed = evaluate_color_pipeline_for_scanout(&warm, false, false, true);
        assert_eq!(bypassed, ColorPassPlan::BypassedForDirectScanout);
        assert!(bypassed.is_noop());

        // HDR still takes precedence over direct scanout bypass.
        assert_eq!(
            evaluate_color_pipeline_for_scanout(&warm, true, false, true),
            ColorPassPlan::BypassedForHdr
        );
        // Neutral settings stay Identity (also no-op).
        let neutral = evaluate_color_pipeline_for_scanout(&DisplayColorParams::default(), false, false, true);
        assert_eq!(neutral, ColorPassPlan::Identity);
        assert!(neutral.is_noop());

        // Tier-1 hardware CTM takes precedence over Tier-2 direct-scanout bypass when supported.
        let tier1 = evaluate_color_pipeline_for_scanout(&warm, false, true, true);
        assert!(matches!(tier1, ColorPassPlan::Tier1DrmCtm { .. }));
        assert!(tier1.is_noop());
    }

    pub(super) static CTM_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn live_hdr_and_direct_scanout_state_round_trip() {
        let _guard = CTM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_live_output_hdr_active(true);
        assert!(live_output_hdr_active());
        set_live_output_hdr_active(false);
        assert!(!live_output_hdr_active());

        set_live_direct_scanout_active(true);
        assert!(live_direct_scanout_active());
        set_live_direct_scanout_active(false);
        assert!(!live_direct_scanout_active());

        set_live_compositor_supports_ctm(true);
        assert!(live_compositor_supports_ctm());
        set_live_compositor_supports_ctm(false);
        assert!(!live_compositor_supports_ctm());
    }

    #[test]
    fn honest_ctm_fallback_uses_tier2_unless_explicitly_enabled() {
        let _guard = CTM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let warm = DisplayColorParams {
            vibrancy: 1.15,
            temperature_k: 4500,
            night_mode_enabled: true,
            night_mode_strength: 0.6,
            color_profile: ColorGamutProfile::Native,
            ..Default::default()
        };

        set_live_compositor_supports_ctm(false);
        assert!(!live_compositor_supports_ctm());
        assert!(matches!(
            evaluate_color_pipeline_for_scanout(&warm, false, live_compositor_supports_ctm(), false),
            ColorPassPlan::Tier2ViewportOverlay { tint_rgba: [_, _, _, a], .. } if a > 0
        ));

        set_live_compositor_supports_ctm(true);
        assert!(live_compositor_supports_ctm());
        assert!(matches!(
            evaluate_color_pipeline_for_scanout(&warm, false, live_compositor_supports_ctm(), false),
            ColorPassPlan::Tier1DrmCtm { .. }
        ));
        set_live_compositor_supports_ctm(false);
    }

    #[test]
    fn colorblind_ctm_matrices_shift_output_and_respect_hdr_and_scanout_bypasses() {
        assert_eq!(colorblind_ctm_3x3(ColorblindFilterMode::None, 1.0), IDENTITY_CTM);
        assert_eq!(colorblind_ctm_3x3(ColorblindFilterMode::Deuteranopia, 0.0), IDENTITY_CTM);

        for mode in [
            ColorblindFilterMode::Protanopia,
            ColorblindFilterMode::Deuteranopia,
            ColorblindFilterMode::Tritanopia,
        ] {
            let params = DisplayColorParams::default().with_colorblind(mode, 1.0);
            assert!(!params.is_identity());
            let ctm = compute_ctm_3x3(&params);
            assert_ne!(ctm, IDENTITY_CTM);
            assert!(ctm.iter().flatten().all(|v| v.is_finite()));
            // Neutral white [255, 255, 255] stays balanced (row sums ~= 1.0).
            let white = apply_ctm_to_srgb(&ctm, [255, 255, 255]);
            assert!(white[0] >= 250 && white[1] >= 250 && white[2] >= 250);

            // Tier 1 emits hardware DRM CTM.
            assert!(matches!(
                evaluate_color_pipeline_for_scanout(&params, false, true, false),
                ColorPassPlan::Tier1DrmCtm { .. }
            ));
            // Tier 2 emits bounded non-zero viewport tint under Sway.
            assert!(matches!(
                evaluate_color_pipeline_for_scanout(&params, false, false, false),
                ColorPassPlan::Tier2ViewportOverlay { tint_rgba: [_, _, _, a], .. }
                    if a > 0 && a <= MAX_TIER2_TINT_ALPHA
            ));
            // HDR active strictly bypasses colorblind CTM/overlay.
            assert_eq!(
                evaluate_color_pipeline_for_scanout(&params, true, true, false),
                ColorPassPlan::BypassedForHdr
            );
            assert_eq!(
                evaluate_color_pipeline_for_scanout(&params, true, false, false),
                ColorPassPlan::BypassedForHdr
            );
            // Direct scanout without hardware CTM strictly bypasses Tier 2 overlay.
            assert_eq!(
                evaluate_color_pipeline_for_scanout(&params, false, false, true),
                ColorPassPlan::BypassedForDirectScanout
            );
        }
    }
}

#[cfg(test)]
mod w21_hdr_tests {
    use super::*;
    #[test]
    fn hdr_keeps_saved_sdr_grade_and_bypasses_both_output_tiers() {
        for guard in [HdrColorGuard::HDR_ACTIVE, HdrColorGuard::AUTO_HDR_ACTIVE] {
            let mut engine = DisplayColorEngine::default();
            engine.hdr_guard = guard;
            engine.settings.vibrancy = 1.6;
            engine.settings.temperature_k = 3400;
            let original = engine.settings;
            let params = engine.to_pass_params(true, 1.0);
            assert!(params.is_identity());
            for ctm in [false, true] {
                for direct in [false, true] {
                    assert!(matches!(evaluate_color_pipeline_for_scanout(&params, true, ctm, direct),
                                     ColorPassPlan::BypassedForHdr));
                }
            }
            assert_eq!(engine.settings, original);
            engine.hdr_guard = HdrColorGuard::SDR;
            assert!(!engine.to_pass_params(true, 1.0).is_identity());
        }
    }

    #[test]
    fn m29d_color_preset_return_avoids_double_grading_and_state_bleed() {
        let _guard = super::tests::CTM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_live_output_hdr_active(false);
        set_live_direct_scanout_active(false);
        set_live_compositor_supports_ctm(false);

        let mut engine = DisplayColorEngine::default();
        let baseline_night = engine.to_pass_params(true, 0.65);
        let baseline_night_ctm = compute_ctm_3x3(&baseline_night);
        let baseline_night_plan = evaluate_color_pipeline_for_scanout(&baseline_night, false, false, false);

        // User builds Custom preset, cycles through sRGB / Boosted / Native while
        // Night Mode and game/HDR states overlap, then returns to Custom and resets.
        engine.settings.set_vibrancy(1.65);
        engine.settings.set_temperature_k(4200);
        assert_eq!(engine.settings.preset, ColorPreset::Custom);
        let custom_saved = engine.settings;

        // sRGB + Night Mode: exact sRGB gamut + night WB once (no 0.85 double-scaling).
        engine.settings.apply_preset(ColorPreset::Srgb);
        let srgb_day = engine.to_pass_params(false, 0.0);
        assert_eq!(srgb_day.vibrancy, VIBRANCY_DEFAULT);
        assert_eq!(compute_ctm_3x3(&srgb_day), SRGB_CLAMP_CTM);
        assert!(evaluate_color_pipeline_for_scanout(&srgb_day, false, false, false).is_noop());
        let srgb_night = engine.to_pass_params(true, 0.65);
        assert_eq!(srgb_night.color_profile, ColorGamutProfile::Srgb);
        assert_eq!(srgb_night.vibrancy, VIBRANCY_DEFAULT);
        assert_eq!(srgb_night.temperature_k, TEMPERATURE_DEFAULT_K);

        // Boosted + Night Mode: exact 1.15 boost + night WB once (no 1.15 double-scaling).
        engine.settings.apply_preset(ColorPreset::Boosted);
        let boosted_day = engine.to_pass_params(false, 0.0);
        assert_eq!(boosted_day.vibrancy, VIBRANCY_DEFAULT);
        assert_eq!(compute_ctm_3x3(&boosted_day), saturation_matrix(BOOSTED_VIBRANCY));
        let boosted_night = engine.to_pass_params(true, 0.65);
        assert_eq!(boosted_night.color_profile, ColorGamutProfile::Boosted);
        assert_eq!(boosted_night.vibrancy, VIBRANCY_DEFAULT);
        assert_eq!(boosted_night.temperature_k, TEMPERATURE_DEFAULT_K);

        // Returning to Native restores exact identity when Night Mode is off,
        // and matches fresh Night Mode with zero bleed from Custom (1.65 / 4200K).
        engine.settings.apply_preset(ColorPreset::Native);
        let native_day = engine.to_pass_params(false, 0.0);
        assert!(native_day.is_identity());
        assert_eq!(compute_ctm_3x3(&native_day), IDENTITY_CTM);
        assert_eq!(evaluate_color_pipeline_for_scanout(&native_day, false, false, false), ColorPassPlan::Identity);
        let native_night = engine.to_pass_params(true, 0.65);
        assert_eq!(compute_ctm_3x3(&native_night), baseline_night_ctm);
        assert_eq!(
            evaluate_color_pipeline_for_scanout(&native_night, false, false, false),
            baseline_night_plan
        );

        // Returning to Custom after Native/HDR/direct-scanout restores exact Custom values.
        engine.hdr_guard = HdrColorGuard::HDR_ACTIVE;
        assert_eq!(engine.to_pass_params(true, 0.65), DisplayColorParams::default());
        engine.hdr_guard = HdrColorGuard::SDR;
        engine.settings.apply_preset(ColorPreset::Custom);
        assert_eq!(engine.settings, custom_saved);
        let custom_night = engine.to_pass_params(true, 0.65);
        assert_eq!(
            evaluate_color_pipeline_for_scanout(&custom_night, false, false, true),
            ColorPassPlan::BypassedForDirectScanout
        );

        // Repeated Tier-2 viewport paints in one pass never double-tint, and late
        // Tier-1 CTM activation vetoes the stale Tier-2 overlay before painting.
        let tier2_plan = evaluate_color_pipeline_for_scanout(&custom_night, false, false, false);
        let ctx = egui::Context::default();
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 720.0));
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                paint_tier2_color_pass_checked(ui.ctx(), &tier2_plan, |a| Some(a.min(MAX_TIER2_TINT_ALPHA)));
                paint_tier2_color_pass_checked(ui.ctx(), &tier2_plan, |a| Some(a.min(MAX_TIER2_TINT_ALPHA)));
            },
        );
        crate::test_textures::finish_frame(&ctx, &mut out);
        let fills = out.shapes.iter().filter(|s| {
            matches!(&s.shape, egui::Shape::Rect(r) if r.rect == screen && r.fill != Color32::TRANSPARENT)
        }).count();
        assert_eq!(fills, 1);

        set_live_compositor_supports_ctm(true);
        assert_eq!(live_tier2_alpha(60), None);
        let mut ctm_veto = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(2.0), ..Default::default() },
            |ui| paint_tier2_color_pass(ui.ctx(), &tier2_plan),
        );
        crate::test_textures::finish_frame(&ctx, &mut ctm_veto);
        assert!(ctm_veto.shapes.is_empty());
        set_live_compositor_supports_ctm(false);

        // Reset clears remembered custom state so re-entering Custom starts from Native defaults.
        engine.reset_to_default();
        engine.settings.apply_preset(ColorPreset::Custom);
        assert_eq!((engine.settings.vibrancy, engine.settings.temperature_k), (VIBRANCY_DEFAULT, TEMPERATURE_DEFAULT_K));
    }
}
