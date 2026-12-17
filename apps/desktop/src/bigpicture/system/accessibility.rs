//! Steam Game Mode accessibility settings, colorblind Daltonization CTM, and
//! Guide+LB screen magnifier state.
//!
//! Pure, portable domain logic with no platform-specific I/O so it compiles and
//! tests identically on Linux ARM64 and Windows. The 3x3 colorblind matrices
//! preserve neutral grays (unit row sums) and compose directly with DRM CTM.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};

/// Minimum supported Big Picture UI text scale percentage.
pub const MIN_UI_TEXT_SCALE_PCT: u8 = 100;
/// Maximum supported Big Picture UI text scale percentage.
pub const MAX_UI_TEXT_SCALE_PCT: u8 = 150;
/// Default Big Picture UI text scale percentage.
pub const DEFAULT_UI_TEXT_SCALE_PCT: u8 = 100;

/// Minimum supported Big Picture UI text scale multiplier.
pub const MIN_UI_TEXT_SCALE_FACTOR: f32 = 1.0;
/// Maximum supported Big Picture UI text scale multiplier.
pub const MAX_UI_TEXT_SCALE_FACTOR: f32 = 1.5;
/// Defensive upper bound for clamped UI animation durations in seconds.
pub const MAX_ANIMATION_DURATION_SECS: f32 = 2.0;

/// Minimum colorblind compensation strength (identity matrix).
pub const MIN_COLORBLIND_STRENGTH: f32 = 0.0;
/// Maximum colorblind compensation strength (full Daltonization matrix).
pub const MAX_COLORBLIND_STRENGTH: f32 = 1.0;
/// Default colorblind compensation strength when a filter mode is selected.
pub const DEFAULT_COLORBLIND_STRENGTH: f32 = 1.0;

/// 3x3 identity color transformation matrix (row-major RGB).
pub const IDENTITY_CTM_3X3: [[f32; 3]; 3] = [
    [1.0, 0.0, 0.0],
    [0.0, 1.0, 0.0],
    [0.0, 0.0, 1.0],
];

// Full-strength Daltonization / compensation 3x3 matrices (row-major RGB) derived
// from Vienot/Brettel dichromacy simulation matrices S via M = I + E * (I - S).
// Because every row of S sums to 1.0, (I - S) * [1, 1, 1]^T = 0, so every row of
// M and of any linear interpolation (1 - t) * I + t * M sums to 1.0, preserving
// neutral white and gray levels without color tinting.

/// Protanopia (L-cone / red-weak) full compensation matrix.
/// Shifts lost red-channel contrast into green and blue channels.
const PROTAN_CTM_3X3: [[f32; 3]; 3] = [
    [1.000_000, 0.000_000, 0.000_000],
    [0.366_606, 0.580_568, 0.052_826],
    [0.425_798, -0.502_234, 1.076_436],
];

/// Deuteranopia (M-cone / green-weak) full compensation matrix.
/// Shifts lost green-channel contrast into red and blue channels.
const DEUTAN_CTM_3X3: [[f32; 3]; 3] = [
    [0.803_941, 0.229_249, -0.033_190],
    [0.000_000, 1.000_000, 0.000_000],
    [-0.196_060, 0.229_249, 0.966_811],
];

/// Tritanopia (S-cone / blue-yellow) full compensation matrix.
/// Shifts lost blue-channel contrast into red and green channels.
const TRITAN_CTM_3X3: [[f32; 3]; 3] = [
    [0.996_687, -0.483_957, 0.487_270],
    [-0.003_313, 0.516_043, 0.487_270],
    [0.000_000, 0.000_000, 1.000_000],
];

/// Colorblindness compensation filter mode (Steam Game Mode Settings -> Accessibility).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorblindFilterMode {
    #[default]
    None,
    Protanopia,
    Deuteranopia,
    Tritanopia,
}

impl ColorblindFilterMode {
    /// All filter modes in UI display order.
    pub const ALL: [Self; 4] = [
        Self::None,
        Self::Protanopia,
        Self::Deuteranopia,
        Self::Tritanopia,
    ];

    /// English display label.
    pub const fn label_en(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Protanopia => "Protanopia (Red-Weak)",
            Self::Deuteranopia => "Deuteranopia (Green-Weak)",
            Self::Tritanopia => "Tritanopia (Blue-Yellow)",
        }
    }

    /// Simplified Chinese (`zh-CN`) display label.
    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::None => "关闭",
            Self::Protanopia => "红色盲（红弱）",
            Self::Deuteranopia => "绿色盲（绿弱）",
            Self::Tritanopia => "蓝黄色盲（蓝弱）",
        }
    }

    /// Localized display label for an [`i18n::Lang`] value.
    pub const fn label(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }

    /// Localized display label for a BCP-47 / POSIX locale tag (e.g. `"zh-CN"`, `"en"`).
    pub fn label_for_locale(self, locale: &str) -> &'static str {
        if is_zh_cn_locale(locale) {
            self.label_zh_cn()
        } else {
            self.label_en()
        }
    }
}

/// Magnification zoom level for the Guide+LB screen magnifier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MagnifierZoom {
    #[serde(rename = "1.5x")]
    X1_5,
    #[default]
    #[serde(rename = "2.0x")]
    X2_0,
    #[serde(rename = "3.0x")]
    X3_0,
}

impl MagnifierZoom {
    /// All supported zoom levels in ascending order.
    pub const ALL: [Self; 3] = [Self::X1_5, Self::X2_0, Self::X3_0];

    /// Numeric zoom multiplier (`1.5`, `2.0`, or `3.0`).
    pub const fn factor(self) -> f32 {
        match self {
            Self::X1_5 => 1.5,
            Self::X2_0 => 2.0,
            Self::X3_0 => 3.0,
        }
    }

    /// Cycle to the next zoom level (`1.5x -> 2.0x -> 3.0x -> 1.5x`).
    pub const fn next(self) -> Self {
        match self {
            Self::X1_5 => Self::X2_0,
            Self::X2_0 => Self::X3_0,
            Self::X3_0 => Self::X1_5,
        }
    }

    /// English display label.
    pub const fn label_en(self) -> &'static str {
        match self {
            Self::X1_5 => "1.5x",
            Self::X2_0 => "2.0x",
            Self::X3_0 => "3.0x",
        }
    }

    /// Simplified Chinese (`zh-CN`) display label.
    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::X1_5 => "1.5 倍",
            Self::X2_0 => "2.0 倍",
            Self::X3_0 => "3.0 倍",
        }
    }

    /// Localized display label for an [`i18n::Lang`] value.
    pub const fn label(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }

    /// Localized display label for a BCP-47 / POSIX locale tag (e.g. `"zh-CN"`, `"en"`).
    pub fn label_for_locale(self, locale: &str) -> &'static str {
        if is_zh_cn_locale(locale) {
            self.label_zh_cn()
        } else {
            self.label_en()
        }
    }
}

/// UI labels for the Steam Game Mode Accessibility settings screen (`en` and `zh-CN`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessibilityLabels {
    pub section_title: &'static str,
    pub high_contrast: &'static str,
    pub reduced_motion: &'static str,
    pub ui_text_scale: &'static str,
    pub colorblind_filter: &'static str,
    pub colorblind_strength: &'static str,
    pub screen_magnifier: &'static str,
    pub magnifier_zoom: &'static str,
    pub screen_reader_hints: &'static str,
}

impl AccessibilityLabels {
    /// English labels.
    pub const EN: Self = Self {
        section_title: "Accessibility",
        high_contrast: "High Contrast Mode",
        reduced_motion: "Reduce Motion",
        ui_text_scale: "UI Text Scale",
        colorblind_filter: "Colorblind Filter",
        colorblind_strength: "Filter Strength",
        screen_magnifier: "Screen Magnifier (Guide + LB)",
        magnifier_zoom: "Magnifier Zoom",
        screen_reader_hints: "Screen Reader Hints",
    };

    /// Simplified Chinese (`zh-CN`) labels.
    pub const ZH_CN: Self = Self {
        section_title: "辅助功能",
        high_contrast: "高对比度模式",
        reduced_motion: "减弱动态效果",
        ui_text_scale: "界面文字缩放",
        colorblind_filter: "色盲滤镜",
        colorblind_strength: "滤镜强度",
        screen_magnifier: "屏幕放大镜 (Guide + LB)",
        magnifier_zoom: "放大镜倍率",
        screen_reader_hints: "屏幕阅读器提示",
    };

    /// Select labels for an [`i18n::Lang`] value.
    pub const fn for_lang(lang: i18n::Lang) -> Self {
        match lang {
            i18n::Lang::SimplifiedChinese => Self::ZH_CN,
            _ => Self::EN,
        }
    }

    /// Select labels for a BCP-47 / POSIX locale tag (e.g. `"zh-CN"`, `"en"`).
    pub fn for_locale(locale: &str) -> Self {
        if is_zh_cn_locale(locale) {
            Self::ZH_CN
        } else {
            Self::EN
        }
    }
}

/// Persistent accessibility configuration for Steam Game Mode.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccessibilityConfig {
    pub high_contrast: bool,
    pub reduced_motion: bool,
    pub ui_text_scale_pct: u8,
    pub colorblind_mode: ColorblindFilterMode,
    pub colorblind_strength: f32,
    pub magnifier_zoom: MagnifierZoom,
    pub screen_reader_hints: bool,
}

impl Default for AccessibilityConfig {
    fn default() -> Self {
        Self {
            high_contrast: false,
            reduced_motion: false,
            ui_text_scale_pct: DEFAULT_UI_TEXT_SCALE_PCT,
            colorblind_mode: ColorblindFilterMode::None,
            colorblind_strength: DEFAULT_COLORBLIND_STRENGTH,
            magnifier_zoom: MagnifierZoom::X2_0,
            screen_reader_hints: false,
        }
    }
}

impl AccessibilityConfig {
    /// Clamp all bounded fields in place (`ui_text_scale_pct` to `100..=150`,
    /// `colorblind_strength` to `0.0..=1.0` with NaN mapped to `0.0`).
    pub fn sanitize(&mut self) {
        self.ui_text_scale_pct = clamp_ui_text_scale_pct(self.ui_text_scale_pct);
        self.colorblind_strength = clamp_colorblind_strength(self.colorblind_strength);
    }

    /// Return a copy with all bounded fields clamped into valid ranges.
    pub fn sanitized(mut self) -> Self {
        self.sanitize();
        self
    }

    /// Set `ui_text_scale_pct` clamped to `100..=150`.
    pub fn set_ui_text_scale_pct(&mut self, pct: u8) {
        self.ui_text_scale_pct = clamp_ui_text_scale_pct(pct);
    }

    /// Return the clamped UI text scale as a multiplier in `1.0..=1.5`.
    pub fn ui_text_scale_factor(&self) -> f32 {
        f32::from(clamp_ui_text_scale_pct(self.ui_text_scale_pct)) / 100.0
    }

    /// Set `ui_text_scale_pct` from a floating-point scale factor clamped to `1.0..=1.5`.
    pub fn set_ui_text_scale_factor(&mut self, factor: f32) {
        let clamped = clamp_ui_text_scale_factor(factor);
        self.ui_text_scale_pct = clamp_ui_text_scale_pct((clamped * 100.0).round() as u8);
    }

    /// Clamp a requested UI animation duration (seconds), returning `0.0` when
    /// `reduced_motion` is enabled or `duration_secs` is non-finite / non-positive.
    pub fn effective_animation_duration_secs(&self, duration_secs: f32) -> f32 {
        clamp_animation_duration_secs(duration_secs, self.reduced_motion)
    }

    /// Clamp a motion/parallax amplitude factor into `0.0..=1.0`, returning `0.0`
    /// whenever `reduced_motion` is enabled or `factor` is non-finite / non-positive.
    pub fn effective_motion_factor(&self, factor: f32) -> f32 {
        clamp_motion_factor(factor, self.reduced_motion)
    }

    /// Set `colorblind_strength` clamped to `0.0..=1.0` (NaN maps to `0.0`).
    pub fn set_colorblind_strength(&mut self, strength: f32) {
        self.colorblind_strength = clamp_colorblind_strength(strength);
    }

    /// Compute the 3x3 color transformation matrix for the current filter settings.
    pub fn ctm_3x3(&self) -> [[f32; 3]; 3] {
        colorblind_ctm_3x3(self.colorblind_mode, self.colorblind_strength)
    }

    /// Serialize this configuration as formatted JSON (with fields sanitized).
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        let clean = self.clone().sanitized();
        serde_json::to_string_pretty(&clean)
    }

    /// Deserialize from JSON and clamp any out-of-range persisted values.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        let cfg: Self = serde_json::from_str(json)?;
        Ok(cfg.sanitized())
    }
}

/// Clamp UI text scale percentage to `100..=150`.
pub const fn clamp_ui_text_scale_pct(pct: u8) -> u8 {
    if pct < MIN_UI_TEXT_SCALE_PCT {
        MIN_UI_TEXT_SCALE_PCT
    } else if pct > MAX_UI_TEXT_SCALE_PCT {
        MAX_UI_TEXT_SCALE_PCT
    } else {
        pct
    }
}

/// Clamp a floating-point UI text scale factor to `1.0..=1.5`, mapping non-finite
/// values to `1.0`.
pub fn clamp_ui_text_scale_factor(factor: f32) -> f32 {
    if !factor.is_finite() {
        return MIN_UI_TEXT_SCALE_FACTOR;
    }
    factor.clamp(MIN_UI_TEXT_SCALE_FACTOR, MAX_UI_TEXT_SCALE_FACTOR)
}

/// Clamp a UI animation duration in seconds under the active `reduced_motion` setting.
///
/// - When `reduced_motion` is `true`, always returns `0.0` (instant transition).
/// - Non-finite or non-positive durations return `0.0`.
/// - Positive finite durations clamp to `0.0..=MAX_ANIMATION_DURATION_SECS`.
pub fn clamp_animation_duration_secs(duration_secs: f32, reduced_motion: bool) -> f32 {
    if reduced_motion || !duration_secs.is_finite() || duration_secs <= 0.0 {
        return 0.0;
    }
    duration_secs.clamp(0.0, MAX_ANIMATION_DURATION_SECS)
}

/// Clamp a normalized motion/parallax amplitude factor into `0.0..=1.0`.
///
/// Always returns `0.0` when `reduced_motion` is `true` or `factor` is non-finite / `<= 0.0`.
pub fn clamp_motion_factor(factor: f32, reduced_motion: bool) -> f32 {
    if reduced_motion || !factor.is_finite() || factor <= 0.0 {
        return 0.0;
    }
    factor.clamp(0.0, 1.0)
}

/// Clamp colorblind filter strength to `0.0..=1.0`, mapping `NaN` to `0.0`.
pub fn clamp_colorblind_strength(strength: f32) -> f32 {
    if strength.is_nan() {
        MIN_COLORBLIND_STRENGTH
    } else {
        let clamped = strength.clamp(MIN_COLORBLIND_STRENGTH, MAX_COLORBLIND_STRENGTH);
        if clamped == 0.0 { 0.0 } else { clamped }
    }
}

/// Compute a 3x3 row-major RGB Daltonization / compensation matrix for DRM CTM.
///
/// - Returns [`IDENTITY_CTM_3X3`] when `mode == ColorblindFilterMode::None` or
///   the clamped `strength == 0.0` (including `NaN` or negative inputs).
/// - Smoothly interpolates linearly between identity and the full-strength
///   compensation matrix for `strength` in `0.0..=1.0`.
/// - Every row sums to `1.0` (within floating-point precision) and every entry
///   is guaranteed finite.
pub fn colorblind_ctm_3x3(mode: ColorblindFilterMode, strength: f32) -> [[f32; 3]; 3] {
    let t = clamp_colorblind_strength(strength);
    if mode == ColorblindFilterMode::None || t == 0.0 {
        return IDENTITY_CTM_3X3;
    }
    let target = match mode {
        ColorblindFilterMode::None => return IDENTITY_CTM_3X3,
        ColorblindFilterMode::Protanopia => PROTAN_CTM_3X3,
        ColorblindFilterMode::Deuteranopia => DEUTAN_CTM_3X3,
        ColorblindFilterMode::Tritanopia => TRITAN_CTM_3X3,
    };
    let inv = 1.0 - t;
    let mut out = IDENTITY_CTM_3X3;
    for r in 0..3 {
        for c in 0..3 {
            let v = IDENTITY_CTM_3X3[r][c] * inv + target[r][c] * t;
            out[r][c] = if v.is_finite() { v } else { IDENTITY_CTM_3X3[r][c] };
        }
    }
    out
}

/// Compose two 3x3 row-major DRM CTM matrices (`a * b`).
///
/// Useful for chaining a colorblindness CTM with Night Mode / color-temperature
/// or gamma-linearization matrices before uploading to DRM `CTM`.
pub fn compose_ctm_3x3(a: [[f32; 3]; 3], b: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let mut out = [[0.0_f32; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            let v = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
            out[r][c] = if v.is_finite() { v } else { IDENTITY_CTM_3X3[r][c] };
        }
    }
    out
}

/// Runtime state for the Guide+LB screen magnifier.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenMagnifierState {
    pub active: bool,
    pub zoom: MagnifierZoom,
    /// Normalized viewport center `(cx, cy)` clamped within `0.0..=1.0`.
    pub center_norm: (f32, f32),
}

impl Default for ScreenMagnifierState {
    fn default() -> Self {
        Self {
            active: false,
            zoom: MagnifierZoom::X2_0,
            center_norm: (0.5, 0.5),
        }
    }
}

impl ScreenMagnifierState {
    /// Create an inactive magnifier centered on the screen with the given zoom.
    pub fn new(zoom: MagnifierZoom) -> Self {
        Self {
            active: false,
            zoom,
            center_norm: (0.5, 0.5),
        }
    }

    /// Clamp `center_norm` into `0.0..=1.0` (mapping `NaN` to `0.5`).
    pub fn sanitize(&mut self) {
        self.center_norm = (
            clamp_norm(self.center_norm.0),
            clamp_norm(self.center_norm.1),
        );
    }

    /// Return a sanitized copy with `center_norm` clamped to `0.0..=1.0`.
    pub fn sanitized(mut self) -> Self {
        self.sanitize();
        self
    }

    /// Toggle the magnifier on or off (Guide+LB), returning the new `active` state.
    pub fn toggle(&mut self) -> bool {
        self.sanitize();
        self.active = !self.active;
        self.active
    }

    /// Pan the magnifier center by normalized deltas `(dx, dy)`, strictly clamped
    /// to `0.0..=1.0`. Non-finite deltas are ignored.
    pub fn pan(&mut self, dx: f32, dy: f32) {
        let dx = if dx.is_finite() { dx } else { 0.0 };
        let dy = if dy.is_finite() { dy } else { 0.0 };
        let cx = clamp_norm(self.center_norm.0) + dx;
        let cy = clamp_norm(self.center_norm.1) + dy;
        self.center_norm = (clamp_norm(cx), clamp_norm(cy));
    }

    /// Update the active zoom level.
    pub fn set_zoom(&mut self, zoom: MagnifierZoom) {
        self.zoom = zoom;
    }

    /// Cycle through the zoom presets (`1.5x -> 2.0x -> 3.0x -> 1.5x`).
    pub fn cycle_zoom(&mut self) {
        self.zoom = self.zoom.next();
    }

    /// Recenter the magnifier to `(0.5, 0.5)`.
    pub fn reset_center(&mut self) {
        self.center_norm = (0.5, 0.5);
    }

    /// Compute the source rectangle `(x, y, w, h)` in pixels to sample from a
    /// framebuffer of size `(screen_w, screen_h)`.
    ///
    /// - Returns `(0.0, 0.0, 0.0, 0.0)` for non-positive or non-finite screen sizes.
    /// - When inactive, returns the full screen `(0.0, 0.0, screen_w, screen_h)`.
    /// - When active, returns an exact zoomed width `screen_w / zoom` and height
    ///   `screen_h / zoom`, strictly clamped so `x >= 0.0`, `y >= 0.0`,
    ///   `x + w <= screen_w`, and `y + h <= screen_h`.
    pub fn viewport_source_rect(&self, screen_w: f32, screen_h: f32) -> (f32, f32, f32, f32) {
        if !screen_w.is_finite() || !screen_h.is_finite() || screen_w <= 0.0 || screen_h <= 0.0 {
            return (0.0, 0.0, 0.0, 0.0);
        }
        if !self.active {
            return (0.0, 0.0, screen_w, screen_h);
        }

        let factor = self.zoom.factor();
        let w = screen_w / factor;
        let h = screen_h / factor;

        let cx = clamp_norm(self.center_norm.0) * screen_w;
        let cy = clamp_norm(self.center_norm.1) * screen_h;

        let max_x = (screen_w - w).max(0.0);
        let max_y = (screen_h - h).max(0.0);

        let mut x = (cx - w * 0.5).clamp(0.0, max_x);
        let mut y = (cy - h * 0.5).clamp(0.0, max_y);

        // Guard against 1-ULP IEEE-754 overshoot where `(screen - size) + size > screen`.
        if x > 0.0 && x + w > screen_w {
            x = f32::from_bits(x.to_bits() - 1);
        }
        if y > 0.0 && y + h > screen_h {
            y = f32::from_bits(y.to_bits() - 1);
        }

        (x, y, w, h)
    }
}

fn clamp_norm(v: f32) -> f32 {
    if v.is_nan() {
        0.5
    } else {
        v.clamp(0.0, 1.0)
    }
}

fn is_zh_cn_locale(locale: &str) -> bool {
    let lower = locale.trim().to_ascii_lowercase();
    let mut parts = lower.split(['.', '@']).next().unwrap_or("").split(['-', '_']);
    match parts.next() {
        Some("zh") => matches!(
            parts.next(),
            None | Some("cn" | "hans" | "chs" | "sg" | "my")
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_ctm_close(actual: [[f32; 3]; 3], expected: [[f32; 3]; 3], eps: f32) {
        for r in 0..3 {
            for c in 0..3 {
                let diff = (actual[r][c] - expected[r][c]).abs();
                assert!(
                    diff <= eps,
                    "CTM[{r}][{c}] mismatch: actual={}, expected={}, diff={diff}",
                    actual[r][c],
                    expected[r][c]
                );
            }
        }
    }

    #[test]
    fn ctm_identity_for_none_and_zero_or_invalid_strength() {
        for strength in [-1.0, 0.0, 0.5, 1.0, 2.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                colorblind_ctm_3x3(ColorblindFilterMode::None, strength),
                IDENTITY_CTM_3X3
            );
        }
        for mode in ColorblindFilterMode::ALL {
            assert_eq!(colorblind_ctm_3x3(mode, 0.0), IDENTITY_CTM_3X3);
            assert_eq!(colorblind_ctm_3x3(mode, -0.5), IDENTITY_CTM_3X3);
            assert_eq!(colorblind_ctm_3x3(mode, f32::NAN), IDENTITY_CTM_3X3);
            assert_eq!(colorblind_ctm_3x3(mode, f32::NEG_INFINITY), IDENTITY_CTM_3X3);
        }
    }

    #[test]
    fn ctm_smooth_interpolation_row_sums_and_finiteness() {
        let strengths = [0.0, 0.25, 0.5, 0.75, 1.0, 1.5, f32::INFINITY];
        for mode in [
            ColorblindFilterMode::Protanopia,
            ColorblindFilterMode::Deuteranopia,
            ColorblindFilterMode::Tritanopia,
        ] {
            let full = colorblind_ctm_3x3(mode, 1.0);
            assert_ne!(full, IDENTITY_CTM_3X3, "{mode:?} full CTM must differ from identity");

            let half = colorblind_ctm_3x3(mode, 0.5);
            for r in 0..3 {
                for c in 0..3 {
                    let expected_mid = 0.5 * IDENTITY_CTM_3X3[r][c] + 0.5 * full[r][c];
                    assert!(
                        (half[r][c] - expected_mid).abs() <= 1e-6,
                        "{mode:?} midpoint mismatch at [{r}][{c}]"
                    );
                }
            }

            // Monotonicity / clamping above 1.0
            assert_ctm_close(colorblind_ctm_3x3(mode, 2.0), full, 1e-6);
            assert_ctm_close(colorblind_ctm_3x3(mode, f32::INFINITY), full, 1e-6);

            for &s in &strengths {
                let m = colorblind_ctm_3x3(mode, s);
                for (r, row) in m.iter().enumerate() {
                    let mut sum = 0.0_f32;
                    for &v in row {
                        assert!(v.is_finite(), "{mode:?} strength={s} produced non-finite entry");
                        sum += v;
                    }
                    assert!(
                        (sum - 1.0).abs() <= 1e-4,
                        "{mode:?} strength={s} row {r} sum={sum} drifted from 1.0"
                    );
                }
            }
        }
    }

    #[test]
    fn ctm_composition_with_identity_and_night_mode_tint() {
        let protan = colorblind_ctm_3x3(ColorblindFilterMode::Protanopia, 0.8);
        assert_ctm_close(compose_ctm_3x3(protan, IDENTITY_CTM_3X3), protan, 1e-6);
        assert_ctm_close(compose_ctm_3x3(IDENTITY_CTM_3X3, protan), protan, 1e-6);

        let warm_tint = [
            [1.0, 0.0, 0.0],
            [0.0, 0.9, 0.0],
            [0.0, 0.0, 0.75],
        ];
        let composed = compose_ctm_3x3(warm_tint, protan);
        for row in composed {
            for v in row {
                assert!(v.is_finite());
            }
        }
        // Neutral white through (warm_tint * protan) should equal the warm tint diagonal.
        let r_out = composed[0][0] + composed[0][1] + composed[0][2];
        let g_out = composed[1][0] + composed[1][1] + composed[1][2];
        let b_out = composed[2][0] + composed[2][1] + composed[2][2];
        assert!((r_out - 1.0).abs() <= 1e-4);
        assert!((g_out - 0.9).abs() <= 1e-4);
        assert!((b_out - 0.75).abs() <= 1e-4);
    }

    #[test]
    fn magnifier_toggle_and_pan_clamping() {
        let mut mag = ScreenMagnifierState::default();
        assert!(!mag.active);
        assert_eq!(mag.zoom, MagnifierZoom::X2_0);
        assert_eq!(mag.center_norm, (0.5, 0.5));

        assert!(mag.toggle());
        assert!(mag.active);
        assert!(!mag.toggle());
        assert!(!mag.active);

        mag.pan(0.25, -0.3);
        assert!((mag.center_norm.0 - 0.75).abs() <= 1e-6);
        assert!((mag.center_norm.1 - 0.2).abs() <= 1e-6);

        // Overshooting edges clamps strictly to 0.0..=1.0
        mag.pan(10.0, -10.0);
        assert_eq!(mag.center_norm, (1.0, 0.0));
        mag.pan(-5.0, 5.0);
        assert_eq!(mag.center_norm, (0.0, 1.0));

        // Non-finite pan deltas are ignored
        mag.pan(f32::NAN, f32::INFINITY);
        assert_eq!(mag.center_norm, (0.0, 1.0));

        mag.reset_center();
        assert_eq!(mag.center_norm, (0.5, 0.5));
    }

    #[test]
    fn magnifier_viewport_edge_clamping_all_three_zooms() {
        let resolutions = [(1280.0_f32, 800.0_f32), (1920.0, 1080.0), (2560.0, 1440.0)];
        let centers = [
            (0.0_f32, 0.0_f32),
            (1.0, 0.0),
            (0.0, 1.0),
            (1.0, 1.0),
            (0.5, 0.5),
            (0.05, 0.95),
            (-0.5, 1.5),
            (f32::NAN, f32::INFINITY),
        ];

        for (sw, sh) in resolutions {
            // Inactive magnifier returns full screen.
            let inactive = ScreenMagnifierState::default();
            assert_eq!(inactive.viewport_source_rect(sw, sh), (0.0, 0.0, sw, sh));

            for zoom in MagnifierZoom::ALL {
                let expected_w = sw / zoom.factor();
                let expected_h = sh / zoom.factor();

                for (cx, cy) in centers {
                    let mag = ScreenMagnifierState {
                        active: true,
                        zoom,
                        center_norm: (cx, cy),
                    };
                    let (x, y, w, h) = mag.viewport_source_rect(sw, sh);
                    assert!(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite());
                    assert_eq!(w, expected_w, "exact zoomed width for {zoom:?} on {sw}x{sh}");
                    assert_eq!(h, expected_h, "exact zoomed height for {zoom:?} on {sw}x{sh}");
                    assert!(x >= 0.0, "x={x} < 0 for {zoom:?} center=({cx},{cy})");
                    assert!(y >= 0.0, "y={y} < 0 for {zoom:?} center=({cx},{cy})");
                    assert!(
                        x + w <= sw,
                        "x+w={} > sw={sw} for {zoom:?} center=({cx},{cy})",
                        x + w
                    );
                    assert!(
                        y + h <= sh,
                        "y+h={} > sh={sh} for {zoom:?} center=({cx},{cy})",
                        y + h
                    );
                }

                // Centered viewport sits symmetrically in the middle.
                let centered = ScreenMagnifierState {
                    active: true,
                    zoom,
                    center_norm: (0.5, 0.5),
                };
                let (x, y, w, h) = centered.viewport_source_rect(sw, sh);
                assert!((x - (sw - w) * 0.5).abs() <= 1e-4);
                assert!((y - (sh - h) * 0.5).abs() <= 1e-4);
            }
        }

        // Degenerate screen sizes return zero rect.
        let mut active = ScreenMagnifierState::default();
        active.toggle();
        assert_eq!(active.viewport_source_rect(0.0, 800.0), (0.0, 0.0, 0.0, 0.0));
        assert_eq!(active.viewport_source_rect(1280.0, -10.0), (0.0, 0.0, 0.0, 0.0));
        assert_eq!(active.viewport_source_rect(f32::NAN, 800.0), (0.0, 0.0, 0.0, 0.0));
    }

    #[test]
    fn text_scale_and_strength_clamping() {
        assert_eq!(clamp_ui_text_scale_pct(0), 100);
        assert_eq!(clamp_ui_text_scale_pct(99), 100);
        assert_eq!(clamp_ui_text_scale_pct(100), 100);
        assert_eq!(clamp_ui_text_scale_pct(125), 125);
        assert_eq!(clamp_ui_text_scale_pct(150), 150);
        assert_eq!(clamp_ui_text_scale_pct(255), 150);

        let mut cfg = AccessibilityConfig::default();
        cfg.set_ui_text_scale_pct(50);
        assert_eq!(cfg.ui_text_scale_pct, 100);
        assert!((cfg.ui_text_scale_factor() - 1.0).abs() <= 1e-6);

        cfg.set_ui_text_scale_pct(130);
        assert_eq!(cfg.ui_text_scale_pct, 130);
        assert!((cfg.ui_text_scale_factor() - 1.3).abs() <= 1e-6);

        cfg.set_ui_text_scale_pct(200);
        assert_eq!(cfg.ui_text_scale_pct, 150);
        assert!((cfg.ui_text_scale_factor() - 1.5).abs() <= 1e-6);

        cfg.set_colorblind_strength(-0.2);
        assert_eq!(cfg.colorblind_strength, 0.0);
        cfg.set_colorblind_strength(1.8);
        assert_eq!(cfg.colorblind_strength, 1.0);
        cfg.set_colorblind_strength(f32::NAN);
        assert_eq!(cfg.colorblind_strength, 0.0);
    }

    #[test]
    fn labels_zh_cn_and_en_coverage() {
        for mode in ColorblindFilterMode::ALL {
            assert!(!mode.label_en().is_empty());
            assert!(!mode.label_zh_cn().is_empty());
            assert_eq!(mode.label(i18n::Lang::English), mode.label_en());
            assert_eq!(mode.label(i18n::Lang::SimplifiedChinese), mode.label_zh_cn());
            assert_eq!(mode.label_for_locale("en-US"), mode.label_en());
            assert_eq!(mode.label_for_locale("zh-CN"), mode.label_zh_cn());
            assert_eq!(mode.label_for_locale("zh_CN.UTF-8"), mode.label_zh_cn());
        }

        for zoom in MagnifierZoom::ALL {
            assert!(!zoom.label_en().is_empty());
            assert!(!zoom.label_zh_cn().is_empty());
            assert_eq!(zoom.label(i18n::Lang::English), zoom.label_en());
            assert_eq!(zoom.label(i18n::Lang::SimplifiedChinese), zoom.label_zh_cn());
            assert_eq!(zoom.label_for_locale("en"), zoom.label_en());
            assert_eq!(zoom.label_for_locale("zh-CN"), zoom.label_zh_cn());
        }

        let en = AccessibilityLabels::for_locale("en");
        let zh = AccessibilityLabels::for_locale("zh-CN");
        assert_eq!(en, AccessibilityLabels::for_lang(i18n::Lang::English));
        assert_eq!(zh, AccessibilityLabels::for_lang(i18n::Lang::SimplifiedChinese));
        assert_ne!(en.section_title, zh.section_title);
        assert_ne!(en.high_contrast, zh.high_contrast);
        assert_ne!(en.screen_magnifier, zh.screen_magnifier);
    }

    #[test]
    fn serde_json_round_trip_and_sanitization() {
        let cfg = AccessibilityConfig {
            high_contrast: true,
            reduced_motion: true,
            ui_text_scale_pct: 135,
            colorblind_mode: ColorblindFilterMode::Deuteranopia,
            colorblind_strength: 0.65,
            magnifier_zoom: MagnifierZoom::X3_0,
            screen_reader_hints: true,
        };
        let json = cfg.to_json_pretty().expect("serialize AccessibilityConfig");
        let decoded = AccessibilityConfig::from_json(&json).expect("deserialize AccessibilityConfig");
        assert_eq!(decoded, cfg);

        // Out-of-range values in hand-edited JSON are sanitized on load.
        let dirty_json = r#"{
            "high_contrast": true,
            "ui_text_scale_pct": 240,
            "colorblind_mode": "tritanopia",
            "colorblind_strength": 3.5,
            "magnifier_zoom": "1.5x"
        }"#;
        let cleaned = AccessibilityConfig::from_json(dirty_json).expect("deserialize dirty JSON");
        assert!(cleaned.high_contrast);
        assert!(!cleaned.reduced_motion);
        assert_eq!(cleaned.ui_text_scale_pct, 150);
        assert_eq!(cleaned.colorblind_mode, ColorblindFilterMode::Tritanopia);
        assert_eq!(cleaned.colorblind_strength, 1.0);
        assert_eq!(cleaned.magnifier_zoom, MagnifierZoom::X1_5);
        assert!(!cleaned.screen_reader_hints);

        // ScreenMagnifierState round-trip.
        let mag = ScreenMagnifierState {
            active: true,
            zoom: MagnifierZoom::X1_5,
            center_norm: (0.25, 0.75),
        };
        let mag_json = serde_json::to_string(&mag).expect("serialize ScreenMagnifierState");
        let mag_decoded: ScreenMagnifierState =
            serde_json::from_str(&mag_json).expect("deserialize ScreenMagnifierState");
        assert_eq!(mag_decoded, mag);
    }

    #[test]
    fn scale_factor_and_reduced_motion_clamping_guards() {
        // Float scale factor clamping handles bounds and non-finite inputs.
        assert_eq!(clamp_ui_text_scale_factor(0.5), MIN_UI_TEXT_SCALE_FACTOR);
        assert_eq!(clamp_ui_text_scale_factor(1.0), 1.0);
        assert_eq!(clamp_ui_text_scale_factor(1.25), 1.25);
        assert_eq!(clamp_ui_text_scale_factor(1.5), MAX_UI_TEXT_SCALE_FACTOR);
        assert_eq!(clamp_ui_text_scale_factor(3.0), MAX_UI_TEXT_SCALE_FACTOR);
        assert_eq!(clamp_ui_text_scale_factor(f32::NAN), MIN_UI_TEXT_SCALE_FACTOR);
        assert_eq!(clamp_ui_text_scale_factor(f32::INFINITY), MIN_UI_TEXT_SCALE_FACTOR);
        assert_eq!(clamp_ui_text_scale_factor(f32::NEG_INFINITY), MIN_UI_TEXT_SCALE_FACTOR);

        let mut cfg = AccessibilityConfig::default();
        cfg.set_ui_text_scale_factor(1.35);
        assert_eq!(cfg.ui_text_scale_pct, 135);
        cfg.set_ui_text_scale_factor(f32::NAN);
        assert_eq!(cfg.ui_text_scale_pct, 100);
        cfg.set_ui_text_scale_factor(2.4);
        assert_eq!(cfg.ui_text_scale_pct, 150);

        // Normal motion clamps negative/non-finite to 0.0 and caps extreme durations.
        assert!(!cfg.reduced_motion);
        assert_eq!(cfg.effective_animation_duration_secs(-0.2), 0.0);
        assert_eq!(cfg.effective_animation_duration_secs(f32::NAN), 0.0);
        assert_eq!(cfg.effective_animation_duration_secs(f32::INFINITY), 0.0);
        assert!((cfg.effective_animation_duration_secs(0.25) - 0.25).abs() <= 1e-6);
        assert_eq!(cfg.effective_animation_duration_secs(99.0), MAX_ANIMATION_DURATION_SECS);
        assert!((cfg.effective_motion_factor(0.6) - 0.6).abs() <= 1e-6);
        assert_eq!(cfg.effective_motion_factor(2.5), 1.0);
        assert_eq!(cfg.effective_motion_factor(f32::NAN), 0.0);

        // Reduced motion strictly zeroes animation duration and motion amplitude.
        cfg.reduced_motion = true;
        assert_eq!(cfg.effective_animation_duration_secs(0.25), 0.0);
        assert_eq!(cfg.effective_animation_duration_secs(1.5), 0.0);
        assert_eq!(cfg.effective_motion_factor(1.0), 0.0);
        assert_eq!(cfg.effective_motion_factor(0.5), 0.0);

        // Negative zero strength normalizes cleanly to +0.0.
        let zero = clamp_colorblind_strength(-0.0);
        assert_eq!(zero, 0.0);
        assert!(zero.is_sign_positive());
    }
}
