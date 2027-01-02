//! Steam Game Mode accessibility settings configuration and localized labels.
//!
//! The persistent domain is pure and portable; the reader submodule isolates
//! optional Linux process I/O on its background worker.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) mod reader;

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

// Shared, pure policy compiled from the same source by native and headless painters.
/// Voice permission is independent of the legacy visual screen-reader hints.
/// Store it inside the existing opaque JSON map so old struct literals and
/// future sibling settings keep their exact persistence format.
const READER_SETTINGS_KEY: &str = "screen_reader_settings";

/// Reader voice preference is a stable local whitelist, independent of the
/// interface locale and of any arbitrary provider/user-supplied string.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ReaderLanguage {
    #[default]
    Auto,
    SimplifiedChinese,
    English,
    French,
    Russian,
    Spanish,
}

impl ReaderLanguage {
    pub(crate) const ALL: [Self; 6] = [
        Self::Auto, Self::SimplifiedChinese, Self::English,
        Self::French, Self::Russian, Self::Spanish,
    ];

    pub(crate) const fn wire(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::SimplifiedChinese => "zh-CN",
            Self::English => "en",
            Self::French => "fr",
            Self::Russian => "ru",
            Self::Spanish => "es",
        }
    }

    fn from_wire(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|language| language.wire() == value)
    }

    pub(crate) const fn resolve(self, interface: i18n::Lang) -> i18n::Lang {
        match self {
            Self::Auto => interface,
            Self::SimplifiedChinese => i18n::Lang::SimplifiedChinese,
            Self::English => i18n::Lang::English,
            Self::French => i18n::Lang::French,
            Self::Russian => i18n::Lang::Russian,
            Self::Spanish => i18n::Lang::Spanish,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReaderSettings {
    pub(crate) enabled: bool,
    pub(crate) volume: u8,
    pub(crate) rate: u8,
    pub(crate) pitch: u8,
    pub(crate) language: ReaderLanguage,
}

impl Default for ReaderSettings {
    fn default() -> Self {
        Self { enabled: false, volume: 100, rate: 50, pitch: 50, language: ReaderLanguage::Auto }
    }
}

impl ReaderSettings {
    fn bounded(self) -> Self {
        Self {
            enabled: self.enabled,
            volume: self.volume.min(100),
            rate: self.rate.min(100),
            pitch: self.pitch.min(100),
            language: self.language,
        }
    }
}

#[path = "ui_text_scale.rs"]
mod ui_text_scale;
pub use self::ui_text_scale::{
    clamp_ui_text_scale_pct, DEFAULT_UI_TEXT_SCALE_PCT, MAX_UI_TEXT_SCALE_PCT,
    MIN_UI_TEXT_SCALE_PCT,
};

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

// Legacy accessibility files wrote X2_0 even when the fixed 1.5x lens
// had never been adjusted. Keep that wire field intact. An explicit choice
// lives alongside it, so an old automatic seed and a new 2x choice differ.
const MAGNIFIER_OVERRIDE: &str = "magnifier_zoom_override_pct";
pub(crate) const MAGNIFIER_ZOOM_STEPS: [u16; 3] = [150, 200, 300];

impl MagnifierZoom {
    fn from_pct(pct: u16) -> Option<Self> {
        match pct {
            150 => Some(Self::X1_5),
            200 => Some(Self::X2_0),
            300 => Some(Self::X3_0),
            _ => None,
        }
    }

    fn legacy_lens(self) -> Self {
        match self {
            Self::X2_0 => Self::X1_5,
            other => other,
        }
    }
}

/// Read the same bounded choice in the launcher, overlay, and display row.
/// Unknown future choices stay in the raw preferences on unrelated edits.
pub(crate) fn effective_magnifier_zoom(prefs: &AccessibilityConfig) -> f32 {
    let selection = prefs.opaque_fields.0.get(MAGNIFIER_OVERRIDE)
        .and_then(serde_json::Value::as_u64)
        .and_then(|pct| u16::try_from(pct).ok())
        .and_then(MagnifierZoom::from_pct)
        .unwrap_or_else(|| prefs.magnifier_zoom.legacy_lens());
    match selection {
        MagnifierZoom::X1_5 => 1.5,
        MagnifierZoom::X2_0 => 2.0,
        MagnifierZoom::X3_0 => 3.0,
    }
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

/// Top-level settings that this build does not interpret. Keep them opaque
/// so saving a view mode cannot discard preferences owned by another version.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct OpaqueAccessibilityFields(BTreeMap<String, serde_json::Value>);

impl std::fmt::Debug for OpaqueAccessibilityFields {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpaqueAccessibilityFields")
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
    #[serde(flatten)]
    pub(crate) opaque_fields: OpaqueAccessibilityFields,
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
            opaque_fields: Default::default(),
        }
    }
}

impl AccessibilityConfig {

    /// Apply only a supported slider stop to the candidate preferences.
    /// Returning to the previous lens removes only our explicit override.
    pub(crate) fn set_magnifier_zoom_pct(&mut self, pct: u16) -> bool {
        let Some(zoom) = MagnifierZoom::from_pct(pct) else { return false; };
        if zoom == self.magnifier_zoom.legacy_lens() {
            self.opaque_fields.0.remove(MAGNIFIER_OVERRIDE);
        } else {
            self.opaque_fields.0.insert(MAGNIFIER_OVERRIDE.to_owned(), pct.into());
        }
        true
    }

    /// Missing, malformed or legacy visual-hint data never grants speech.
    pub(crate) fn reader_settings(&self) -> ReaderSettings {
        let defaults = ReaderSettings::default();
        let Some(map) = self.opaque_fields.0.get(READER_SETTINGS_KEY).and_then(|v| v.as_object()) else {
            return defaults;
        };
        let number = |key: &str, fallback: u8| {
            map.get(key).and_then(|v| {
                v.as_i64().map(|n| n.clamp(0, 100) as u8)
                    .or_else(|| v.as_u64().map(|n| n.min(100) as u8))
            }).unwrap_or(fallback)
        };
        ReaderSettings {
            enabled: map.get("enabled").and_then(|v| v.as_bool()) == Some(true),
            volume: number("volume", defaults.volume),
            rate: number("rate", defaults.rate),
            pitch: number("pitch", defaults.pitch),
            // Older records and unrecognized future values safely use Auto.
            // Never forward a raw persisted value to the voice command.
            language: map.get("language").and_then(|v| v.as_str())
                .and_then(ReaderLanguage::from_wire).unwrap_or_default(),
        }
    }

    /// A real reader edit changes only effective fields selected by that
    /// edit. Missing values keep their read defaults without materializing
    /// them into the persisted delta. Preserve unrelated raw fields and hints.
    pub(crate) fn set_reader_settings(&mut self, settings: ReaderSettings) {
        let settings = settings.bounded();
        let before = self.reader_settings();
        // Preserve the explicit full-snapshot setter's compatibility behavior
        // when supplied an identical snapshot. Production reader save returns
        // before calling this setter for a no-op; real edits take the delta path.
        let full_snapshot = before == settings;
        let entry = self.opaque_fields.0.entry(READER_SETTINGS_KEY.to_owned())
            .or_insert_with(|| serde_json::Value::Object(Default::default()));
        if !entry.is_object() {
            *entry = serde_json::Value::Object(Default::default());
        }
        let map = entry.as_object_mut().expect("reader settings object");
        if full_snapshot || settings.enabled != before.enabled {
            map.insert("enabled".into(), serde_json::Value::Bool(settings.enabled));
        }
        if full_snapshot || settings.volume != before.volume {
            map.insert("volume".into(), settings.volume.into());
        }
        if full_snapshot || settings.rate != before.rate {
            map.insert("rate".into(), settings.rate.into());
        }
        if full_snapshot || settings.pitch != before.pitch {
            map.insert("pitch".into(), settings.pitch.into());
        }
        // An unknown future-language value resolves to Auto in this build,
        // but a sibling volume/rate/pitch edit must not erase it. Explicitly
        // selecting a known manual language does replace an unknown value.
        let unknown_language = map.get("language").is_some_and(|value|
            value.as_str().and_then(ReaderLanguage::from_wire).is_none());
        if (full_snapshot || settings.language != before.language)
            && (!unknown_language || settings.language != ReaderLanguage::Auto) {
            map.insert("language".into(), settings.language.wire().into());
        }
    }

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
    fn w38_view_save_round_trips_without_dropping_sibling_preferences() {
        use super::super::display_ergonomics::{
            ViewScalePreference as View, view_scale_preference,
        };
        use serde_json::json;

        for serialized_restore in [0.85_f64, 1.0, 1.25, 1.5] {
            let restore = serialized_restore as f32;
            let mut expected = json!({
                "high_contrast": true,
                "reduced_motion": true,
                "ui_text_scale_pct": 125,
                "colorblind_mode": "deuteranopia",
                "colorblind_strength": 0.625,
                "magnifier_zoom": "3.0x",
                "screen_reader_hints": true,
                "future_appearance": {"layout": ["synthetic", 7, null], "enabled": false},
            });
            let manual = View::Manual(restore);
            let mut cfg = AccessibilityConfig::from_json(&expected.to_string()).unwrap();
            // The old schema has only the legacy manual input. Leaving V unset
            // must still omit the field, not persist a made-up mode.
            assert_eq!(view_scale_preference(&cfg, restore), Some(manual));
            let old: serde_json::Value =
                serde_json::from_str(&cfg.to_json_pretty().unwrap()).unwrap();
            assert_eq!(old, expected);

            for text in [150, 100, 125] {
                let previous_text = cfg.ui_text_scale_pct;
                let auto = view_scale_preference(&cfg, restore)
                    .unwrap()
                    .request_auto(true)
                    .unwrap();
                assert_eq!(auto.effective_multiplier(), 1.0);
                cfg.ui_view_scale = Some(auto);
                expected["ui_view_scale"] = json!({"auto": {"restore": serialized_restore}});

                let saved_auto = cfg.to_json_pretty().unwrap();
                let raw: serde_json::Value = serde_json::from_str(&saved_auto).unwrap();
                assert_eq!(raw, expected);
                // Reopen with a different legacy input as after process restart.
                cfg = AccessibilityConfig::from_json(&saved_auto).unwrap();
                assert_eq!(view_scale_preference(&cfg, 1.0), Some(auto));
                assert_eq!(cfg.ui_text_scale_pct, previous_text);

                cfg.set_ui_text_scale_pct(text);
                expected["ui_text_scale_pct"] = json!(text);
                let saved_text = cfg.to_json_pretty().unwrap();
                let raw: serde_json::Value = serde_json::from_str(&saved_text).unwrap();
                assert_eq!(raw, expected);
                cfg = AccessibilityConfig::from_json(&saved_text).unwrap();
                assert_eq!(cfg.ui_text_scale_factor(), f32::from(text) / 100.0);
                assert_eq!(cfg.ui_view_scale, Some(auto));

                let restored = view_scale_preference(&cfg, 1.0)
                    .unwrap()
                    .request_auto(false)
                    .unwrap();
                assert_eq!(restored, manual);
                cfg.ui_view_scale = Some(restored);
                expected["ui_view_scale"] = json!({"manual": serialized_restore});
                let saved_manual = cfg.to_json_pretty().unwrap();
                let raw: serde_json::Value = serde_json::from_str(&saved_manual).unwrap();
                assert_eq!(raw, expected);
                cfg = AccessibilityConfig::from_json(&saved_manual).unwrap();
                assert_eq!(cfg.ui_text_scale_pct, text);
                assert_eq!(view_scale_preference(&cfg, 1.0), Some(manual));
            }
        }
    }

    #[test]
    fn w52_lens_legacy_and_explicit_two_x_have_distinct_reversible_wire_values() {
        use super::super::display_ergonomics::merge_preference_fields;
        use serde_json::json;

        assert_eq!(effective_magnifier_zoom(&AccessibilityConfig::default()), 1.5);
        assert_eq!(MAGNIFIER_ZOOM_STEPS, [150, 200, 300]);
        for (seed, initial) in [
            (json!({}), 150),
            (json!({"magnifier_zoom":"1.5x"}), 150),
            (json!({"magnifier_zoom":"2.0x"}), 150),
            (json!({"magnifier_zoom":"3.0x"}), 300),
        ] {
            let mut raw = seed;
            raw["ui_text_scale_pct"] = json!(125);
            raw["ui_view_scale"] = json!({"auto":{"restore":1.5}});
            raw[READER_SETTINGS_KEY] = json!({"enabled":false,"future":null});
            raw["future_layout"] = json!([4,"fixture"]);
            let original = raw.clone();
            let mut live = AccessibilityConfig::from_json(&raw.to_string()).unwrap();
            assert_eq!(effective_magnifier_zoom(&live), f32::from(initial) / 100.0);
            for pct in [200, 300, 150, 200, initial] {
                let mut desired = live.clone();
                assert!(desired.set_magnifier_zoom_pct(pct));
                // The production field merge must handle both insertion and
                // removal, including a sparse file without a legacy field.
                live = merge_preference_fields(&live, &desired, &live, &mut raw).unwrap();
                assert_eq!(live, desired);
                assert_eq!(raw.get("magnifier_zoom"), original.get("magnifier_zoom"));
                let loaded = AccessibilityConfig::from_json(&raw.to_string()).unwrap();
                assert_eq!(effective_magnifier_zoom(&loaded), f32::from(pct) / 100.0);
                let mut untouched = raw.clone();
                untouched.as_object_mut().unwrap().remove(MAGNIFIER_OVERRIDE);
                assert_eq!(untouched, original);
            }
            assert_eq!(raw, original);
        }
    }

    #[test]
    fn w52_lens_rejects_unknown_stops_and_conflicting_edits_keeps_siblings() {
        use super::super::display_ergonomics::merge_preference_fields;
        use serde_json::json;

        for value in [json!(65536 + 200), json!(-1), json!(180), json!("200"), json!({"future":2})] {
            let mut cfg = AccessibilityConfig::from_json(&json!({(MAGNIFIER_OVERRIDE):value}).to_string()).unwrap();
            assert_eq!(effective_magnifier_zoom(&cfg), 1.5);
            let before = cfg.clone();
            for bad in [0, 100, 149, 151, 199, 201, 250, 301, u16::MAX] {
                assert!(!cfg.set_magnifier_zoom_pct(bad));
                assert_eq!(cfg, before);
            }
            cfg.high_contrast = true;
            let saved: serde_json::Value = serde_json::from_str(&cfg.to_json_pretty().unwrap()).unwrap();
            assert_eq!(saved[MAGNIFIER_OVERRIDE], value);
        }

        let expected = AccessibilityConfig::default();
        let mut desired = expected.clone();
        assert!(desired.set_magnifier_zoom_pct(200));
        let mut disk = expected.clone();
        disk.reduced_motion = true;
        let mut raw = serde_json::to_value(&disk).unwrap();
        let merged = merge_preference_fields(&expected, &desired, &disk, &mut raw).unwrap();
        assert!(merged.reduced_motion);
        assert_eq!(effective_magnifier_zoom(&merged), 2.0);

        assert!(disk.set_magnifier_zoom_pct(300));
        let mut raw = serde_json::to_value(&disk).unwrap();
        let conflict = merge_preference_fields(&expected, &desired, &disk, &mut raw).unwrap_err();
        assert_eq!(conflict.kind(), std::io::ErrorKind::WouldBlock);
        assert_eq!(raw, serde_json::to_value(&disk).unwrap());
    }

    #[test]
    fn w38_unknown_field_passthrough_keeps_existing_seed_shape_when_empty() {
        // Synthetic canonical 269-byte Auto seed; no real seed or user path.
        let seed = r#"{
  "high_contrast": false,
  "reduced_motion": false,
  "ui_text_scale_pct": 125,
  "ui_view_scale": {
    "auto": {
      "restore": 1.5
    }
  },
  "colorblind_mode": "none",
  "colorblind_strength": 1.0,
  "magnifier_zoom": "2.0x",
  "screen_reader_hints": false
}"#;
        assert_eq!(seed.len(), 269);
        let auto = AccessibilityConfig::from_json(seed).unwrap();
        assert_eq!(auto.to_json_pretty().unwrap(), seed);

        let mut legacy = auto;
        legacy.ui_view_scale = None;
        let legacy_wire = legacy.to_json_pretty().unwrap();
        assert!(!legacy_wire.contains("ui_view_scale"));
        assert!(!legacy_wire.contains("opaque_fields"));
        assert_eq!(AccessibilityConfig::from_json(&legacy_wire).unwrap(), legacy);
    }


    #[test]
    fn w50_reader_permission_defaults_and_opaque_json_round_trip() {
        use serde_json::json;
        let cfg = AccessibilityConfig::from_json(r#"{"screen_reader_hints":true}"#).unwrap();
        assert_eq!(cfg.reader_settings(), ReaderSettings::default());
        assert!(cfg.screen_reader_hints);
        assert!(!cfg.to_json_pretty().unwrap().contains(READER_SETTINGS_KEY));
        for malformed in [json!(true), json!("true"), json!({"enabled":"true"}), json!({"enabled":1})] {
            let raw = json!({(READER_SETTINGS_KEY): malformed, "screen_reader_hints": true});
            let cfg = AccessibilityConfig::from_json(&raw.to_string()).unwrap();
            assert!(!cfg.reader_settings().enabled);
        }
        let raw = json!({
            "screen_reader_hints": true,
            "unrelated_future": {"x":[1,2,3]},
            "screen_reader_settings": {"enabled":true, "volume":-20, "rate":255,
                                       "pitch":"30", "future_voice":"synthetic"}
        });
        let mut cfg = AccessibilityConfig::from_json(&raw.to_string()).unwrap();
        assert_eq!(cfg.reader_settings(), ReaderSettings { enabled: true, volume: 0, rate: 100, pitch: 50, language: ReaderLanguage::Auto });
        cfg.set_reader_settings(ReaderSettings { enabled: false, volume: 255, rate: 33, pitch: 0, language: ReaderLanguage::Auto });
        let encoded = cfg.to_json_pretty().unwrap();
        let saved: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(saved["unrelated_future"], raw["unrelated_future"]);
        assert_eq!(saved["screen_reader_settings"]["future_voice"], "synthetic");
        assert!(cfg.screen_reader_hints);
        assert_eq!(AccessibilityConfig::from_json(&encoded).unwrap().reader_settings(),
            ReaderSettings { enabled: false, volume: 100, rate: 33, pitch: 0, language: ReaderLanguage::Auto });
    }


    #[test]
    fn m52n_reader_sparse_enable_disable_reload_keeps_missing_and_explicit_off_distinct() {
        use super::super::display_ergonomics::merge_preference_fields;
        use serde_json::json;
        let cfg = |value: &serde_json::Value| AccessibilityConfig::from_json(&value.to_string()).unwrap();
        let mut wire = json!({"screen_reader_hints":true,"ui_text_scale_pct":145,
            "screen_reader_settings":{"volume":0,"rate":37,"future_reader":{"schema":2}},
            "unknown_appearance":{"mode":3}});
        let initial = cfg(&wire);
        assert!(!initial.reader_settings().enabled);
        assert!(wire[READER_SETTINGS_KEY].get("enabled").is_none());
        assert_eq!(initial.reader_settings().volume,0);
        assert_eq!(initial.reader_settings().pitch,50);
        // The toggle is the only real edit; absent pitch/language are not
        // explicit default selections and zero volume stays exactly zero.
        for enabled in [true,false,true] {
            let before = cfg(&wire);
            let mut desired = before.clone();
            desired.set_reader_settings(ReaderSettings { enabled, ..before.reader_settings() });
            let mut saved = wire.clone();
            let returned = merge_preference_fields(&before,&desired,&before,&mut saved).unwrap();
            wire[READER_SETTINGS_KEY]["enabled"] = json!(enabled);
            assert_eq!(saved,wire);
            let reloaded = AccessibilityConfig::from_json(&returned.to_json_pretty().unwrap()).unwrap();
            assert_eq!(reloaded.reader_settings(),ReaderSettings {
                enabled,volume:0,rate:37,pitch:50,language:ReaderLanguage::Auto });
            assert_eq!(reloaded.ui_text_scale_pct,145);
            assert!(reloaded.screen_reader_hints);
        }

        // An independent fresh configuration has no reader object. A manual
        // language choice while disabled must not turn missing permission into
        // an explicit false nor persist any default audio sliders.
        let mut second = json!({"ui_text_scale_pct":117,"screen_reader_hints":false});
        let before = cfg(&second);
        assert_eq!(before.reader_settings(),ReaderSettings::default());
        let mut desired = before.clone();
        desired.set_reader_settings(ReaderSettings { language:ReaderLanguage::French,..before.reader_settings() });
        let returned = merge_preference_fields(&before,&desired,&before,&mut second).unwrap();
        assert_eq!(second[READER_SETTINGS_KEY],json!({"language":"fr"}));
        assert!(!returned.reader_settings().enabled);
        assert_eq!(returned.reader_settings().language.resolve(i18n::Lang::SimplifiedChinese),i18n::Lang::French);
        assert_eq!(returned.ui_text_scale_pct,117);

        // A text-only edit has no authority to create or reset reader fields.
        let before = cfg(&second);
        let mut desired = before.clone();
        desired.set_ui_text_scale_pct(123);
        let merged = merge_preference_fields(&before,&desired,&before,&mut second).unwrap();
        assert_eq!(second[READER_SETTINGS_KEY],json!({"language":"fr"}));
        assert_eq!(merged.reader_settings(),before.reader_settings());
        assert_eq!(merged.ui_text_scale_pct,123);
    }

    #[test]
    fn m52n_reader_sparse_delta_preserves_sibling_after_reloaded_readback() {
        use super::super::display_ergonomics::merge_preference_fields;
        use serde_json::json;
        let cfg = |value: &serde_json::Value| AccessibilityConfig::from_json(&value.to_string()).unwrap();
        let mut wire = json!({"ui_text_scale_pct":130,
            "screen_reader_settings":{"enabled":true,"rate":31,"language":{"future":7},"extra":null}});
        let painted = cfg(&wire);
        let mut desired = painted.clone();
        desired.set_reader_settings(ReaderSettings { rate:68,..painted.reader_settings() });
        // The volume was absent at paint. A different editor records a
        // real value during save. A synthetic default-volume write would
        // make this unrelated edit conflict or overwrite that selection.
        wire[READER_SETTINGS_KEY]["volume"] = json!(47);
        wire["ui_text_scale_pct"] = json!(139);
        let latest = cfg(&wire);
        let mut merged_wire = wire.clone();
        let result = merge_preference_fields(&painted,&desired,&latest,&mut merged_wire).unwrap();
        wire[READER_SETTINGS_KEY]["rate"] = json!(68);
        assert_eq!(merged_wire,wire);
        let reloaded = cfg(&merged_wire);
        assert_eq!(result,reloaded);
        assert_eq!(reloaded.reader_settings(),ReaderSettings {
            enabled:true,volume:47,rate:68,pitch:50,language:ReaderLanguage::Auto });
        assert_eq!(reloaded.ui_text_scale_pct,139);
        assert_eq!(merged_wire[READER_SETTINGS_KEY]["language"],json!({"future":7}));
        assert!(merged_wire[READER_SETTINGS_KEY].get("pitch").is_none());

        // A genuinely stale change to the *same* selected field still fails.
        let mut changed_same = wire.clone();
        changed_same[READER_SETTINGS_KEY]["rate"] = json!(92);
        let now = cfg(&changed_same);
        let mut scratch = changed_same.clone();
        assert_eq!(merge_preference_fields(&painted,&desired,&now,&mut scratch).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock);
        assert_eq!(changed_same[READER_SETTINGS_KEY]["rate"],92);
    }

    #[test]
    fn w50_reader_language_is_independent_and_legacy_values_stay_intact() {
        use serde_json::json;
        let new = AccessibilityConfig::default();
        assert_eq!(new.reader_settings(), ReaderSettings {
            enabled: false, volume: 100, rate: 50, pitch: 50, language: ReaderLanguage::Auto
        });
        let raw = json!({
            "screen_reader_hints":true, "future_sibling":{"keep":7},
            "screen_reader_settings":{"enabled":true,"volume":80,"rate":32,"pitch":74}
        });
        let mut cfg = AccessibilityConfig::from_json(&raw.to_string()).unwrap();
        assert_eq!(cfg.reader_settings().volume, 80); // do not migrate saved 80 to new 100
        for language in ReaderLanguage::ALL {
            let mut selected = cfg.reader_settings();
            selected.language = language;
            cfg.set_reader_settings(selected);
            let encoded = cfg.to_json_pretty().unwrap();
            let wire: serde_json::Value = serde_json::from_str(&encoded).unwrap();
            assert_eq!(wire["screen_reader_settings"]["language"], language.wire());
            assert_eq!(wire["future_sibling"], raw["future_sibling"]);
            cfg = AccessibilityConfig::from_json(&encoded).unwrap();
            assert_eq!(cfg.reader_settings(), selected);
            assert_eq!(selected.volume, 80);
            assert_eq!((selected.rate, selected.pitch), (32, 74));
        }
        for value in [json!("future-voice"), json!("-v bad"), json!({"version":2}), json!(null)] {
            let raw = json!({"screen_reader_settings":{"language":value,"volume":41,"future":7}});
            let mut cfg = AccessibilityConfig::from_json(&raw.to_string()).unwrap();
            let mut selected = cfg.reader_settings();
            assert_eq!(selected.language, ReaderLanguage::Auto);
            selected.rate = 22;
            cfg.set_reader_settings(selected);
            let saved: serde_json::Value = serde_json::from_str(&cfg.to_json_pretty().unwrap()).unwrap();
            assert_eq!(saved["screen_reader_settings"]["language"], raw["screen_reader_settings"]["language"]);
            assert_eq!(saved["screen_reader_settings"]["future"], 7);
            selected.language = ReaderLanguage::French;
            cfg.set_reader_settings(selected);
            assert_eq!(cfg.reader_settings(), selected);
        }
        for interface in i18n::Lang::ALL {
            assert_eq!(ReaderLanguage::Auto.resolve(interface), interface);
            for (manual, expected) in [
                (ReaderLanguage::SimplifiedChinese, i18n::Lang::SimplifiedChinese),
                (ReaderLanguage::English, i18n::Lang::English),
                (ReaderLanguage::French, i18n::Lang::French),
                (ReaderLanguage::Russian, i18n::Lang::Russian),
                (ReaderLanguage::Spanish, i18n::Lang::Spanish),
            ] {
                assert_eq!(manual.resolve(interface), expected);
            }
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
            ..Default::default()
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

    #[test]
    fn m49c_text_default_rejects_late_edit_and_keeps_reader_on_fresh_reset() {
        use super::super::display_ergonomics::merge_preference_fields;
        use serde_json::json;

        let initial = json!({
            "ui_text_scale_pct": 135,
            "ui_view_scale": {"auto": {"restore": 1.25}},
            "screen_reader_hints": true,
            "screen_reader_settings": {
                "enabled": true, "language": "fr", "volume": 46, "rate": 37, "pitch": 69,
                "future_reader": {"profile": [1, 2, null]}
            },
            "future_appearance": {"layout": 4}
        });
        let from_value = |value: &serde_json::Value| {
            AccessibilityConfig::from_json(&value.to_string()).unwrap()
        };
        let painted = from_value(&initial);
        let mut late_default = painted.clone();
        late_default.set_ui_text_scale_pct(DEFAULT_UI_TEXT_SCALE_PCT);

        let mut confirmed = initial.clone();
        confirmed["ui_text_scale_pct"] = json!(145);
        confirmed[READER_SETTINGS_KEY]["pitch"] = json!(56);
        let latest = from_value(&confirmed);
        assert_eq!(
            merge_preference_fields(&painted, &late_default, &latest, &mut confirmed.clone())
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(from_value(&confirmed).ui_text_scale_pct, 145);
        assert_eq!(from_value(&confirmed).reader_settings().pitch, 56);

        let fresh = from_value(&confirmed);
        let mut desired = fresh.clone();
        desired.set_ui_text_scale_pct(DEFAULT_UI_TEXT_SCALE_PCT);
        // An independent reader edit between paint and save must survive.
        confirmed[READER_SETTINGS_KEY]["language"] = json!("es");
        let observed = from_value(&confirmed);
        let mut saved = confirmed.clone();
        let actual = merge_preference_fields(&fresh, &desired, &observed, &mut saved).unwrap();
        confirmed["ui_text_scale_pct"] = json!(DEFAULT_UI_TEXT_SCALE_PCT);
        assert_eq!(saved, confirmed);
        assert_eq!(actual.ui_text_scale_factor(), 1.0);
        assert_eq!(actual.reader_settings(), observed.reader_settings());
        assert_eq!(actual.ui_view_scale, observed.ui_view_scale);
    }

    #[test]
    fn m49c_reader_default_steps_do_not_grant_or_replace_unrelated_preferences() {
        use super::super::display_ergonomics::merge_preference_fields;
        use serde_json::json;

        for enabled in [true, false] {
            let mut wire = json!({
                "ui_text_scale_pct": 142,
                "screen_reader_hints": !enabled,
                "screen_reader_settings": {
                    "enabled": enabled, "language": {"future_language": 3},
                    "volume": 38, "rate": 71, "pitch": 62, "future_reader": [8, null]
                },
                "future_appearance": {"layout": 8}
            });
            let from_value = |value: &serde_json::Value| {
                AccessibilityConfig::from_json(&value.to_string()).unwrap()
            };
            let before = from_value(&wire);
            let defaults = ReaderSettings::default();
            let current_reader = before.reader_settings();
            assert_eq!(current_reader.language, ReaderLanguage::Auto);
            let mut reset = before.clone();
            reset.set_reader_settings(ReaderSettings {
                volume: defaults.volume,
                rate: defaults.rate,
                pitch: defaults.pitch,
                ..current_reader
            });

            wire[READER_SETTINGS_KEY]["volume"] = json!(54);
            wire["ui_text_scale_pct"] = json!(148);
            let current = from_value(&wire);
            let mut scratch = wire.clone();
            assert_eq!(
                merge_preference_fields(&before, &reset, &current, &mut scratch)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::WouldBlock
            );
            assert_eq!(from_value(&wire).reader_settings().volume, 54);
            assert_eq!(from_value(&wire).reader_settings().rate, 71);

            let mut fresh = current.clone();
            fresh.set_reader_settings(ReaderSettings {
                volume: defaults.volume,
                rate: defaults.rate,
                pitch: defaults.pitch,
                ..current.reader_settings()
            });
            let mut saved = wire.clone();
            let accepted = merge_preference_fields(&current, &fresh, &current, &mut saved).unwrap();
            wire[READER_SETTINGS_KEY]["volume"] = json!(defaults.volume);
            wire[READER_SETTINGS_KEY]["rate"] = json!(defaults.rate);
            wire[READER_SETTINGS_KEY]["pitch"] = json!(defaults.pitch);
            assert_eq!(wire, saved);
            assert_eq!(accepted, from_value(&saved));
            assert_eq!(accepted.reader_settings().enabled, enabled);
            assert_eq!(accepted.screen_reader_hints, !enabled);
            assert_eq!(accepted.ui_text_scale_pct, 148);
        }
    }
}

#[cfg(test)]
mod m56c_display_text_style_tests {
    use super::*;
    use crate::bigpicture::{
        picture_scale, steam_ui::settings_paint as paint,
        system::display_ergonomics::{view_scale_preference, ViewScalePreference as V},
    };

    // Actual style/font layout on a 1.42-DPR egui surface, not a duplicated
    // arithmetic policy. Returning/previewing must not mutate the base
    // style, and T is applied once after the independent V picture scale.
    #[test]
    fn repeated_manual_auto_reopen_and_text_preview_keep_one_style_scale() {
        let ctx = egui::Context::default();
        let initial_style = ctx.global_style().text_styles.clone();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1353.0, 761.0));
        let dpr = 1.42;
        let manual = V::Manual(1.35);
        let auto = manual.request_auto(true).unwrap();
        let mut cfg = AccessibilityConfig::from_json(
            r#"{"ui_text_scale_pct":145,"ui_view_scale":{"manual":1.35},"future_appearance":{"keep":7}}"#
        ).unwrap();
        let mut first: std::collections::BTreeMap<(bool,u8), (f32,f32)> = Default::default();
        for _ in 0..4 {
            for mode in [manual, auto, auto.request_auto(false).unwrap(), auto] {
                cfg.ui_view_scale = Some(mode);
                for pct in [100, 125, 145, 150] {
                    cfg.set_ui_text_scale_pct(pct);
                    cfg = AccessibilityConfig::from_json(&cfg.to_json_pretty().unwrap()).unwrap();
                    assert_eq!(view_scale_preference(&cfg, 1.0), Some(mode));
                    assert_eq!(cfg.ui_text_scale_pct, pct);
                    assert_eq!(mode.manual_restore_value(), 1.35);
                    let input = || {
                        let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                        input
                    };
                    // Leave settings and enter it again. The real frame
                    // consumer owns texture deltas on every pass.
                    let mut out = ctx.run_ui(input(), |_| {});
                    textures.finish(&mut out);
                    let mut out = ctx.run_ui(input(), |ui| {
                        let ctx = ui.ctx();
                        assert!((ctx.pixels_per_point() - dpr).abs() < 0.001);
                        assert_eq!(ui.style().text_styles, initial_style);
                        paint::publish_native_text_scale(ctx, cfg.ui_text_scale_pct);
                        let page = picture_scale(screen, ctx.pixels_per_point(), 1.0, None,
                            mode.effective_multiplier(), true);
                        // The renderer receives an unmodified base egui style
                        // face, geometry scale V and the native T policy once.
                        let mut base = egui::TextStyle::Body.resolve(ui.style());
                        base.size *= page;
                        let text = paint::with_text_scale(base.clone(),
                            paint::text_scale_factor(paint::settings_text_scale_pct(ctx)));
                        assert!((text.size - base.size * cfg.ui_text_scale_factor()).abs() < 1e-5);
                        let galley = ui.painter().layout_no_wrap("Synthetic style probe".into(),
                            text.clone(), egui::Color32::WHITE);
                        let actual = (text.size * ctx.pixels_per_point(), galley.size().x * ctx.pixels_per_point());
                        assert!(actual.0 > 0.0 && actual.1 > 0.0);
                        let key = (mode.is_auto(), pct);
                        if let Some(prior) = first.get(&key) {
                            assert_eq!(actual, *prior, "reopened same V/T cannot accumulate scaling");
                        } else {
                            first.insert(key, actual);
                        }
                        paint::publish_settings_text_preview(ctx, Some(150));
                        let preview = paint::with_text_scale(base.clone(),
                            paint::text_scale_factor(paint::settings_text_scale_pct(ctx)));
                        assert!((preview.size - base.size * 1.5).abs() < 1e-5);
                        assert_eq!(paint::native_text_scale_pct(ctx), pct);
                        paint::publish_settings_text_preview(ctx, None);
                        assert_eq!(paint::settings_text_scale_pct(ctx), pct);
                        assert_eq!(ui.style().text_styles, initial_style);
                    });
                    textures.finish(&mut out);
                }
            }
        }
        assert_eq!(first.len(), 8);
        for mode in [false, true] {
            let small = first[&(mode,100)];
            let large = first[&(mode,150)];
            assert!((large.0 / small.0 - 1.5).abs() < 1e-5);
            assert!(large.1 > small.1);
        }
        assert_eq!(cfg.ui_view_scale, Some(auto));
        assert_eq!(cfg.ui_text_scale_pct, 150);
        assert_eq!(cfg.opaque_fields.0["future_appearance"], serde_json::json!({"keep":7}));
        assert_eq!(ctx.global_style().text_styles, initial_style);
    }
}
