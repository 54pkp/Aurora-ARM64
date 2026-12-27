//! Steam Game Mode accessibility settings configuration and localized labels.
//!
//! Pure, portable domain logic with no platform-specific I/O so it compiles and
//! tests identically on Linux ARM64 and Windows.

use serde::{Deserialize, Serialize};

/// Resolves **fixed** labels requested for a specific language. Production UI
/// calls use the normal `t!` lookup. The i18n crate only exposes the current
/// language; compatibility accessors (some of them const) must not mutate it.
/// These particular catalog values are plain single-line strings. The
/// all-language parity test checks them against the canonical TOML translator.
pub(crate) const fn fixed_label(lang: i18n::Lang, key: &'static str) -> &'static str {
    let src = match lang {
        i18n::Lang::English => "",
        i18n::Lang::French => include_str!("../../../../../crates/i18n/locales/fr.toml"),
        i18n::Lang::Spanish => include_str!("../../../../../crates/i18n/locales/es.toml"),
        i18n::Lang::Russian => include_str!("../../../../../crates/i18n/locales/ru.toml"),
        i18n::Lang::SimplifiedChinese => include_str!("../../../../../crates/i18n/locales/zh-CN.toml"),
    };
    let bytes = src.as_bytes();
    let k = key.as_bytes();
    let mut end = bytes.len();
    // New catalog entries are normally appended. All indices returned below
    // are at ASCII delimiters, hence valid UTF-8 boundaries.
    while end > 0 {
        let mut start = end;
        while start > 0 && bytes[start - 1] != b'\n' { start -= 1; }
        let mut last = end;
        while last > start && matches!(bytes[last - 1], b'\r' | b' ' | b'\t') { last -= 1; }
        if last > start + k.len() + 5 && bytes[start] == b'"' && bytes[last - 1] == b'"' {
            let mut n = 0;
            while n < k.len() && bytes[start + 1 + n] == k[n] { n += 1; }
            let mut p = start + 1 + n;
            if n == k.len() && bytes[p] == b'"' {
                p += 1;
                while p < last && matches!(bytes[p], b' ' | b'\t') { p += 1; }
                if p < last && bytes[p] == b'=' {
                    p += 1;
                    while p < last && matches!(bytes[p], b' ' | b'\t') { p += 1; }
                    if p + 1 < last && bytes[p] == b'"' {
                        return src.split_at(last - 1).0.split_at(p + 1).1;
                    }
                }
            }
        }
        end = start.saturating_sub(1);
    }
    // Match the translator's English fallback, including context-tagged keys.
    let mut i = 0;
    while i < k.len() && k[i] != b'|' { i += 1; }
    key.split_at(i).0
}

/// Old const accessors take an explicit locale and cannot call the runtime
/// translator. Resolve their literals from that same catalog at compile time:
/// selecting a language costs one match, even inside a per-frame settings row.
macro_rules! const_label {
    ($lang:expr, t!($key:literal)) => {{
        use i18n::Lang::*;
        use crate::bigpicture::system::accessibility::fixed_label as get;
        match $lang {
            English => const { get(English, $key) },
            Spanish => const { get(Spanish, $key) },
            French => const { get(French, $key) },
            Russian => const { get(Russian, $key) },
            SimplifiedChinese => const { get(SimplifiedChinese, $key) },
        }
    }};
}
pub(crate) use const_label;

/// Only explicit off-screen language requests use the compatibility path.
/// Literal keys remain visible to the repository's translation-coverage scan.
macro_rules! label_for {
    ($lang:expr, t!($key:literal)) => {{
        let requested = $lang;
        if requested == i18n::language() {
            i18n::t!($key)
        } else {
            crate::bigpicture::system::accessibility::fixed_label(requested, $key)
        }
    }};
}
pub(crate) use label_for;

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

    /// Const compatibility accessor for an explicitly Chinese label.
    pub const fn label_zh_cn(self) -> &'static str {
        self.from_catalog(i18n::Lang::SimplifiedChinese)
    }

    #[cfg(test)]
    const fn catalog_key(self) -> &'static str {
        match self {
            Self::None => "None|colorblind filter",
            _ => self.label_en(),
        }
    }

    /// Localize for the requested language without changing the process locale.
    pub const fn label(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::English => self.label_en(),
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            other => self.from_catalog(other),
        }
    }

    const fn from_catalog(self, lang: i18n::Lang) -> &'static str {
        match self {
            Self::None => const_label!(lang, t!("None|colorblind filter")),
            Self::Protanopia => const_label!(lang, t!("Protanopia (Red-Weak)")),
            Self::Deuteranopia => const_label!(lang, t!("Deuteranopia (Green-Weak)")),
            Self::Tritanopia => const_label!(lang, t!("Tritanopia (Blue-Yellow)")),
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

/// UI labels for the Steam Game Mode Accessibility settings screen.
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

    pub const ZH_CN: Self = Self::from_catalog(i18n::Lang::SimplifiedChinese);

    const fn from_catalog(lang: i18n::Lang) -> Self {
        Self {
            high_contrast: const_label!(lang, t!("High Contrast")),
            reduced_motion: const_label!(lang, t!("Reduce Motion")),
            ui_text_scale: const_label!(lang, t!("UI Text Scale")),
            colorblind_filter: const_label!(lang, t!("Colorblind Filter")),
        }
    }

    pub const fn for_lang(lang: i18n::Lang) -> Self {
        match lang {
            i18n::Lang::English => Self::EN,
            i18n::Lang::SimplifiedChinese => Self::ZH_CN,
            other => Self::from_catalog(other),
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
    /// The single persisted Interface/QAM view mode; old files have no mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ui_view_scale: Option<super::display_ergonomics::ViewScalePreference>,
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
            ui_view_scale: None,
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
    fn accessibility_labels_match_the_selected_catalog_without_changing_it() {
        for active in i18n::Lang::ALL {
            crate::builtin::with_language(active, || {
                for mode in ColorblindFilterMode::ALL {
                    let canonical = i18n::tr(mode.catalog_key());
                    assert_eq!(mode.label(active), canonical);
                    assert_eq!(fixed_label(active, mode.catalog_key()), canonical);
                    assert_eq!(mode.label(i18n::Lang::English), mode.label_en());
                    assert_eq!(mode.label(i18n::Lang::SimplifiedChinese), mode.label_zh_cn());
                }
                // Also catch an accidentally missing or English-only catalog entry;
                // equality with the translator alone would accept its fallback.
                let expected = match active {
                    i18n::Lang::English => "Protanopia (Red-Weak)",
                    i18n::Lang::SimplifiedChinese => "红色盲（红弱）",
                    i18n::Lang::Spanish => "Protanopia (déficit de rojo)",
                    i18n::Lang::French => "Protanopie (déficience du rouge)",
                    i18n::Lang::Russian => "Протанопия (слабое восприятие красного)",
                };
                assert_eq!(ColorblindFilterMode::Protanopia.label(active), expected);
                let labels = AccessibilityLabels::for_lang(active);
                for (key, actual) in [
                    ("High Contrast", labels.high_contrast),
                    ("Reduce Motion", labels.reduced_motion),
                    ("UI Text Scale", labels.ui_text_scale),
                    ("Colorblind Filter", labels.colorblind_filter),
                ] {
                    assert_eq!(actual, i18n::tr(key));
                    assert_eq!(fixed_label(active, key), actual);
                }
                assert_eq!(i18n::language(), active);
            });
        }
    }

    #[test]
    fn serde_json_round_trip_and_sanitization() {
        let cfg = AccessibilityConfig {
            high_contrast: true,
            reduced_motion: true,
            ui_text_scale_pct: 135,
            ui_view_scale: Some(crate::bigpicture::system::display_ergonomics::ViewScalePreference::Auto { restore: 1.15 }),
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
        assert_eq!(cleaned.ui_view_scale, None);
        assert_eq!(cleaned.colorblind_mode, ColorblindFilterMode::Tritanopia);
        assert_eq!(cleaned.colorblind_strength, 1.0);
        assert_eq!(cleaned.magnifier_zoom, MagnifierZoom::X1_5);
        assert!(!cleaned.screen_reader_hints);
    }
}
