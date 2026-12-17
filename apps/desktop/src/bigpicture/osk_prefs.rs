//! On-screen keyboard (OSK) preferences and input language manager for
//! Big Picture / Steam Game Mode (Settings -> Keyboard parity).
//!
//! Keeps theme presets, docking / auto-avoid-focus positioning, scale &
//! opacity, dual-thumb typing, key repeat timing, enabled input languages,
//! and local-only Pinyin privacy flags in a self-contained, serializable
//! structure with strict bounds clamping and safe fallback deserialization.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// Minimum allowed OSK scale percentage.
pub const SCALE_PCT_MIN: u8 = 75;
/// Maximum allowed OSK scale percentage.
pub const SCALE_PCT_MAX: u8 = 125;
/// Default OSK scale percentage.
pub const DEFAULT_SCALE_PCT: u8 = 100;

/// Minimum allowed OSK opacity percentage.
pub const OPACITY_PCT_MIN: u8 = 60;
/// Maximum allowed OSK opacity percentage.
pub const OPACITY_PCT_MAX: u8 = 100;
/// Default OSK opacity percentage.
pub const DEFAULT_OPACITY_PCT: u8 = 92;

/// Minimum allowed dual-trackpad typing sensitivity percentage.
pub const TRACKPAD_SENSITIVITY_MIN: u8 = 50;
/// Maximum allowed dual-trackpad typing sensitivity percentage.
pub const TRACKPAD_SENSITIVITY_MAX: u8 = 200;
/// Default dual-trackpad typing sensitivity percentage.
pub const DEFAULT_TRACKPAD_SENSITIVITY_PCT: u8 = 100;

/// Filename under `$XDG_CONFIG_HOME/aurora/` for OSK preferences persistence.
pub const OSK_PREFS_FILENAME: &str = "osk_prefs.json";
/// Maximum size in bytes accepted when loading `osk_prefs.json`.
const MAX_PREFS_FILE_BYTES: u64 = 64 * 1024;

/// Minimum allowed key repeat initial delay in milliseconds.
pub const KEY_REPEAT_DELAY_MS_MIN: u16 = 200;
/// Maximum allowed key repeat initial delay in milliseconds.
pub const KEY_REPEAT_DELAY_MS_MAX: u16 = 800;
/// Default key repeat initial delay in milliseconds.
pub const DEFAULT_KEY_REPEAT_DELAY_MS: u16 = 400;

/// Minimum allowed key repeat interval in milliseconds.
pub const KEY_REPEAT_INTERVAL_MS_MIN: u16 = 30;
/// Maximum allowed key repeat interval in milliseconds.
pub const KEY_REPEAT_INTERVAL_MS_MAX: u16 = 200;
/// Default key repeat interval in milliseconds.
pub const DEFAULT_KEY_REPEAT_INTERVAL_MS: u16 = 60;

/// Visual theme preset for the Big Picture on-screen keyboard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OskThemePreset {
    #[default]
    SteamDeckDefault,
    NightShift,
    HighContrast,
    OdinDark,
}

impl OskThemePreset {
    pub const ALL: [Self; 4] = [
        Self::SteamDeckDefault,
        Self::NightShift,
        Self::HighContrast,
        Self::OdinDark,
    ];

    pub const fn display_name_en(self) -> &'static str {
        match self {
            Self::SteamDeckDefault => "Steam Deck Default",
            Self::NightShift => "Night Shift",
            Self::HighContrast => "High Contrast",
            Self::OdinDark => "Odin Dark",
        }
    }

    pub const fn display_name_zh_cn(self) -> &'static str {
        match self {
            Self::SteamDeckDefault => "Steam Deck 默认",
            Self::NightShift => "夜间护眼",
            Self::HighContrast => "高对比度",
            Self::OdinDark => "Odin 深邃暗黑",
        }
    }

    pub fn display_name(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.display_name_zh_cn(),
            _ => self.display_name_en(),
        }
    }
}

/// Docking strategy for the on-screen keyboard overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OskPositionMode {
    #[default]
    AutoAvoidFocus,
    DockBottom,
    DockTop,
}

impl OskPositionMode {
    pub const ALL: [Self; 3] = [Self::AutoAvoidFocus, Self::DockBottom, Self::DockTop];

    pub const fn display_name_en(self) -> &'static str {
        match self {
            Self::AutoAvoidFocus => "Auto (Avoid Focus)",
            Self::DockBottom => "Dock Bottom",
            Self::DockTop => "Dock Top",
        }
    }

    pub const fn display_name_zh_cn(self) -> &'static str {
        match self {
            Self::AutoAvoidFocus => "自动避让输入框",
            Self::DockBottom => "固定底部",
            Self::DockTop => "固定顶部",
        }
    }

    pub fn display_name(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.display_name_zh_cn(),
            _ => self.display_name_en(),
        }
    }
}

/// Concrete screen edge where the OSK should dock for the current frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResolvedOskEdge {
    Top,
    Bottom,
}

impl ResolvedOskEdge {
    pub const ALL: [Self; 2] = [Self::Top, Self::Bottom];

    pub const fn display_name_en(self) -> &'static str {
        match self {
            Self::Top => "Top",
            Self::Bottom => "Bottom",
        }
    }

    pub const fn display_name_zh_cn(self) -> &'static str {
        match self {
            Self::Top => "顶部",
            Self::Bottom => "底部",
        }
    }

    pub fn display_name(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.display_name_zh_cn(),
            _ => self.display_name_en(),
        }
    }
}

/// Supported on-screen keyboard input languages / layouts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OskInputLanguage {
    #[default]
    ZhCnPinyin,
    EnUsQwerty,
    JaJpRomaji,
    KoKr,
    RuRu,
    EsEs,
}

impl OskInputLanguage {
    pub const ALL: [Self; 6] = [
        Self::ZhCnPinyin,
        Self::EnUsQwerty,
        Self::JaJpRomaji,
        Self::KoKr,
        Self::RuRu,
        Self::EsEs,
    ];

    pub const fn bcp47(self) -> &'static str {
        match self {
            Self::ZhCnPinyin => "zh-CN",
            Self::EnUsQwerty => "en-US",
            Self::JaJpRomaji => "ja-JP",
            Self::KoKr => "ko-KR",
            Self::RuRu => "ru-RU",
            Self::EsEs => "es-ES",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::ZhCnPinyin => "中",
            Self::EnUsQwerty => "EN",
            Self::JaJpRomaji => "JA",
            Self::KoKr => "KO",
            Self::RuRu => "RU",
            Self::EsEs => "ES",
        }
    }

    pub const fn display_name_en(self) -> &'static str {
        match self {
            Self::ZhCnPinyin => "Chinese (Pinyin)",
            Self::EnUsQwerty => "English (US QWERTY)",
            Self::JaJpRomaji => "Japanese (Romaji)",
            Self::KoKr => "Korean (2-Set)",
            Self::RuRu => "Russian (ЙЦУКЕН)",
            Self::EsEs => "Spanish (QWERTY)",
        }
    }

    pub const fn display_name_zh_cn(self) -> &'static str {
        match self {
            Self::ZhCnPinyin => "简体中文（拼音）",
            Self::EnUsQwerty => "英语（美式 QWERTY）",
            Self::JaJpRomaji => "日语（罗马音）",
            Self::KoKr => "韩语（标准）",
            Self::RuRu => "俄语（ЙЦУКЕН）",
            Self::EsEs => "西班牙语（QWERTY）",
        }
    }

    pub fn display_name(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.display_name_zh_cn(),
            _ => self.display_name_en(),
        }
    }
}

/// User-configurable on-screen keyboard preferences for Steam Game Mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OskPreferences {
    pub theme: OskThemePreset,
    pub position: OskPositionMode,
    pub scale_pct: u8,
    pub opacity_pct: u8,
    pub dual_thumb_mode: bool,
    pub trackpad_sensitivity_pct: u8,
    pub key_hover_haptics: bool,
    pub key_repeat_delay_ms: u16,
    pub key_repeat_interval_ms: u16,
    pub enabled_languages: Vec<OskInputLanguage>,
    pub active_language: OskInputLanguage,
    pub pinyin_fuzzy_enabled: bool,
    /// Keeps Pinyin candidate lookup strictly local (zero cloud keystroke telemetry).
    pub pinyin_local_only: bool,
}

impl Default for OskPreferences {
    fn default() -> Self {
        Self {
            theme: OskThemePreset::default(),
            position: OskPositionMode::default(),
            scale_pct: DEFAULT_SCALE_PCT,
            opacity_pct: DEFAULT_OPACITY_PCT,
            dual_thumb_mode: false,
            trackpad_sensitivity_pct: DEFAULT_TRACKPAD_SENSITIVITY_PCT,
            key_hover_haptics: true,
            key_repeat_delay_ms: DEFAULT_KEY_REPEAT_DELAY_MS,
            key_repeat_interval_ms: DEFAULT_KEY_REPEAT_INTERVAL_MS,
            enabled_languages: Self::default_enabled_languages(),
            active_language: OskInputLanguage::ZhCnPinyin,
            pinyin_fuzzy_enabled: false,
            pinyin_local_only: true,
        }
    }
}

impl OskPreferences {
    /// Default enabled input languages (`[ZhCnPinyin, EnUsQwerty]`).
    pub fn default_enabled_languages() -> Vec<OskInputLanguage> {
        vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty]
    }

    /// Enforce all numeric bounds and language invariants in place.
    pub fn sanitize(&mut self) {
        self.scale_pct = self.scale_pct.clamp(SCALE_PCT_MIN, SCALE_PCT_MAX);
        self.opacity_pct = self.opacity_pct.clamp(OPACITY_PCT_MIN, OPACITY_PCT_MAX);
        self.trackpad_sensitivity_pct = self
            .trackpad_sensitivity_pct
            .clamp(TRACKPAD_SENSITIVITY_MIN, TRACKPAD_SENSITIVITY_MAX);
        self.key_repeat_delay_ms = self
            .key_repeat_delay_ms
            .clamp(KEY_REPEAT_DELAY_MS_MIN, KEY_REPEAT_DELAY_MS_MAX);
        self.key_repeat_interval_ms = self
            .key_repeat_interval_ms
            .clamp(KEY_REPEAT_INTERVAL_MS_MIN, KEY_REPEAT_INTERVAL_MS_MAX);

        self.ensure_valid_languages();
    }

    /// Return a sanitized copy with all bounds and invariants enforced.
    pub fn sanitized(mut self) -> Self {
        self.sanitize();
        self
    }

    fn ensure_valid_languages(&mut self) {
        let mut deduped = Vec::with_capacity(self.enabled_languages.len());
        for lang in self.enabled_languages.drain(..) {
            if !deduped.contains(&lang) {
                deduped.push(lang);
            }
        }
        let reset_to_default = deduped.is_empty();
        if reset_to_default {
            deduped = Self::default_enabled_languages();
        }
        self.enabled_languages = deduped;
        if reset_to_default || !self.enabled_languages.contains(&self.active_language) {
            self.active_language = self.enabled_languages[0];
        }
    }

    /// Set OSK scale percentage, clamped to `75..=125`.
    pub fn set_scale_pct(&mut self, pct: u8) {
        self.scale_pct = pct.clamp(SCALE_PCT_MIN, SCALE_PCT_MAX);
    }

    /// Set OSK opacity percentage, clamped to `60..=100`.
    pub fn set_opacity_pct(&mut self, pct: u8) {
        self.opacity_pct = pct.clamp(OPACITY_PCT_MIN, OPACITY_PCT_MAX);
    }

    /// Set dual-trackpad sensitivity percentage, clamped to `50..=200`.
    pub fn set_trackpad_sensitivity_pct(&mut self, pct: u8) {
        self.trackpad_sensitivity_pct =
            pct.clamp(TRACKPAD_SENSITIVITY_MIN, TRACKPAD_SENSITIVITY_MAX);
    }

    /// Set key repeat initial delay in milliseconds, clamped to `200..=800`.
    pub fn set_key_repeat_delay_ms(&mut self, ms: u16) {
        self.key_repeat_delay_ms = ms.clamp(KEY_REPEAT_DELAY_MS_MIN, KEY_REPEAT_DELAY_MS_MAX);
    }

    /// Set key repeat interval in milliseconds, clamped to `30..=200`.
    pub fn set_key_repeat_interval_ms(&mut self, ms: u16) {
        self.key_repeat_interval_ms =
            ms.clamp(KEY_REPEAT_INTERVAL_MS_MIN, KEY_REPEAT_INTERVAL_MS_MAX);
    }

    /// Normalized scale multiplier in `0.75..=1.25`.
    pub fn scale_factor(&self) -> f32 {
        f32::from(self.scale_pct.clamp(SCALE_PCT_MIN, SCALE_PCT_MAX)) / 100.0
    }

    /// Normalized opacity alpha in `0.60..=1.00`.
    pub fn opacity_alpha(&self) -> f32 {
        f32::from(self.opacity_pct.clamp(OPACITY_PCT_MIN, OPACITY_PCT_MAX)) / 100.0
    }

    /// Enable an input language (preserving existing order, ignoring duplicates).
    pub fn enable_language(&mut self, lang: OskInputLanguage) {
        self.ensure_valid_languages();
        if !self.enabled_languages.contains(&lang) {
            self.enabled_languages.push(lang);
        }
    }

    /// Disable an input language. Returns `false` if it was not enabled or if
    /// removing it would leave zero enabled languages.
    pub fn disable_language(&mut self, lang: OskInputLanguage) -> bool {
        self.ensure_valid_languages();
        let Some(pos) = self.enabled_languages.iter().position(|&l| l == lang) else {
            return false;
        };
        if self.enabled_languages.len() <= 1 {
            return false;
        }
        self.enabled_languages.remove(pos);
        if self.active_language == lang {
            self.active_language = self.enabled_languages[0];
        }
        true
    }

    /// Toggle an input language on or off, refusing to disable the final remaining language.
    /// Returns `true` if the language list was modified.
    pub fn toggle_language(&mut self, lang: OskInputLanguage) -> bool {
        self.ensure_valid_languages();
        if self.enabled_languages.contains(&lang) {
            self.disable_language(lang)
        } else {
            self.enable_language(lang);
            true
        }
    }

    /// Replace the enabled language list, deduplicating and guaranteeing at least 1 language.
    pub fn set_enabled_languages(&mut self, languages: Vec<OskInputLanguage>) {
        self.enabled_languages = languages;
        self.ensure_valid_languages();
    }

    /// Switch directly to `lang`, enabling it if it was not yet enabled.
    pub fn set_active_language(&mut self, lang: OskInputLanguage) {
        self.enable_language(lang);
        self.active_language = lang;
    }

    /// Advance to the next enabled input language, wrapping cleanly around the list.
    /// Always enforces the non-empty language guard before cycling.
    pub fn cycle_next_language(&mut self) -> OskInputLanguage {
        self.ensure_valid_languages();
        let next_idx = match self
            .enabled_languages
            .iter()
            .position(|&lang| lang == self.active_language)
        {
            Some(idx) => (idx + 1) % self.enabled_languages.len(),
            None => 0,
        };
        self.active_language = self.enabled_languages[next_idx];
        self.active_language
    }

    /// Resolve which screen edge the OSK should dock to given the focused text
    /// field's vertical center fraction (`0.0` = top edge, `1.0` = bottom edge).
    ///
    /// For `OskPositionMode::AutoAvoidFocus`, docks `Top` when the focused field
    /// is in the bottom half (`>= 0.5`) and `Bottom` when in the top half (`< 0.5`).
    /// Non-finite inputs (`NaN`, `±Inf`) fall back safely to `ResolvedOskEdge::Bottom`.
    pub fn select_dock_edge(&self, focus_y_fraction: f32) -> ResolvedOskEdge {
        match self.position {
            OskPositionMode::DockBottom => ResolvedOskEdge::Bottom,
            OskPositionMode::DockTop => ResolvedOskEdge::Top,
            OskPositionMode::AutoAvoidFocus => {
                if !focus_y_fraction.is_finite() {
                    return ResolvedOskEdge::Bottom;
                }
                let y = focus_y_fraction.clamp(0.0, 1.0);
                if y >= 0.5 {
                    ResolvedOskEdge::Top
                } else {
                    ResolvedOskEdge::Bottom
                }
            }
        }
    }

    /// Serialize sanitized preferences to pretty JSON.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(&self.clone().sanitized())
    }

    /// Deserialize preferences from JSON, applying bounds clamping and language
    /// invariants. Falls back to `OskPreferences::default()` on invalid JSON.
    pub fn from_json(raw: &str) -> Self {
        Self::try_from_json(raw).unwrap_or_default()
    }

    /// Deserialize preferences from JSON and sanitize, returning any parse error.
    pub fn try_from_json(raw: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str::<Self>(raw).map(Self::sanitized)
    }

    /// Default Aurora-owned persistence path (`$XDG_CONFIG_HOME/aurora/osk_prefs.json`
    /// on Linux/macOS, `%APPDATA%\aurora\osk_prefs.json` on Windows). Never touches Steam VDFs.
    pub fn default_store_path() -> Option<PathBuf> {
        #[cfg(target_os = "windows")]
        {
            std::env::var_os("APPDATA")
                .filter(|v| !v.is_empty())
                .map(|dir| PathBuf::from(dir).join("aurora").join(OSK_PREFS_FILENAME))
        }
        #[cfg(not(target_os = "windows"))]
        {
            if let Some(cfg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
                return Some(PathBuf::from(cfg).join("aurora").join(OSK_PREFS_FILENAME));
            }
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| {
                    PathBuf::from(home)
                        .join(".config")
                        .join("aurora")
                        .join(OSK_PREFS_FILENAME)
                })
        }
    }

    /// Load preferences from `path`, falling back to defaults on missing, oversized,
    /// symlinked, or malformed files.
    pub fn load_from_path(path: &Path) -> Self {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return Self::default();
        };
        if !meta.file_type().is_file() || meta.len() > MAX_PREFS_FILE_BYTES {
            return Self::default();
        }
        std::fs::read_to_string(path)
            .ok()
            .map(|raw| Self::from_json(&raw))
            .unwrap_or_default()
    }

    /// Atomically persist sanitized preferences to `path` via a sibling temp file + rename.
    pub fn save_to_path(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let json = self
            .to_json()
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    /// Load OSK preferences from [`Self::default_store_path()`], or return defaults.
    pub fn load_or_default() -> Self {
        Self::default_store_path()
            .map(|path| Self::load_from_path(&path))
            .unwrap_or_default()
    }

    /// Atomically persist OSK preferences to [`Self::default_store_path()`].
    pub fn save_to_disk(&self) -> io::Result<()> {
        let path = Self::default_store_path().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "no Aurora config directory available")
        })?;
        self.save_to_path(&path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_privacy_and_language_requirements() {
        let prefs = OskPreferences::default();
        assert_eq!(prefs.theme, OskThemePreset::SteamDeckDefault);
        assert_eq!(prefs.position, OskPositionMode::AutoAvoidFocus);
        assert_eq!(prefs.scale_pct, DEFAULT_SCALE_PCT);
        assert_eq!(prefs.opacity_pct, DEFAULT_OPACITY_PCT);
        assert!(!prefs.dual_thumb_mode);
        assert_eq!(prefs.key_repeat_delay_ms, DEFAULT_KEY_REPEAT_DELAY_MS);
        assert_eq!(prefs.key_repeat_interval_ms, DEFAULT_KEY_REPEAT_INTERVAL_MS);
        assert_eq!(
            prefs.enabled_languages,
            vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty]
        );
        assert_eq!(prefs.active_language, OskInputLanguage::ZhCnPinyin);
        assert!(!prefs.pinyin_fuzzy_enabled);
        assert!(
            prefs.pinyin_local_only,
            "pinyin_local_only must default to true (zero cloud keystroke telemetry)"
        );
    }

    #[test]
    fn cycle_next_language_wraps_cleanly() {
        let mut prefs = OskPreferences::default();
        prefs.set_enabled_languages(vec![
            OskInputLanguage::ZhCnPinyin,
            OskInputLanguage::EnUsQwerty,
            OskInputLanguage::JaJpRomaji,
        ]);
        assert_eq!(prefs.active_language, OskInputLanguage::ZhCnPinyin);

        assert_eq!(prefs.cycle_next_language(), OskInputLanguage::EnUsQwerty);
        assert_eq!(prefs.cycle_next_language(), OskInputLanguage::JaJpRomaji);
        assert_eq!(prefs.cycle_next_language(), OskInputLanguage::ZhCnPinyin);
    }

    #[test]
    fn cycle_next_language_single_enabled_is_stable() {
        let mut prefs = OskPreferences::default();
        prefs.set_enabled_languages(vec![OskInputLanguage::RuRu]);
        assert_eq!(prefs.active_language, OskInputLanguage::RuRu);
        assert_eq!(prefs.cycle_next_language(), OskInputLanguage::RuRu);
        assert_eq!(prefs.cycle_next_language(), OskInputLanguage::RuRu);
    }

    #[test]
    fn empty_language_guard_prevents_zero_languages() {
        let mut prefs = OskPreferences::default();

        // Removing down to 1 language succeeds, removing the last is rejected.
        assert!(prefs.disable_language(OskInputLanguage::ZhCnPinyin));
        assert_eq!(prefs.enabled_languages, vec![OskInputLanguage::EnUsQwerty]);
        assert_eq!(prefs.active_language, OskInputLanguage::EnUsQwerty);
        assert!(!prefs.disable_language(OskInputLanguage::EnUsQwerty));
        assert_eq!(prefs.enabled_languages, vec![OskInputLanguage::EnUsQwerty]);

        // Passing an empty Vec falls back to default languages.
        prefs.set_enabled_languages(Vec::new());
        assert_eq!(
            prefs.enabled_languages,
            vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty]
        );
        assert_eq!(prefs.active_language, OskInputLanguage::ZhCnPinyin);

        // Even direct field clearing is recovered before cycling.
        prefs.enabled_languages.clear();
        let next = prefs.cycle_next_language();
        assert!(!prefs.enabled_languages.is_empty());
        assert!(prefs.enabled_languages.contains(&next));
    }

    #[test]
    fn deduplicates_enabled_languages_preserving_order() {
        let mut prefs = OskPreferences::default();
        prefs.set_enabled_languages(vec![
            OskInputLanguage::KoKr,
            OskInputLanguage::EsEs,
            OskInputLanguage::KoKr,
            OskInputLanguage::EnUsQwerty,
            OskInputLanguage::EsEs,
        ]);
        assert_eq!(
            prefs.enabled_languages,
            vec![
                OskInputLanguage::KoKr,
                OskInputLanguage::EsEs,
                OskInputLanguage::EnUsQwerty,
            ]
        );
        assert_eq!(prefs.active_language, OskInputLanguage::KoKr);
    }

    #[test]
    fn select_dock_edge_auto_avoid_focus_and_fixed_modes() {
        let mut prefs = OskPreferences {
            position: OskPositionMode::AutoAvoidFocus,
            ..Default::default()
        };
        // Field in top half -> dock OSK at bottom.
        assert_eq!(prefs.select_dock_edge(0.0), ResolvedOskEdge::Bottom);
        assert_eq!(prefs.select_dock_edge(0.25), ResolvedOskEdge::Bottom);
        assert_eq!(prefs.select_dock_edge(0.49), ResolvedOskEdge::Bottom);
        // Field in bottom half -> dock OSK at top.
        assert_eq!(prefs.select_dock_edge(0.5), ResolvedOskEdge::Top);
        assert_eq!(prefs.select_dock_edge(0.75), ResolvedOskEdge::Top);
        assert_eq!(prefs.select_dock_edge(1.0), ResolvedOskEdge::Top);
        // Out-of-range finite values clamp cleanly; non-finite falls back to Bottom.
        assert_eq!(prefs.select_dock_edge(-0.5), ResolvedOskEdge::Bottom);
        assert_eq!(prefs.select_dock_edge(1.5), ResolvedOskEdge::Top);
        assert_eq!(prefs.select_dock_edge(f32::NAN), ResolvedOskEdge::Bottom);
        assert_eq!(
            prefs.select_dock_edge(f32::INFINITY),
            ResolvedOskEdge::Bottom
        );
        assert_eq!(
            prefs.select_dock_edge(f32::NEG_INFINITY),
            ResolvedOskEdge::Bottom
        );

        prefs.position = OskPositionMode::DockBottom;
        assert_eq!(prefs.select_dock_edge(0.9), ResolvedOskEdge::Bottom);
        assert_eq!(prefs.select_dock_edge(0.1), ResolvedOskEdge::Bottom);

        prefs.position = OskPositionMode::DockTop;
        assert_eq!(prefs.select_dock_edge(0.1), ResolvedOskEdge::Top);
        assert_eq!(prefs.select_dock_edge(0.9), ResolvedOskEdge::Top);
    }

    #[test]
    fn numeric_clamping_enforced_by_setters_and_sanitize() {
        let mut prefs = OskPreferences::default();
        prefs.set_scale_pct(10);
        assert_eq!(prefs.scale_pct, SCALE_PCT_MIN);
        prefs.set_scale_pct(250);
        assert_eq!(prefs.scale_pct, SCALE_PCT_MAX);

        prefs.set_opacity_pct(0);
        assert_eq!(prefs.opacity_pct, OPACITY_PCT_MIN);
        prefs.set_opacity_pct(150);
        assert_eq!(prefs.opacity_pct, OPACITY_PCT_MAX);

        prefs.set_key_repeat_delay_ms(50);
        assert_eq!(prefs.key_repeat_delay_ms, KEY_REPEAT_DELAY_MS_MIN);
        prefs.set_key_repeat_delay_ms(5000);
        assert_eq!(prefs.key_repeat_delay_ms, KEY_REPEAT_DELAY_MS_MAX);

        prefs.set_key_repeat_interval_ms(1);
        assert_eq!(prefs.key_repeat_interval_ms, KEY_REPEAT_INTERVAL_MS_MIN);
        prefs.set_key_repeat_interval_ms(999);
        assert_eq!(prefs.key_repeat_interval_ms, KEY_REPEAT_INTERVAL_MS_MAX);

        let raw = OskPreferences {
            scale_pct: 5,
            opacity_pct: 200,
            key_repeat_delay_ms: 10,
            key_repeat_interval_ms: 900,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(raw.scale_pct, SCALE_PCT_MIN);
        assert_eq!(raw.opacity_pct, OPACITY_PCT_MAX);
        assert_eq!(raw.key_repeat_delay_ms, KEY_REPEAT_DELAY_MS_MIN);
        assert_eq!(raw.key_repeat_interval_ms, KEY_REPEAT_INTERVAL_MS_MAX);
    }

    #[test]
    fn json_round_trip_clamping_and_fallback() {
        let original = OskPreferences {
            theme: OskThemePreset::OdinDark,
            position: OskPositionMode::DockTop,
            scale_pct: 115,
            opacity_pct: 85,
            dual_thumb_mode: true,
            trackpad_sensitivity_pct: 140,
            key_hover_haptics: false,
            key_repeat_delay_ms: 320,
            key_repeat_interval_ms: 45,
            enabled_languages: vec![
                OskInputLanguage::ZhCnPinyin,
                OskInputLanguage::JaJpRomaji,
                OskInputLanguage::EnUsQwerty,
            ],
            active_language: OskInputLanguage::JaJpRomaji,
            pinyin_fuzzy_enabled: true,
            pinyin_local_only: true,
        };
        let json = original.to_json().expect("serialize OskPreferences");
        let restored = OskPreferences::from_json(&json);
        assert_eq!(restored, original);

        // Out-of-range values & empty languages in JSON are clamped and repaired.
        let messy = r#"{
            "theme": "HighContrast",
            "position": "AutoAvoidFocus",
            "scale_pct": 255,
            "opacity_pct": 10,
            "key_repeat_delay_ms": 50,
            "key_repeat_interval_ms": 500,
            "enabled_languages": [],
            "active_language": "KoKr"
        }"#;
        let parsed = OskPreferences::from_json(messy);
        assert_eq!(parsed.theme, OskThemePreset::HighContrast);
        assert_eq!(parsed.scale_pct, SCALE_PCT_MAX);
        assert_eq!(parsed.opacity_pct, OPACITY_PCT_MIN);
        assert_eq!(parsed.key_repeat_delay_ms, KEY_REPEAT_DELAY_MS_MIN);
        assert_eq!(parsed.key_repeat_interval_ms, KEY_REPEAT_INTERVAL_MS_MAX);
        assert_eq!(
            parsed.enabled_languages,
            vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty]
        );
        assert_eq!(parsed.active_language, OskInputLanguage::ZhCnPinyin);
        assert!(
            parsed.pinyin_local_only,
            "omitted pinyin_local_only must default to true"
        );

        // Corrupt JSON falls back cleanly to defaults.
        assert_eq!(
            OskPreferences::from_json("{not valid json"),
            OskPreferences::default()
        );
        assert_eq!(OskPreferences::from_json(""), OskPreferences::default());
        assert!(OskPreferences::try_from_json("{bad").is_err());
    }

    #[test]
    fn disk_atomic_persistence_round_trip_clamping_and_fallback() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("aurora-osk-prefs-test-{unique}"));
        let path = dir.join(OSK_PREFS_FILENAME);

        // Missing file falls back safely to defaults.
        assert_eq!(OskPreferences::load_from_path(&path), OskPreferences::default());

        let mut prefs = OskPreferences::default();
        prefs.theme = OskThemePreset::NightShift;
        prefs.position = OskPositionMode::DockBottom;
        prefs.set_scale_pct(150); // clamps to 125
        prefs.set_opacity_pct(30); // clamps to 60
        prefs.set_trackpad_sensitivity_pct(240); // clamps to 200
        prefs.key_hover_haptics = false;
        assert!(prefs.toggle_language(OskInputLanguage::RuRu));
        assert!(prefs.enabled_languages.contains(&OskInputLanguage::RuRu));

        prefs.save_to_path(&path).expect("atomic save osk_prefs.json");
        let loaded = OskPreferences::load_from_path(&path);
        assert_eq!(loaded, prefs);
        assert_eq!(loaded.scale_pct, SCALE_PCT_MAX);
        assert_eq!(loaded.opacity_pct, OPACITY_PCT_MIN);
        assert_eq!(loaded.trackpad_sensitivity_pct, TRACKPAD_SENSITIVITY_MAX);
        assert!(!loaded.key_hover_haptics);
        assert!(!path.with_extension("json.tmp").exists());

        // Corrupt file on disk falls back cleanly to defaults.
        std::fs::write(&path, "{not valid json").expect("write corrupt json");
        assert_eq!(OskPreferences::load_from_path(&path), OskPreferences::default());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn all_variants_have_non_empty_en_and_zh_cn_display_names() {
        for theme in OskThemePreset::ALL {
            assert!(!theme.display_name_en().is_empty());
            assert!(!theme.display_name_zh_cn().is_empty());
            assert_eq!(
                theme.display_name(i18n::Lang::English),
                theme.display_name_en()
            );
            assert_eq!(
                theme.display_name(i18n::Lang::SimplifiedChinese),
                theme.display_name_zh_cn()
            );
        }
        for pos in OskPositionMode::ALL {
            assert!(!pos.display_name_en().is_empty());
            assert!(!pos.display_name_zh_cn().is_empty());
            assert_eq!(pos.display_name(i18n::Lang::English), pos.display_name_en());
            assert_eq!(
                pos.display_name(i18n::Lang::SimplifiedChinese),
                pos.display_name_zh_cn()
            );
        }
        for edge in ResolvedOskEdge::ALL {
            assert!(!edge.display_name_en().is_empty());
            assert!(!edge.display_name_zh_cn().is_empty());
        }
        for lang in OskInputLanguage::ALL {
            assert!(!lang.bcp47().is_empty());
            assert!(!lang.short_label().is_empty());
            assert!(!lang.display_name_en().is_empty());
            assert!(!lang.display_name_zh_cn().is_empty());
            assert_eq!(
                lang.display_name(i18n::Lang::English),
                lang.display_name_en()
            );
            assert_eq!(
                lang.display_name(i18n::Lang::SimplifiedChinese),
                lang.display_name_zh_cn()
            );
        }
    }
}
