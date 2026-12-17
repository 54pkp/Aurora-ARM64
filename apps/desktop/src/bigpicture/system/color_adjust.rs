//! Steam Deck Game Mode "Adjust Display Colors" (`调整显示颜色`) engine.
//!
//! Computes an exact 3×3 row-major linear-RGB color transformation matrix (CTM)
//! combining Rec.709 luma-preserving vibrancy/saturation (`0.5..=2.0`) and
//! white-point color temperature gain (`3500..=9000 K`, normalized at D65 / `6500 K`),
//! encodes it into Linux DRM KMS S31.32 sign-magnitude fixed-point format, and
//! enforces an [`HdrColorGuard`] so active HDR / Auto-HDR pipelines never have
//! their hardware LUTs silently overwritten.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};

/// Localized title for the display color adjustment panel (Simplified Chinese).
pub(crate) const TITLE_ZH: &str = "调整显示颜色";
/// Localized title for the display color adjustment panel (English).
pub(crate) const TITLE_EN: &str = "Adjust Display Colors";

/// Minimum continuous display vibrancy / saturation multiplier.
pub(crate) const MIN_VIBRANCY: f32 = 0.5;
/// Default neutral vibrancy / saturation multiplier (identity).
pub(crate) const DEFAULT_VIBRANCY: f32 = 1.0;
/// Maximum continuous display vibrancy / saturation multiplier.
pub(crate) const MAX_VIBRANCY: f32 = 2.0;

/// Minimum display color temperature in Kelvin (warmest).
pub(crate) const MIN_TEMPERATURE_K: u32 = 3500;
/// Default D65 neutral white-point color temperature in Kelvin.
pub(crate) const DEFAULT_TEMPERATURE_K: u32 = 6500;
/// Maximum display color temperature in Kelvin (coolest).
pub(crate) const MAX_TEMPERATURE_K: u32 = 9000;

/// Rec.709 linear-RGB luma weights (sum = 1.0 exactly).
const REC709_LUMA_R: f64 = 0.2126;
const REC709_LUMA_G: f64 = 0.7152;
const REC709_LUMA_B: f64 = 0.0722;

/// Defensive clamp bound for each CTM entry (well within DRM S31.32 range).
const CTM_ENTRY_LIMIT: f64 = 4.0;

/// Steam Deck Game Mode display color presets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ColorPreset {
    /// Native panel gamut (neutral identity pass-through).
    #[default]
    Native,
    /// Calibrated sRGB target (slightly restrained saturation on wide-gamut panels).
    Srgb,
    /// Vivid / boosted saturation preset.
    Boosted,
    /// User-defined vibrancy and color temperature sliders.
    Custom,
}

impl ColorPreset {
    /// All presets in Game Mode UI order.
    pub(crate) const ALL: [Self; 4] = [Self::Native, Self::Srgb, Self::Boosted, Self::Custom];

    /// Simplified Chinese display name.
    pub(crate) const fn label_zh(self) -> &'static str {
        match self {
            Self::Native => "原生色域",
            Self::Srgb => "sRGB 标准",
            Self::Boosted => "鲜艳",
            Self::Custom => "自定义",
        }
    }

    /// English display name.
    pub(crate) const fn label_en(self) -> &'static str {
        match self {
            Self::Native => "Native",
            Self::Srgb => "sRGB",
            Self::Boosted => "Boosted",
            Self::Custom => "Custom",
        }
    }

    /// Default `(vibrancy, temperature_k)` pair for built-in presets, or `None` for `Custom`.
    pub(crate) const fn default_params(self) -> Option<(f32, u32)> {
        match self {
            Self::Native => Some((DEFAULT_VIBRANCY, DEFAULT_TEMPERATURE_K)),
            Self::Srgb => Some((0.85, DEFAULT_TEMPERATURE_K)),
            Self::Boosted => Some((1.25, DEFAULT_TEMPERATURE_K)),
            Self::Custom => None,
        }
    }
}

/// 3×3 row-major linear RGB color transformation matrix (CTM).
///
/// ```text
/// | R_out |   | m[0] m[1] m[2] |   | R_in |
/// | G_out | = | m[3] m[4] m[5] | × | G_in |
/// | B_out |   | m[6] m[7] m[8] |   | B_in |
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ColorMatrix3x3 {
    pub(crate) m: [f64; 9],
}

impl ColorMatrix3x3 {
    /// Exact 3×3 identity matrix.
    pub(crate) const IDENTITY: Self = Self {
        m: [
            1.0, 0.0, 0.0,
            0.0, 1.0, 0.0,
            0.0, 0.0, 1.0,
        ],
    };

    /// Return the underlying 9-element row-major array.
    pub(crate) const fn as_array(&self) -> [f64; 9] {
        self.m
    }

    /// Check whether every entry matches the identity matrix within `eps`.
    pub(crate) fn is_identity(&self, eps: f64) -> bool {
        if !eps.is_finite() || eps < 0.0 {
            return false;
        }
        self.m
            .iter()
            .zip(Self::IDENTITY.m.iter())
            .all(|(a, b)| a.is_finite() && (a - b).abs() <= eps)
    }

    /// Return a sanitized copy with non-finite entries replaced by identity entries
    /// and finite entries clamped within `[-CTM_ENTRY_LIMIT, CTM_ENTRY_LIMIT]`.
    pub(crate) fn sanitized(&self) -> Self {
        let mut out = [0.0_f64; 9];
        for (i, &val) in self.m.iter().enumerate() {
            out[i] = if val.is_finite() {
                val.clamp(-CTM_ENTRY_LIMIT, CTM_ENTRY_LIMIT)
            } else {
                Self::IDENTITY.m[i]
            };
        }
        Self { m: out }
    }

    /// Apply this linear-RGB matrix to a linear RGB triplet.
    /// Non-finite inputs or matrix entries are sanitized so the output is always finite.
    pub(crate) fn apply_linear_rgb(&self, rgb: [f64; 3]) -> [f64; 3] {
        let r = if rgb[0].is_finite() { rgb[0] } else { 0.0 };
        let g = if rgb[1].is_finite() { rgb[1] } else { 0.0 };
        let b = if rgb[2].is_finite() { rgb[2] } else { 0.0 };
        let m = self.sanitized().m;
        let out = [
            m[0] * r + m[1] * g + m[2] * b,
            m[3] * r + m[4] * g + m[5] * b,
            m[6] * r + m[7] * g + m[8] * b,
        ];
        [
            if out[0].is_finite() { out[0] } else { 0.0 },
            if out[1].is_finite() { out[1] } else { 0.0 },
            if out[2].is_finite() { out[2] } else { 0.0 },
        ]
    }

    /// Encode this matrix into Linux DRM KMS `drm_color_ctm` S31.32 format.
    pub(crate) fn to_drm_s31_32(&self) -> [u64; 9] {
        ctm_to_drm_s31_32(&self.m)
    }
}

impl Default for ColorMatrix3x3 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Persistent Steam Game Mode display color adjustment settings.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct DisplayColorSettings {
    pub(crate) preset: ColorPreset,
    /// Continuous vibrancy / saturation multiplier (`0.5..=2.0`, default `1.0`).
    pub(crate) vibrancy: f32,
    /// White-point color temperature in Kelvin (`3500..=9000`, default `6500`).
    pub(crate) temperature_k: u32,
}

impl Default for DisplayColorSettings {
    fn default() -> Self {
        Self {
            preset: ColorPreset::Native,
            vibrancy: DEFAULT_VIBRANCY,
            temperature_k: DEFAULT_TEMPERATURE_K,
        }
    }
}

impl DisplayColorSettings {
    /// Clamp vibrancy and temperature into valid bounds (recovering from NaN/Inf).
    pub(crate) fn sanitized(self) -> Self {
        let vibrancy = clamp_vibrancy(self.vibrancy);
        let temperature_k = clamp_temperature_k(self.temperature_k);
        Self {
            preset: self.preset,
            vibrancy,
            temperature_k,
        }
    }

    /// Select a preset, updating vibrancy and temperature for built-in presets.
    pub(crate) fn apply_preset(&mut self, preset: ColorPreset) {
        self.preset = preset;
        if let Some((vib, temp)) = preset.default_params() {
            self.vibrancy = vib;
            self.temperature_k = temp;
        } else {
            self.vibrancy = clamp_vibrancy(self.vibrancy);
            self.temperature_k = clamp_temperature_k(self.temperature_k);
        }
    }

    /// Set continuous vibrancy (`0.5..=2.0`) and switch to [`ColorPreset::Custom`].
    pub(crate) fn set_vibrancy(&mut self, vibrancy: f32) {
        self.vibrancy = clamp_vibrancy(vibrancy);
        self.preset = ColorPreset::Custom;
    }

    /// Set continuous color temperature (`3500..=9000 K`) and switch to [`ColorPreset::Custom`].
    pub(crate) fn set_temperature_k(&mut self, temperature_k: u32) {
        self.temperature_k = clamp_temperature_k(temperature_k);
        self.preset = ColorPreset::Custom;
    }

    /// Reset all adjustments to default (`Native`, `1.0`, `6500 K`), restoring the exact identity CTM.
    pub(crate) fn reset_to_default(&mut self) {
        *self = Self::default();
    }

    /// Compute the exact 3×3 row-major linear-RGB CTM for these settings.
    pub(crate) fn compute_ctm(&self) -> ColorMatrix3x3 {
        let s = self.sanitized();
        compute_display_ctm(f64::from(s.vibrancy), s.temperature_k)
    }
}

/// Strict Auto-HDR / HDR preservation guard.
///
/// When HDR or Auto-HDR is active on the output, software CTM adjustments must
/// never silently overwrite hardware HDR LUTs or tone-mapping pipelines. The
/// guard forces an exact identity matrix, disables hardware LUT writes, and
/// surfaces a localized notice for the Game Mode UI.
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

    /// Localized notice shown when HDR protection pauses color adjustment.
    pub(crate) const fn localized_notice(&self) -> Option<(&'static str, &'static str)> {
        if self.hdr_active {
            Some((
                "HDR 已启用，为保护硬件 HDR LUT 已自动暂停显示颜色调整（已回退为单位矩阵）。",
                "HDR is active; display color adjustment is paused to preserve hardware HDR LUTs (using identity matrix).",
            ))
        } else if self.auto_hdr_active {
            Some((
                "Auto-HDR 已启用，为保护硬件 HDR LUT 已自动暂停显示颜色调整（已回退为单位矩阵）。",
                "Auto-HDR is active; display color adjustment is paused to preserve hardware HDR LUTs (using identity matrix).",
            ))
        } else {
            None
        }
    }

    /// Evaluate `settings` under this HDR guard, producing the safe CTM, DRM encoding,
    /// hardware write permission, and optional localized notice.
    pub(crate) fn evaluate(&self, settings: &DisplayColorSettings) -> ColorAdjustOutput {
        if let Some((notice_zh, notice_en)) = self.localized_notice() {
            let matrix = ColorMatrix3x3::IDENTITY;
            return ColorAdjustOutput {
                matrix,
                drm_ctm: matrix.to_drm_s31_32(),
                bypassed_for_hdr: true,
                allow_hardware_lut_write: false,
                notice_zh: Some(notice_zh),
                notice_en: Some(notice_en),
            };
        }

        let matrix = settings.compute_ctm();
        ColorAdjustOutput {
            matrix,
            drm_ctm: matrix.to_drm_s31_32(),
            bypassed_for_hdr: false,
            allow_hardware_lut_write: true,
            notice_zh: None,
            notice_en: None,
        }
    }
}

/// Evaluated output ready to submit to a DRM/compositor backend or preview in UI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ColorAdjustOutput {
    /// 3×3 row-major linear-RGB color transformation matrix.
    pub(crate) matrix: ColorMatrix3x3,
    /// Linux DRM KMS `drm_color_ctm` S31.32 sign-magnitude fixed-point representation.
    pub(crate) drm_ctm: [u64; 9],
    /// True if HDR/Auto-HDR protection forced an identity pass-through.
    pub(crate) bypassed_for_hdr: bool,
    /// False whenever HDR/Auto-HDR is active so callers never overwrite hardware HDR LUTs.
    pub(crate) allow_hardware_lut_write: bool,
    /// Simplified Chinese notice explaining why color adjustment was paused.
    pub(crate) notice_zh: Option<&'static str>,
    /// English notice explaining why color adjustment was paused.
    pub(crate) notice_en: Option<&'static str>,
}

/// Stateful controller pairing [`DisplayColorSettings`] with [`HdrColorGuard`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct DisplayColorEngine {
    pub(crate) settings: DisplayColorSettings,
    pub(crate) hdr_guard: HdrColorGuard,
}

impl DisplayColorEngine {
    /// Evaluate the current settings through the HDR guard.
    pub(crate) fn evaluate(&self) -> ColorAdjustOutput {
        self.hdr_guard.evaluate(&self.settings)
    }

    /// Reset color settings to default (`Native`, `1.0`, `6500 K`), restoring exact identity CTM.
    pub(crate) fn reset_to_default(&mut self) {
        self.settings.reset_to_default();
    }
}

/// Clamp vibrancy to `0.5..=2.0`, treating non-finite values as `DEFAULT_VIBRANCY`.
pub(crate) fn clamp_vibrancy(vibrancy: f32) -> f32 {
    if !vibrancy.is_finite() {
        return DEFAULT_VIBRANCY;
    }
    vibrancy.clamp(MIN_VIBRANCY, MAX_VIBRANCY)
}

/// Clamp color temperature in Kelvin to `3500..=9000 K`.
pub(crate) fn clamp_temperature_k(temperature_k: u32) -> u32 {
    temperature_k.clamp(MIN_TEMPERATURE_K, MAX_TEMPERATURE_K)
}

/// Compute normalized linear-RGB white-point gains `[r, g, b]` for a color temperature
/// in `3500..=9000 K`, referenced to D65 (`6500 K`) so that:
/// - `6500 K` produces exact `[1.0, 1.0, 1.0]`,
/// - `max(r, g, b) == 1.0` (peak-normalized to avoid linear white clipping),
/// - `< 6500 K` warms the white point (`r == 1.0 > g > b`),
/// - `> 6500 K` cools the white point (`b == 1.0 > g > r`).
pub(crate) fn temperature_white_point_gain(temperature_k: u32) -> [f64; 3] {
    let clamped = clamp_temperature_k(temperature_k);
    if clamped == DEFAULT_TEMPERATURE_K {
        return [1.0, 1.0, 1.0];
    }

    let raw = kelvin_to_linear_rgb(f64::from(clamped));
    let ref_d65 = kelvin_to_linear_rgb(f64::from(DEFAULT_TEMPERATURE_K));

    let ratio = [
        raw[0] / ref_d65[0],
        raw[1] / ref_d65[1],
        raw[2] / ref_d65[2],
    ];
    let peak = ratio[0].max(ratio[1]).max(ratio[2]);
    if !peak.is_finite() || peak <= 0.0 {
        return [1.0, 1.0, 1.0];
    }
    [
        (ratio[0] / peak).clamp(0.0, 1.0),
        (ratio[1] / peak).clamp(0.0, 1.0),
        (ratio[2] / peak).clamp(0.0, 1.0),
    ]
}

/// Approximate blackbody white-point RGB in linear light from Kelvin (`3500..=9000 K`).
fn kelvin_to_linear_rgb(kelvin: f64) -> [f64; 3] {
    let t = kelvin / 100.0;

    let (r_srgb, g_srgb, b_srgb) = if t <= 66.0 {
        let r = 255.0;
        let g = (99.470_802_586_1 * t.ln() - 161.119_568_166_1).clamp(0.0, 255.0);
        let b = if t <= 19.0 {
            0.0
        } else {
            (138.517_731_223_1 * (t - 10.0).ln() - 305.044_792_730_7).clamp(0.0, 255.0)
        };
        (r / 255.0, g / 255.0, b / 255.0)
    } else {
        let r = (329.698_727_446 * (t - 60.0).powf(-0.133_204_759_2)).clamp(0.0, 255.0);
        let g = (288.122_169_528_3 * (t - 60.0).powf(-0.075_514_849_2)).clamp(0.0, 255.0);
        let b = 255.0;
        (r / 255.0, g / 255.0, b / 255.0)
    };

    [
        srgb_to_linear(r_srgb),
        srgb_to_linear(g_srgb),
        srgb_to_linear(b_srgb),
    ]
}

/// IEC 61966-2-1 sRGB EOTF (sRGB transfer value in `0.0..=1.0` to linear light).
fn srgb_to_linear(c: f64) -> f64 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Compute the combined 3×3 row-major linear-RGB CTM for vibrancy (`0.5..=2.0`)
/// and color temperature (`3500..=9000 K`).
///
/// The matrix is `diag(gain_r, gain_g, gain_b) × S(vibrancy)`, where `S` is the
/// Rec.709 luma-preserving saturation matrix. At `vibrancy == 1.0` and
/// `temperature_k == 6500`, this returns the exact identity matrix.
pub(crate) fn compute_display_ctm(vibrancy: f64, temperature_k: u32) -> ColorMatrix3x3 {
    let s = if vibrancy.is_finite() {
        vibrancy.clamp(f64::from(MIN_VIBRANCY), f64::from(MAX_VIBRANCY))
    } else {
        f64::from(DEFAULT_VIBRANCY)
    };
    let temp = clamp_temperature_k(temperature_k);

    if (s - 1.0).abs() == 0.0 && temp == DEFAULT_TEMPERATURE_K {
        return ColorMatrix3x3::IDENTITY;
    }

    let inv = 1.0 - s;
    let sr = inv * REC709_LUMA_R;
    let sg = inv * REC709_LUMA_G;
    let sb = inv * REC709_LUMA_B;

    let [gr, gg, gb] = temperature_white_point_gain(temp);

    let raw = [
        gr * (sr + s), gr * sg,       gr * sb,
        gg * sr,       gg * (sg + s), gg * sb,
        gb * sr,       gb * sg,       gb * (sb + s),
    ];

    let mut clamped = [0.0_f64; 9];
    for (dst, val) in clamped.iter_mut().zip(raw.iter()) {
        *dst = if val.is_finite() {
            val.clamp(-CTM_ENTRY_LIMIT, CTM_ENTRY_LIMIT)
        } else {
            0.0
        };
    }

    ColorMatrix3x3 { m: clamped }
}

/// Encode a single floating-point CTM coefficient into Linux DRM KMS S31.32
/// sign-magnitude fixed-point format (`u64`).
///
/// Bit 63 is the sign bit (`1` = negative, `0` = non-negative); bits 62..0 hold
/// the unsigned 31.32 magnitude `round(|value| × 2^32)`. Non-finite values and
/// zero (including `-0.0`) encode as `0`.
pub(crate) fn f64_to_drm_s31_32(value: f64) -> u64 {
    if !value.is_finite() || value == 0.0 {
        return 0;
    }
    const SIGN_BIT: u64 = 1u64 << 63;
    const MAX_MAGNITUDE: u64 = SIGN_BIT - 1;
    const SCALE: f64 = 4_294_967_296.0; // 2^32

    let negative = value.is_sign_negative();
    let scaled = (value.abs() * SCALE).round();
    let mag = if !scaled.is_finite() || scaled >= (SIGN_BIT as f64) {
        MAX_MAGNITUDE
    } else {
        scaled as u64
    };

    if mag == 0 {
        0
    } else if negative {
        SIGN_BIT | mag
    } else {
        mag
    }
}

/// Decode a Linux DRM KMS S31.32 sign-magnitude fixed-point `u64` back to `f64`.
pub(crate) fn drm_s31_32_to_f64(raw: u64) -> f64 {
    const SIGN_BIT: u64 = 1u64 << 63;
    const MAG_MASK: u64 = SIGN_BIT - 1;
    const SCALE: f64 = 4_294_967_296.0; // 2^32

    let mag = (raw & MAG_MASK) as f64 / SCALE;
    if (raw & SIGN_BIT) != 0 && mag != 0.0 {
        -mag
    } else {
        mag
    }
}

/// Encode a 3×3 row-major CTM (`[f64; 9]`) into Linux DRM KMS `drm_color_ctm`
/// S31.32 sign-magnitude fixed-point format (`[u64; 9]`).
pub(crate) fn ctm_to_drm_s31_32(ctm: &[f64; 9]) -> [u64; 9] {
    let mut out = [0u64; 9];
    for (dst, &val) in out.iter_mut().zip(ctm.iter()) {
        *dst = f64_to_drm_s31_32(val);
    }
    out
}

/// Decode a Linux DRM KMS `drm_color_ctm` S31.32 array back into a [`ColorMatrix3x3`].
pub(crate) fn ctm_from_drm_s31_32(raw: &[u64; 9]) -> ColorMatrix3x3 {
    let mut m = [0.0_f64; 9];
    for (dst, &val) in m.iter_mut().zip(raw.iter()) {
        *dst = drm_s31_32_to_f64(val);
    }
    ColorMatrix3x3 { m }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_settings_produce_exact_identity_ctm() {
        let settings = DisplayColorSettings::default();
        assert_eq!(settings.preset, ColorPreset::Native);
        assert_eq!(settings.vibrancy, DEFAULT_VIBRANCY);
        assert_eq!(settings.temperature_k, DEFAULT_TEMPERATURE_K);

        let ctm = settings.compute_ctm();
        assert_eq!(ctm, ColorMatrix3x3::IDENTITY);
        assert!(ctm.is_identity(0.0));

        let drm = ctm.to_drm_s31_32();
        let one = 1u64 << 32;
        assert_eq!(drm, [one, 0, 0, 0, one, 0, 0, 0, one]);
    }

    #[test]
    fn presets_have_expected_labels_and_parameters() {
        assert_eq!(TITLE_ZH, "调整显示颜色");
        assert_eq!(ColorPreset::Native.label_zh(), "原生色域");
        assert_eq!(ColorPreset::Srgb.label_zh(), "sRGB 标准");
        assert_eq!(ColorPreset::Boosted.label_zh(), "鲜艳");
        assert_eq!(ColorPreset::Custom.label_zh(), "自定义");

        let mut settings = DisplayColorSettings::default();
        settings.apply_preset(ColorPreset::Srgb);
        assert_eq!(settings.preset, ColorPreset::Srgb);
        assert!(settings.vibrancy < DEFAULT_VIBRANCY);
        assert!(!settings.compute_ctm().is_identity(1e-6));

        settings.apply_preset(ColorPreset::Boosted);
        assert_eq!(settings.preset, ColorPreset::Boosted);
        assert!(settings.vibrancy > DEFAULT_VIBRANCY);
        assert!(!settings.compute_ctm().is_identity(1e-6));

        settings.apply_preset(ColorPreset::Native);
        assert_eq!(settings.compute_ctm(), ColorMatrix3x3::IDENTITY);
    }

    #[test]
    fn saturation_bounds_clamping_and_gray_preservation() {
        let mut settings = DisplayColorSettings::default();

        // Lower bound clamping (0.5).
        settings.set_vibrancy(-2.0);
        assert_eq!(settings.preset, ColorPreset::Custom);
        assert_eq!(settings.vibrancy, MIN_VIBRANCY);

        let low_ctm = settings.compute_ctm();
        // Neutral gray (0.6, 0.6, 0.6) must remain unchanged at 6500 K.
        let gray_out = low_ctm.apply_linear_rgb([0.6, 0.6, 0.6]);
        for ch in gray_out {
            assert!((ch - 0.6).abs() < 1e-12, "expected 0.6, got {ch}");
        }
        // Pure red desaturates toward Rec.709 luma.
        let red_low = low_ctm.apply_linear_rgb([1.0, 0.0, 0.0]);
        assert!(red_low[0] < 1.0 && red_low[1] > 0.0 && red_low[2] > 0.0);

        // Upper bound clamping (2.0).
        settings.set_vibrancy(9.5);
        assert_eq!(settings.vibrancy, MAX_VIBRANCY);

        let high_ctm = settings.compute_ctm();
        let gray_high = high_ctm.apply_linear_rgb([0.4, 0.4, 0.4]);
        for ch in gray_high {
            assert!((ch - 0.4).abs() < 1e-12, "expected 0.4, got {ch}");
        }
        // Pure red increases chroma at saturation 2.0.
        let red_high = high_ctm.apply_linear_rgb([1.0, 0.0, 0.0]);
        assert!(red_high[0] > 1.0 && red_high[1] < 0.0 && red_high[2] < 0.0);

        // Non-finite inputs safely recover to default 1.0.
        assert_eq!(clamp_vibrancy(f32::NAN), DEFAULT_VIBRANCY);
        assert_eq!(clamp_vibrancy(f32::INFINITY), DEFAULT_VIBRANCY);
        assert_eq!(clamp_vibrancy(f32::NEG_INFINITY), DEFAULT_VIBRANCY);
    }

    #[test]
    fn temperature_bounds_and_white_point_gains() {
        // Exact D65 identity gain.
        assert_eq!(temperature_white_point_gain(DEFAULT_TEMPERATURE_K), [1.0, 1.0, 1.0]);

        // Warm bound (3500 K) and clamping below minimum.
        assert_eq!(clamp_temperature_k(1000), MIN_TEMPERATURE_K);
        let warm = temperature_white_point_gain(MIN_TEMPERATURE_K);
        assert_eq!(warm, temperature_white_point_gain(1000));
        assert!((warm[0] - 1.0).abs() < 1e-12);
        assert!(warm[1] > 0.0 && warm[1] < warm[0]);
        assert!(warm[2] > 0.0 && warm[2] < warm[1]);

        // Cool bound (9000 K) and clamping above maximum.
        assert_eq!(clamp_temperature_k(25_000), MAX_TEMPERATURE_K);
        let cool = temperature_white_point_gain(MAX_TEMPERATURE_K);
        assert_eq!(cool, temperature_white_point_gain(25_000));
        assert!((cool[2] - 1.0).abs() < 1e-12);
        assert!(cool[1] > 0.0 && cool[1] < cool[2]);
        assert!(cool[0] > 0.0 && cool[0] < cool[1]);

        // White (1, 1, 1) mapped through a temperature-only CTM never exceeds 1.0.
        let mut settings = DisplayColorSettings::default();
        settings.set_temperature_k(MIN_TEMPERATURE_K);
        let warm_white = settings.compute_ctm().apply_linear_rgb([1.0, 1.0, 1.0]);
        assert!((warm_white[0] - 1.0).abs() < 1e-12);
        assert!(warm_white[2] < warm_white[1] && warm_white[1] < warm_white[0]);
    }

    #[test]
    fn drm_s31_32_encoding_sign_magnitude_and_roundtrip() {
        const SIGN_BIT: u64 = 1u64 << 63;
        const ONE: u64 = 1u64 << 32;
        const HALF: u64 = 1u64 << 31;

        assert_eq!(f64_to_drm_s31_32(0.0), 0);
        assert_eq!(f64_to_drm_s31_32(-0.0), 0);
        assert_eq!(f64_to_drm_s31_32(f64::NAN), 0);
        assert_eq!(f64_to_drm_s31_32(f64::INFINITY), 0);
        assert_eq!(f64_to_drm_s31_32(1.0), ONE);
        assert_eq!(f64_to_drm_s31_32(-1.0), SIGN_BIT | ONE);
        assert_eq!(f64_to_drm_s31_32(0.5), HALF);
        assert_eq!(f64_to_drm_s31_32(-0.5), SIGN_BIT | HALF);

        // Overflow saturates magnitude cleanly while preserving sign.
        let max_mag = SIGN_BIT - 1;
        assert_eq!(f64_to_drm_s31_32(1e15), max_mag);
        assert_eq!(f64_to_drm_s31_32(-1e15), SIGN_BIT | max_mag);

        // Full CTM round-trip accuracy for boosted + warm settings.
        let ctm = compute_display_ctm(1.65, 4500);
        let encoded = ctm_to_drm_s31_32(&ctm.as_array());
        let decoded = ctm_from_drm_s31_32(&encoded);
        for (orig, dec) in ctm.as_array().iter().zip(decoded.as_array().iter()) {
            assert!(
                (orig - dec).abs() < 1e-9,
                "S31.32 roundtrip drift too large: orig={orig}, dec={dec}"
            );
        }
    }

    #[test]
    fn hdr_guard_blocks_lut_overwrite_and_returns_identity_with_notice() {
        let mut settings = DisplayColorSettings::default();
        settings.set_vibrancy(1.6);
        settings.set_temperature_k(4800);

        // SDR allows hardware LUT writes and applies the requested CTM.
        let sdr_out = HdrColorGuard::SDR.evaluate(&settings);
        assert!(!sdr_out.bypassed_for_hdr);
        assert!(sdr_out.allow_hardware_lut_write);
        assert!(sdr_out.notice_zh.is_none());
        assert!(sdr_out.notice_en.is_none());
        assert!(!sdr_out.matrix.is_identity(1e-6));

        // Active HDR forces exact identity and forbids LUT overwrite.
        let hdr_out = HdrColorGuard::HDR_ACTIVE.evaluate(&settings);
        assert!(hdr_out.bypassed_for_hdr);
        assert!(!hdr_out.allow_hardware_lut_write);
        assert_eq!(hdr_out.matrix, ColorMatrix3x3::IDENTITY);
        assert_eq!(hdr_out.drm_ctm, ColorMatrix3x3::IDENTITY.to_drm_s31_32());
        assert!(hdr_out.notice_zh.is_some_and(|s| s.contains("HDR")));
        assert!(hdr_out.notice_en.is_some_and(|s| s.contains("HDR")));

        // Active Auto-HDR likewise forces exact identity and forbids LUT overwrite.
        let auto_hdr_out = HdrColorGuard::AUTO_HDR_ACTIVE.evaluate(&settings);
        assert!(auto_hdr_out.bypassed_for_hdr);
        assert!(!auto_hdr_out.allow_hardware_lut_write);
        assert_eq!(auto_hdr_out.matrix, ColorMatrix3x3::IDENTITY);
        assert!(auto_hdr_out.notice_zh.is_some_and(|s| s.contains("Auto-HDR")));
        assert!(auto_hdr_out.notice_en.is_some_and(|s| s.contains("Auto-HDR")));
    }

    #[test]
    fn reset_to_default_restores_exact_identity() {
        let mut engine = DisplayColorEngine::default();
        engine.settings.set_vibrancy(1.8);
        engine.settings.set_temperature_k(8200);
        assert!(!engine.evaluate().matrix.is_identity(1e-6));

        engine.reset_to_default();
        assert_eq!(engine.settings, DisplayColorSettings::default());
        let out = engine.evaluate();
        assert_eq!(out.matrix, ColorMatrix3x3::IDENTITY);
        assert_eq!(out.drm_ctm, ColorMatrix3x3::IDENTITY.to_drm_s31_32());
    }

    #[test]
    fn serialization_roundtrip_and_sanitization() {
        let engine = DisplayColorEngine {
            settings: DisplayColorSettings {
                preset: ColorPreset::Custom,
                vibrancy: 1.35,
                temperature_k: 5400,
            },
            hdr_guard: HdrColorGuard {
                hdr_active: false,
                auto_hdr_active: true,
            },
        };

        let json = serde_json::to_string(&engine).expect("serialize DisplayColorEngine");
        let parsed: DisplayColorEngine =
            serde_json::from_str(&json).expect("deserialize DisplayColorEngine");
        assert_eq!(parsed, engine);

        // Out-of-bounds deserialized settings clamp cleanly via sanitized().
        let dirty_json = r#"{"preset":"custom","vibrancy":99.0,"temperature_k":1200}"#;
        let dirty: DisplayColorSettings =
            serde_json::from_str(dirty_json).expect("deserialize dirty settings");
        let clean = dirty.sanitized();
        assert_eq!(clean.vibrancy, MAX_VIBRANCY);
        assert_eq!(clean.temperature_k, MIN_TEMPERATURE_K);

        // Empty JSON object falls back to defaults via #[serde(default)].
        let empty: DisplayColorSettings =
            serde_json::from_str("{}").expect("deserialize empty settings");
        assert_eq!(empty, DisplayColorSettings::default());
    }

    #[test]
    fn ctm_nan_inf_sanitization_and_drm_s31_32_edge_guards() {
        const SIGN_BIT: u64 = 1u64 << 63;
        const MAX_MAG: u64 = SIGN_BIT - 1;

        // Non-finite vibrancy falls back to identity when temperature is D65.
        assert_eq!(compute_display_ctm(f64::NAN, DEFAULT_TEMPERATURE_K), ColorMatrix3x3::IDENTITY);
        assert_eq!(
            compute_display_ctm(f64::INFINITY, DEFAULT_TEMPERATURE_K),
            ColorMatrix3x3::IDENTITY
        );
        assert_eq!(
            compute_display_ctm(f64::NEG_INFINITY, DEFAULT_TEMPERATURE_K),
            ColorMatrix3x3::IDENTITY
        );

        // Corrupted matrix entries sanitize cleanly and never produce NaN RGB output.
        let dirty = ColorMatrix3x3 {
            m: [f64::NAN, 99.0, -99.0, f64::INFINITY, 1.0, 0.0, 0.0, 0.0, f64::NEG_INFINITY],
        };
        assert!(!dirty.is_identity(1e-6));
        assert!(!ColorMatrix3x3::IDENTITY.is_identity(f64::NAN));
        assert!(!ColorMatrix3x3::IDENTITY.is_identity(-1e-6));

        let clean = dirty.sanitized();
        assert_eq!(clean.m[0], 1.0);
        assert_eq!(clean.m[1], CTM_ENTRY_LIMIT);
        assert_eq!(clean.m[2], -CTM_ENTRY_LIMIT);
        assert_eq!(clean.m[3], 0.0);
        assert_eq!(clean.m[8], 1.0);

        let rgb = dirty.apply_linear_rgb([f64::NAN, 0.5, f64::INFINITY]);
        assert!(rgb.iter().all(|c| c.is_finite()));

        // DRM S31.32 edge values: subnormal/tiny negative -> 0 (no stray sign bit),
        // negative zero encoded raw decodes to +0.0, f64::MAX saturates cleanly.
        assert_eq!(f64_to_drm_s31_32(-1e-20), 0);
        assert_eq!(f64_to_drm_s31_32(f64::NEG_INFINITY), 0);
        assert_eq!(f64_to_drm_s31_32(f64::MAX), MAX_MAG);
        assert_eq!(f64_to_drm_s31_32(f64::MIN), SIGN_BIT | MAX_MAG);
        let neg_zero_decoded = drm_s31_32_to_f64(SIGN_BIT);
        assert_eq!(neg_zero_decoded, 0.0);
        assert!(neg_zero_decoded.is_sign_positive());

        // Simultaneous HDR + Auto-HDR still strictly bypasses and blocks LUT writes.
        let both_hdr = HdrColorGuard {
            hdr_active: true,
            auto_hdr_active: true,
        };
        assert!(both_hdr.is_hdr_protected());
        let mut settings = DisplayColorSettings::default();
        settings.set_vibrancy(1.75);
        settings.set_temperature_k(4000);
        let out = both_hdr.evaluate(&settings);
        assert!(out.bypassed_for_hdr);
        assert!(!out.allow_hardware_lut_write);
        assert_eq!(out.matrix, ColorMatrix3x3::IDENTITY);
        assert_eq!(out.drm_ctm, ColorMatrix3x3::IDENTITY.to_drm_s31_32());
    }
}
