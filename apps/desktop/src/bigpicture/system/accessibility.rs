//! Steam Game Mode accessibility settings configuration and localized labels.
//!
//! Pure, portable domain logic with no platform-specific I/O so it compiles and
//! tests identically on Linux ARM64 and Windows.

use serde::{Deserialize, Serialize};

/// Minimum supported Big Picture UI text scale percentage.
pub const MIN_UI_TEXT_SCALE_PCT: u8 = 100;
/// Maximum supported Big Picture UI text scale percentage.
pub const MAX_UI_TEXT_SCALE_PCT: u8 = 150;
/// Default Big Picture UI text scale percentage.
pub const DEFAULT_UI_TEXT_SCALE_PCT: u8 = 100;

/// Minimum colorblind compensation strength (identity matrix).
pub const MIN_COLORBLIND_STRENGTH: f32 = 0.0;
/// Maximum colorblind compensation strength (full Daltonization matrix).
pub const MAX_COLORBLIND_STRENGTH: f32 = 1.0;
/// Default colorblind compensation strength when a filter mode is selected.
pub const DEFAULT_COLORBLIND_STRENGTH: f32 = 1.0;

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
}

/// Magnification zoom level persisted in [`AccessibilityConfig`].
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

/// UI labels for the Steam Game Mode Accessibility settings screen (`en` and `zh-CN`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessibilityLabels {
    pub high_contrast: &'static str,
    pub reduced_motion: &'static str,
    pub ui_text_scale: &'static str,
    pub colorblind_filter: &'static str,
}

impl AccessibilityLabels {
    /// English labels.
    pub const EN: Self = Self {
        high_contrast: "High Contrast",
        reduced_motion: "Reduce Motion",
        ui_text_scale: "UI Text Scale",
        colorblind_filter: "Colorblind Filter",
    };

    /// Simplified Chinese (`zh-CN`) labels.
    pub const ZH_CN: Self = Self {
        high_contrast: "高对比度",
        reduced_motion: "减弱动态效果",
        ui_text_scale: "界面文字缩放",
        colorblind_filter: "色盲滤镜",
    };

    /// Select labels for an [`i18n::Lang`] value.
    pub const fn for_lang(lang: i18n::Lang) -> Self {
        match lang {
            i18n::Lang::SimplifiedChinese => Self::ZH_CN,
            _ => Self::EN,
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

/// Clamp colorblind filter strength to `0.0..=1.0`, mapping `NaN` to `0.0`.
pub fn clamp_colorblind_strength(strength: f32) -> f32 {
    if strength.is_nan() {
        MIN_COLORBLIND_STRENGTH
    } else {
        let clamped = strength.clamp(MIN_COLORBLIND_STRENGTH, MAX_COLORBLIND_STRENGTH);
        if clamped == 0.0 { 0.0 } else { clamped }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        assert_eq!(clamp_colorblind_strength(-0.2), 0.0);
        assert_eq!(clamp_colorblind_strength(1.8), 1.0);
        assert_eq!(clamp_colorblind_strength(f32::NAN), 0.0);
        let zero = clamp_colorblind_strength(-0.0);
        assert_eq!(zero, 0.0);
        assert!(zero.is_sign_positive());
    }

    #[test]
    fn labels_zh_cn_and_en_coverage() {
        for mode in ColorblindFilterMode::ALL {
            assert!(!mode.label_en().is_empty());
            assert!(!mode.label_zh_cn().is_empty());
            assert_eq!(mode.label(i18n::Lang::English), mode.label_en());
            assert_eq!(mode.label(i18n::Lang::SimplifiedChinese), mode.label_zh_cn());
        }

        let en = AccessibilityLabels::for_lang(i18n::Lang::English);
        let zh = AccessibilityLabels::for_lang(i18n::Lang::SimplifiedChinese);
        assert_ne!(en.high_contrast, zh.high_contrast);
        assert_ne!(en.reduced_motion, zh.reduced_motion);
        assert_ne!(en.ui_text_scale, zh.ui_text_scale);
        assert_ne!(en.colorblind_filter, zh.colorblind_filter);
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
    }
}
