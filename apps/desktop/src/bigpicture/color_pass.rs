#![allow(dead_code)]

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

use egui::{Color32, CornerRadius, Id, LayerId, Order, Rect, Stroke, StrokeKind, Ui, pos2, vec2};
use serde::{Deserialize, Serialize};

/// Minimum allowed vibrancy multiplier (desaturated).
pub const VIBRANCY_MIN: f32 = 0.5;
/// Maximum allowed vibrancy multiplier (vivid).
pub const VIBRANCY_MAX: f32 = 1.5;
/// Neutral vibrancy multiplier (identity).
pub const VIBRANCY_DEFAULT: f32 = 1.0;

/// Minimum allowed color temperature in Kelvin (warm / Night Mode target).
pub const TEMPERATURE_MIN_K: u32 = 2700;
/// Maximum allowed color temperature in Kelvin (cool daylight).
pub const TEMPERATURE_MAX_K: u32 = 9300;
/// Neutral D65 white point in Kelvin (identity).
pub const TEMPERATURE_DEFAULT_K: u32 = 6500;

/// Minimum allowed Night Mode strength.
pub const NIGHT_MODE_STRENGTH_MIN: f32 = 0.0;
/// Maximum allowed Night Mode strength.
pub const NIGHT_MODE_STRENGTH_MAX: f32 = 1.0;

/// Total minutes in a 24-hour day.
pub const MINUTES_PER_DAY: u16 = 24 * 60;
/// Default Night Mode schedule start (`22:00`, minute 1320).
pub const DEFAULT_NIGHT_MODE_START_MIN: u16 = 22 * 60;
/// Default Night Mode schedule end (`07:00`, minute 420).
pub const DEFAULT_NIGHT_MODE_END_MIN: u16 = 7 * 60;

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

/// User-facing SDR display color grading and Night Mode parameters.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayColorParams {
    /// Chroma/saturation multiplier, clamped to `0.5..=1.5` (default `1.0`).
    pub vibrancy: f32,
    /// White-point color temperature in Kelvin, clamped to `2700..=9300` (default `6500`).
    pub temperature_k: u32,
    /// Whether Night Mode warm blue-light reduction is enabled.
    pub night_mode_enabled: bool,
    /// Night Mode warmth blend strength, clamped to `0.0..=1.0` (default `0.0`).
    pub night_mode_strength: f32,
    /// Target display color gamut profile (default `Native`).
    pub color_profile: ColorGamutProfile,
}

impl Default for DisplayColorParams {
    fn default() -> Self {
        Self {
            vibrancy: VIBRANCY_DEFAULT,
            temperature_k: TEMPERATURE_DEFAULT_K,
            night_mode_enabled: false,
            night_mode_strength: NIGHT_MODE_STRENGTH_MIN,
            color_profile: ColorGamutProfile::Native,
        }
    }
}

impl DisplayColorParams {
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
        Self {
            vibrancy,
            temperature_k,
            night_mode_enabled: self.night_mode_enabled,
            night_mode_strength,
            color_profile: self.color_profile,
        }
    }

    /// Returns `true` when sanitized parameters represent a no-op identity transform.
    pub fn is_identity(&self) -> bool {
        let p = self.sanitized();
        p.color_profile == ColorGamutProfile::Native
            && (p.vibrancy - VIBRANCY_DEFAULT).abs() <= 1e-4
            && p.temperature_k == TEMPERATURE_DEFAULT_K
            && (!p.night_mode_enabled || p.night_mode_strength <= 1e-4)
    }
}

/// Resolved execution plan for the 2-Tier SDR color pipeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ColorPassPlan {
    /// Parameters are at neutral defaults; no CTM or viewport pass needed.
    Identity,
    /// HDR or Auto-HDR is active; SDR CTM and Tier 2 overlay are strictly bypassed.
    BypassedForHdr,
    /// Tier 1: Hardware 3x3 CTM encoded as 9 row-major Linux DRM s31.32 `u64` values.
    Tier1DrmCtm {
        matrix_s31_32: [u64; 9],
    },
    /// Tier 2: Non-interactable egui foreground viewport tint fallback under Sway.
    Tier2ViewportOverlay {
        /// Unmultiplied `[R, G, B, A]` tint color (`A <= MAX_TIER2_TINT_ALPHA`).
        tint_rgba: [u8; 4],
        /// Effective saturation hint combining `vibrancy` and `color_profile`.
        saturation_hint: f32,
    },
}

/// Daily Night Mode schedule using half-open `[start_minute, end_minute)`
/// minute-of-day boundaries (`0..1440`), supporting midnight-wrap windows
/// such as the default `22:00–07:00`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct NightModeSchedule {
    /// Inclusive start minute of day (`0..1440`, default `1320` = 22:00).
    pub start_minute: u16,
    /// Exclusive end minute of day (`0..1440`, default `420` = 07:00).
    pub end_minute: u16,
}

impl Default for NightModeSchedule {
    fn default() -> Self {
        Self {
            start_minute: DEFAULT_NIGHT_MODE_START_MIN,
            end_minute: DEFAULT_NIGHT_MODE_END_MIN,
        }
    }
}

impl NightModeSchedule {
    /// Construct a schedule normalized into `0..1440`.
    pub const fn new(start_minute: u16, end_minute: u16) -> Self {
        Self {
            start_minute: start_minute % MINUTES_PER_DAY,
            end_minute: end_minute % MINUTES_PER_DAY,
        }
    }

    /// Construct a schedule from 24-hour `(hour, minute)` pairs, returning `None`
    /// if any hour is `>= 24` or any minute is `>= 60`.
    pub const fn from_hm(start_hour: u8, start_min: u8, end_hour: u8, end_min: u8) -> Option<Self> {
        if start_hour >= 24 || start_min >= 60 || end_hour >= 24 || end_min >= 60 {
            return None;
        }
        Some(Self {
            start_minute: (start_hour as u16) * 60 + (start_min as u16),
            end_minute: (end_hour as u16) * 60 + (end_min as u16),
        })
    }

    /// Return a copy with both endpoints normalized modulo `MINUTES_PER_DAY`.
    pub const fn sanitized(self) -> Self {
        Self::new(self.start_minute, self.end_minute)
    }

    /// Returns `true` when the normalized window wraps across midnight (`start > end`).
    pub const fn is_midnight_wrap(&self) -> bool {
        let s = self.start_minute % MINUTES_PER_DAY;
        let e = self.end_minute % MINUTES_PER_DAY;
        s > e
    }

    /// Returns `true` if `minute_of_day` (normalized modulo 1440) falls inside
    /// the half-open schedule window `[start_minute, end_minute)`.
    ///
    /// - When `start == end`, the window is empty and returns `false`.
    /// - When `start < end` (same-day), active iff `start <= m < end`.
    /// - When `start > end` (midnight-wrap, e.g. 22:00–07:00), active iff `m >= start || m < end`.
    pub const fn is_active_at(&self, minute_of_day: u16) -> bool {
        let m = minute_of_day % MINUTES_PER_DAY;
        let start = self.start_minute % MINUTES_PER_DAY;
        let end = self.end_minute % MINUTES_PER_DAY;
        if start == end {
            false
        } else if start < end {
            m >= start && m < end
        } else {
            m >= start || m < end
        }
    }

    /// Returns `true` if `(hour, minute)` is a valid 24-hour clock time inside this schedule.
    pub const fn is_active_at_hm(&self, hour: u8, minute: u8) -> bool {
        if hour >= 24 || minute >= 60 {
            return false;
        }
        self.is_active_at((hour as u16) * 60 + (minute as u16))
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

/// Computes the 3x3 row-major SDR Color Transformation Matrix (CTM).
///
/// Guaranteed to return strict `IDENTITY_CTM` when `params` are at default
/// (`ColorGamutProfile::Native`, `vibrancy = 1.0`, `temperature_k = 6500`,
/// `night_mode_enabled = false`).
pub fn compute_ctm_3x3(params: &DisplayColorParams) -> [[f32; 3]; 3] {
    let p = params.sanitized();
    if p.is_identity() {
        return IDENTITY_CTM;
    }

    let profile_m = match p.color_profile {
        ColorGamutProfile::Native => IDENTITY_CTM,
        ColorGamutProfile::Srgb => SRGB_CLAMP_CTM,
        ColorGamutProfile::Boosted => saturation_matrix(1.15),
    };

    let sat_m = saturation_matrix(p.vibrancy);
    let gains = white_balance_gains(effective_temperature_k(&p));
    let wb_m = [
        [gains[0], 0.0, 0.0],
        [0.0, gains[1], 0.0],
        [0.0, 0.0, gains[2]],
    ];

    mat3_mul(wb_m, mat3_mul(sat_m, profile_m))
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
pub fn evaluate_color_pipeline(
    params: &DisplayColorParams,
    hdr_or_auto_hdr_active: bool,
    compositor_supports_ctm: bool,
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

    let profile_sat = match p.color_profile {
        ColorGamutProfile::Native => 1.0,
        ColorGamutProfile::Srgb => 0.85,
        ColorGamutProfile::Boosted => 1.15,
    };
    let saturation_hint = (p.vibrancy * profile_sat).clamp(0.4, 1.75);

    let eff_k = effective_temperature_k(&p);
    let neutral_k = TEMPERATURE_DEFAULT_K as f32;
    let tint_rgba = if eff_k < neutral_k {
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

    ColorPassPlan::Tier2ViewportOverlay {
        tint_rgba,
        saturation_hint,
    }
}

/// Evaluates the 2-Tier SDR display color pipeline with an optional [`NightModeSchedule`]
/// evaluated at `minute_of_day` (`0..1440`, normalized modulo 1440).
///
/// Enforces the mandatory HDR guard first: when `hdr_or_auto_hdr_active` is `true`,
/// returns `ColorPassPlan::BypassedForHdr` regardless of schedule or compositor state.
pub fn evaluate_color_pipeline_scheduled(
    params: &DisplayColorParams,
    schedule: Option<&NightModeSchedule>,
    minute_of_day: u16,
    hdr_or_auto_hdr_active: bool,
    compositor_supports_ctm: bool,
) -> ColorPassPlan {
    if hdr_or_auto_hdr_active {
        return ColorPassPlan::BypassedForHdr;
    }
    let mut effective = params.sanitized();
    if let Some(sched) = schedule {
        if effective.night_mode_enabled && !sched.is_active_at(minute_of_day) {
            effective.night_mode_enabled = false;
            effective.night_mode_strength = NIGHT_MODE_STRENGTH_MIN;
        }
    }
    evaluate_color_pipeline(&effective, false, compositor_supports_ctm)
}

fn rect_is_finite(r: Rect) -> bool {
    r.min.x.is_finite() && r.min.y.is_finite() && r.max.x.is_finite() && r.max.y.is_finite()
}

/// Paints the Tier 2 universal live viewport color tint on a strictly
/// click-through `Order::Foreground` layer (`ctx.layer_painter`, zero pointer
/// hit-testing or focus capture).
///
/// Does nothing for `Identity`, `BypassedForHdr`, `Tier1DrmCtm`, or zero alpha.
pub fn paint_tier2_color_pass(ctx: &egui::Context, plan: &ColorPassPlan) {
    let ColorPassPlan::Tier2ViewportOverlay { tint_rgba: [r, g, b, a], .. } = *plan else {
        return;
    };
    let safe_alpha = a.min(MAX_TIER2_TINT_ALPHA);
    if safe_alpha == 0 {
        return;
    }

    let screen = ctx.content_rect();
    if !rect_is_finite(screen) || screen.width() <= 0.0 || screen.height() <= 0.0 {
        return;
    }

    let layer_id = LayerId::new(
        Order::Foreground,
        Id::unique(("bp-tier2-color-pass", ctx.viewport_id())),
    );
    let painter = ctx.layer_painter(layer_id);
    painter.rect_filled(
        screen,
        0.0,
        Color32::from_rgba_unmultiplied(r, g, b, safe_alpha),
    );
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
    fn hdr_bypass_invariant_blocks_both_tiers() {
        let aggressive = DisplayColorParams {
            vibrancy: 1.5,
            temperature_k: 2700,
            night_mode_enabled: true,
            night_mode_strength: 1.0,
            color_profile: ColorGamutProfile::Boosted,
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
            saturation_hint: 1.0,
        };
        let ctx = egui::Context::default();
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
        output.textures_delta.clear();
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
            output.textures_delta.clear();
            assert!(output.shapes.is_empty(), "plan {plan:?} should emit zero shapes");
        }
    }

    #[test]
    fn paint_color_preview_swatches_emits_six_swatches() {
        let ctx = egui::Context::default();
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
        output.textures_delta.clear();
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
        };
        let clean = dirty.sanitized();
        assert_eq!(clean.vibrancy, VIBRANCY_DEFAULT);
        assert_eq!(clean.temperature_k, TEMPERATURE_MIN_K);
        assert_eq!(clean.night_mode_strength, NIGHT_MODE_STRENGTH_MAX);
        assert_eq!(clean.color_profile, ColorGamutProfile::Srgb);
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
            },
            DisplayColorParams {
                vibrancy: 0.75,
                temperature_k: 8500,
                night_mode_enabled: false,
                night_mode_strength: 0.2,
                color_profile: ColorGamutProfile::Boosted,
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
    fn night_mode_schedule_midnight_wrap_22_00_to_07_00_boundaries() {
        let sched = NightModeSchedule::default();
        assert_eq!(sched.start_minute, 22 * 60);
        assert_eq!(sched.end_minute, 7 * 60);
        assert!(sched.is_midnight_wrap());

        // Exact boundary accuracy around 22:00 and 07:00 (half-open [22:00, 07:00)).
        assert!(!sched.is_active_at_hm(21, 59));
        assert!(sched.is_active_at_hm(22, 0));
        assert!(sched.is_active_at_hm(22, 1));
        assert!(sched.is_active_at_hm(23, 59));
        assert!(sched.is_active_at_hm(0, 0));
        assert!(sched.is_active_at(MINUTES_PER_DAY)); // 1440 wraps to 00:00
        assert!(sched.is_active_at_hm(6, 59));
        assert!(!sched.is_active_at_hm(7, 0));
        assert!(!sched.is_active_at_hm(7, 1));
        assert!(!sched.is_active_at_hm(12, 0));

        // Invalid 24-hour times never activate.
        assert!(!sched.is_active_at_hm(24, 0));
        assert!(!sched.is_active_at_hm(22, 60));
        assert!(NightModeSchedule::from_hm(24, 0, 7, 0).is_none());
        assert!(NightModeSchedule::from_hm(22, 0, 7, 60).is_none());

        // Same-day schedule [09:00, 17:00).
        let daytime = NightModeSchedule::from_hm(9, 0, 17, 0).expect("valid daytime schedule");
        assert!(!daytime.is_midnight_wrap());
        assert!(!daytime.is_active_at_hm(8, 59));
        assert!(daytime.is_active_at_hm(9, 0));
        assert!(daytime.is_active_at_hm(16, 59));
        assert!(!daytime.is_active_at_hm(17, 0));

        // Equal endpoints represent an empty (inactive) schedule.
        let empty = NightModeSchedule::new(22 * 60, 22 * 60);
        assert!(!empty.is_midnight_wrap());
        assert!(!empty.is_active_at_hm(22, 0));
        assert!(!empty.is_active_at_hm(0, 0));
    }

    #[test]
    fn scheduled_color_pipeline_respects_midnight_wrap_and_hdr_bypass() {
        let sched = NightModeSchedule::default();
        let params = DisplayColorParams {
            night_mode_enabled: true,
            night_mode_strength: 0.8,
            ..Default::default()
        };

        // At 21:59 (outside window) -> Identity.
        assert_eq!(
            evaluate_color_pipeline_scheduled(&params, Some(&sched), 21 * 60 + 59, false, false),
            ColorPassPlan::Identity
        );
        // At 22:00 (inclusive start) -> Tier 2 warm tint.
        assert!(matches!(
            evaluate_color_pipeline_scheduled(&params, Some(&sched), 22 * 60, false, false),
            ColorPassPlan::Tier2ViewportOverlay { tint_rgba: [_, _, _, a], .. } if a > 0 && a <= MAX_TIER2_TINT_ALPHA
        ));
        // At 00:00 (midnight) -> Tier 2 warm tint.
        assert!(matches!(
            evaluate_color_pipeline_scheduled(&params, Some(&sched), 0, false, false),
            ColorPassPlan::Tier2ViewportOverlay { tint_rgba: [_, _, _, a], .. } if a > 0 && a <= MAX_TIER2_TINT_ALPHA
        ));
        // At 06:59 -> Tier 2 warm tint.
        assert!(matches!(
            evaluate_color_pipeline_scheduled(&params, Some(&sched), 6 * 60 + 59, false, false),
            ColorPassPlan::Tier2ViewportOverlay { tint_rgba: [_, _, _, a], .. } if a > 0 && a <= MAX_TIER2_TINT_ALPHA
        ));
        // At 07:00 (exclusive end) -> Identity.
        assert_eq!(
            evaluate_color_pipeline_scheduled(&params, Some(&sched), 7 * 60, false, false),
            ColorPassPlan::Identity
        );
        // Auto-HDR active strictly bypasses even inside Night Mode window.
        assert_eq!(
            evaluate_color_pipeline_scheduled(&params, Some(&sched), 23 * 60, true, false),
            ColorPassPlan::BypassedForHdr
        );
        assert_eq!(
            evaluate_color_pipeline_scheduled(&params, Some(&sched), 23 * 60, true, true),
            ColorPassPlan::BypassedForHdr
        );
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
        };
        let ctm = compute_ctm_3x3(&dirty);
        assert!(ctm.iter().flatten().all(|v| v.is_finite()));
        assert!(matches!(
            evaluate_color_pipeline(&dirty, false, false),
            ColorPassPlan::Tier2ViewportOverlay { tint_rgba: [_, _, _, a], saturation_hint }
                if a <= MAX_TIER2_TINT_ALPHA && saturation_hint.is_finite()
        ));
    }
}
