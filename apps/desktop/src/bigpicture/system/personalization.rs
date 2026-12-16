//! Steam Game Mode personalization, startup movie, UI scale, clock format, and
//! Home shelf configuration.
//!
//! Pure configuration model, validation, reordering, clock formatting, bilingual
//! (`en` / `zh-CN`) labels, and resilient JSON serialization with unknown-shelf
//! filtering and deduplication.

#![allow(dead_code)]

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};

/// Startup movie selection shown when entering Steam Game Mode / Big Picture.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupMoviePreset {
    /// Skip startup movie and enter Home immediately.
    None,
    /// Built-in Aurora startup animation.
    #[default]
    AuroraDefault,
    /// Classic Steam Deck boot animation.
    SteamDeckClassic,
    /// User-selected local `.webm` or `.mp4` startup movie.
    CustomLocal(PathBuf),
}

impl StartupMoviePreset {
    /// English display label for this preset.
    pub fn label_en(&self) -> &'static str {
        match self {
            Self::None => "None",
            Self::AuroraDefault => "Aurora Default",
            Self::SteamDeckClassic => "Steam Deck Classic",
            Self::CustomLocal(_) => "Custom Local Video",
        }
    }

    /// Simplified Chinese (`zh-CN`) display label for this preset.
    pub fn label_zh_cn(&self) -> &'static str {
        match self {
            Self::None => "无",
            Self::AuroraDefault => "Aurora 默认",
            Self::SteamDeckClassic => "Steam Deck 经典",
            Self::CustomLocal(_) => "自定义本地视频",
        }
    }

    /// Localized display label for the given application language.
    pub fn label(&self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }

    /// Localized display label for a BCP-47 / POSIX locale tag (e.g. `"zh-CN"`, `"en"`).
    pub fn label_for_locale(&self, locale: &str) -> &'static str {
        if is_zh_cn_locale(locale) {
            self.label_zh_cn()
        } else {
            self.label_en()
        }
    }

    /// Validate the preset (checks `CustomLocal` path safety and extension).
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::CustomLocal(path) => validate_custom_movie_path(path),
            Self::None | Self::AuroraDefault | Self::SteamDeckClassic => Ok(()),
        }
    }
}

/// UI scale preset for Steam Game Mode / Big Picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiScalePreset {
    /// Automatically choose scale based on viewport resolution.
    #[default]
    Auto,
    /// Fixed 100% scale (`1.0`).
    Scale100,
    /// Fixed 125% scale (`1.25`).
    Scale125,
    /// Fixed 150% scale (`1.5`).
    Scale150,
    /// Fixed 175% scale (`1.75`).
    Scale175,
}

impl UiScalePreset {
    /// All presets in settings display order.
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::Scale100,
        Self::Scale125,
        Self::Scale150,
        Self::Scale175,
    ];

    /// English display label for this scale preset.
    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Scale100 => "100%",
            Self::Scale125 => "125%",
            Self::Scale150 => "150%",
            Self::Scale175 => "175%",
        }
    }

    /// Simplified Chinese (`zh-CN`) display label for this scale preset.
    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::Scale100 => "100%",
            Self::Scale125 => "125%",
            Self::Scale150 => "150%",
            Self::Scale175 => "175%",
        }
    }

    /// Localized display label for the given application language.
    pub const fn label(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }

    /// Localized display label for a BCP-47 / POSIX locale tag.
    pub fn label_for_locale(self, locale: &str) -> &'static str {
        if is_zh_cn_locale(locale) {
            self.label_zh_cn()
        } else {
            self.label_en()
        }
    }
}

/// Top-bar clock display format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockFormat {
    /// 24-hour clock (e.g. `14:05`).
    #[default]
    Hour24,
    /// 12-hour clock with AM/PM suffix (e.g. `2:05 PM`).
    Hour12,
}

impl ClockFormat {
    /// All clock formats in settings display order.
    pub const ALL: [Self; 2] = [Self::Hour24, Self::Hour12];

    /// English display label.
    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Hour24 => "24-Hour",
            Self::Hour12 => "12-Hour (AM/PM)",
        }
    }

    /// Simplified Chinese (`zh-CN`) display label.
    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::Hour24 => "24 小时制",
            Self::Hour12 => "12 小时制 (AM/PM)",
        }
    }

    /// Localized display label for the given application language.
    pub const fn label(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }

    /// Localized display label for a BCP-47 / POSIX locale tag.
    pub fn label_for_locale(self, locale: &str) -> &'static str {
        if is_zh_cn_locale(locale) {
            self.label_zh_cn()
        } else {
            self.label_en()
        }
    }
}

/// Built-in shelf rows available on the Steam Game Mode Home screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeShelfKind {
    RecentGames,
    WhatsNew,
    Collections,
    Installed,
    Favorites,
    NonSteam,
}

impl HomeShelfKind {
    /// Canonical default shelf order.
    pub const ALL: [Self; 6] = [
        Self::RecentGames,
        Self::WhatsNew,
        Self::Collections,
        Self::Installed,
        Self::Favorites,
        Self::NonSteam,
    ];

    /// English display label for this Home shelf.
    pub const fn label_en(self) -> &'static str {
        match self {
            Self::RecentGames => "Recent Games",
            Self::WhatsNew => "What's New",
            Self::Collections => "Collections",
            Self::Installed => "Installed",
            Self::Favorites => "Favorites",
            Self::NonSteam => "Non-Steam",
        }
    }

    /// Simplified Chinese (`zh-CN`) display label for this Home shelf.
    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::RecentGames => "最近游玩",
            Self::WhatsNew => "最新动态",
            Self::Collections => "收藏夹",
            Self::Installed => "已安装",
            Self::Favorites => "我的最爱",
            Self::NonSteam => "非 Steam 游戏",
        }
    }

    /// Localized display label for the given application language.
    pub const fn label(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }

    /// Localized display label for a BCP-47 / POSIX locale tag.
    pub fn label_for_locale(self, locale: &str) -> &'static str {
        if is_zh_cn_locale(locale) {
            self.label_zh_cn()
        } else {
            self.label_en()
        }
    }
}

/// A single Home screen shelf entry with visibility toggle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeShelfEntry {
    pub kind: HomeShelfKind,
    #[serde(default = "default_true")]
    pub visible: bool,
}

impl HomeShelfEntry {
    /// Create a new Home shelf entry.
    pub const fn new(kind: HomeShelfKind, visible: bool) -> Self {
        Self { kind, visible }
    }
}

/// UI labels for the Customization & Home settings page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PersonalizationLabel {
    SectionCustomization,
    SectionHomeShelves,
    StartupMovie,
    PlayMovieOnWake,
    UiScale,
    ClockFormat,
    ShowBatteryPercentage,
    UseSteamGameModeSkin,
    HomeShelves,
    MoveShelfUp,
    MoveShelfDown,
    ResetShelves,
}

impl PersonalizationLabel {
    /// All UI label keys.
    pub const ALL: [Self; 12] = [
        Self::SectionCustomization,
        Self::SectionHomeShelves,
        Self::StartupMovie,
        Self::PlayMovieOnWake,
        Self::UiScale,
        Self::ClockFormat,
        Self::ShowBatteryPercentage,
        Self::UseSteamGameModeSkin,
        Self::HomeShelves,
        Self::MoveShelfUp,
        Self::MoveShelfDown,
        Self::ResetShelves,
    ];

    /// English display label.
    pub const fn en(self) -> &'static str {
        match self {
            Self::SectionCustomization => "Customization",
            Self::SectionHomeShelves => "Home",
            Self::StartupMovie => "Startup Movie",
            Self::PlayMovieOnWake => "Use as Wake Movie",
            Self::UiScale => "Interface Scale",
            Self::ClockFormat => "Clock Format",
            Self::ShowBatteryPercentage => "Show Battery Percentage",
            Self::UseSteamGameModeSkin => "Steam Game Mode Skin",
            Self::HomeShelves => "Home Shelves",
            Self::MoveShelfUp => "Move Up",
            Self::MoveShelfDown => "Move Down",
            Self::ResetShelves => "Reset to Default Order",
        }
    }

    /// Simplified Chinese (`zh-CN`) display label.
    pub const fn zh_cn(self) -> &'static str {
        match self {
            Self::SectionCustomization => "自定义",
            Self::SectionHomeShelves => "主页",
            Self::StartupMovie => "启动动画",
            Self::PlayMovieOnWake => "唤醒时播放动画",
            Self::UiScale => "界面缩放",
            Self::ClockFormat => "时钟格式",
            Self::ShowBatteryPercentage => "显示电量百分比",
            Self::UseSteamGameModeSkin => "Steam 游戏模式外观",
            Self::HomeShelves => "主页书架",
            Self::MoveShelfUp => "上移",
            Self::MoveShelfDown => "下移",
            Self::ResetShelves => "恢复默认顺序",
        }
    }

    /// Localized display label for the given application language.
    pub const fn label(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.zh_cn(),
            _ => self.en(),
        }
    }

    /// Localized display label for a BCP-47 / POSIX locale tag.
    pub fn label_for_locale(self, locale: &str) -> &'static str {
        if is_zh_cn_locale(locale) {
            self.zh_cn()
        } else {
            self.en()
        }
    }
}

/// Complete Steam Game Mode personalization & Home shelf configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersonalizationConfig {
    pub startup_movie: StartupMoviePreset,
    pub play_movie_on_wake: bool,
    pub ui_scale: UiScalePreset,
    pub clock_format: ClockFormat,
    pub show_battery_percentage: bool,
    pub use_steam_game_mode_skin: bool,
    #[serde(
        default = "default_home_shelves",
        deserialize_with = "deserialize_home_shelves"
    )]
    pub home_shelves: Vec<HomeShelfEntry>,
}

impl Default for PersonalizationConfig {
    fn default() -> Self {
        Self {
            startup_movie: StartupMoviePreset::AuroraDefault,
            play_movie_on_wake: false,
            ui_scale: UiScalePreset::Auto,
            clock_format: ClockFormat::Hour24,
            show_battery_percentage: true,
            use_steam_game_mode_skin: true,
            home_shelves: default_home_shelves(),
        }
    }
}

impl PersonalizationConfig {
    /// Deduplicate `home_shelves` (keeping the first occurrence of each kind) and
    /// append any missing built-in shelves in canonical order as visible.
    pub fn normalize(&mut self) {
        let taken = std::mem::take(&mut self.home_shelves);
        self.home_shelves = normalize_home_shelves(taken);
    }

    /// Serialize to pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Deserialize from JSON, filtering unknown shelves, deduplicating repeated
    /// shelves, and falling back to defaults for any missing fields or shelves.
    pub fn from_json(raw: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(raw)
    }

    /// Move the shelf at `index` one position up. Returns `true` if moved.
    pub fn move_shelf_up(&mut self, index: usize) -> bool {
        move_shelf_up(&mut self.home_shelves, index)
    }

    /// Move the shelf at `index` one position down. Returns `true` if moved.
    pub fn move_shelf_down(&mut self, index: usize) -> bool {
        move_shelf_down(&mut self.home_shelves, index)
    }

    /// Move the shelf matching `kind` one position up. Returns `true` if moved.
    pub fn move_shelf_kind_up(&mut self, kind: HomeShelfKind) -> bool {
        self.home_shelves
            .iter()
            .position(|entry| entry.kind == kind)
            .is_some_and(|idx| move_shelf_up(&mut self.home_shelves, idx))
    }

    /// Move the shelf matching `kind` one position down. Returns `true` if moved.
    pub fn move_shelf_kind_down(&mut self, kind: HomeShelfKind) -> bool {
        self.home_shelves
            .iter()
            .position(|entry| entry.kind == kind)
            .is_some_and(|idx| move_shelf_down(&mut self.home_shelves, idx))
    }

    /// Update visibility for a shelf kind. Returns `true` if the shelf was found.
    pub fn set_shelf_visible(&mut self, kind: HomeShelfKind, visible: bool) -> bool {
        if let Some(entry) = self.home_shelves.iter_mut().find(|e| e.kind == kind) {
            entry.visible = visible;
            true
        } else {
            false
        }
    }

    /// Iterate over visible Home shelves in their configured display order.
    pub fn visible_shelves(&self) -> impl Iterator<Item = HomeShelfKind> + '_ {
        self.home_shelves
            .iter()
            .filter(|entry| entry.visible)
            .map(|entry| entry.kind)
    }
}

/// Return the default Home shelf list with all built-in shelves visible.
pub fn default_home_shelves() -> Vec<HomeShelfEntry> {
    HomeShelfKind::ALL
        .into_iter()
        .map(|kind| HomeShelfEntry::new(kind, true))
        .collect()
}

/// Deduplicate shelves (first occurrence wins) and append any missing built-in
/// shelves in canonical order so the Home screen always has a complete set.
pub fn normalize_home_shelves(entries: Vec<HomeShelfEntry>) -> Vec<HomeShelfEntry> {
    let mut seen = HashSet::with_capacity(HomeShelfKind::ALL.len());
    let mut normalized = Vec::with_capacity(HomeShelfKind::ALL.len());

    for entry in entries {
        if seen.insert(entry.kind) {
            normalized.push(entry);
        }
    }

    for kind in HomeShelfKind::ALL {
        if seen.insert(kind) {
            normalized.push(HomeShelfEntry::new(kind, true));
        }
    }

    normalized
}

/// Compute the effective UI scale factor for the given viewport dimensions and
/// scale preset.
///
/// - For [`UiScalePreset::Auto`]:
///   - `1440p` / `4K` (`short_edge >= 1440 && long_edge >= 2560`): `1.75`
///   - `1080p` (`short_edge >= 1080 || long_edge >= 1920`): `1.5`
///   - `900p` (`short_edge >= 900 || long_edge >= 1600`): `1.25`
///   - `800p` / `720p` and smaller: `1.0`
/// - For fixed presets: returns the exact scale (`1.0`, `1.25`, `1.5`, `1.75`).
pub fn effective_ui_scale(viewport_width: u32, viewport_height: u32, preset: UiScalePreset) -> f32 {
    match preset {
        UiScalePreset::Scale100 => 1.0,
        UiScalePreset::Scale125 => 1.25,
        UiScalePreset::Scale150 => 1.5,
        UiScalePreset::Scale175 => 1.75,
        UiScalePreset::Auto => {
            let short_edge = viewport_width.min(viewport_height);
            let long_edge = viewport_width.max(viewport_height);
            if short_edge >= 1440 && long_edge >= 2560 {
                1.75
            } else if short_edge >= 1080 || long_edge >= 1920 {
                1.5
            } else if short_edge >= 900 || long_edge >= 1600 {
                1.25
            } else {
                1.0
            }
        }
    }
}

/// Validate a custom local startup movie path.
///
/// Rejects empty paths, NUL bytes, `..` parent-directory traversal (across both
/// `/` and `\` separators on all platforms), missing file stems, and extensions
/// other than `.webm` or `.mp4` (case-insensitive).
pub fn validate_custom_movie_path(path: &Path) -> Result<(), &'static str> {
    if path.as_os_str().is_empty() {
        return Err("Startup movie path cannot be empty");
    }

    if let Some(raw) = path.to_str() {
        if raw.trim().is_empty() {
            return Err("Startup movie path cannot be blank");
        }
        if raw.contains('\0') {
            return Err("Startup movie path cannot contain NUL bytes");
        }
        // Check both POSIX and Windows separators so backslash traversal is
        // blocked even when validated on Linux.
        if raw.split(['/', '\\']).any(|segment| segment == "..") {
            return Err("Startup movie path cannot contain parent directory traversal (..)");
        }
    }

    for component in path.components() {
        if matches!(component, Component::ParentDir) {
            return Err("Startup movie path cannot contain parent directory traversal (..)");
        }
    }

    let Some(stem) = path.file_stem() else {
        return Err("Startup movie path must point to a file");
    };
    if stem.is_empty() {
        return Err("Startup movie path must have a valid file name");
    }

    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return Err("Startup movie must have a .webm or .mp4 extension");
    };
    if !(ext.eq_ignore_ascii_case("webm") || ext.eq_ignore_ascii_case("mp4")) {
        return Err("Startup movie must be a .webm or .mp4 file");
    }

    Ok(())
}

/// Move the shelf at `index` one slot earlier in the list.
/// Returns `true` if a swap occurred, or `false` if already first or out of bounds.
pub fn move_shelf_up(shelves: &mut [HomeShelfEntry], index: usize) -> bool {
    if index == 0 || index >= shelves.len() {
        return false;
    }
    shelves.swap(index - 1, index);
    true
}

/// Move the shelf at `index` one slot later in the list.
/// Returns `true` if a swap occurred, or `false` if already last or out of bounds.
pub fn move_shelf_down(shelves: &mut [HomeShelfEntry], index: usize) -> bool {
    if shelves.len() < 2 || index >= shelves.len() - 1 {
        return false;
    }
    shelves.swap(index, index + 1);
    true
}

/// Format an hour and minute pair according to `fmt`.
///
/// Values above valid clock bounds are clamped (`hour <= 23`, `minute <= 59`).
/// - [`ClockFormat::Hour24`]: zero-padded `HH:MM` (e.g. `00:05`, `13:45`).
/// - [`ClockFormat::Hour12`]: `H:MM AM/PM` (e.g. `12:05 AM`, `1:45 PM`).
pub fn format_clock_hm(hour: u8, minute: u8, fmt: ClockFormat) -> String {
    let h = hour.min(23);
    let m = minute.min(59);
    match fmt {
        ClockFormat::Hour24 => format!("{h:02}:{m:02}"),
        ClockFormat::Hour12 => {
            let (h12, period) = match h {
                0 => (12, "AM"),
                1..=11 => (h, "AM"),
                12 => (12, "PM"),
                _ => (h - 12, "PM"),
            };
            format!("{h12}:{m:02} {period}")
        }
    }
}

const fn default_true() -> bool {
    true
}

fn is_zh_cn_locale(locale: &str) -> bool {
    i18n::Lang::from_code(locale) == Some(i18n::Lang::SimplifiedChinese)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum MaybeKnownShelfKind {
    Known(HomeShelfKind),
    Unknown(serde::de::IgnoredAny),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawShelfItem {
    Entry {
        kind: MaybeKnownShelfKind,
        #[serde(default = "default_true")]
        visible: bool,
    },
    Invalid(serde::de::IgnoredAny),
}

fn deserialize_home_shelves<'de, D>(deserializer: D) -> Result<Vec<HomeShelfEntry>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw_items: Option<Vec<RawShelfItem>> = Option::deserialize(deserializer)?;
    let Some(items) = raw_items else {
        return Ok(default_home_shelves());
    };

    let entries = items
        .into_iter()
        .filter_map(|item| match item {
            RawShelfItem::Entry {
                kind: MaybeKnownShelfKind::Known(kind),
                visible,
            } => Some(HomeShelfEntry::new(kind, visible)),
            RawShelfItem::Entry {
                kind: MaybeKnownShelfKind::Unknown(_),
                ..
            }
            | RawShelfItem::Invalid(_) => None,
        })
        .collect();

    Ok(normalize_home_shelves(entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_ui_scale_auto_matches_target_resolutions() {
        // 1080p (landscape and portrait) -> 1.5
        assert_eq!(effective_ui_scale(1920, 1080, UiScalePreset::Auto), 1.5);
        assert_eq!(effective_ui_scale(1080, 1920, UiScalePreset::Auto), 1.5);

        // 800p (Steam Deck) and 720p -> 1.0
        assert_eq!(effective_ui_scale(1280, 800, UiScalePreset::Auto), 1.0);
        assert_eq!(effective_ui_scale(1280, 720, UiScalePreset::Auto), 1.0);
        assert_eq!(effective_ui_scale(0, 0, UiScalePreset::Auto), 1.0);

        // Higher-than-1080p and intermediate 900p
        assert_eq!(effective_ui_scale(1600, 900, UiScalePreset::Auto), 1.25);
        assert_eq!(effective_ui_scale(2560, 1440, UiScalePreset::Auto), 1.75);
        assert_eq!(effective_ui_scale(3840, 2160, UiScalePreset::Auto), 1.75);
    }

    #[test]
    fn effective_ui_scale_fixed_presets_override_viewport() {
        assert_eq!(effective_ui_scale(1920, 1080, UiScalePreset::Scale100), 1.0);
        assert_eq!(effective_ui_scale(1280, 800, UiScalePreset::Scale125), 1.25);
        assert_eq!(effective_ui_scale(1280, 720, UiScalePreset::Scale150), 1.5);
        assert_eq!(effective_ui_scale(1280, 720, UiScalePreset::Scale175), 1.75);
    }

    #[test]
    fn validate_custom_movie_path_accepts_valid_webm_and_mp4() {
        assert!(validate_custom_movie_path(Path::new("/home/deck/movies/intro.webm")).is_ok());
        assert!(validate_custom_movie_path(Path::new("/home/deck/movies/intro.mp4")).is_ok());
        assert!(validate_custom_movie_path(Path::new("movies/BOOT.WEBM")).is_ok());
        assert!(validate_custom_movie_path(Path::new("C:\\Users\\deck\\intro.MP4")).is_ok());
    }

    #[test]
    fn validate_custom_movie_path_blocks_traversal_and_invalid_extensions() {
        assert!(validate_custom_movie_path(Path::new("")).is_err());
        assert!(validate_custom_movie_path(Path::new("   ")).is_err());
        assert!(validate_custom_movie_path(Path::new("../intro.webm")).is_err());
        assert!(validate_custom_movie_path(Path::new("/home/deck/../etc/intro.mp4")).is_err());
        assert!(validate_custom_movie_path(Path::new("movies\\..\\secret.webm")).is_err());
        assert!(validate_custom_movie_path(Path::new("..")).is_err());
        assert!(validate_custom_movie_path(Path::new("/home/deck/intro.mkv")).is_err());
        assert!(validate_custom_movie_path(Path::new("/home/deck/intro.avi")).is_err());
        assert!(validate_custom_movie_path(Path::new("/home/deck/intro")).is_err());
        assert!(validate_custom_movie_path(Path::new(".webm")).is_err());
        assert!(validate_custom_movie_path(Path::new("intro\0.webm")).is_err());
    }

    #[test]
    fn startup_movie_preset_validate_checks_custom_path() {
        assert!(StartupMoviePreset::None.validate().is_ok());
        assert!(StartupMoviePreset::AuroraDefault.validate().is_ok());
        assert!(StartupMoviePreset::SteamDeckClassic.validate().is_ok());
        assert!(StartupMoviePreset::CustomLocal(PathBuf::from("boot.webm")).validate().is_ok());
        assert!(StartupMoviePreset::CustomLocal(PathBuf::from("../boot.webm")).validate().is_err());
    }

    #[test]
    fn move_shelf_up_and_down_reorders_and_handles_bounds() {
        let mut shelves = default_home_shelves();
        let initial_len = shelves.len();

        // Boundaries are safe no-ops
        assert!(!move_shelf_up(&mut shelves, 0));
        assert!(!move_shelf_up(&mut shelves, initial_len));
        assert!(!move_shelf_down(&mut shelves, initial_len - 1));
        assert!(!move_shelf_down(&mut shelves, initial_len + 5));
        assert!(!move_shelf_down(&mut shelves, usize::MAX));

        // Move index 1 (WhatsNew) up to index 0
        assert!(move_shelf_up(&mut shelves, 1));
        assert_eq!(shelves[0].kind, HomeShelfKind::WhatsNew);
        assert_eq!(shelves[1].kind, HomeShelfKind::RecentGames);

        // Move index 0 (WhatsNew) back down to index 1
        assert!(move_shelf_down(&mut shelves, 0));
        assert_eq!(shelves[0].kind, HomeShelfKind::RecentGames);
        assert_eq!(shelves[1].kind, HomeShelfKind::WhatsNew);

        // Empty and single-element slices never panic
        let mut empty: Vec<HomeShelfEntry> = Vec::new();
        assert!(!move_shelf_up(&mut empty, 0));
        assert!(!move_shelf_down(&mut empty, 0));

        let mut single = vec![HomeShelfEntry::new(HomeShelfKind::Favorites, true)];
        assert!(!move_shelf_up(&mut single, 0));
        assert!(!move_shelf_down(&mut single, 0));
    }

    #[test]
    fn format_clock_hm_formats_24h_and_12h_with_clamping() {
        assert_eq!(format_clock_hm(0, 0, ClockFormat::Hour24), "00:00");
        assert_eq!(format_clock_hm(9, 5, ClockFormat::Hour24), "09:05");
        assert_eq!(format_clock_hm(13, 45, ClockFormat::Hour24), "13:45");
        assert_eq!(format_clock_hm(23, 59, ClockFormat::Hour24), "23:59");
        assert_eq!(format_clock_hm(99, 99, ClockFormat::Hour24), "23:59");

        assert_eq!(format_clock_hm(0, 0, ClockFormat::Hour12), "12:00 AM");
        assert_eq!(format_clock_hm(0, 59, ClockFormat::Hour12), "12:59 AM");
        assert_eq!(format_clock_hm(1, 5, ClockFormat::Hour12), "1:05 AM");
        assert_eq!(format_clock_hm(11, 59, ClockFormat::Hour12), "11:59 AM");
        assert_eq!(format_clock_hm(12, 0, ClockFormat::Hour12), "12:00 PM");
        assert_eq!(format_clock_hm(13, 5, ClockFormat::Hour12), "1:05 PM");
        assert_eq!(format_clock_hm(23, 59, ClockFormat::Hour12), "11:59 PM");
        assert_eq!(format_clock_hm(25, 75, ClockFormat::Hour12), "11:59 PM");
    }

    #[test]
    fn json_round_trip_preserves_all_fields() {
        let mut config = PersonalizationConfig {
            startup_movie: StartupMoviePreset::CustomLocal(PathBuf::from("/movies/aurora.webm")),
            play_movie_on_wake: true,
            ui_scale: UiScalePreset::Scale150,
            clock_format: ClockFormat::Hour12,
            show_battery_percentage: false,
            use_steam_game_mode_skin: false,
            home_shelves: default_home_shelves(),
        };
        assert!(config.move_shelf_kind_up(HomeShelfKind::Favorites));
        assert!(config.set_shelf_visible(HomeShelfKind::WhatsNew, false));

        let json = config.to_json_pretty().expect("serialize config");
        let decoded = PersonalizationConfig::from_json(&json).expect("deserialize config");
        assert_eq!(decoded, config);
    }

    #[test]
    fn json_deserialization_deduplicates_filters_unknown_and_falls_back() {
        let raw = r#"{
            "startup_movie": "steam_deck_classic",
            "play_movie_on_wake": true,
            "home_shelves": [
                { "kind": "unknown_future_shelf", "visible": true },
                { "kind": "favorites", "visible": false },
                { "kind": "favorites", "visible": true },
                { "kind": "non_steam" },
                12345,
                null
            ]
        }"#;

        let decoded = PersonalizationConfig::from_json(raw).expect("resilient deserialize");
        assert_eq!(decoded.startup_movie, StartupMoviePreset::SteamDeckClassic);
        assert!(decoded.play_movie_on_wake);
        // Omitted fields fall back to Default
        assert_eq!(decoded.ui_scale, UiScalePreset::Auto);
        assert_eq!(decoded.clock_format, ClockFormat::Hour24);
        assert!(decoded.show_battery_percentage);
        assert!(decoded.use_steam_game_mode_skin);

        // First occurrence of Favorites (visible: false) wins, NonSteam defaults visible: true,
        // unknown/invalid entries are dropped, and remaining canonical shelves are appended.
        assert_eq!(decoded.home_shelves.len(), HomeShelfKind::ALL.len());
        assert_eq!(
            decoded.home_shelves[0],
            HomeShelfEntry::new(HomeShelfKind::Favorites, false)
        );
        assert_eq!(
            decoded.home_shelves[1],
            HomeShelfEntry::new(HomeShelfKind::NonSteam, true)
        );
        assert_eq!(
            decoded.home_shelves[2],
            HomeShelfEntry::new(HomeShelfKind::RecentGames, true)
        );
        assert_eq!(
            decoded.home_shelves[3],
            HomeShelfEntry::new(HomeShelfKind::WhatsNew, true)
        );
        assert_eq!(
            decoded.home_shelves[4],
            HomeShelfEntry::new(HomeShelfKind::Collections, true)
        );
        assert_eq!(
            decoded.home_shelves[5],
            HomeShelfEntry::new(HomeShelfKind::Installed, true)
        );
    }

    #[test]
    fn json_empty_or_null_shelves_falls_back_to_default_shelves() {
        let from_empty_obj = PersonalizationConfig::from_json("{}").expect("empty object");
        assert_eq!(from_empty_obj, PersonalizationConfig::default());

        let from_null_shelves =
            PersonalizationConfig::from_json(r#"{"home_shelves": null}"#).expect("null shelves");
        assert_eq!(from_null_shelves.home_shelves, default_home_shelves());

        let from_only_unknown = PersonalizationConfig::from_json(
            r#"{"home_shelves": [{"kind": "mystery", "visible": false}]}"#,
        )
        .expect("unknown-only shelves");
        assert_eq!(from_only_unknown.home_shelves, default_home_shelves());
    }

    #[test]
    fn all_zh_cn_and_en_labels_are_non_empty_and_distinct_where_expected() {
        let movie_presets = [
            StartupMoviePreset::None,
            StartupMoviePreset::AuroraDefault,
            StartupMoviePreset::SteamDeckClassic,
            StartupMoviePreset::CustomLocal(PathBuf::from("a.webm")),
        ];
        for preset in &movie_presets {
            assert!(!preset.label_en().is_empty());
            assert!(!preset.label_zh_cn().is_empty());
            assert_eq!(preset.label(i18n::Lang::English), preset.label_en());
            assert_eq!(preset.label(i18n::Lang::SimplifiedChinese), preset.label_zh_cn());
            assert_eq!(preset.label_for_locale("zh-CN"), preset.label_zh_cn());
            assert_eq!(preset.label_for_locale("en"), preset.label_en());
        }

        for scale in UiScalePreset::ALL {
            assert!(!scale.label_en().is_empty());
            assert!(!scale.label_zh_cn().is_empty());
            assert_eq!(scale.label_for_locale("zh_CN.UTF-8"), scale.label_zh_cn());
            assert_eq!(scale.label_for_locale("en-US"), scale.label_en());
        }

        for fmt in ClockFormat::ALL {
            assert!(!fmt.label_en().is_empty());
            assert!(!fmt.label_zh_cn().is_empty());
            assert_eq!(fmt.label(i18n::Lang::SimplifiedChinese), fmt.label_zh_cn());
        }

        for shelf in HomeShelfKind::ALL {
            assert!(!shelf.label_en().is_empty());
            assert!(!shelf.label_zh_cn().is_empty());
            assert_ne!(shelf.label_en(), shelf.label_zh_cn());
            assert_eq!(shelf.label(i18n::Lang::SimplifiedChinese), shelf.label_zh_cn());
        }

        for key in PersonalizationLabel::ALL {
            assert!(!key.en().is_empty());
            assert!(!key.zh_cn().is_empty());
            assert_ne!(key.en(), key.zh_cn());
            assert_eq!(key.label(i18n::Lang::SimplifiedChinese), key.zh_cn());
            assert_eq!(key.label_for_locale("zh-CN"), key.zh_cn());
            assert_eq!(key.label_for_locale("en"), key.en());
        }
    }
}
