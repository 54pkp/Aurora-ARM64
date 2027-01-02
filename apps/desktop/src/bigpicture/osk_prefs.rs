//! On-screen keyboard (OSK) preferences and input language manager for
//! Big Picture / Steam Game Mode (Settings -> Keyboard parity).
//!
//! Keeps theme presets, docking / auto-avoid-focus positioning, scale &
//! opacity, trackpad sensitivity, keyboard haptics, and enabled input languages
//! in a self-contained, serializable structure with strict bounds clamping
//! and backward-compatible fallback deserialization.

use client::pads::haptics::HapticUiStrength;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

pub(crate) mod quick_chat;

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

/// Each key is declared once, literally, for both the translator and the
/// coverage scanner. Explicit-language callers never change the active locale.
macro_rules! osk_display_names {
    ($($variant:ident => t!($key:literal)),+ $(,)?) => {
        pub const fn display_name_en(self) -> &'static str {
            match self { $(Self::$variant => $key),+ }
        }

        // Retain the existing const accessor, not a second translation table.
        pub const fn display_name_zh_cn(self) -> &'static str {
            crate::bigpicture::system::accessibility::fixed_label(
                i18n::Lang::SimplifiedChinese, self.display_name_en(),
            )
        }

        pub fn display_name(self, lang: i18n::Lang) -> &'static str {
            if lang == i18n::language() {
                match self { $(Self::$variant => i18n::t!($key)),+ }
            } else if lang == i18n::Lang::SimplifiedChinese {
                self.display_name_zh_cn()
            } else {
                crate::bigpicture::system::accessibility::fixed_label(lang, self.display_name_en())
            }
        }
    };
}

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

    osk_display_names! {
        SteamDeckDefault => t!("Steam Deck Default"),
        NightShift => t!("Night Shift"),
        HighContrast => t!("High Contrast"),
        OdinDark => t!("Odin Dark"),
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

    osk_display_names! {
        AutoAvoidFocus => t!("Auto (Avoid Focus)"),
        DockBottom => t!("Dock Bottom"),
        DockTop => t!("Dock Top"),
    }
}

/// Identifies the position preference owner, not an input or window grant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum OskPositionSurface {
    #[default]
    Desktop,
    GameOverlay,
}

/// Unknown new optional choices must not discard valid legacy preferences.
fn optional_supported<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    Ok(serde_json::from_value(serde_json::Value::deserialize(deserializer)?).ok())
}

/// Supported on-screen keyboard input languages / layouts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OskInputLanguage {
    #[default]
    ZhCnPinyin,
    EnUsQwerty,
    RuRu,
    DeDeQwertz,
    FrFrAzerty,
    EsEsQwerty,
    DaDkQwerty,
    NbNoQwerty,
    SvSeQwerty,
    FiFiQwerty,
    EnUsDvorak,
    EnUsColemak,
    UkUa,
    ElGr,
    ItItQwerty,
}

impl OskInputLanguage {
    pub const ALL: [Self; 15] = [Self::ZhCnPinyin, Self::EnUsQwerty, Self::RuRu,
        Self::DeDeQwertz, Self::FrFrAzerty, Self::EsEsQwerty,
        Self::DaDkQwerty, Self::NbNoQwerty, Self::SvSeQwerty, Self::FiFiQwerty, Self::ItItQwerty,
        Self::EnUsDvorak, Self::EnUsColemak, Self::UkUa, Self::ElGr];

    pub const fn bcp47(self) -> &'static str {
        match self {
            Self::ZhCnPinyin => "zh-CN",
            Self::EnUsQwerty => "en-US",
            Self::RuRu => "ru-RU",
            Self::DeDeQwertz => "de-DE",
            Self::FrFrAzerty => "fr-FR",
            Self::EsEsQwerty => "es-ES",
            Self::DaDkQwerty => "da-DK",
            Self::NbNoQwerty => "nb-NO",
            Self::SvSeQwerty => "sv-SE",
            Self::FiFiQwerty => "fi-FI",
            // Distinct private-use BCP47 variants also identify actual picker rows;
            // the two English alternatives must not alias existing en-US.
            Self::EnUsDvorak => "en-US-x-dvorak",
            Self::EnUsColemak => "en-US-x-colemak",
            Self::UkUa => "uk-UA",
            Self::ElGr => "el-GR",
            Self::ItItQwerty => "it-IT",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::ZhCnPinyin => "中",
            Self::EnUsQwerty => "EN",
            Self::RuRu => "RU",
            Self::DeDeQwertz => "DE",
            Self::FrFrAzerty => "FR",
            Self::EsEsQwerty => "ES",
            Self::DaDkQwerty => "DA",
            Self::NbNoQwerty => "NB",
            Self::SvSeQwerty => "SV",
            Self::FiFiQwerty => "FI",
            Self::EnUsDvorak => "DV",
            Self::EnUsColemak => "CO",
            Self::UkUa => "UK",
            Self::ElGr => "EL",
            Self::ItItQwerty => "IT",
        }
    }

    /// The European direct layouts use their native self-names in every
    /// UI locale. Existing translated layout names retain their exact keys.
    pub const fn native_name(self) -> Option<&'static str> {
        match self {
            Self::DeDeQwertz => Some("Deutsch (QWERTZ)"),
            Self::FrFrAzerty => Some("Français (AZERTY)"),
            Self::EsEsQwerty => Some("Español (QWERTY)"),
            Self::DaDkQwerty => Some("Dansk (QWERTY)"),
            Self::NbNoQwerty => Some("Norsk bokmål (QWERTY)"),
            Self::SvSeQwerty => Some("Svenska (QWERTY)"),
            Self::FiFiQwerty => Some("Suomi (QWERTY)"),
            Self::EnUsDvorak => Some("English (Dvorak)"),
            Self::EnUsColemak => Some("English (Colemak)"),
            Self::UkUa => Some("Українська"),
            Self::ElGr => Some("Ελληνικά"),
            Self::ItItQwerty => Some("Italiano (QWERTY)"),
            _ => None,
        }
    }

    pub const fn display_name_en(self) -> &'static str {
        match self {
            Self::ZhCnPinyin => "Chinese (Pinyin)",
            Self::EnUsQwerty => "English (US QWERTY)",
            Self::RuRu => "Russian (ЙЦУКЕН)",
            Self::DeDeQwertz => "Deutsch (QWERTZ)",
            Self::FrFrAzerty => "Français (AZERTY)",
            Self::EsEsQwerty => "Español (QWERTY)",
            Self::DaDkQwerty => "Dansk (QWERTY)",
            Self::NbNoQwerty => "Norsk bokmål (QWERTY)",
            Self::SvSeQwerty => "Svenska (QWERTY)",
            Self::FiFiQwerty => "Suomi (QWERTY)",
            Self::EnUsDvorak => "English (Dvorak)",
            Self::EnUsColemak => "English (Colemak)",
            Self::UkUa => "Українська",
            Self::ElGr => "Ελληνικά",
            Self::ItItQwerty => "Italiano (QWERTY)",
        }
    }

    pub const fn display_name_zh_cn(self) -> &'static str {
        match self.native_name() {
            Some(name) => name,
            None => crate::bigpicture::system::accessibility::fixed_label(
                i18n::Lang::SimplifiedChinese, self.display_name_en()),
        }
    }

    pub fn display_name(self, lang: i18n::Lang) -> &'static str {
        if let Some(name) = self.native_name() {
            return name;
        }
        if lang == i18n::language() {
            match self {
                Self::ZhCnPinyin => i18n::t!("Chinese (Pinyin)"),
                Self::EnUsQwerty => i18n::t!("English (US QWERTY)"),
                Self::RuRu => i18n::t!("Russian (ЙЦУКЕН)"),
                _ => self.display_name_en(),
            }
        } else if lang == i18n::Lang::SimplifiedChinese {
            self.display_name_zh_cn()
        } else {
            crate::bigpicture::system::accessibility::fixed_label(lang, self.display_name_en())
        }
    }
}

/// Unknown future catalog entries cannot erase known layouts or unrelated
/// settings. The usual sanitize path still enforces a non-empty known list.
fn supported_languages<'de, D>(deserializer: D) -> Result<Vec<OskInputLanguage>, D::Error>
where D: serde::Deserializer<'de> {
    let values = Vec::<serde_json::Value>::deserialize(deserializer)?;
    Ok(values.into_iter().filter_map(|value| serde_json::from_value(value).ok()).collect())
}

/// User-configurable on-screen keyboard preferences for Steam Game Mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OskPreferences {
    pub theme: OskThemePreset,
    /// Desktop position; legacy files used this key for both surfaces.
    pub position: OskPositionMode,
    #[serde(default, deserialize_with = "optional_supported", skip_serializing_if = "Option::is_none")]
    pub overlay_position: Option<OskPositionMode>,
    /// None preserves the previous locale/field default for legacy files.
    #[serde(default, deserialize_with = "optional_supported", skip_serializing_if = "Option::is_none")]
    pub current_layout: Option<OskInputLanguage>,
    pub scale_pct: u8,
    pub opacity_pct: u8,
    pub trackpad_sensitivity_pct: u8,
    /// Legacy projection; the explicit keyboard level takes priority.
    pub key_hover_haptics: bool,
    #[serde(default, deserialize_with = "optional_supported", skip_serializing_if = "Option::is_none")]
    pub key_haptic_strength: Option<HapticUiStrength>,
    /// LT/RT click the active left/right trackpad key only when enabled.
    /// Older preferences omit this field and retain the prior enabled behavior.
    pub trigger_clicks: bool,
    #[serde(deserialize_with = "supported_languages")]
    pub enabled_languages: Vec<OskInputLanguage>,
}

impl Default for OskPreferences {
    fn default() -> Self {
        Self {
            theme: OskThemePreset::default(),
            position: OskPositionMode::default(),
            overlay_position: None,
            current_layout: None,
            scale_pct: DEFAULT_SCALE_PCT,
            opacity_pct: DEFAULT_OPACITY_PCT,
            trackpad_sensitivity_pct: DEFAULT_TRACKPAD_SENSITIVITY_PCT,
            key_hover_haptics: true,
            key_haptic_strength: None,
            trigger_clicks: true,
            enabled_languages: Self::default_enabled_languages(),
        }
    }
}

impl OskPreferences {
    /// Old enabled maps to Medium; old disabled maps to Off. A future unknown
    /// level is ignored without resetting the rest of the keyboard settings.
    pub(super) fn haptic_strength(&self) -> HapticUiStrength {
        self.key_haptic_strength.unwrap_or(if self.key_hover_haptics {
            HapticUiStrength::Medium
        } else {
            HapticUiStrength::Off
        })
    }

    pub(super) fn set_haptic_strength(&mut self, strength: HapticUiStrength) -> bool {
        if self.key_haptic_strength == Some(strength) {
            return false;
        }
        self.key_haptic_strength = Some(strength);
        // Keep older binaries' hover switch meaningful after an explicit save.
        self.key_hover_haptics = strength != HapticUiStrength::Off;
        true
    }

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
        self.ensure_valid_languages();
    }

    /// Return a sanitized copy with all bounds and invariants enforced.
    pub fn sanitized(mut self) -> Self {
        self.sanitize();
        self
    }

    fn ensure_valid_languages(&mut self) {
        let mut deduped = Vec::with_capacity(OskInputLanguage::ALL.len());
        for lang in self.enabled_languages.drain(..) {
            if !deduped.contains(&lang) {
                deduped.push(lang);
            }
        }
        if deduped.is_empty() {
            deduped = Self::default_enabled_languages();
        }
        self.enabled_languages = deduped;
        self.repair_current_layout();
    }

    fn repair_current_layout(&mut self) {
        if self.current_layout.is_some_and(|lang| !self.enabled_languages.contains(&lang)) {
            self.current_layout = self.enabled_languages.first().copied();
        }
    }

    pub(super) fn position_for(&self, surface: OskPositionSurface) -> OskPositionMode {
        match surface {
            OskPositionSurface::Desktop => self.position,
            OskPositionSurface::GameOverlay => self.overlay_position.unwrap_or(self.position),
        }
    }

    pub(super) fn set_position_for(&mut self, surface: OskPositionSurface, next: OskPositionMode) -> bool {
        if self.position_for(surface) == next { return false; }
        match surface {
            OskPositionSurface::Desktop => {
                // Preserve the old shared value on the first separate desktop write.
                self.overlay_position.get_or_insert(self.position);
                self.position = next;
            }
            OskPositionSurface::GameOverlay => self.overlay_position = Some(next),
        }
        true
    }

    pub(super) fn select_layout(&mut self, lang: OskInputLanguage) -> bool {
        if self.current_layout == Some(lang) || !self.enabled_languages.contains(&lang) {
            return false;
        }
        self.current_layout = Some(lang);
        true
    }

    pub(super) fn move_layout_earlier(&mut self, lang: OskInputLanguage) -> bool {
        let Some(index) = self.enabled_languages.iter().position(|&item| item == lang) else {
            return false;
        };
        if index == 0 { return false; }
        self.enabled_languages.swap(index - 1, index);
        true
    }

    /// Settings is not a text field. Prefer the explicit saved row, otherwise
    /// use the last ordinary keyboard actually shown for this UI language.
    /// With no observation, show only the public ordinary-launcher fallback;
    /// never infer the current layout from the enabled-list ordering.
    pub(super) fn settings_current_layout(
        &self,
        language: i18n::Lang,
        recent: Option<OskInputLanguage>,
    ) -> Option<OskInputLanguage> {
        use OskInputLanguage::{EnUsQwerty, ZhCnPinyin};
        let enabled = |layout: &OskInputLanguage| self.enabled_languages.contains(layout);
        if let Some(selected) = self.current_layout {
            return Some(selected).filter(enabled);
        }
        recent.filter(enabled).or_else(|| {
            if language == i18n::Lang::SimplifiedChinese && enabled(&ZhCnPinyin) {
                Some(ZhCnPinyin)
            } else {
                Some(EnUsQwerty).filter(enabled)
            }
        })
    }

    /// Apply the field's admission rules before using any saved default.
    pub(super) fn selected_layout_for_field(&self, allow_pinyin: bool) -> Option<OskInputLanguage> {
        let selected = self.current_layout?;
        let cycle = self.languages_for_field(allow_pinyin);
        Some(if cycle.contains(&selected) { selected } else { cycle[0] })
    }

    /// Resolve saved preferences without ever offering composition in a
    /// sensitive field. Filtering does not rewrite the persisted language list.
    pub(super) fn languages_for_field(&self, allow_pinyin: bool) -> Vec<OskInputLanguage> {
        let mut out = Vec::with_capacity(OskInputLanguage::ALL.len());
        for &lang in &self.enabled_languages {
            if (allow_pinyin || lang != OskInputLanguage::ZhCnPinyin) && !out.contains(&lang) {
                out.push(lang);
            }
        }
        if out.is_empty() { out.push(OskInputLanguage::EnUsQwerty); }
        out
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

    /// Normalized scale multiplier in `0.75..=1.25`.
    pub fn scale_factor(&self) -> f32 {
        f32::from(self.scale_pct.clamp(SCALE_PCT_MIN, SCALE_PCT_MAX)) / 100.0
    }

    /// Normalized opacity alpha in `0.60..=1.00`.
    pub fn opacity_alpha(&self) -> f32 {
        f32::from(self.opacity_pct.clamp(OPACITY_PCT_MIN, OPACITY_PCT_MAX)) / 100.0
    }

    /// Normalized dual-trackpad reticle sensitivity gain in `0.50..=2.00`.
    pub fn trackpad_sensitivity_factor(&self) -> f32 {
        f32::from(
            self.trackpad_sensitivity_pct
                .clamp(TRACKPAD_SENSITIVITY_MIN, TRACKPAD_SENSITIVITY_MAX),
        ) / 100.0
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
        self.repair_current_layout();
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
        let _write = OSK_PREF_WRITE.lock().map_err(|_| io::ErrorKind::Other)?;
        self.save_unlocked(path)
    }

    fn save_unlocked(&self, path: &Path) -> io::Result<()> {
        let json = self.to_json().map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        Self::write_json_unlocked(path, &json)
    }

    fn write_json_unlocked(path: &Path, json: &str) -> io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    /// Require the exact saved object, not a fallback projection.
    #[cfg(test)]
    fn confirms_exact_readback(&self, raw: &str) -> bool {
        let Ok(expected) = serde_json::to_value(self.clone().sanitized()) else { return false; };
        serde_json::from_str::<serde_json::Value>(raw).is_ok_and(|actual| actual == expected)
    }

    // Unlike load_or_default, a missing, malformed or replaced record never
    // masquerades as a previously confirmed preference. Existing bounded
    // readback and atomic sibling-temp path contract are shared.
    fn read_layout_raw(path: &Path) -> io::Result<Option<String>> {
        use std::io::Read as _;
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if !meta.file_type().is_file() || meta.len() > MAX_PREFS_FILE_BYTES { return Err(invalid()); }
        let file = std::fs::File::open(path)?;
        if !file.metadata()?.is_file() { return Err(invalid()); }
        let mut raw = String::new();
        file.take(MAX_PREFS_FILE_BYTES + 1).read_to_string(&mut raw)?;
        if raw.len() as u64 > MAX_PREFS_FILE_BYTES { return Err(invalid()); }
        Ok(Some(raw))
    }

    // Loading for display in the runtime is deliberately forgiving. Settings
    // must distinguish a confirmed first use from a fallback caused by damage.
    fn current_layout_record(raw: &str) -> io::Result<(serde_json::Value, Self)> {
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        let record: serde_json::Value = serde_json::from_str(raw).map_err(|_| invalid())?;
        let object = record.as_object().ok_or_else(invalid)?;
        let prefs: Self = serde_json::from_str(raw).map_err(|_| invalid())?;
        // An absent list inherits the legacy catalog. An explicit list that
        // decodes to no enabled layouts must not invent selectable layouts.
        // Keep future string entries in the raw list, even when not displayed.
        if let Some(languages) = object.get("enabled_languages") {
            if prefs.enabled_languages.is_empty()
                || !languages.as_array().is_some_and(|entries| entries.iter().all(|v| v.is_string()))
            { return Err(invalid()); }
        }
        if object.get("current_layout").is_some_and(|v| !v.is_null() && prefs.current_layout.is_none()) {
            return Err(invalid());
        }
        // A known saved layout can outlive its membership in a valid list.
        // Use the same deterministic fallback as the runtime, without changing
        // the raw record on read or letting unrelated writes rewrite that pair.
        Ok((record, prefs.sanitized()))
    }

    pub(super) fn load_for_settings_at(path: &Path) -> io::Result<Self> {
        match Self::read_layout_raw(path)? {
            None => Ok(Self::default()), // explicitly absent, not an I/O or parse failure
            Some(raw) => Self::current_layout_record(&raw).map(|(_, prefs)| prefs),
        }
    }

    pub(super) fn load_for_settings() -> io::Result<Self> {
        let path = Self::default_store_path().ok_or(io::ErrorKind::NotFound)?;
        Self::load_for_settings_at(&path)
    }

    // The Settings list can select *any* reviewed enabled language. Only
    // the Globe action (validated by its caller) requires the next in cycle.
    fn current_layout_delta(raw: Option<&str>, before: &Self, next: &Self) -> io::Result<serde_json::Value> {
        let mut expected = before.clone();
        let to = next.current_layout.ok_or(io::ErrorKind::InvalidInput)?;
        if !expected.select_layout(to) || &expected != next {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut record = match raw {
            Some(raw) => {
                let (record, observed) = Self::current_layout_record(raw)?;
                if &observed != before { return Err(io::ErrorKind::WouldBlock.into()); }
                record
            }
            None if before == &Self::default() => serde_json::json!({}),
            None => return Err(io::ErrorKind::WouldBlock.into()),
        };
        record["current_layout"] = serde_json::to_value(to).map_err(|_| io::ErrorKind::InvalidData)?;
        Ok(record)
    }

    pub(super) fn save_current_layout_confirmed(before: &Self, next: &Self) -> io::Result<()> {
        #[cfg(test)]
        { let _ = (before, next); Err(io::ErrorKind::PermissionDenied.into()) }
        #[cfg(not(test))]
        {
            let path = Self::default_store_path().ok_or(io::ErrorKind::NotFound)?;
            Self::save_current_layout_confirmed_at(&path, before, next)
        }
    }

    pub(super) fn save_current_layout_confirmed_at(path: &Path, before: &Self, next: &Self) -> io::Result<()> {
        Self::save_reviewed_delta_at(path, before, next, Self::current_layout_delta)
    }

    pub(super) fn save_globe_layout_confirmed(before: &Self, to: OskInputLanguage) -> io::Result<Self> {
        // Synthetic UI fixtures must inject their own save/readback, never
        // open the actual user's configuration file.
        #[cfg(test)]
        { let _ = (before, to); Err(io::ErrorKind::PermissionDenied.into()) }
        #[cfg(not(test))]
        {
            let path = Self::default_store_path().ok_or(io::ErrorKind::NotFound)?;
            Self::save_globe_layout_confirmed_at(&path, before, to)
        }
    }

    fn save_globe_layout_confirmed_at(path: &Path, before: &Self, to: OskInputLanguage) -> io::Result<Self> {
        let mut next = before.clone();
        if !next.select_layout(to) { return Err(io::ErrorKind::WouldBlock.into()); }
        Self::save_current_layout_confirmed_at(path, before, &next)?;
        Ok(next)
    }

    // The checklist owns the final enabled/current pair only. Compare its exact
    // reviewed old preference object under the same lock used by Globe and
    // every other Aurora OSK writer; leave future JSON fields untouched.
    fn layout_set_delta(raw: Option<&str>, before: &Self, next: &Self) -> io::Result<serde_json::Value> {
        let stale=||io::Error::from(io::ErrorKind::WouldBlock);
        let invalid=||io::Error::from(io::ErrorKind::InvalidData);
        let mut expected=before.clone();
        expected.enabled_languages=next.enabled_languages.clone();
        expected.current_layout=next.current_layout;
        if next.enabled_languages.is_empty() || expected.sanitized()!=*next || next==before {
            return Err(invalid());
        }
        let mut record = match raw {
            Some(raw) => {
                let (record, observed) = Self::current_layout_record(raw)?;
                if &observed != before { return Err(stale()); }
                record
            }
            None if before == &Self::default() => serde_json::json!({}),
            None => return Err(stale()),
        };
        if before.enabled_languages != next.enabled_languages {
            let mut known = next.enabled_languages.iter().map(|layout| {
                serde_json::to_value(layout).map_err(|_| invalid())
            });
            let mut merged = Vec::new();
            let mut seen = Vec::new();
            if let Some(previous) = record.get("enabled_languages").and_then(|rows| rows.as_array()) {
                for row in previous {
                    match serde_json::from_value::<OskInputLanguage>(row.clone()) {
                        // This build cannot display or edit that identifier.
                        Err(_) => merged.push(row.clone()),
                        // Fill only retained, distinct known slots in the new
                        // visible order. Removed known rows and duplicates
                        // must not count as anchors for unavailable rows.
                        Ok(layout) if next.enabled_languages.contains(&layout)
                            && !seen.contains(&layout) =>
                        {
                            seen.push(layout);
                            if let Some(row) = known.next() {
                                merged.push(row?);
                            }
                        }
                        Ok(_) => {}
                    }
                }
            }
            for row in known {
                merged.push(row?);
            }
            record["enabled_languages"] = serde_json::Value::Array(merged);
        }
        // Commit the final current choice alongside the checklist. Even if
        // its projected value is unchanged, membership edits can re-enable
        // a stale raw selection that would otherwise become current again.
        record["current_layout"] = serde_json::to_value(next.current_layout).map_err(|_| invalid())?;
        Ok(record)
    }

    pub(super) fn save_layout_set_confirmed(before:&Self,next:&Self)->io::Result<()> {
        #[cfg(test)]
        { let _=(before,next);Err(io::ErrorKind::PermissionDenied.into()) }
        #[cfg(not(test))]
        {
            let path=Self::default_store_path().ok_or(io::ErrorKind::NotFound)?;
            Self::save_layout_set_confirmed_at(&path,before,next)
        }
    }

    fn save_layout_set_confirmed_at(path: &Path, before: &Self, next: &Self) -> io::Result<()> {
        Self::save_reviewed_delta_at(path, before, next, Self::layout_set_delta)
    }

    // The legacy boolean mirrors the explicit strength for older readers.
    // Neither member grants ownership of layouts or any other preference.
    fn haptic_strength_delta(raw: Option<&str>, before: &Self, next: &Self) -> io::Result<serde_json::Value> {
        let strength = next.key_haptic_strength.ok_or(io::ErrorKind::InvalidInput)?;
        let mut expected = before.clone();
        if !expected.set_haptic_strength(strength) || &expected != next || next.clone().sanitized() != *next {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut record = match raw {
            Some(raw) => {
                let (record, observed) = Self::current_layout_record(raw)?;
                if &observed != before { return Err(io::ErrorKind::WouldBlock.into()); }
                // None can also mean a future explicit setting this build cannot edit.
                if observed.key_haptic_strength.is_none()
                    && record.get("key_haptic_strength").is_some_and(|v| !v.is_null())
                {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                record
            }
            None if before == &Self::default() => serde_json::json!({}),
            None => return Err(io::ErrorKind::WouldBlock.into()),
        };
        record["key_haptic_strength"] = serde_json::to_value(strength).map_err(|_| io::ErrorKind::InvalidData)?;
        record["key_hover_haptics"] = serde_json::Value::from(next.key_hover_haptics);
        Ok(record)
    }

    pub(super) fn save_haptic_strength_confirmed(before: &Self, next: &Self) -> io::Result<()> {
        #[cfg(test)]
        { let _ = (before, next); Err(io::ErrorKind::PermissionDenied.into()) }
        #[cfg(not(test))]
        {
            let path = Self::default_store_path().ok_or(io::ErrorKind::NotFound)?;
            Self::save_haptic_strength_confirmed_at(&path, before, next)
        }
    }

    pub(super) fn save_haptic_strength_confirmed_at(path: &Path, before: &Self, next: &Self) -> io::Result<()> {
        Self::save_reviewed_delta_at(path, before, next, Self::haptic_strength_delta)
    }

    // A native keyboard rail changes exactly one reviewed numeric preference.
    // Keep other JSON members (including future unknown members) and the same
    // before-image/atomic-write/readback contract as the existing layout CAS.
    fn keyboard_rail_delta(raw:Option<&str>,before:&Self,next:&Self)->io::Result<serde_json::Value> {
        let invalid=||io::Error::from(io::ErrorKind::InvalidData);
        let stale=||io::Error::from(io::ErrorKind::WouldBlock);
        let mut expected=before.clone();
        let (key,pct)=if before.scale_pct!=next.scale_pct {
            expected.scale_pct=next.scale_pct;("scale_pct",next.scale_pct)
        }else if before.opacity_pct!=next.opacity_pct {
            expected.opacity_pct=next.opacity_pct;("opacity_pct",next.opacity_pct)
        }else if before.trackpad_sensitivity_pct!=next.trackpad_sensitivity_pct {
            expected.trackpad_sensitivity_pct=next.trackpad_sensitivity_pct;
            ("trackpad_sensitivity_pct",next.trackpad_sensitivity_pct)
        }else{return Err(invalid());};
        if expected!=*next || next.clone().sanitized()!=*next {return Err(invalid());}
        let mut value=match raw{
            Some(raw)=>{
                if Self::try_from_json(raw).map_err(|_|invalid())?!=*before{return Err(stale());}
                serde_json::from_str::<serde_json::Value>(raw).map_err(|_|invalid())?
            }
            None if *before==Self::default()=>serde_json::json!({}),
            None=>return Err(stale()),
        };
        value.as_object_mut().ok_or_else(invalid)?.insert(key.into(),serde_json::Value::from(pct));
        Ok(value)
    }

    pub(super) fn save_keyboard_rail_confirmed(before:&Self,next:&Self)->io::Result<()> {
        // The real settings file is never opened by synthetic UI tests.
        #[cfg(test)]
        {let _=(before,next);Err(io::ErrorKind::PermissionDenied.into())}
        #[cfg(not(test))]
        {
            let path=Self::default_store_path().ok_or(io::ErrorKind::NotFound)?;
            Self::save_keyboard_rail_confirmed_at(&path,before,next)
        }
    }

    pub(super) fn save_keyboard_rail_confirmed_at(path:&Path,before:&Self,next:&Self)->io::Result<()> {
        Self::save_reviewed_delta_at(path, before, next, Self::keyboard_rail_delta)
    }

    // A position write owns one surface. On the first desktop move only, split
    // the legacy shared position to leave the effective overlay unchanged.
    fn position_delta(
        raw: Option<&str>, before: &Self, next: &Self, surface: OskPositionSurface,
    ) -> io::Result<serde_json::Value> {
        let mut allowed = before.clone();
        if !allowed.set_position_for(surface, next.position_for(surface)) || &allowed != next {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut record = match raw {
            Some(raw) => {
                let (record, disk) = Self::current_layout_record(raw)?;
                if &disk != before { return Err(io::ErrorKind::WouldBlock.into()); }
                // optional_supported maps a future overlay mode to None. Never
                // overwrite that real value as though it were an absent legacy key.
                if disk.overlay_position.is_none()
                    && record.get("overlay_position").is_some_and(|v| !v.is_null())
                { return Err(io::ErrorKind::InvalidData.into()); }
                record
            }
            None if before == &Self::default() => serde_json::json!({}),
            None => return Err(io::ErrorKind::WouldBlock.into()),
        };
        if matches!(surface, OskPositionSurface::Desktop) {
            record["position"] = serde_json::to_value(next.position).map_err(|_| io::ErrorKind::InvalidData)?;
        }
        if before.overlay_position != next.overlay_position {
            record["overlay_position"] = serde_json::to_value(next.overlay_position).map_err(|_| io::ErrorKind::InvalidData)?;
        }
        Ok(record)
    }

    pub(super) fn save_position_confirmed_at(
        path: &Path, before: &Self, next: &Self, surface: OskPositionSurface,
    ) -> io::Result<()> {
        Self::save_reviewed_delta_at(path, before, next, |raw, old, new| Self::position_delta(raw, old, new, surface))
    }

    #[cfg(test)]
    pub(super) fn with_position_fixture(path: &Path, run: impl FnOnce()) {
        // Only an explicit private test path may stand in for the product store.
        struct Restore(Option<PathBuf>);
        impl Drop for Restore {
            fn drop(&mut self) { POSITION_FIXTURE.with(|slot| slot.replace(self.0.take())); }
        }
        let _restore = Restore(POSITION_FIXTURE.with(|slot| slot.replace(Some(path.to_owned()))));
        run();
    }

    pub(super) fn save_position_confirmed(
        before: &Self, next: &Self, surface: OskPositionSurface,
    ) -> io::Result<()> {
        #[cfg(test)]
        {
            POSITION_FIXTURE.with(|slot| {
                let path = slot.borrow();
                let path = path.as_deref().ok_or(io::ErrorKind::PermissionDenied)?;
                Self::save_position_confirmed_at(path, before, next, surface)
            })
        }
        #[cfg(not(test))]
        {
            let path = Self::default_store_path().ok_or(io::ErrorKind::NotFound)?;
            Self::save_position_confirmed_at(&path, before, next, surface)
        }
    }

    // A theme commit owns only the "theme" member. Older files may omit
    // fields and newer files may contain members this build cannot decode.
    fn theme_delta(raw: Option<&str>, before: &Self, next: &Self) -> io::Result<serde_json::Value> {
        let mut expected = before.clone();
        expected.theme = next.theme;
        if next.theme == before.theme || expected != *next || next.clone().sanitized() != *next {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut record = match raw {
            Some(raw) => {
                let parsed = Self::try_from_json(raw).map_err(|_| io::ErrorKind::InvalidData)?;
                if &parsed != before { return Err(io::ErrorKind::WouldBlock.into()); }
                serde_json::from_str::<serde_json::Value>(raw).map_err(|_| io::ErrorKind::InvalidData)?
            }
            None if before == &Self::default() => serde_json::json!({}),
            None => return Err(io::ErrorKind::WouldBlock.into()),
        };
        let object = record.as_object_mut().ok_or(io::ErrorKind::InvalidData)?;
        object.insert("theme".into(), serde_json::to_value(next.theme).map_err(|_| io::ErrorKind::InvalidData)?);
        // A valid compact legacy object can grow beyond the read limit when
        // prettified. Refuse before replacing it, not at readback afterwards.
        if serde_json::to_vec_pretty(&record).map_err(|_| io::ErrorKind::InvalidData)?.len() as u64 > MAX_PREFS_FILE_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(record)
    }

    pub(super) fn save_theme_confirmed(before: &Self, next: &Self) -> io::Result<()> {
        // UI tests supply a saver; production accounts are never test fixtures.
        #[cfg(test)]
        { let _ = (before, next); Err(io::ErrorKind::PermissionDenied.into()) }
        #[cfg(not(test))]
        {
            let path = Self::default_store_path().ok_or(io::ErrorKind::NotFound)?;
            Self::save_theme_confirmed_at(&path, before, next)
        }
    }

    pub(super) fn save_theme_confirmed_at(path: &Path, before: &Self, next: &Self) -> io::Result<()> {
        Self::save_reviewed_delta_at(path, before, next, Self::theme_delta)
    }

    // Lock, bounded read, exact before-image recheck, atomic replace, and
    // strict JSON + typed readback are identical for single-field commits.
    fn save_reviewed_delta_at(
        path: &Path, before: &Self, next: &Self,
        delta: impl FnOnce(Option<&str>, &Self, &Self) -> io::Result<serde_json::Value>,
    ) -> io::Result<()> {
        let _write=OSK_PREF_WRITE.lock().map_err(|_|io::ErrorKind::Other)?;
        let raw=Self::read_layout_raw(path)?;
        let value=delta(raw.as_deref(),before,next)?;
        let json=serde_json::to_string_pretty(&value).map_err(|_|io::ErrorKind::InvalidData)?;
        if json.len() as u64 > MAX_PREFS_FILE_BYTES { return Err(io::ErrorKind::InvalidData.into()); }
        if Self::read_layout_raw(path)?!=raw{return Err(io::ErrorKind::WouldBlock.into());}
        match std::fs::symlink_metadata(path.with_extension("json.tmp")){
            Ok(meta) if !meta.file_type().is_file()=>return Err(io::ErrorKind::InvalidData.into()),
            Err(error) if error.kind()!=io::ErrorKind::NotFound=>return Err(error),
            _=>{}
        }
        Self::write_json_unlocked(path,&json)?;
        let saved=Self::read_layout_raw(path)?.ok_or(io::ErrorKind::NotFound)?;
        if !Self::confirms_reviewed_readback(&saved, &value, next) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    fn confirms_reviewed_readback(raw: &str, record: &serde_json::Value, next: &Self) -> bool {
        serde_json::from_str::<serde_json::Value>(raw).ok().as_ref() == Some(record)
            && Self::try_from_json(raw).ok().as_ref() == Some(next)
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

// Existing normal save and conditional Globe share one in-process write lock.
// No new service, persistence path, or behavior change to other preferences.
static OSK_PREF_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
#[cfg(test)]
thread_local! {
    static POSITION_FIXTURE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w53_position_file_cas_preserves_unknown_fields_and_legacy_partner() {
        use OskPositionMode::{AutoAvoidFocus, DockBottom, DockTop};
        use OskPositionSurface::{Desktop, GameOverlay};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic-position.json");
        // Compact older file; no overlay key. Editing Desktop must materialize
        // that old effective overlay. Editing Overlay owns no desktop key.
        for surface in [Desktop, GameOverlay] {
            let raw = r#"{"future":{"v":[3,2,1]},"opacity_pct":81}"#;
            std::fs::write(&path, raw).unwrap();
            let old = OskPreferences::load_for_settings_at(&path).unwrap();
            let mut next = old.clone();
            assert!(next.set_position_for(surface, DockTop));
            OskPreferences::save_position_confirmed_at(&path, &old, &next, surface).unwrap();
            let mut wanted: serde_json::Value = serde_json::from_str(raw).unwrap();
            match surface {
                Desktop => {
                    wanted["position"] = serde_json::json!(DockTop);
                    wanted["overlay_position"] = serde_json::json!(AutoAvoidFocus);
                }
                GameOverlay => wanted["overlay_position"] = serde_json::json!(DockTop),
            }
            let saved = std::fs::read_to_string(&path).unwrap();
            assert!(OskPreferences::confirms_reviewed_readback(&saved, &wanted, &next));
            assert_eq!(OskPreferences::load_for_settings_at(&path).unwrap(), next);
            // An injected unreviewed second edit can never be smuggled into this receipt.
            let mut mixed = next.clone();
            assert!(mixed.set_position_for(surface, DockBottom));
            mixed.opacity_pct = 67;
            assert!(OskPreferences::save_position_confirmed_at(&path, &next, &mixed, surface).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
        }
    }

    #[test]
    fn w53_position_file_cas_rejects_stale_damaged_and_unreadable_before_images() {
        use OskPositionMode::{DockBottom, DockTop};
        use OskPositionSurface::{Desktop, GameOverlay};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic-position.json");
        let a = OskPreferences::default();
        for surface in [Desktop, GameOverlay] {
            let mut c = a.clone();
            assert!(c.set_position_for(surface, DockTop));
            let mut b = a.clone();
            assert!(b.set_position_for(surface, DockBottom));
            let mut row = serde_json::to_value(&b).unwrap();
            row["future"] = serde_json::json!({"revision": 91});
            let bytes = serde_json::to_vec(&row).unwrap();
            std::fs::write(&path, &bytes).unwrap();
            assert_eq!(OskPreferences::save_position_confirmed_at(&path, &a, &c, surface)
                .unwrap_err().kind(), io::ErrorKind::WouldBlock);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                let locked = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
                assert!(OskPreferences::save_position_confirmed_at(&path, &a, &c, surface).is_err());
                drop(locked);
                assert_eq!(std::fs::read(&path).unwrap(), bytes);
            }
            // Directory, malformed JSON and an undecodable explicit partner
            // are not proof of a legacy default. Do not replace their content.
            assert!(OskPreferences::save_position_confirmed_at(dir.path(), &a, &c, surface).is_err());
            for bad in ["{broken", r#"{"overlay_position":"FutureFloating","extra":2}"#] {
                std::fs::write(&path, bad).unwrap();
                assert!(OskPreferences::save_position_confirmed_at(&path, &a, &c, surface).is_err());
                assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
            }
        }
    }

    #[test]
    fn defaults_match_language_and_scale_requirements() {
        let prefs = OskPreferences::default();
        assert_eq!(prefs.theme, OskThemePreset::SteamDeckDefault);
        assert_eq!(prefs.position, OskPositionMode::AutoAvoidFocus);
        assert_eq!(prefs.scale_pct, DEFAULT_SCALE_PCT);
        assert_eq!(prefs.opacity_pct, DEFAULT_OPACITY_PCT);
        assert_eq!(
            prefs.trackpad_sensitivity_pct,
            DEFAULT_TRACKPAD_SENSITIVITY_PCT
        );
        assert!(prefs.key_hover_haptics);
        assert!(prefs.trigger_clicks);
        assert_eq!(
            prefs.enabled_languages,
            vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty]
        );
        assert!((prefs.scale_factor() - 1.0).abs() <= f32::EPSILON);
        assert!((prefs.opacity_alpha() - 0.92).abs() <= 1e-6);
        assert!((prefs.trackpad_sensitivity_factor() - 1.0).abs() <= f32::EPSILON);
    }

    #[test]
    fn empty_language_guard_prevents_zero_languages() {
        let mut prefs = OskPreferences::default();

        // Removing down to 1 language succeeds, removing the last is rejected.
        assert!(prefs.disable_language(OskInputLanguage::ZhCnPinyin));
        assert_eq!(prefs.enabled_languages, vec![OskInputLanguage::EnUsQwerty]);
        assert!(!prefs.disable_language(OskInputLanguage::EnUsQwerty));
        assert_eq!(prefs.enabled_languages, vec![OskInputLanguage::EnUsQwerty]);

        // Clearing directly is recovered on sanitize.
        prefs.enabled_languages.clear();
        prefs.sanitize();
        assert_eq!(
            prefs.enabled_languages,
            vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty]
        );
    }

    #[test]
    fn deduplicates_enabled_languages_preserving_order() {
        let prefs = OskPreferences {
            enabled_languages: vec![
                OskInputLanguage::RuRu,
                OskInputLanguage::EnUsQwerty,
                OskInputLanguage::RuRu,
                OskInputLanguage::ZhCnPinyin,
                OskInputLanguage::EnUsQwerty,
            ],
            ..Default::default()
        }
        .sanitized();
        assert_eq!(
            prefs.enabled_languages,
            vec![
                OskInputLanguage::RuRu,
                OskInputLanguage::EnUsQwerty,
                OskInputLanguage::ZhCnPinyin,
            ]
        );
    }

    #[test]
    fn w52_keyboard_position_legacy_value_splits_without_moving_the_other_surface() {
        use OskPositionMode::{AutoAvoidFocus, DockBottom, DockTop};
        use OskPositionSurface::{Desktop, GameOverlay};
        let legacy = OskPreferences::try_from_json(r#"{"position":"DockTop","opacity_pct":88}"#).unwrap();
        assert_eq!((legacy.position_for(Desktop), legacy.position_for(GameOverlay)), (DockTop, DockTop));
        let mut desktop_first = legacy.clone();
        assert!(desktop_first.set_position_for(Desktop, DockBottom));
        assert_eq!((desktop_first.position_for(Desktop), desktop_first.position_for(GameOverlay)), (DockBottom, DockTop));
        let mut overlay_first = legacy;
        assert!(overlay_first.set_position_for(GameOverlay, AutoAvoidFocus));
        assert_eq!((overlay_first.position_for(Desktop), overlay_first.position_for(GameOverlay)), (DockTop, AutoAvoidFocus));
        assert_eq!(OskPreferences::try_from_json(&desktop_first.to_json().unwrap()).unwrap(), desktop_first);
        assert_eq!(OskPreferences::try_from_json(&overlay_first.to_json().unwrap()).unwrap(), overlay_first);
    }

    #[test]
    fn m24z_settings_layout_only_marks_explicit_recent_or_enabled_public_fallback() {
        use OskInputLanguage::{EnUsQwerty as En, RuRu as Ru, ZhCnPinyin as Zh};
        use i18n::Lang::{English, SimplifiedChinese};
        let mut prefs = OskPreferences {
            enabled_languages: vec![Ru, En, Zh],
            current_layout: None,
            ..Default::default()
        };
        assert_eq!(prefs.settings_current_layout(English, None), Some(En));
        assert_eq!(prefs.settings_current_layout(SimplifiedChinese, None), Some(Zh));
        assert_eq!(prefs.settings_current_layout(English, Some(Ru)), Some(Ru));
        assert!(prefs.select_layout(Zh));
        assert_eq!(prefs.settings_current_layout(English, Some(Ru)), Some(Zh));
        prefs.enabled_languages = vec![Ru, En];
        assert_eq!(prefs.settings_current_layout(English, Some(Ru)), None);
        prefs.current_layout = None;
        assert_eq!(prefs.settings_current_layout(SimplifiedChinese, Some(Zh)), Some(En));
        prefs.enabled_languages = vec![Ru];
        assert_eq!(prefs.settings_current_layout(SimplifiedChinese, Some(Zh)), None);
        assert_eq!(prefs.settings_current_layout(English, Some(Ru)), Some(Ru));
        assert_eq!(prefs.current_layout, None, "marker observation never persists a choice");
    }

    #[test]
    fn w52_layout_order_default_removal_and_protected_fallback_are_independent() {
        use OskInputLanguage::{EnUsQwerty as En, RuRu as Ru, ZhCnPinyin as Zh};
        let mut prefs = OskPreferences::from_json(
            r#"{"position":"DockBottom","overlay_position":"UnknownPosition","current_layout":"UnknownLayout","enabled_languages":["EnUsQwerty","ZhCnPinyin"]}"#,
        );
        assert_eq!(prefs.position, OskPositionMode::DockBottom);
        assert_eq!(prefs.overlay_position, None);
        assert_eq!(prefs.current_layout, None);
        assert!(!prefs.select_layout(Ru));
        prefs.enable_language(Ru);
        assert!(prefs.select_layout(Zh));
        assert!(prefs.move_layout_earlier(Ru));
        assert_eq!(prefs.enabled_languages, [En, Ru, Zh]);
        assert_eq!(prefs.selected_layout_for_field(false), Some(En));
        assert_eq!(prefs.selected_layout_for_field(true), Some(Zh));
        assert_eq!(prefs.current_layout, Some(Zh));
        assert!(prefs.disable_language(Zh));
        assert_eq!(prefs.current_layout, Some(En));
        assert!(prefs.disable_language(Ru));
        assert!(!prefs.disable_language(En));
        assert_eq!(prefs.enabled_languages, [En]);
    }

    #[test]
    fn w52_native_catalog_order_and_exact_readback_preserve_known_legacy_values() {
        use OskInputLanguage::*;
        let mut prefs = OskPreferences::from_json(
            r#"{"position":"DockTop","enabled_languages":["FrFrAzerty","UnknownFuture","RuRu","EsEsQwerty","DeDeQwertz","FrFrAzerty"],"current_layout":"EsEsQwerty"}"#);
        assert_eq!(prefs.position, OskPositionMode::DockTop);
        assert_eq!(prefs.enabled_languages, [FrFrAzerty, RuRu, EsEsQwerty, DeDeQwertz]);
        assert_eq!(prefs.current_layout, Some(EsEsQwerty));
        assert_eq!(prefs.selected_layout_for_field(false), Some(EsEsQwerty));
        assert!(prefs.move_layout_earlier(DeDeQwertz));
        assert!(prefs.select_layout(FrFrAzerty));
        let raw = prefs.to_json().unwrap();
        assert!(prefs.confirms_exact_readback(&raw));
        assert_eq!(OskPreferences::try_from_json(&raw).unwrap(), prefs);
        assert_eq!(prefs.enabled_languages, [FrFrAzerty, RuRu, DeDeQwertz, EsEsQwerty]);
        assert!(!prefs.confirms_exact_readback(&raw.replace("FrFrAzerty", "UnknownFuture")));
        let unknown = OskPreferences::from_json(
            r#"{"position":"DockTop","enabled_languages":["Future"],"current_layout":"Future"}"#);
        assert_eq!(unknown.position, OskPositionMode::DockTop);
        assert_eq!(unknown.enabled_languages, OskPreferences::default_enabled_languages());
        assert_eq!(unknown.current_layout, None);
        assert_eq!(OskPreferences::from_json(r#"{"position":"DockTop"}"#).enabled_languages,
                   OskPreferences::default_enabled_languages());
        for layout in [DeDeQwertz, FrFrAzerty, EsEsQwerty, DaDkQwerty, NbNoQwerty, SvSeQwerty, FiFiQwerty] {
            for lang in i18n::Lang::ALL {
                assert_eq!(layout.display_name(lang), layout.native_name().unwrap());
                assert!(!layout.bcp47().is_empty() && !layout.short_label().is_empty());
            }
        }
    }

    #[test]
    fn w52_exact_readback_rejects_a_missing_explicit_layout_even_if_defaults_match() {
        let mut prefs = OskPreferences::default();
        assert!(prefs.select_layout(OskInputLanguage::ZhCnPinyin));
        assert!(prefs.set_position_for(OskPositionSurface::GameOverlay, OskPositionMode::DockBottom));
        let raw = prefs.to_json().unwrap();
        assert!(prefs.confirms_exact_readback(&raw));
        let mut missing = serde_json::from_str::<serde_json::Value>(&raw).unwrap();
        missing.as_object_mut().unwrap().remove("current_layout");
        assert!(!prefs.confirms_exact_readback(&missing.to_string()));
        missing["current_layout"] = serde_json::Value::String("ZhCnPinyin".into());
        missing["overlay_position"] = serde_json::Value::String("DockTop".into());
        assert!(!prefs.confirms_exact_readback(&missing.to_string()));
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

        prefs.set_trackpad_sensitivity_pct(10);
        assert_eq!(prefs.trackpad_sensitivity_pct, TRACKPAD_SENSITIVITY_MIN);
        prefs.set_trackpad_sensitivity_pct(250);
        assert_eq!(prefs.trackpad_sensitivity_pct, TRACKPAD_SENSITIVITY_MAX);

        let raw = OskPreferences {
            scale_pct: 5,
            opacity_pct: 200,
            trackpad_sensitivity_pct: 10,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(raw.scale_pct, SCALE_PCT_MIN);
        assert_eq!(raw.opacity_pct, OPACITY_PCT_MAX);
        assert_eq!(raw.trackpad_sensitivity_pct, TRACKPAD_SENSITIVITY_MIN);
    }

    #[test]
    fn json_round_trip_clamping_legacy_compat_and_fallback() {
        let original = OskPreferences {
            theme: OskThemePreset::OdinDark,
            position: OskPositionMode::DockTop,
            overlay_position: None,
            current_layout: None,
            scale_pct: 115,
            opacity_pct: 85,
            trackpad_sensitivity_pct: 140,
            key_hover_haptics: false,
            key_haptic_strength: Some(HapticUiStrength::Off),
            trigger_clicks: false,
            enabled_languages: vec![
                OskInputLanguage::ZhCnPinyin,
                OskInputLanguage::RuRu,
                OskInputLanguage::EnUsQwerty,
            ],
        };
        let json = original.to_json().expect("serialize OskPreferences");
        let restored = OskPreferences::from_json(&json);
        assert_eq!(restored, original);

        // Legacy fields from older osk_prefs.json schemas are ignored cleanly,
        // while out-of-range values & empty languages are clamped and repaired.
        let legacy_messy = r#"{
            "theme": "HighContrast",
            "position": "AutoAvoidFocus",
            "scale_pct": 255,
            "opacity_pct": 10,
            "dual_thumb_mode": true,
            "key_repeat_delay_ms": 50,
            "key_repeat_interval_ms": 500,
            "pinyin_fuzzy_enabled": true,
            "pinyin_local_only": true,
            "active_language": "ZhCnPinyin",
            "enabled_languages": []
        }"#;
        let parsed = OskPreferences::from_json(legacy_messy);
        assert_eq!(parsed.theme, OskThemePreset::HighContrast);
        assert_eq!(parsed.scale_pct, SCALE_PCT_MAX);
        assert_eq!(parsed.opacity_pct, OPACITY_PCT_MIN);
        assert!(parsed.trigger_clicks);
        assert_eq!(
            parsed.enabled_languages,
            vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty]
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
    fn w52_globe_delta_readback_changes_only_layout_and_rejects_newer_or_damaged_record() {
        use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};
        let dir = tempfile::tempdir().unwrap(); // isolated fixture, never default_store_path
        let path = dir.path().join(OSK_PREFS_FILENAME);
        let raw = r#"{"opacity_pct":88,"current_layout":"EnUsQwerty","unknown_future":{"keep":true}}"#;
        std::fs::write(&path, raw).unwrap();
        let before = OskPreferences::try_from_json(raw).unwrap();
        assert_eq!(before.current_layout, Some(En));
        let next = OskPreferences::save_globe_layout_confirmed_at(&path, &before, Zh).unwrap();
        assert_eq!(next.current_layout, Some(Zh));
        let mut expected: serde_json::Value = serde_json::from_str(raw).unwrap();
        expected["current_layout"] = serde_json::json!("ZhCnPinyin");
        let actual = std::fs::read_to_string(&path).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&actual).unwrap(), expected);
        assert_eq!(OskPreferences::try_from_json(&actual).unwrap(), next);
        assert!(OskPreferences::save_globe_layout_confirmed_at(&path, &before, Zh).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), actual);
        std::fs::write(&path, "{bad").unwrap();
        assert!(OskPreferences::save_globe_layout_confirmed_at(&path, &next, En).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{bad");
        let missing = dir.path().join("first-use.json");
        let default = OskPreferences::default();
        let selected = OskPreferences::save_globe_layout_confirmed_at(&missing, &default, En).unwrap();
        assert_eq!(selected.current_layout, Some(En));
        assert_eq!(serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(missing).unwrap()).unwrap(),
            serde_json::json!({"current_layout":"EnUsQwerty"}));
    }

    #[test]
    fn w53_m33z_current_choice_preserves_latest_unknowns_and_rejects_stale_snapshot() {
        use OskInputLanguage::{EnUsQwerty as En, FrFrAzerty as Fr, RuRu as Ru};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(OSK_PREFS_FILENAME);
        let mut record = serde_json::json!({
            "enabled_languages":["EnUsQwerty","FutureEntry","RuRu","FrFrAzerty"],
            "current_layout":"EnUsQwerty", "opacity_pct":87, "overlay_position":"DockTop",
            "future":{"revision":1}
        });
        std::fs::write(&path, record.to_string()).unwrap();
        let before = OskPreferences::load_for_settings_at(&path).unwrap();
        assert_eq!(before.enabled_languages, [En, Ru, Fr]);
        let mut next = before.clone();
        assert!(next.select_layout(Fr)); // arbitrary listed choice, not the Globe's next
        record["future"] = serde_json::json!({"revision":2,"nested":[true,null]});
        std::fs::write(&path, record.to_string()).unwrap();
        OskPreferences::save_current_layout_confirmed_at(&path, &before, &next).unwrap();
        record["current_layout"] = serde_json::json!("FrFrAzerty");
        let saved = std::fs::read_to_string(&path).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&saved).unwrap(), record);
        assert_eq!(OskPreferences::load_for_settings_at(&path).unwrap(), next);
        assert!(OskPreferences::confirms_reviewed_readback(&saved, &record, &next));
        let mut wrong = record.clone(); wrong.as_object_mut().unwrap().remove("future");
        assert!(!OskPreferences::confirms_reviewed_readback(&wrong.to_string(), &record, &next));
        wrong = record.clone(); wrong.as_object_mut().unwrap().remove("current_layout");
        assert!(!OskPreferences::confirms_reviewed_readback(&wrong.to_string(), &record, &next));

        let mut pick = next.clone(); assert!(pick.select_layout(Ru));
        for (key, update) in [
            ("enabled_languages", serde_json::json!(["EnUsQwerty","FrFrAzerty"])),
            ("enabled_languages", serde_json::json!(["RuRu","EnUsQwerty","FrFrAzerty"])),
            ("current_layout", serde_json::json!("EnUsQwerty")),
            ("opacity_pct", serde_json::json!(94)),
        ] {
            let mut external = record.clone();
            external[key] = update;
            let bytes = external.to_string();
            std::fs::write(&path, &bytes).unwrap();
            assert_eq!(OskPreferences::save_current_layout_confirmed_at(&path, &next, &pick)
                .unwrap_err().kind(), io::ErrorKind::WouldBlock);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn w53_m33z_settings_load_and_choice_distinguish_absent_from_invalid_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(OSK_PREFS_FILENAME);
        let before = OskPreferences::load_for_settings_at(&path).unwrap();
        assert_eq!(before, OskPreferences::default());
        let mut next = before.clone();
        assert!(next.select_layout(OskInputLanguage::EnUsQwerty));
        let mut stale = before.clone(); stale.opacity_pct = 87;
        let mut other = stale.clone(); other.current_layout = next.current_layout;
        assert!(OskPreferences::save_current_layout_confirmed_at(&path, &stale, &other).is_err());
        assert!(!path.exists(), "only the reviewed first-use defaults may create a file");
        OskPreferences::save_current_layout_confirmed_at(&path, &before, &next).unwrap();
        let initial = std::fs::read_to_string(&path).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&initial).unwrap(),
            serde_json::json!({"current_layout":"EnUsQwerty"}));
        let mut forged = next.clone();
        assert!(forged.select_layout(OskInputLanguage::ZhCnPinyin));
        forged.opacity_pct = 90;
        assert!(OskPreferences::save_current_layout_confirmed_at(&path, &next, &forged).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), initial);
        for bytes in [b"{invalid".as_slice(), &[0xff], b"[]", b"{\"enabled_languages\":[]}",
            br#"{"enabled_languages":["future"]}"#,
            br#"{"enabled_languages":["EnUsQwerty"],"current_layout":"UnknownFuture"}"#] {
            std::fs::write(&path, bytes).unwrap();
            assert!(OskPreferences::load_for_settings_at(&path).is_err());
            assert!(OskPreferences::save_current_layout_confirmed_at(&path, &before, &next).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        assert!(OskPreferences::load_for_settings_at(dir.path()).is_err());
        assert!(OskPreferences::save_current_layout_confirmed_at(dir.path(), &before, &next).is_err());
        assert!(dir.path().is_dir());
        let oversized = vec![b' '; MAX_PREFS_FILE_BYTES as usize + 1];
        std::fs::write(&path, &oversized).unwrap();
        assert!(OskPreferences::load_for_settings_at(&path).is_err());
        assert!(OskPreferences::save_current_layout_confirmed_at(&path, &before, &next).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), oversized);
    }

    #[test]
    fn m43q_disabled_saved_layout_recovers_without_rewriting_unowned_fields() {
        use OskInputLanguage::{EnUsQwerty as En, FrFrAzerty as Fr, RuRu as Ru};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(OSK_PREFS_FILENAME);
        let raw = r#"{"enabled_languages":["FutureEntry","FrFrAzerty","EnUsQwerty"],"current_layout":"RuRu","future":{"keep":true}}"#;
        std::fs::write(&path, raw).unwrap();
        let fallback = OskPreferences::load_for_settings_at(&path).unwrap();
        assert_eq!(fallback, OskPreferences::load_from_path(&path));
        assert_eq!(fallback.enabled_languages, [Fr, En]);
        assert_eq!(fallback.current_layout, Some(Fr));
        assert_eq!(fallback.settings_current_layout(i18n::Lang::English, Some(Ru)), Some(Fr));
        assert_eq!(fallback.selected_layout_for_field(false), Some(Fr));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw, "a read is not a repair write");

        let mut changed = fallback.clone();
        changed.set_opacity_pct(83);
        OskPreferences::save_keyboard_rail_confirmed_at(&path, &fallback, &changed).unwrap();
        let mut expected: serde_json::Value = serde_json::from_str(raw).unwrap();
        expected["opacity_pct"] = serde_json::json!(83);
        let disk = std::fs::read_to_string(&path).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&disk).unwrap(), expected);
        assert_eq!(OskPreferences::load_for_settings_at(&path).unwrap(), changed);

        // A newly available old language must not reclaim the current layout.
        let mut edited = changed.clone();
        edited.enable_language(Ru);
        OskPreferences::save_layout_set_confirmed_at(&path, &changed, &edited).unwrap();
        let reopened = OskPreferences::load_for_settings_at(&path).unwrap();
        assert_eq!(reopened.enabled_languages, [Fr, En, Ru]);
        assert_eq!(reopened.current_layout, Some(Fr));
        assert_eq!(OskPreferences::load_from_path(&path), reopened);
        let selected = OskPreferences::save_globe_layout_confirmed_at(&path, &reopened, En).unwrap();
        assert_eq!(selected.current_layout, Some(En));
        assert_eq!(OskPreferences::load_for_settings_at(&path).unwrap(), selected);
        assert_eq!(OskPreferences::load_from_path(&path), selected);
    }

    #[test]
    fn m43q_haptic_update_preserves_newer_layouts_and_legacy_projection() {
        use OskInputLanguage::{EnUsQwerty as En, FrFrAzerty as Fr, RuRu as Ru};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(OSK_PREFS_FILENAME);
        let raw = r#"{"enabled_languages":["FrFrAzerty","FutureEntry","EnUsQwerty"],"current_layout":"RuRu","key_hover_haptics":true,"future":{"keep":true}}"#;
        std::fs::write(&path, raw).unwrap();
        let before = OskPreferences::load_for_settings_at(&path).unwrap();
        let mut pending = before.clone();
        assert!(pending.set_haptic_strength(HapticUiStrength::Off));

        let mut external: serde_json::Value = serde_json::from_str(raw).unwrap();
        external["enabled_languages"] = serde_json::json!(["RuRu", "FutureEntry", "EnUsQwerty", "FrFrAzerty"]);
        let disk = external.to_string();
        std::fs::write(&path, &disk).unwrap();
        assert_eq!(OskPreferences::save_haptic_strength_confirmed_at(&path, &before, &pending)
            .unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), disk);
        let current = OskPreferences::load_for_settings_at(&path).unwrap();
        assert_eq!(current.enabled_languages, [Ru, En, Fr]);
        assert_eq!(current.current_layout, Some(Ru));
        let mut retry = current.clone();
        assert!(retry.set_haptic_strength(HapticUiStrength::Off));
        let mut forged = retry.clone();
        assert!(forged.select_layout(En));
        assert!(OskPreferences::save_haptic_strength_confirmed_at(&path, &current, &forged).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), disk);

        OskPreferences::save_haptic_strength_confirmed_at(&path, &current, &retry).unwrap();
        external["key_haptic_strength"] = serde_json::json!("off");
        external["key_hover_haptics"] = serde_json::json!(false);
        let disk = std::fs::read_to_string(&path).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&disk).unwrap(), external);
        let reopened = OskPreferences::load_for_settings_at(&path).unwrap();
        assert_eq!(reopened, retry);
        assert_eq!(reopened.haptic_strength(), HapticUiStrength::Off);
    }

    #[cfg(windows)]
    #[test]
    fn w53_m33z_current_choice_refuses_unreadable_regular_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(OSK_PREFS_FILENAME);
        std::fs::write(&path, "{}").unwrap();
        let before = OskPreferences::load_for_settings_at(&path).unwrap();
        let mut next = before.clone(); assert!(next.select_layout(OskInputLanguage::EnUsQwerty));
        // Exclusive handle only on this synthetic, isolated fixture.
        let locked = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        assert!(OskPreferences::load_for_settings_at(&path).is_err());
        assert!(OskPreferences::save_current_layout_confirmed_at(&path, &before, &next).is_err());
        drop(locked);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
    }

    #[test]
    fn keyboard_haptic_level_migrates_and_requires_explicit_readback() {
        use HapticUiStrength::{High, Medium, Off};
        let mut legacy = OskPreferences::from_json(r#"{"key_hover_haptics":false,"scale_pct":115}"#);
        assert_eq!(legacy.haptic_strength(), Off);
        assert_eq!(legacy.scale_pct, 115);
        assert_eq!(OskPreferences::from_json(r#"{"key_hover_haptics":true}"#).haptic_strength(), Medium);
        let future = OskPreferences::from_json(
            r#"{"key_hover_haptics":false,"key_haptic_strength":"future","scale_pct":115}"#,
        );
        assert_eq!(future, legacy);
        assert_eq!(OskPreferences::from_json(
            r#"{"key_hover_haptics":false,"key_haptic_strength":"high"}"#,
        ).haptic_strength(), High);
        for strength in HapticUiStrength::ALL {
            assert!(legacy.set_haptic_strength(strength));
            assert!(!legacy.set_haptic_strength(strength));
            assert_eq!(legacy.key_hover_haptics, strength != Off);
            let json = legacy.to_json().unwrap();
            assert_eq!(OskPreferences::try_from_json(&json).unwrap(), legacy);
            assert!(legacy.confirms_exact_readback(&json));
            let mut repaired: serde_json::Value = serde_json::from_str(&json).unwrap();
            repaired.as_object_mut().unwrap().remove("key_haptic_strength");
            assert!(!legacy.confirms_exact_readback(&repaired.to_string()));
        }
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
    fn display_names_match_all_locales_and_preserve_the_original_chinese_labels() {
        use crate::bigpicture::system::accessibility::fixed_label;
        use i18n::Lang;

        for active in Lang::ALL {
            crate::builtin::with_language(active, || {
                for requested in Lang::ALL {
                    let check = |name: &str, key: &'static str, chinese: &str, expected_zh: &str| {
                        assert!(!name.is_empty(), "{key}: {requested:?}");
                        assert_eq!(name, fixed_label(requested, key), "{key}: {requested:?}");
                        if active == requested {
                            assert_eq!(name, i18n::tr(key));
                        }
                        if requested == Lang::English {
                            assert_eq!(name, key);
                        }
                        if requested == Lang::SimplifiedChinese {
                            assert_eq!(name, expected_zh, "missing or changed zh-CN key: {key}");
                            assert_eq!(name, chinese);
                        }
                    };
                    for (v, zh) in OskThemePreset::ALL.into_iter().zip(["Steam Deck 默认", "夜间护眼", "高对比度", "Odin 深邃暗黑"]) {
                        check(v.display_name(requested), v.display_name_en(), v.display_name_zh_cn(), zh);
                    }
                    for (v, zh) in OskPositionMode::ALL.into_iter().zip(["自动避让输入框", "固定底部", "固定顶部"]) {
                        check(v.display_name(requested), v.display_name_en(), v.display_name_zh_cn(), zh);
                    }
                    for (v, zh) in OskInputLanguage::ALL.into_iter().zip(["简体中文（拼音）", "英语（美式 QWERTY）", "俄语（ЙЦУКЕН）"]) {
                        assert!(!v.bcp47().is_empty() && !v.short_label().is_empty());
                        check(v.display_name(requested), v.display_name_en(), v.display_name_zh_cn(), zh);
                    }
                    assert_eq!(i18n::language(), active);
                }
            });
        }
    }
}

#[cfg(test)]
#[test]
fn w52_layout_set_delta_preserves_unknown_and_rejects_stale_or_invalid_selection() {
    use OskInputLanguage::*;
    let before=OskPreferences::default();
    let mut object=serde_json::to_value(&before).unwrap();
    object["future_layout_field"]=serde_json::json!({"opaque":[7,8,9]});
    let raw=object.to_string();
    let mut next=before.clone();
    next.enabled_languages=vec![EnUsQwerty,RuRu];
    next.current_layout=Some(RuRu);
    let result=OskPreferences::layout_set_delta(Some(&raw),&before,&next).unwrap();
    assert_eq!(result["future_layout_field"],object["future_layout_field"]);
    assert_eq!(OskPreferences::try_from_json(&result.to_string()).unwrap(),next);
    let mut stripped=result.clone();stripped.as_object_mut().unwrap().remove("current_layout");
    stripped.as_object_mut().unwrap().remove("enabled_languages");
    object.as_object_mut().unwrap().remove("current_layout");
    object.as_object_mut().unwrap().remove("enabled_languages");
    assert_eq!(stripped,object);
    assert!(OskPreferences::layout_set_delta(Some(&result.to_string()),&before,&next).is_err());
    assert!(OskPreferences::layout_set_delta(Some("not-json"),&before,&next).is_err());
    let mut invalid=next.clone();invalid.enabled_languages.clear();
    assert!(OskPreferences::layout_set_delta(Some(&raw),&before,&invalid).is_err());
    invalid=next.clone();invalid.scale_pct=before.scale_pct+1;
    assert!(OskPreferences::layout_set_delta(Some(&raw),&before,&invalid).is_err());
    invalid=next.clone();invalid.enabled_languages.push(RuRu);
    assert!(OskPreferences::layout_set_delta(Some(&raw),&before,&invalid).is_err());
    assert!(OskPreferences::layout_set_delta(None,&before,&next).is_ok());
    assert!(OskPreferences::layout_set_delta(None,&next,&before).is_err());
}

#[cfg(test)]
#[test]
fn w52_layout_set_confirmed_uses_isolated_file_and_keeps_external_fields_on_conflict() {
    use OskInputLanguage::*;
    let dir=tempfile::tempdir().unwrap();
    let path=dir.path().join(OSK_PREFS_FILENAME);
    let raw=r#"{"opacity_pct":88,"current_layout":"EnUsQwerty","unknown_future":{"keep":true}}"#;
    std::fs::write(&path,raw).unwrap();
    let before=OskPreferences::try_from_json(raw).unwrap();
    let mut next=before.clone();next.enabled_languages=vec![EnUsQwerty,RuRu];
    OskPreferences::save_layout_set_confirmed_at(&path,&before,&next).unwrap();
    let confirmed=std::fs::read_to_string(&path).unwrap();
    assert_eq!(OskPreferences::try_from_json(&confirmed).unwrap(),next);
    let value:serde_json::Value=serde_json::from_str(&confirmed).unwrap();
    assert_eq!(value["unknown_future"],serde_json::json!({"keep":true}));
    assert_eq!(value["opacity_pct"],88);
    assert!(OskPreferences::save_layout_set_confirmed_at(&path,&before,&next).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(),confirmed);
    std::fs::write(&path,"{bad").unwrap();
    assert!(OskPreferences::save_layout_set_confirmed_at(&path,&next,&before).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(),"{bad");
}

#[cfg(test)]
#[test]
fn w52_osk_theme_file_cas_preserves_unowned_fields_and_refuses_stale_or_invalid_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(OSK_PREFS_FILENAME);
    let raw = r#"{"opacity_pct":88,"future":{"keep":[1,2]},"enabled_languages":["EnUsQwerty","Future"]}"#;
    std::fs::write(&path, raw).unwrap();
    let before = OskPreferences::try_from_json(raw).unwrap();
    let mut next = before.clone();
    next.theme = OskThemePreset::HighContrast;

    // Never write if even one other known setting has advanced since review.
    let concurrent = raw.replace("88", "86");
    std::fs::write(&path, &concurrent).unwrap();
    assert_eq!(OskPreferences::save_theme_confirmed_at(&path, &before, &next).unwrap_err().kind(),
               io::ErrorKind::WouldBlock);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), concurrent);
    std::fs::write(&path, raw).unwrap();
    let mut forged = next.clone(); forged.opacity_pct = 90;
    assert!(OskPreferences::save_theme_confirmed_at(&path, &before, &forged).is_err());
    assert!(OskPreferences::save_theme_confirmed_at(&path, &before, &before).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);

    OskPreferences::save_theme_confirmed_at(&path, &before, &next).unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    let mut expected: serde_json::Value = serde_json::from_str(raw).unwrap();
    expected["theme"] = serde_json::json!("HighContrast");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&saved).unwrap(), expected);
    assert_eq!(OskPreferences::try_from_json(&saved).unwrap(), next);
    assert!(OskPreferences::save_theme_confirmed_at(&path, &before, &next).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    std::fs::write(&path, "{bad").unwrap();
    assert!(OskPreferences::save_theme_confirmed_at(&path, &before, &next).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{bad");

    let near_limit = serde_json::json!({"future":"x".repeat(MAX_PREFS_FILE_BYTES as usize - 20)}).to_string();
    assert!(near_limit.len() as u64 <= MAX_PREFS_FILE_BYTES);
    std::fs::write(&path, &near_limit).unwrap();
    let old = OskPreferences::default();
    let mut larger = old.clone(); larger.theme = OskThemePreset::HighContrast;
    assert!(OskPreferences::save_theme_confirmed_at(&path, &old, &larger).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), near_limit);

    let absent = dir.path().join("first-use.json");
    assert!(OskPreferences::save_theme_confirmed_at(&absent, &before, &next).is_err());
    assert!(!absent.exists());
    let default = OskPreferences::default();
    let mut first = default.clone(); first.theme = OskThemePreset::NightShift;
    OskPreferences::save_theme_confirmed_at(&absent, &default, &first).unwrap();
    assert_eq!(OskPreferences::load_from_path(&absent), first);
}

#[cfg(test)]
#[test]
fn w52_keyboard_rail_confirmed_single_field_preserves_unknown_and_rejects_conflict() {
    let dir=tempfile::tempdir().unwrap();
    let path=dir.path().join(OSK_PREFS_FILENAME);
    let raw=r#"{"scale_pct":105,"opacity_pct":92,"trackpad_sensitivity_pct":75,"current_layout":"EnUsQwerty","unknown_future":{"keep":true}}"#;
    std::fs::write(&path,raw).unwrap();
    let before=OskPreferences::try_from_json(raw).unwrap();
    let mut next=before.clone();next.set_trackpad_sensitivity_pct(50);
    let mut invalid=next.clone();invalid.set_opacity_pct(95);
    assert!(OskPreferences::save_keyboard_rail_confirmed_at(&path,&before,&invalid).is_err());
    invalid=next.clone();invalid.current_layout=None;
    assert!(OskPreferences::save_keyboard_rail_confirmed_at(&path,&before,&invalid).is_err());
    assert!(OskPreferences::save_keyboard_rail_confirmed_at(&path,&before,&before).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(),raw);
    OskPreferences::save_keyboard_rail_confirmed_at(&path,&before,&next).unwrap();
    let saved=std::fs::read_to_string(&path).unwrap();
    assert_eq!(OskPreferences::try_from_json(&saved).unwrap(),next);
    let old:serde_json::Value=serde_json::from_str(raw).unwrap();
    let actual:serde_json::Value=serde_json::from_str(&saved).unwrap();
    let mut expected=old;expected["trackpad_sensitivity_pct"]=serde_json::json!(50);
    assert_eq!(actual,expected,"only one JSON member changes");
    assert!(OskPreferences::save_keyboard_rail_confirmed_at(&path,&before,&next).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(),saved);
    let mut third=next.clone();third.set_opacity_pct(95);
    let mut concurrent:serde_json::Value=serde_json::from_str(&saved).unwrap();
    concurrent["scale_pct"]=serde_json::json!(110);
    let concurrent=serde_json::to_string(&concurrent).unwrap();std::fs::write(&path,&concurrent).unwrap();
    assert!(OskPreferences::save_keyboard_rail_confirmed_at(&path,&next,&third).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(),concurrent);
    let missing=dir.path().join("new-prefs.json");
    let defaults=OskPreferences::default();let mut changed=defaults.clone();changed.set_scale_pct(125);
    assert!(OskPreferences::save_keyboard_rail_confirmed_at(&missing,&next,&third).is_err());
    assert!(!missing.exists());
    OskPreferences::save_keyboard_rail_confirmed_at(&missing,&defaults,&changed).unwrap();
    assert_eq!(OskPreferences::try_from_json(&std::fs::read_to_string(&missing).unwrap()).unwrap(),changed);
    std::fs::create_dir(missing.with_extension("json.tmp")).unwrap();
    let readback=std::fs::read_to_string(&missing).unwrap();
    let mut newer=changed.clone();newer.set_scale_pct(120);
    assert!(OskPreferences::save_keyboard_rail_confirmed_at(&missing,&changed,&newer).is_err());
    assert_eq!(std::fs::read_to_string(&missing).unwrap(),readback);
    std::fs::write(&path,"{bad").unwrap();
    assert!(OskPreferences::save_keyboard_rail_confirmed_at(&path,&next,&third).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(),"{bad");
}

#[cfg(test)]
#[test]
fn w52_nordic_layout_opt_in_exact_isolated_readback_and_globe_preserve_legacy() {
    use OskInputLanguage::*;
    assert_eq!(&OskInputLanguage::ALL[..6], &[ZhCnPinyin, EnUsQwerty, RuRu, DeDeQwertz, FrFrAzerty, EsEsQwerty]);
    let nordic = [DaDkQwerty, NbNoQwerty, SvSeQwerty, FiFiQwerty];
    assert_eq!(&OskInputLanguage::ALL[6..10], &nordic);
    assert_eq!(nordic.map(OskInputLanguage::bcp47), ["da-DK", "nb-NO", "sv-SE", "fi-FI"]);
    assert_eq!(nordic.map(OskInputLanguage::short_label), ["DA", "NB", "SV", "FI"]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(OSK_PREFS_FILENAME);
    let raw = r#"{"enabled_languages":["ZhCnPinyin","EnUsQwerty"],"current_layout":"EnUsQwerty","opacity_pct":88,"future":{"retain":true}}"#;
    std::fs::write(&path, raw).unwrap();
    let before = OskPreferences::try_from_json(raw).unwrap();
    assert_eq!(before.enabled_languages, OskPreferences::default_enabled_languages());
    let mut next = before.clone();
    for lang in nordic { next.enable_language(lang); }
    assert_eq!(&next.enabled_languages[2..], &nordic);
    assert!(next.select_layout(DaDkQwerty));
    OskPreferences::save_layout_set_confirmed_at(&path, &before, &next).unwrap();
    // This writer is a narrow exact JSON delta, not the full canonical
    // preferences serializer. Compute the expected object from
    // the original legacy bytes independently of the production delta.
    let mut expected: serde_json::Value = serde_json::from_str(raw).unwrap();
    expected["enabled_languages"] = serde_json::to_value(&next.enabled_languages).unwrap();
    expected["current_layout"] = serde_json::to_value(DaDkQwerty).unwrap();
    let opted_in = std::fs::read_to_string(&path).unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&opted_in).unwrap(), expected);
    assert_eq!(OskPreferences::try_from_json(&opted_in).unwrap(), next);
    for lang in [NbNoQwerty, SvSeQwerty, FiFiQwerty, DaDkQwerty] {
        let old = next.clone();
        next = OskPreferences::save_globe_layout_confirmed_at(&path, &old, lang).unwrap();
        let disk = std::fs::read_to_string(&path).unwrap();
        expected["current_layout"] = serde_json::to_value(lang).unwrap();
        // All JSON members must match the exact intended result, including
        // unknown future fields and omitted legacy defaults. Re-serialization
        // to the full canonical schema would drop the very fields this tests.
        assert_eq!(serde_json::from_str::<serde_json::Value>(&disk).unwrap(), expected);
        assert_eq!(OskPreferences::try_from_json(&disk).unwrap(), next);
        assert_eq!(next.current_layout, Some(lang));
        assert_eq!(next.selected_layout_for_field(false), Some(lang));
        assert_eq!(next.enabled_languages, old.enabled_languages);
        assert_eq!(serde_json::from_str::<serde_json::Value>(&disk).unwrap()["future"], serde_json::json!({"retain":true}));
        assert_eq!(next.opacity_pct, 88);
        assert!(OskPreferences::save_globe_layout_confirmed_at(&path, &old, lang).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), disk, "stale receipt cannot write");
    }
}


#[cfg(test)]
#[test]
fn w52_alt_direct_stable_identity_and_confirmed_globe_readback() {
    use OskInputLanguage::*;
    let legacy = [ZhCnPinyin, EnUsQwerty, RuRu, DeDeQwertz, FrFrAzerty, EsEsQwerty,
        DaDkQwerty, NbNoQwerty, SvSeQwerty, FiFiQwerty];
    assert_eq!(&OskInputLanguage::ALL[..10], &legacy);
    let alt = [EnUsDvorak, EnUsColemak, UkUa, ElGr];
    assert_eq!(&OskInputLanguage::ALL[10..], &[ItItQwerty, EnUsDvorak, EnUsColemak, UkUa, ElGr]);
    assert_eq!(alt.map(OskInputLanguage::bcp47), ["en-US-x-dvorak", "en-US-x-colemak", "uk-UA", "el-GR"]);
    let keys = OskInputLanguage::ALL.into_iter().map(OskInputLanguage::bcp47)
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(keys.len(), OskInputLanguage::ALL.len());
    for (lang, identifier) in OskInputLanguage::ALL.into_iter().zip([
        "ZhCnPinyin", "EnUsQwerty", "RuRu", "DeDeQwertz", "FrFrAzerty", "EsEsQwerty",
        "DaDkQwerty", "NbNoQwerty", "SvSeQwerty", "FiFiQwerty",
        "ItItQwerty", "EnUsDvorak", "EnUsColemak", "UkUa", "ElGr",
    ]) {
        assert_eq!(serde_json::to_value(lang).unwrap(), serde_json::json!(identifier));
        assert_eq!(serde_json::from_value::<OskInputLanguage>(serde_json::json!(identifier)).unwrap(), lang);
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(OSK_PREFS_FILENAME);
    let raw = r#"{"enabled_languages":["ZhCnPinyin","EnUsQwerty"],"current_layout":"EnUsQwerty","opacity_pct":88,"future":{"retain":true}}"#;
    std::fs::write(&path, raw).unwrap();
    let before = OskPreferences::try_from_json(raw).unwrap();
    assert_eq!(before.enabled_languages, OskPreferences::default_enabled_languages());
    let mut next = before.clone();
    for lang in alt { next.enable_language(lang); }
    assert_eq!(&next.enabled_languages[2..], &alt);
    assert!(next.select_layout(EnUsDvorak));
    OskPreferences::save_layout_set_confirmed_at(&path, &before, &next).unwrap();
    // This path is a narrow JSON delta, not the full canonical serializer:
    // omitted legacy defaults and the unknown future object must survive.
    let mut expected: serde_json::Value = serde_json::from_str(raw).unwrap();
    expected["enabled_languages"] = serde_json::json!(["ZhCnPinyin", "EnUsQwerty",
        "EnUsDvorak", "EnUsColemak", "UkUa", "ElGr"]);
    expected["current_layout"] = serde_json::to_value(EnUsDvorak).unwrap();
    let selected = std::fs::read_to_string(&path).unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&selected).unwrap(), expected);
    assert_eq!(OskPreferences::try_from_json(&selected).unwrap(), next);
    for lang in [EnUsColemak, UkUa, ElGr, EnUsDvorak] {
        let prior = next;
        next = OskPreferences::save_globe_layout_confirmed_at(&path, &prior, lang).unwrap();
        let disk = std::fs::read_to_string(&path).unwrap();
        expected["current_layout"] = serde_json::to_value(lang).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&disk).unwrap(), expected);
        assert_eq!(OskPreferences::try_from_json(&disk).unwrap(), next);
        assert_eq!(next.current_layout, Some(lang));
        assert_eq!(next.selected_layout_for_field(false), Some(lang));
        assert_eq!(next.enabled_languages, prior.enabled_languages);
        assert_eq!(next.opacity_pct, 88);
        assert_eq!(serde_json::from_str::<serde_json::Value>(&disk).unwrap()["future"], serde_json::json!({"retain":true}));
        assert!(OskPreferences::save_globe_layout_confirmed_at(&path, &prior, lang).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), disk, "stale Globe receipt cannot write");
    }
    let future = OskPreferences::from_json(r#"{"enabled_languages":["Future","UkUa","EnUsDvorak"],"current_layout":"Future"}"#);
    assert_eq!(future.enabled_languages, [UkUa, EnUsDvorak]);
    assert_eq!(future.current_layout, None);
}


#[cfg(test)]
#[test]
fn m44z_italian_opt_in_reorder_select_reopen_and_remove_without_legacy_drift() {
    use OskInputLanguage::*;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(OSK_PREFS_FILENAME);
    let legacy = r#"{"enabled_languages":["DeDeQwertz","ZhCnPinyin"],"current_layout":"DeDeQwertz","future":{"retain":1}}"#;
    std::fs::write(&path, legacy).unwrap();
    let before = OskPreferences::load_for_settings_at(&path).unwrap();
    assert_eq!(OskPreferences::default().enabled_languages, [ZhCnPinyin, EnUsQwerty]);
    assert_eq!((ItItQwerty.bcp47(), ItItQwerty.short_label()), ("it-IT", "IT"));
    assert_eq!(ItItQwerty.display_name_en(), "Italiano (QWERTY)");
    assert_eq!(ItItQwerty.display_name_zh_cn(), "Italiano (QWERTY)");
    let mut checked = before.clone();
    assert!(checked.toggle_language(ItItQwerty));
    assert!(checked.move_layout_earlier(ItItQwerty));
    assert_eq!(checked.enabled_languages, [DeDeQwertz, ItItQwerty, ZhCnPinyin]);
    OskPreferences::save_layout_set_confirmed_at(&path, &before, &checked).unwrap();
    let mut selected = OskPreferences::load_for_settings_at(&path).unwrap();
    assert_eq!(selected, checked);
    assert!(selected.select_layout(ItItQwerty));
    OskPreferences::save_current_layout_confirmed_at(&path, &checked, &selected).unwrap();
    assert_eq!(OskPreferences::load_for_settings_at(&path).unwrap(), selected);
    let next = OskPreferences::save_globe_layout_confirmed_at(&path, &selected, ZhCnPinyin).unwrap();
    let mut removed = next.clone();
    assert!(removed.toggle_language(ItItQwerty));
    assert!(removed.toggle_language(ZhCnPinyin));
    assert!(!removed.toggle_language(DeDeQwertz));
    OskPreferences::save_layout_set_confirmed_at(&path, &next, &removed).unwrap();
    assert_eq!(OskPreferences::load_for_settings_at(&path).unwrap(), removed);
    assert_eq!((removed.enabled_languages.as_slice(), removed.current_layout), (&[DeDeQwertz][..], Some(DeDeQwertz)));
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(record["future"]["retain"], 1);
}

#[cfg(test)]
#[test]
fn m46u_legacy_layout_edit_keeps_current_and_unavailable_rows() {
    use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(OSK_PREFS_FILENAME);
    let raw = r#"{"enabled_languages":["FormerLayout","ZhCnPinyin","EnUsQwerty","EnUsQwerty","FutureLayout"],"current_layout":"ZhCnPinyin","opacity_pct":89}"#;
    std::fs::write(&path, raw).unwrap();

    let before = OskPreferences::load_for_settings_at(&path).unwrap();
    assert_eq!(before.enabled_languages, [Zh, En]);
    assert_eq!(before.selected_layout_for_field(true), Some(Zh));
    assert_eq!(before.selected_layout_for_field(false), Some(En));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);

    let en = OskPreferences::save_globe_layout_confirmed_at(&path, &before, En).unwrap();
    assert_eq!(en.current_layout, Some(En));
    assert!(OskPreferences::save_globe_layout_confirmed_at(&path, &before, En).is_err());
    let reviewed = OskPreferences::load_for_settings_at(&path).unwrap();
    assert_eq!(reviewed.selected_layout_for_field(true), Some(En));
    assert_eq!(reviewed, en);

    let mut next = reviewed.clone();
    assert!(next.toggle_language(Zh));
    assert!(!next.toggle_language(En), "the final known layout must remain selectable");
    OskPreferences::save_layout_set_confirmed_at(&path, &reviewed, &next).unwrap();
    let reopened = OskPreferences::load_for_settings_at(&path).unwrap();
    assert_eq!(reopened, next);
    assert_eq!(reopened.enabled_languages, [En]);
    assert_eq!(reopened.selected_layout_for_field(true), Some(En));
    assert_eq!(reopened.selected_layout_for_field(false), Some(En));

    let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        stored,
        serde_json::json!({
            "enabled_languages": ["FormerLayout", "EnUsQwerty", "FutureLayout"],
            "current_layout": "EnUsQwerty",
            "opacity_pct": 89
        }),
        "the checklist only owns known rows; a downgrade must not delete unavailable rows"
    );
}

#[cfg(test)]
#[test]
fn m55q_readded_raw_layout_does_not_steal_current_after_reopen() {
    use OskInputLanguage::{DeDeQwertz as De, EnUsColemak as Co, EnUsQwerty as En,
        FrFrAzerty as Fr};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(OSK_PREFS_FILENAME);
    let original = r#"{"enabled_languages":["DeDeQwertz","FutureLayout","EnUsQwerty"],"current_layout":"EnUsColemak","other":{"keep":1}}"#;
    std::fs::write(&path, original).unwrap();

    let before = OskPreferences::load_for_settings_at(&path).unwrap();
    assert_eq!(before.current_layout, Some(De));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    let mut edited = before.clone();
    assert!(edited.toggle_language(Co));
    assert!(edited.toggle_language(Fr));
    OskPreferences::save_layout_set_confirmed_at(&path, &before, &edited).unwrap();
    let reopened = OskPreferences::load_from_path(&path);
    assert_eq!(reopened, edited);
    assert_eq!(reopened.selected_layout_for_field(true), Some(De));

    let lang = i18n::Lang::English;
    let mut previous = reopened;
    for wanted in [En, Co, Fr, De] {
        let cycle = previous.languages_for_field(true);
        let current = previous.selected_layout_for_field(true).unwrap();
        let from = cycle.iter().position(|&layout| layout == current).unwrap();
        assert_eq!(cycle[(from + 1) % cycle.len()], wanted);
        let confirmed = OskPreferences::save_globe_layout_confirmed_at(
            &path, &previous, wanted,
        ).unwrap();
        previous = OskPreferences::load_from_path(&path);
        assert_eq!(previous, confirmed);
        assert_eq!(previous.settings_current_layout(lang, Some(Co)), Some(wanted));
        assert_eq!(previous.selected_layout_for_field(true), Some(wanted));
    }

    let mut removed = previous.clone();
    assert!(removed.toggle_language(De));
    OskPreferences::save_layout_set_confirmed_at(&path, &previous, &removed).unwrap();
    let reopened = OskPreferences::load_from_path(&path);
    assert_eq!(reopened.selected_layout_for_field(true), Some(En));
    assert_eq!(reopened.settings_current_layout(lang, Some(De)), Some(En));
    let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(stored["current_layout"], "EnUsQwerty");
    assert_eq!(stored["enabled_languages"],
        serde_json::json!(["FutureLayout", "EnUsQwerty", "EnUsColemak", "FrFrAzerty"]));
    assert_eq!(stored["other"], serde_json::json!({"keep":1}));
}

#[cfg(test)]
#[test]
fn m55q_empty_disk_list_keeps_runtime_input_but_is_not_a_reviewed_settings_record() {
    use OskInputLanguage::{EnUsQwerty as En, FrFrAzerty as Fr, ZhCnPinyin as Zh};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(OSK_PREFS_FILENAME);
    let raw = r#"{"enabled_languages":[],"current_layout":"FrFrAzerty","opacity_pct":86}"#;
    std::fs::write(&path, raw).unwrap();

    let runtime = OskPreferences::load_from_path(&path);
    assert_eq!(runtime.opacity_pct, 86);
    assert_eq!(runtime.selected_layout_for_field(true), Some(Zh));
    assert_eq!(runtime.languages_for_field(true), [Zh, En]);
    assert_eq!(runtime.languages_for_field(false), [En]);
    assert_eq!(runtime.selected_layout_for_field(false), Some(En));
    assert_eq!(OskPreferences::load_for_settings_at(&path).unwrap_err().kind(),
        io::ErrorKind::InvalidData);

    let mut edited = runtime.clone();
    assert!(edited.toggle_language(Fr));
    assert_eq!(OskPreferences::save_layout_set_confirmed_at(&path, &runtime, &edited)
        .unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
}
