//! Stage-3 Steam Game Mode skin switcher & integration facade for Big Picture.
//!
//! Self-contained module providing:
//! - [`ActiveSkin`] (`AuroraDefault` / `SteamGameMode`) with zh-CN and English
//!   labels (`"Aurora 默认"` / `"Steam 游戏模式"`).
//! - [`SkinPreferenceStore`] with clean JSON serialization and live switching
//!   without restarting the client.
//! - [`SteamSkinSurface`] & [`SteamSkinCoverageMap`] declaring skin bindings
//!   and active state across all 13 non-web Big Picture UI surfaces.
//! - [`SkinStylePatch`] transforming [`egui::Visuals`] & [`egui::Spacing`] for
//!   Steam Game Mode and restoring the exact baseline on switch-back
//!   (idempotent, zero visual drift).
//! - [`SteamSkinSwitcher`] coordinating preference state, surface coverage, and
//!   live `egui` style patching.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use egui::{Color32, CornerRadius, Margin, Shadow, Stroke, Visuals, vec2};
use serde::{Deserialize, Serialize};

/// Schema version for persisted [`SkinPreferenceStore`] JSON payloads.
pub(crate) const SKIN_PREFERENCE_SCHEMA_VERSION: u32 = 1;

/// Active Big Picture visual skin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActiveSkin {
    /// Aurora's native Big Picture theme.
    #[default]
    AuroraDefault,
    /// Valve SteamOS / Steam Deck Game Mode visual skin.
    SteamGameMode,
}

impl ActiveSkin {
    /// All selectable skins in display order.
    pub const ALL: [Self; 2] = [Self::AuroraDefault, Self::SteamGameMode];

    /// Stable machine-readable identifier.
    pub const fn id(self) -> &'static str {
        match self {
            Self::AuroraDefault => "aurora_default",
            Self::SteamGameMode => "steam_game_mode",
        }
    }

    /// Stable serialized slug matching `serde(rename_all = "snake_case")`.
    pub const fn slug(self) -> &'static str {
        self.id()
    }

    /// Parse a persisted slug (case-insensitive, trimmed).
    pub fn from_slug(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "aurora_default" | "aurora-default" | "default" => Some(Self::AuroraDefault),
            "steam_game_mode" | "steam-game-mode" | "steam" => Some(Self::SteamGameMode),
            _ => None,
        }
    }

    /// Returns `true` when the Steam Game Mode skin is active.
    pub const fn is_steam_game_mode(self) -> bool {
        matches!(self, Self::SteamGameMode)
    }

    /// Returns `true` when Aurora's default skin is active.
    pub const fn is_aurora_default(self) -> bool {
        matches!(self, Self::AuroraDefault)
    }

    /// Returns the opposite skin for live toggling.
    pub const fn toggled(self) -> Self {
        match self {
            Self::AuroraDefault => Self::SteamGameMode,
            Self::SteamGameMode => Self::AuroraDefault,
        }
    }

    /// Cycle to the next skin option (alias of [`Self::toggled`]).
    pub const fn next(self) -> Self {
        self.toggled()
    }

    /// Simplified Chinese (zh-CN) display label.
    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::AuroraDefault => "Aurora 默认",
            Self::SteamGameMode => "Steam 游戏模式",
        }
    }

    /// English (en) display label.
    pub const fn label_en(self) -> &'static str {
        match self {
            Self::AuroraDefault => "Aurora Default",
            Self::SteamGameMode => "Steam Game Mode",
        }
    }

    /// Simplified Chinese (`zh-CN`) display name (alias of [`Self::label_zh_cn`]).
    pub const fn display_name_zh(self) -> &'static str {
        self.label_zh_cn()
    }

    /// English (`en`) display name (alias of [`Self::label_en`]).
    pub const fn display_name_en(self) -> &'static str {
        self.label_en()
    }

    /// Display label for a given [`i18n::Lang`].
    pub const fn label_for_lang(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }

    /// Display name for the given UI language (alias of [`Self::label_for_lang`]).
    pub const fn display_name_for(self, lang: i18n::Lang) -> &'static str {
        self.label_for_lang(lang)
    }

    /// Display label for a BCP-47 locale tag (e.g. `"zh-CN"`, `"en"`).
    pub fn label_for_locale(self, locale: &str) -> &'static str {
        if locale
            .trim()
            .get(..2)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("zh"))
        {
            self.label_zh_cn()
        } else {
            self.label_en()
        }
    }

    /// Display label for the currently active application language.
    pub fn label(self) -> &'static str {
        self.label_for_lang(i18n::language())
    }

    /// Display name for the currently active `i18n` language (alias of [`Self::label`]).
    pub fn display_name(self) -> &'static str {
        self.label()
    }

    /// Short description in Simplified Chinese (zh-CN).
    pub const fn description_zh_cn(self) -> &'static str {
        match self {
            Self::AuroraDefault => "使用 Aurora 原生大屏幕视觉主题与布局间距。",
            Self::SteamGameMode => "即时切换为 Steam 游戏模式视觉风格，无需重启客户端。",
        }
    }

    /// Short description in English (en).
    pub const fn description_en(self) -> &'static str {
        match self {
            Self::AuroraDefault => "Use Aurora's native Big Picture theme and spacing.",
            Self::SteamGameMode => "Switch live to Steam Game Mode visuals without restarting.",
        }
    }

    /// Short description for a given [`i18n::Lang`].
    pub const fn description_for_lang(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.description_zh_cn(),
            _ => self.description_en(),
        }
    }
}

const fn default_schema_version() -> u32 {
    SKIN_PREFERENCE_SCHEMA_VERSION
}

/// Persistent preference store for the active Big Picture skin.
///
/// Designed for clean JSON serialization and instant live toggling without
/// requiring an application restart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SkinPreferenceStore {
    #[serde(default = "default_schema_version")]
    pub(crate) schema_version: u32,
    #[serde(default)]
    pub(crate) active_skin: ActiveSkin,
}

impl Default for SkinPreferenceStore {
    fn default() -> Self {
        Self {
            schema_version: SKIN_PREFERENCE_SCHEMA_VERSION,
            active_skin: ActiveSkin::AuroraDefault,
        }
    }
}

impl SkinPreferenceStore {
    /// Creates a store initialized with the given skin.
    pub(crate) const fn new(active_skin: ActiveSkin) -> Self {
        Self {
            schema_version: SKIN_PREFERENCE_SCHEMA_VERSION,
            active_skin,
        }
    }

    /// Currently selected skin.
    pub(crate) const fn active_skin(&self) -> ActiveSkin {
        self.active_skin
    }

    /// Switching skins applies live and never requires restarting Aurora.
    pub(crate) const fn requires_restart(&self) -> bool {
        false
    }

    /// Selects a skin live. Returns `true` if the active skin changed.
    pub(crate) fn set_active_skin(&mut self, skin: ActiveSkin) -> bool {
        if self.active_skin == skin {
            return false;
        }
        self.active_skin = skin;
        true
    }

    /// Toggles between `AuroraDefault` and `SteamGameMode` live and returns the
    /// newly active skin.
    pub(crate) fn toggle(&mut self) -> ActiveSkin {
        self.active_skin = self.active_skin.toggled();
        self.active_skin
    }

    /// Serializes preferences to compact JSON.
    pub(crate) fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Serializes preferences to pretty-printed JSON.
    pub(crate) fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Deserializes preferences from JSON.
    pub(crate) fn from_json(raw: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(raw)
    }

    /// Deserializes preferences from JSON, falling back to defaults if the
    /// payload is empty or invalid.
    pub(crate) fn from_json_or_default(raw: &str) -> Self {
        Self::from_json(raw).unwrap_or_default()
    }

    /// Default Aurora-owned persistence path (`~/.local/state/aurora-odin/skin_preference.json`
    /// on Linux, `%APPDATA%\aurora-odin\skin_preference.json` on Windows). Never touches Steam VDFs.
    pub(crate) fn default_path() -> Option<PathBuf> {
        #[cfg(target_os = "windows")]
        {
            std::env::var_os("APPDATA")
                .filter(|v| !v.is_empty())
                .map(|dir| PathBuf::from(dir).join("aurora-odin").join("skin_preference.json"))
        }
        #[cfg(not(target_os = "windows"))]
        {
            if let Some(state) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
                return Some(PathBuf::from(state).join("aurora-odin").join("skin_preference.json"));
            }
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| {
                    PathBuf::from(home)
                        .join(".local")
                        .join("state")
                        .join("aurora-odin")
                        .join("skin_preference.json")
                })
        }
    }

    /// Loads preferences from [`Self::default_path()`], defaulting to [`ActiveSkin::AuroraDefault`]
    /// if the file does not exist or cannot be parsed.
    pub(crate) fn load_default() -> Self {
        Self::default_path()
            .and_then(|path| Self::load_from_path(&path).ok())
            .unwrap_or_default()
    }

    /// Saves preferences to [`Self::default_path()`], ignoring I/O errors when no writable dir exists.
    pub(crate) fn save_default(&self) {
        if let Some(path) = Self::default_path() {
            let _ = self.save_to_path(&path);
        }
    }

    /// Loads preferences from a JSON file on disk.
    pub(crate) fn load_from_path(path: &Path) -> io::Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        Self::from_json(&raw).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    /// Saves preferences as pretty-printed JSON, creating parent directories if
    /// needed.
    pub(crate) fn save_to_path(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let payload = self
            .to_json_pretty()
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        std::fs::write(path, payload)
    }
}

/// Every non-web native UI surface inside Aurora's Big Picture mode that must
/// declare its Steam Game Mode skin binding and active state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SteamSkinSurface {
    HomeCarousel,
    LibraryGrid,
    GameDetailHero,
    LeftSteamMenu,
    RightQamDrawer,
    BottomFooterBar,
    SettingsDualPane,
    DownloadsView,
    FriendsChat,
    MediaGallery,
    PowerModal,
    OnScreenKeyboard,
    ToastNotifications,
}

impl SteamSkinSurface {
    /// Total number of non-web Big Picture UI surfaces tracked for parity.
    pub(crate) const COUNT: usize = 13;

    /// Canonical ordered list of all 13 non-web Big Picture UI surfaces.
    pub(crate) const ALL: [Self; Self::COUNT] = [
        Self::HomeCarousel,
        Self::LibraryGrid,
        Self::GameDetailHero,
        Self::LeftSteamMenu,
        Self::RightQamDrawer,
        Self::BottomFooterBar,
        Self::SettingsDualPane,
        Self::DownloadsView,
        Self::FriendsChat,
        Self::MediaGallery,
        Self::PowerModal,
        Self::OnScreenKeyboard,
        Self::ToastNotifications,
    ];

    /// Stable machine-readable surface identifier.
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::HomeCarousel => "home_carousel",
            Self::LibraryGrid => "library_grid",
            Self::GameDetailHero => "game_detail_hero",
            Self::LeftSteamMenu => "left_steam_menu",
            Self::RightQamDrawer => "right_qam_drawer",
            Self::BottomFooterBar => "bottom_footer_bar",
            Self::SettingsDualPane => "settings_dual_pane",
            Self::DownloadsView => "downloads_view",
            Self::FriendsChat => "friends_chat",
            Self::MediaGallery => "media_gallery",
            Self::PowerModal => "power_modal",
            Self::OnScreenKeyboard => "on_screen_keyboard",
            Self::ToastNotifications => "toast_notifications",
        }
    }

    /// Steam Game Mode skin binding token for this surface.
    pub(crate) const fn binding_token(self) -> &'static str {
        match self {
            Self::HomeCarousel => "steam_skin.surface.home_carousel",
            Self::LibraryGrid => "steam_skin.surface.library_grid",
            Self::GameDetailHero => "steam_skin.surface.game_detail_hero",
            Self::LeftSteamMenu => "steam_skin.surface.left_steam_menu",
            Self::RightQamDrawer => "steam_skin.surface.right_qam_drawer",
            Self::BottomFooterBar => "steam_skin.surface.bottom_footer_bar",
            Self::SettingsDualPane => "steam_skin.surface.settings_dual_pane",
            Self::DownloadsView => "steam_skin.surface.downloads_view",
            Self::FriendsChat => "steam_skin.surface.friends_chat",
            Self::MediaGallery => "steam_skin.surface.media_gallery",
            Self::PowerModal => "steam_skin.surface.power_modal",
            Self::OnScreenKeyboard => "steam_skin.surface.on_screen_keyboard",
            Self::ToastNotifications => "steam_skin.surface.toast_notifications",
        }
    }

    /// Native Aurora Big Picture module owning this surface.
    pub(crate) const fn aurora_module(self) -> &'static str {
        match self {
            Self::HomeCarousel => "bigpicture::screens::home",
            Self::LibraryGrid => "bigpicture::screens::library",
            Self::GameDetailHero => "bigpicture::screens::game",
            Self::LeftSteamMenu => "bigpicture::menu",
            Self::RightQamDrawer => "bigpicture::quick_access",
            Self::BottomFooterBar => "bigpicture::paint",
            Self::SettingsDualPane => "bigpicture::settings",
            Self::DownloadsView => "bigpicture::screens::downloads",
            Self::FriendsChat => "bigpicture::screens::friends",
            Self::MediaGallery => "bigpicture::screens::media",
            Self::PowerModal => "bigpicture::menu::power",
            Self::OnScreenKeyboard => "bigpicture::osk",
            Self::ToastNotifications => "bigpicture::notifications",
        }
    }

    /// Simplified Chinese (zh-CN) surface label.
    pub(crate) const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::HomeCarousel => "主页轮播",
            Self::LibraryGrid => "游戏库网格",
            Self::GameDetailHero => "游戏详情头图",
            Self::LeftSteamMenu => "左侧 Steam 菜单",
            Self::RightQamDrawer => "右侧快捷访问抽屉",
            Self::BottomFooterBar => "底部按键提示栏",
            Self::SettingsDualPane => "双栏设置",
            Self::DownloadsView => "下载管理",
            Self::FriendsChat => "好友与聊天",
            Self::MediaGallery => "媒体与截图库",
            Self::PowerModal => "电源菜单弹窗",
            Self::OnScreenKeyboard => "屏幕键盘",
            Self::ToastNotifications => "通知弹窗",
        }
    }

    /// English (en) surface label.
    pub(crate) const fn label_en(self) -> &'static str {
        match self {
            Self::HomeCarousel => "Home Carousel",
            Self::LibraryGrid => "Library Grid",
            Self::GameDetailHero => "Game Detail Hero",
            Self::LeftSteamMenu => "Left Steam Menu",
            Self::RightQamDrawer => "Right QAM Drawer",
            Self::BottomFooterBar => "Bottom Footer Bar",
            Self::SettingsDualPane => "Settings Dual Pane",
            Self::DownloadsView => "Downloads View",
            Self::FriendsChat => "Friends & Chat",
            Self::MediaGallery => "Media Gallery",
            Self::PowerModal => "Power Modal",
            Self::OnScreenKeyboard => "On-Screen Keyboard",
            Self::ToastNotifications => "Toast Notifications",
        }
    }

    /// Localized surface label for a given [`i18n::Lang`].
    pub(crate) fn label_for_lang(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }
}

/// Declared Steam Game Mode skin binding and live active state for a single
/// non-web Big Picture UI surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SurfaceSkinBinding {
    pub(crate) surface: SteamSkinSurface,
    pub(crate) binding_token: &'static str,
    pub(crate) aurora_module: &'static str,
    pub(crate) active_skin: ActiveSkin,
    pub(crate) skin_active: bool,
    pub(crate) non_web_native: bool,
    pub(crate) supports_live_switch: bool,
}

impl SurfaceSkinBinding {
    /// Builds the canonical binding entry for `surface` under `active_skin`.
    pub(crate) const fn new(surface: SteamSkinSurface, active_skin: ActiveSkin) -> Self {
        Self {
            surface,
            binding_token: surface.binding_token(),
            aurora_module: surface.aurora_module(),
            active_skin,
            skin_active: active_skin.is_steam_game_mode(),
            non_web_native: true,
            supports_live_switch: true,
        }
    }

    /// Updates the live skin state of this surface binding.
    pub(crate) fn set_active_skin(&mut self, skin: ActiveSkin) {
        self.active_skin = skin;
        self.skin_active = skin.is_steam_game_mode();
    }
}

/// Complete parity checklist and coverage map across all 13 non-web Big Picture
/// UI surfaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SteamSkinCoverageMap {
    bindings: BTreeMap<SteamSkinSurface, SurfaceSkinBinding>,
}

impl Default for SteamSkinCoverageMap {
    fn default() -> Self {
        Self::for_skin(ActiveSkin::AuroraDefault)
    }
}

impl SteamSkinCoverageMap {
    /// Builds a complete coverage map with all 13 non-web surfaces synchronized
    /// to `skin`.
    pub(crate) fn for_skin(skin: ActiveSkin) -> Self {
        let mut bindings = BTreeMap::new();
        for surface in SteamSkinSurface::ALL {
            bindings.insert(surface, SurfaceSkinBinding::new(surface, skin));
        }
        Self { bindings }
    }

    /// Updates every registered surface binding to match `skin`.
    pub(crate) fn sync_skin(&mut self, skin: ActiveSkin) {
        for binding in self.bindings.values_mut() {
            binding.set_active_skin(skin);
        }
    }

    /// Looks up the declared binding for a surface.
    pub(crate) fn get(&self, surface: SteamSkinSurface) -> Option<&SurfaceSkinBinding> {
        self.bindings.get(&surface)
    }

    /// Returns `true` if `surface` is registered and currently rendering with
    /// the Steam Game Mode skin active.
    pub(crate) fn is_skin_active(&self, surface: SteamSkinSurface) -> bool {
        self.bindings
            .get(&surface)
            .is_some_and(|binding| binding.skin_active)
    }

    /// Lists any [`SteamSkinSurface`] variants missing from the coverage map.
    pub(crate) fn missing_surfaces(&self) -> Vec<SteamSkinSurface> {
        SteamSkinSurface::ALL
            .into_iter()
            .filter(|surface| !self.bindings.contains_key(surface))
            .collect()
    }

    /// Returns `true` when all 13 non-web Big Picture surfaces are declared
    /// with non-empty binding tokens and live-switch support.
    pub(crate) fn is_complete(&self) -> bool {
        self.bindings.len() == SteamSkinSurface::COUNT
            && SteamSkinSurface::ALL.into_iter().all(|surface| {
                self.bindings.get(&surface).is_some_and(|entry| {
                    entry.surface == surface
                        && !entry.binding_token.is_empty()
                        && !entry.aurora_module.is_empty()
                        && entry.non_web_native
                        && entry.supports_live_switch
                })
            })
    }

    /// Number of declared surfaces in this coverage map.
    pub(crate) fn covered_count(&self) -> usize {
        self.bindings.len()
    }

    /// Number of surfaces currently rendering with Steam Game Mode active.
    pub(crate) fn active_surface_count(&self) -> usize {
        self.bindings.values().filter(|entry| entry.skin_active).count()
    }

    /// Iterates over all declared surface bindings in deterministic enum order.
    pub(crate) fn entries(&self) -> impl Iterator<Item = &SurfaceSkinBinding> {
        self.bindings.values()
    }
}

/// Steam Game Mode visual palette constants sourced directly from canonical
/// [`super::steam_sp_tokens::SpPalette`] (single source of truth).
mod steam_palette {
    use egui::Color32;

    use super::super::steam_sp_tokens::SpPalette;

    pub(super) const BG_EXTREME: Color32 = SpPalette::GREYNEUTRAL_1;
    pub(super) const BG_MENU: Color32 = SpPalette::GREYNEUTRAL_2;
    pub(super) const BG_BASE: Color32 = SpPalette::GREYNEUTRAL_3;
    pub(super) const BG_SIDEBAR: Color32 = SpPalette::GREYNEUTRAL_4;
    pub(super) const BG_WELL: Color32 = SpPalette::GREYNEUTRAL_5;
    pub(super) const BG_PANEL: Color32 = SpPalette::GREYNEUTRAL_6;
    pub(super) const BG_HOVER: Color32 = SpPalette::GREYNEUTRAL_7;
    pub(super) const BORDER_SUBTLE: Color32 = SpPalette::GREYNEUTRAL_8;
    pub(super) const ACCENT_BLUE: Color32 = SpPalette::BLUE_8;
    pub(super) const ACCENT_LINK: Color32 = SpPalette::BLUE_10;
    pub(super) const PLAY_GREEN: Color32 = SpPalette::PLAY_GREEN;
    pub(super) const FOCUS_WHITE: Color32 = SpPalette::FOCUS_BG;
    pub(super) const FOCUS_INK: Color32 = SpPalette::FOCUS_INK;
    pub(super) const TEXT_PRIMARY: Color32 = SpPalette::GREYNEUTRAL_12;
    pub(super) const TEXT_SECONDARY: Color32 = SpPalette::GREYNEUTRAL_11;
}

#[derive(Clone)]
struct StyleBaseline {
    visuals: egui::Visuals,
    spacing: egui::Spacing,
}

/// Idempotent `egui::Visuals` & `egui::Spacing` patcher that transforms the
/// style for [`ActiveSkin::SteamGameMode`] and restores the exact captured
/// Aurora baseline on switch-back to [`ActiveSkin::AuroraDefault`].
#[derive(Clone, Default)]
pub(crate) struct SkinStylePatch {
    baseline: Option<StyleBaseline>,
    applied_skin: ActiveSkin,
}

impl SkinStylePatch {
    /// Creates a new unpatched `SkinStylePatch` in [`ActiveSkin::AuroraDefault`].
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Returns the skin currently applied by this patch.
    pub(crate) const fn applied_skin(&self) -> ActiveSkin {
        self.applied_skin
    }

    /// Returns `true` when an Aurora baseline snapshot is currently captured
    /// (i.e. Steam Game Mode style patch is active).
    pub(crate) fn has_baseline(&self) -> bool {
        self.baseline.is_some()
    }

    /// Applies `skin` to `style` idempotently.
    ///
    /// - Switching `AuroraDefault -> SteamGameMode` captures an exact snapshot
    ///   of `style.visuals` and `style.spacing` before applying Steam Game Mode
    ///   visuals and spacing.
    /// - Re-applying `SteamGameMode` while already active preserves the
    ///   original baseline snapshot and produces identical Steam visuals.
    /// - Switching `SteamGameMode -> AuroraDefault` restores the exact captured
    ///   `Visuals` and `Spacing` with zero drift.
    /// - Re-applying `AuroraDefault` while already default is a no-op.
    pub(crate) fn apply_to_style(&mut self, style: &mut egui::Style, skin: ActiveSkin) {
        match skin {
            ActiveSkin::SteamGameMode => {
                if self.baseline.is_none() {
                    self.baseline = Some(StyleBaseline {
                        visuals: style.visuals.clone(),
                        spacing: style.spacing.clone(),
                    });
                }
                Self::write_steam_visuals(&mut style.visuals);
                Self::write_steam_spacing(&mut style.spacing);
                self.applied_skin = ActiveSkin::SteamGameMode;
            }
            ActiveSkin::AuroraDefault => {
                if let Some(baseline) = self.baseline.take() {
                    style.visuals = baseline.visuals;
                    style.spacing = baseline.spacing;
                }
                self.applied_skin = ActiveSkin::AuroraDefault;
            }
        }
    }

    /// Applies `skin` to the global style of an [`egui::Context`] idempotently.
    /// Fast-paths as a zero-allocation no-op when `skin` is already applied.
    pub(crate) fn apply_to_ctx(&mut self, ctx: &egui::Context, skin: ActiveSkin) {
        if self.applied_skin == skin && (skin.is_aurora_default() || self.baseline.is_some()) {
            return;
        }
        ctx.global_style_mut(|style| {
            self.apply_to_style(style, skin);
        });
    }

    /// Builds a standalone Steam Game Mode [`egui::Visuals`] snapshot.
    pub(crate) fn steam_visuals() -> egui::Visuals {
        let mut visuals = Visuals::dark();
        Self::write_steam_visuals(&mut visuals);
        visuals
    }

    fn write_steam_visuals(v: &mut egui::Visuals) {
        *v = Visuals::dark();
        v.dark_mode = true;
        v.override_text_color = Some(steam_palette::TEXT_PRIMARY);
        v.panel_fill = steam_palette::BG_BASE;
        v.window_fill = steam_palette::BG_PANEL;
        v.window_stroke = Stroke::new(1.0, steam_palette::BORDER_SUBTLE);
        v.window_corner_radius = CornerRadius::same(4);
        v.window_shadow = Shadow {
            offset: [0, 10],
            blur: 28,
            spread: 0,
            color: Color32::from_black_alpha(170),
        };
        v.popup_shadow = Shadow {
            offset: [0, 6],
            blur: 20,
            spread: 0,
            color: Color32::from_black_alpha(150),
        };
        v.menu_corner_radius = CornerRadius::same(4);
        v.extreme_bg_color = steam_palette::BG_EXTREME;
        v.faint_bg_color = steam_palette::BG_SIDEBAR;
        v.code_bg_color = steam_palette::BG_WELL;
        v.hyperlink_color = steam_palette::ACCENT_LINK;
        v.selection.bg_fill = steam_palette::ACCENT_BLUE.linear_multiply(0.35);
        v.selection.stroke = Stroke::new(1.5, steam_palette::FOCUS_WHITE);
        v.text_cursor.stroke = Stroke::new(2.0, steam_palette::ACCENT_BLUE);

        let r = CornerRadius::same(4);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = steam_palette::BG_PANEL;
        w.noninteractive.weak_bg_fill = steam_palette::BG_PANEL;
        w.noninteractive.bg_stroke = Stroke::new(1.0, steam_palette::BORDER_SUBTLE);
        w.noninteractive.fg_stroke = Stroke::new(1.0, steam_palette::TEXT_SECONDARY);
        w.noninteractive.corner_radius = r;
        w.noninteractive.expansion = 0.0;

        w.inactive.bg_fill = steam_palette::BG_WELL;
        w.inactive.weak_bg_fill = steam_palette::BG_WELL;
        w.inactive.bg_stroke = Stroke::NONE;
        w.inactive.fg_stroke = Stroke::new(1.0, steam_palette::TEXT_PRIMARY);
        w.inactive.corner_radius = r;
        w.inactive.expansion = 0.0;

        w.hovered.bg_fill = steam_palette::BG_HOVER;
        w.hovered.weak_bg_fill = steam_palette::BG_HOVER;
        w.hovered.bg_stroke = Stroke::new(2.0, steam_palette::FOCUS_WHITE);
        w.hovered.fg_stroke = Stroke::new(1.5, steam_palette::FOCUS_WHITE);
        w.hovered.corner_radius = r;
        w.hovered.expansion = 1.0;

        w.active.bg_fill = steam_palette::FOCUS_WHITE;
        w.active.weak_bg_fill = steam_palette::FOCUS_WHITE;
        w.active.bg_stroke = Stroke::new(2.0, steam_palette::FOCUS_WHITE);
        w.active.fg_stroke = Stroke::new(2.0, steam_palette::FOCUS_INK);
        w.active.corner_radius = r;
        w.active.expansion = 0.0;

        w.open.bg_fill = steam_palette::BG_HOVER;
        w.open.weak_bg_fill = steam_palette::BG_HOVER;
        w.open.bg_stroke = Stroke::new(1.5, steam_palette::ACCENT_BLUE);
        w.open.fg_stroke = Stroke::new(1.5, steam_palette::TEXT_PRIMARY);
        w.open.corner_radius = r;
        w.open.expansion = 0.0;
    }

    fn write_steam_spacing(s: &mut egui::Spacing) {
        // Handheld / 10-foot gamepad ergonomics matching Steam Game Mode.
        s.item_spacing = vec2(10.0, 10.0);
        s.button_padding = vec2(16.0, 10.0);
        s.interact_size = vec2(44.0, 44.0);
        s.menu_margin = Margin::same(12);
        s.scroll.bar_width = 8.0;
        s.scroll.floating = true;
        s.scroll.bar_inner_margin = 3.0;
    }
}

/// High-level Big Picture integration facade combining [`SkinPreferenceStore`],
/// [`SteamSkinCoverageMap`], and [`SkinStylePatch`].
#[derive(Clone)]
pub(crate) struct SteamSkinSwitcher {
    store: SkinPreferenceStore,
    coverage: SteamSkinCoverageMap,
    style_patch: SkinStylePatch,
    change_revision: u64,
}

impl Default for SteamSkinSwitcher {
    fn default() -> Self {
        Self::new(SkinPreferenceStore::default())
    }
}

impl SteamSkinSwitcher {
    /// Creates a switcher initialized from an existing preference store.
    pub(crate) fn new(store: SkinPreferenceStore) -> Self {
        let coverage = SteamSkinCoverageMap::for_skin(store.active_skin());
        Self {
            store,
            coverage,
            style_patch: SkinStylePatch::new(),
            change_revision: 0,
        }
    }

    /// Creates a switcher loaded from [`SkinPreferenceStore::load_default()`],
    /// defaulting to [`ActiveSkin::AuroraDefault`] when no preference exists.
    pub(crate) fn load_default() -> Self {
        Self::new(SkinPreferenceStore::load_default())
    }

    /// Persists the current skin selection to the default Aurora preference path.
    pub(crate) fn save_preference(&self) {
        self.store.save_default();
    }

    /// Currently active skin.
    pub(crate) const fn active_skin(&self) -> ActiveSkin {
        self.store.active_skin()
    }

    /// Read-only access to the underlying preference store.
    pub(crate) const fn store(&self) -> &SkinPreferenceStore {
        &self.store
    }

    /// Read-only access to the 13-surface parity coverage map.
    pub(crate) const fn coverage(&self) -> &SteamSkinCoverageMap {
        &self.coverage
    }

    /// Read-only access to the `egui` style patcher.
    pub(crate) const fn style_patch(&self) -> &SkinStylePatch {
        &self.style_patch
    }

    /// Monotonic counter incremented whenever the active skin changes.
    pub(crate) const fn change_revision(&self) -> u64 {
        self.change_revision
    }

    /// Returns `true` if `surface` currently has the Steam Game Mode skin active.
    pub(crate) fn is_surface_skinned(&self, surface: SteamSkinSurface) -> bool {
        self.coverage.is_skin_active(surface)
    }

    /// Updates the active skin and synchronizes the 13-surface coverage map
    /// without restarting. Returns `true` if the skin changed.
    pub(crate) fn set_skin(&mut self, skin: ActiveSkin) -> bool {
        let changed = self.store.set_active_skin(skin);
        if changed {
            self.coverage.sync_skin(skin);
            self.change_revision = self.change_revision.saturating_add(1);
        }
        changed
    }

    /// Toggles the active skin live and returns the newly active skin.
    pub(crate) fn toggle(&mut self) -> ActiveSkin {
        let next = self.store.toggle();
        self.coverage.sync_skin(next);
        self.change_revision = self.change_revision.saturating_add(1);
        next
    }

    /// Sets the active skin and immediately patches `style`.
    pub(crate) fn set_skin_and_apply_style(
        &mut self,
        style: &mut egui::Style,
        skin: ActiveSkin,
    ) -> bool {
        let changed = self.set_skin(skin);
        self.style_patch.apply_to_style(style, self.active_skin());
        changed
    }

    /// Toggles the active skin and immediately patches `style`.
    pub(crate) fn toggle_and_apply_style(&mut self, style: &mut egui::Style) -> ActiveSkin {
        let next = self.toggle();
        self.style_patch.apply_to_style(style, next);
        next
    }

    /// Sets the active skin and immediately patches `ctx`'s global `egui::Style`.
    pub(crate) fn set_skin_and_apply_ctx(
        &mut self,
        ctx: &egui::Context,
        skin: ActiveSkin,
    ) -> bool {
        let changed = self.set_skin(skin);
        self.style_patch.apply_to_ctx(ctx, self.active_skin());
        changed
    }

    /// Toggles the active skin and immediately patches `ctx`'s global `egui::Style`.
    pub(crate) fn toggle_and_apply_ctx(&mut self, ctx: &egui::Context) -> ActiveSkin {
        let next = self.toggle();
        self.style_patch.apply_to_ctx(ctx, next);
        next
    }

    /// Ensures `ctx`'s global style matches the switcher's active skin.
    pub(crate) fn sync_ctx(&mut self, ctx: &egui::Context) {
        self.style_patch.apply_to_ctx(ctx, self.active_skin());
    }

    /// Idempotently synchronizes `ctx`'s global `egui::Style` with the active skin
    /// (snapshotting Aurora's baseline on first switch to `SteamGameMode` and restoring
    /// the exact baseline on switch-back with zero drift).
    pub(crate) fn sync_egui_style(&mut self, ctx: &egui::Context) {
        self.sync_ctx(ctx);
    }

    /// Restores the snapshotted Aurora desktop `egui::Style` when leaving Big Picture,
    /// without altering the persisted active skin preference.
    pub(crate) fn restore_ctx_baseline(&mut self, ctx: &egui::Context) {
        self.style_patch.apply_to_ctx(ctx, ActiveSkin::AuroraDefault);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_shadow_eq(actual: Shadow, expected: Shadow) {
        assert_eq!(actual.offset, expected.offset);
        assert_eq!(actual.blur, expected.blur);
        assert_eq!(actual.spread, expected.spread);
        assert_eq!(actual.color, expected.color);
    }

    fn assert_style_visuals_and_spacing_eq(actual: &egui::Style, expected: &egui::Style) {
        let av = &actual.visuals;
        let ev = &expected.visuals;
        assert_eq!(av.dark_mode, ev.dark_mode);
        assert_eq!(av.override_text_color, ev.override_text_color);
        assert_eq!(av.panel_fill, ev.panel_fill);
        assert_eq!(av.window_fill, ev.window_fill);
        assert_eq!(av.window_stroke, ev.window_stroke);
        assert_eq!(av.window_corner_radius, ev.window_corner_radius);
        assert_shadow_eq(av.window_shadow, ev.window_shadow);
        assert_shadow_eq(av.popup_shadow, ev.popup_shadow);
        assert_eq!(av.menu_corner_radius, ev.menu_corner_radius);
        assert_eq!(av.extreme_bg_color, ev.extreme_bg_color);
        assert_eq!(av.faint_bg_color, ev.faint_bg_color);
        assert_eq!(av.code_bg_color, ev.code_bg_color);
        assert_eq!(av.hyperlink_color, ev.hyperlink_color);
        assert_eq!(av.selection.bg_fill, ev.selection.bg_fill);
        assert_eq!(av.selection.stroke, ev.selection.stroke);
        assert_eq!(av.text_cursor.stroke, ev.text_cursor.stroke);
        for (a, e) in [
            (&av.widgets.noninteractive, &ev.widgets.noninteractive),
            (&av.widgets.inactive, &ev.widgets.inactive),
            (&av.widgets.hovered, &ev.widgets.hovered),
            (&av.widgets.active, &ev.widgets.active),
            (&av.widgets.open, &ev.widgets.open),
        ] {
            assert_eq!(a.bg_fill, e.bg_fill);
            assert_eq!(a.weak_bg_fill, e.weak_bg_fill);
            assert_eq!(a.bg_stroke, e.bg_stroke);
            assert_eq!(a.fg_stroke, e.fg_stroke);
            assert_eq!(a.corner_radius, e.corner_radius);
            assert_eq!(a.expansion, e.expansion);
        }

        let asp = &actual.spacing;
        let esp = &expected.spacing;
        assert_eq!(asp.item_spacing, esp.item_spacing);
        assert_eq!(asp.button_padding, esp.button_padding);
        assert_eq!(asp.interact_size, esp.interact_size);
        assert_eq!(asp.menu_margin, esp.menu_margin);
        assert_eq!(asp.scroll.bar_width, esp.scroll.bar_width);
        assert_eq!(asp.scroll.floating, esp.scroll.floating);
        assert_eq!(asp.scroll.bar_inner_margin, esp.scroll.bar_inner_margin);
    }

    fn custom_aurora_baseline_style() -> egui::Style {
        let mut style = egui::Style::default();
        style.visuals = Visuals::light();
        style.visuals.override_text_color = Some(Color32::from_rgb(0x11, 0x22, 0x33));
        style.visuals.panel_fill = Color32::from_rgb(0xF5, 0xF7, 0xFA);
        style.visuals.window_fill = Color32::from_rgb(0xFF, 0xFF, 0xFF);
        style.visuals.window_stroke = Stroke::new(1.5, Color32::from_rgb(0xCC, 0xD2, 0xDC));
        style.visuals.window_corner_radius = CornerRadius::same(12);
        style.visuals.menu_corner_radius = CornerRadius::same(9);
        style.visuals.hyperlink_color = Color32::from_rgb(0x1E, 0x66, 0xF5);
        style.visuals.widgets.inactive.bg_fill = Color32::from_rgb(0xE8, 0xEC, 0xF2);
        style.visuals.widgets.inactive.corner_radius = CornerRadius::same(8);
        style.spacing.item_spacing = vec2(7.0, 9.0);
        style.spacing.button_padding = vec2(13.0, 6.0);
        style.spacing.interact_size = vec2(36.0, 32.0);
        style.spacing.menu_margin = Margin::same(9);
        style.spacing.scroll.bar_width = 5.0;
        style.spacing.scroll.floating = false;
        style.spacing.scroll.bar_inner_margin = 1.5;
        style
    }

    #[test]
    fn active_skin_labels_match_zh_cn_and_en() {
        assert_eq!(ActiveSkin::AuroraDefault.label_zh_cn(), "Aurora 默认");
        assert_eq!(ActiveSkin::SteamGameMode.label_zh_cn(), "Steam 游戏模式");
        assert_eq!(ActiveSkin::AuroraDefault.label_en(), "Aurora Default");
        assert_eq!(ActiveSkin::SteamGameMode.label_en(), "Steam Game Mode");

        assert_eq!(
            ActiveSkin::AuroraDefault.label_for_lang(i18n::Lang::SimplifiedChinese),
            "Aurora 默认"
        );
        assert_eq!(
            ActiveSkin::SteamGameMode.label_for_lang(i18n::Lang::SimplifiedChinese),
            "Steam 游戏模式"
        );
        assert_eq!(
            ActiveSkin::AuroraDefault.label_for_lang(i18n::Lang::English),
            "Aurora Default"
        );
        assert_eq!(
            ActiveSkin::SteamGameMode.label_for_lang(i18n::Lang::English),
            "Steam Game Mode"
        );

        assert_eq!(ActiveSkin::SteamGameMode.label_for_locale("zh-CN"), "Steam 游戏模式");
        assert_eq!(ActiveSkin::AuroraDefault.label_for_locale("ZH_Hans"), "Aurora 默认");
        assert_eq!(ActiveSkin::SteamGameMode.label_for_locale("en-US"), "Steam Game Mode");
    }

    #[test]
    fn preference_store_serde_round_trip_and_fallback() {
        for skin in ActiveSkin::ALL {
            let original = SkinPreferenceStore::new(skin);
            assert!(!original.requires_restart());

            let compact = original.to_json().expect("compact json serialization");
            let from_compact =
                SkinPreferenceStore::from_json(&compact).expect("compact json deserialization");
            assert_eq!(from_compact, original);

            let pretty = original.to_json_pretty().expect("pretty json serialization");
            let from_pretty =
                SkinPreferenceStore::from_json(&pretty).expect("pretty json deserialization");
            assert_eq!(from_pretty, original);
        }

        // Minimal partial JSON defaults missing fields cleanly.
        let minimal = SkinPreferenceStore::from_json(r#"{"active_skin":"steam_game_mode"}"#)
            .expect("partial json should deserialize");
        assert_eq!(minimal.schema_version, SKIN_PREFERENCE_SCHEMA_VERSION);
        assert_eq!(minimal.active_skin(), ActiveSkin::SteamGameMode);

        // Corrupt JSON gracefully falls back to AuroraDefault.
        let fallback = SkinPreferenceStore::from_json_or_default("{not valid json");
        assert_eq!(fallback, SkinPreferenceStore::default());
        assert_eq!(fallback.active_skin(), ActiveSkin::AuroraDefault);
    }

    #[test]
    fn preference_store_disk_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("skin_pref.json");

        let mut store = SkinPreferenceStore::default();
        assert_eq!(store.toggle(), ActiveSkin::SteamGameMode);
        store.save_to_path(&path).expect("save skin preference");

        let loaded = SkinPreferenceStore::load_from_path(&path).expect("load skin preference");
        assert_eq!(loaded, store);
        assert_eq!(loaded.active_skin(), ActiveSkin::SteamGameMode);
    }

    #[test]
    fn all_13_non_web_surfaces_are_covered_and_sync_live() {
        let expected_surfaces = [
            SteamSkinSurface::HomeCarousel,
            SteamSkinSurface::LibraryGrid,
            SteamSkinSurface::GameDetailHero,
            SteamSkinSurface::LeftSteamMenu,
            SteamSkinSurface::RightQamDrawer,
            SteamSkinSurface::BottomFooterBar,
            SteamSkinSurface::SettingsDualPane,
            SteamSkinSurface::DownloadsView,
            SteamSkinSurface::FriendsChat,
            SteamSkinSurface::MediaGallery,
            SteamSkinSurface::PowerModal,
            SteamSkinSurface::OnScreenKeyboard,
            SteamSkinSurface::ToastNotifications,
        ];
        assert_eq!(expected_surfaces.len(), 13);
        assert_eq!(SteamSkinSurface::COUNT, 13);
        assert_eq!(SteamSkinSurface::ALL, expected_surfaces);

        let mut map = SteamSkinCoverageMap::default();
        assert!(map.is_complete());
        assert!(map.missing_surfaces().is_empty());
        assert_eq!(map.covered_count(), 13);
        assert_eq!(map.active_surface_count(), 0);

        for surface in expected_surfaces {
            let entry = map.get(surface).expect("surface must be registered");
            assert_eq!(entry.surface, surface);
            assert!(entry.non_web_native);
            assert!(entry.supports_live_switch);
            assert!(!entry.binding_token.is_empty());
            assert!(!entry.aurora_module.is_empty());
            assert_eq!(entry.active_skin, ActiveSkin::AuroraDefault);
            assert!(!entry.skin_active);
            assert!(!surface.label_zh_cn().is_empty());
            assert!(!surface.label_en().is_empty());
        }

        // Toggle live to SteamGameMode -> all 13 surfaces report active.
        map.sync_skin(ActiveSkin::SteamGameMode);
        assert!(map.is_complete());
        assert_eq!(map.active_surface_count(), 13);
        for surface in expected_surfaces {
            assert!(map.is_skin_active(surface));
            assert_eq!(
                map.get(surface).expect("surface").active_skin,
                ActiveSkin::SteamGameMode
            );
        }

        // Toggle live back to AuroraDefault -> all 13 surfaces report inactive.
        map.sync_skin(ActiveSkin::AuroraDefault);
        assert_eq!(map.active_surface_count(), 0);
        for surface in expected_surfaces {
            assert!(!map.is_skin_active(surface));
        }
    }

    #[test]
    fn style_patch_switches_idempotently_and_restores_exact_baseline() {
        let baseline = custom_aurora_baseline_style();
        let mut style = baseline.clone();
        let mut patch = SkinStylePatch::new();

        // Repeated AuroraDefault on untouched style is a strict no-op.
        patch.apply_to_style(&mut style, ActiveSkin::AuroraDefault);
        assert!(!patch.has_baseline());
        assert_eq!(patch.applied_skin(), ActiveSkin::AuroraDefault);
        assert_style_visuals_and_spacing_eq(&style, &baseline);

        // Switch to SteamGameMode -> visuals & spacing transform.
        patch.apply_to_style(&mut style, ActiveSkin::SteamGameMode);
        assert!(patch.has_baseline());
        assert_eq!(patch.applied_skin(), ActiveSkin::SteamGameMode);
        assert!(style.visuals.dark_mode);
        assert_eq!(style.visuals.panel_fill, steam_palette::BG_BASE);
        assert_eq!(style.visuals.window_fill, steam_palette::BG_PANEL);
        assert_eq!(style.spacing.item_spacing, vec2(10.0, 10.0));
        assert_eq!(style.spacing.button_padding, vec2(16.0, 10.0));
        assert_eq!(style.spacing.interact_size, vec2(44.0, 44.0));

        // Applying SteamGameMode repeatedly is idempotent and does not corrupt baseline.
        let steam_snapshot = style.clone();
        patch.apply_to_style(&mut style, ActiveSkin::SteamGameMode);
        patch.apply_to_style(&mut style, ActiveSkin::SteamGameMode);
        assert_style_visuals_and_spacing_eq(&style, &steam_snapshot);

        // Switch back to AuroraDefault -> exact baseline restoration (zero drift).
        patch.apply_to_style(&mut style, ActiveSkin::AuroraDefault);
        assert!(!patch.has_baseline());
        assert_eq!(patch.applied_skin(), ActiveSkin::AuroraDefault);
        assert_style_visuals_and_spacing_eq(&style, &baseline);

        // Repeated restore cycles maintain zero drift.
        for _ in 0..3 {
            patch.apply_to_style(&mut style, ActiveSkin::SteamGameMode);
            assert_style_visuals_and_spacing_eq(&style, &steam_snapshot);
            patch.apply_to_style(&mut style, ActiveSkin::AuroraDefault);
            assert_style_visuals_and_spacing_eq(&style, &baseline);
        }
    }

    #[test]
    fn switcher_facade_live_toggle_and_ctx_baseline_restoration() {
        let ctx = egui::Context::default();
        let baseline = custom_aurora_baseline_style();
        ctx.global_style_mut(|s| {
            s.visuals = baseline.visuals.clone();
            s.spacing = baseline.spacing.clone();
        });

        let mut switcher = SteamSkinSwitcher::default();
        assert_eq!(switcher.active_skin(), ActiveSkin::AuroraDefault);
        assert_eq!(switcher.change_revision(), 0);
        assert!(switcher.coverage().is_complete());
        assert_eq!(switcher.coverage().active_surface_count(), 0);

        // Setting the same skin is a no-op on revision and style.
        assert!(!switcher.set_skin_and_apply_ctx(&ctx, ActiveSkin::AuroraDefault));
        assert_eq!(switcher.change_revision(), 0);
        assert_style_visuals_and_spacing_eq(&ctx.global_style(), &baseline);

        // Live toggle -> SteamGameMode patches egui::Context and all 13 surfaces.
        let active = switcher.toggle_and_apply_ctx(&ctx);
        assert_eq!(active, ActiveSkin::SteamGameMode);
        assert_eq!(switcher.change_revision(), 1);
        assert_eq!(switcher.coverage().active_surface_count(), 13);
        assert!(switcher.is_surface_skinned(SteamSkinSurface::HomeCarousel));
        assert!(switcher.is_surface_skinned(SteamSkinSurface::ToastNotifications));
        assert_eq!(ctx.global_style().visuals.panel_fill, steam_palette::BG_BASE);
        assert_eq!(ctx.global_style().spacing.interact_size, vec2(44.0, 44.0));

        // Live toggle back -> AuroraDefault restores exact egui::Context baseline.
        let restored = switcher.toggle_and_apply_ctx(&ctx);
        assert_eq!(restored, ActiveSkin::AuroraDefault);
        assert_eq!(switcher.change_revision(), 2);
        assert_eq!(switcher.coverage().active_surface_count(), 0);
        assert!(!switcher.is_surface_skinned(SteamSkinSurface::HomeCarousel));
        assert_style_visuals_and_spacing_eq(&ctx.global_style(), &baseline);

        // sync_egui_style + restore_ctx_baseline round-trip cleanly with zero drift.
        assert!(switcher.set_skin(ActiveSkin::SteamGameMode));
        switcher.sync_egui_style(&ctx);
        assert_eq!(ctx.global_style().visuals.panel_fill, steam_palette::BG_BASE);
        assert_eq!(ctx.global_style().visuals.widgets.active.bg_fill, steam_palette::FOCUS_WHITE);
        assert_eq!(ctx.global_style().visuals.widgets.active.fg_stroke.color, steam_palette::FOCUS_INK);
        switcher.restore_ctx_baseline(&ctx);
        assert_eq!(switcher.active_skin(), ActiveSkin::SteamGameMode);
        assert_style_visuals_and_spacing_eq(&ctx.global_style(), &baseline);
        switcher.sync_egui_style(&ctx);
        assert_eq!(ctx.global_style().visuals.panel_fill, steam_palette::BG_BASE);
    }

    #[test]
    fn steam_palette_matches_verified_sp_css_neutral_ramp() {
        assert_eq!(steam_palette::BG_EXTREME, Color32::from_rgb(0x06, 0x0A, 0x0E));
        assert_eq!(steam_palette::BG_MENU, Color32::from_rgb(0x0E, 0x14, 0x1B));
        assert_eq!(steam_palette::BG_BASE, Color32::from_rgb(0x14, 0x1A, 0x21));
        assert_eq!(steam_palette::BG_SIDEBAR, Color32::from_rgb(0x17, 0x1D, 0x25));
        assert_eq!(steam_palette::BG_WELL, Color32::from_rgb(0x1D, 0x1F, 0x23));
        assert_eq!(steam_palette::BG_PANEL, Color32::from_rgb(0x23, 0x26, 0x2E));
        assert_eq!(steam_palette::BG_HOVER, Color32::from_rgb(0x2D, 0x32, 0x3D));
        assert_eq!(steam_palette::BORDER_SUBTLE, Color32::from_rgb(0x3D, 0x44, 0x50));
        assert_eq!(steam_palette::TEXT_SECONDARY, Color32::from_rgb(0x8B, 0x92, 0x9A));
        assert_eq!(steam_palette::TEXT_PRIMARY, Color32::from_rgb(0xB8, 0xBC, 0xBF));
        assert_eq!(steam_palette::FOCUS_WHITE, Color32::from_rgb(0xFF, 0xFF, 0xFF));
        assert_eq!(steam_palette::FOCUS_INK, Color32::from_rgb(0x0E, 0x14, 0x1B));
        assert_eq!(steam_palette::ACCENT_BLUE, Color32::from_rgb(0x1A, 0x9F, 0xFF));
        assert_eq!(steam_palette::PLAY_GREEN, Color32::from_rgb(0x59, 0xBF, 0x40));
    }

    #[test]
    fn aurora_default_leaves_legacy_theme_tokens_unmodified() {
        let ctx = egui::Context::default();
        let legacy = custom_aurora_baseline_style();
        ctx.global_style_mut(|s| {
            *s = legacy.clone();
        });

        let mut switcher = SteamSkinSwitcher::default();
        assert_eq!(switcher.active_skin(), ActiveSkin::AuroraDefault);
        assert!(switcher.active_skin().is_aurora_default());
        assert!(!switcher.active_skin().is_steam_game_mode());
        assert!(!switcher.style_patch().has_baseline());

        // Applying or syncing AuroraDefault must leave every legacy visual, spacing,
        // and text_style token 100% untouched.
        switcher.sync_egui_style(&ctx);
        assert!(!switcher.set_skin_and_apply_ctx(&ctx, ActiveSkin::AuroraDefault));
        switcher.restore_ctx_baseline(&ctx);
        assert!(!switcher.style_patch().has_baseline());
        assert_style_visuals_and_spacing_eq(&ctx.global_style(), &legacy);
        assert_eq!(ctx.global_style().text_styles, legacy.text_styles);

        let mut style = legacy.clone();
        assert!(!switcher.set_skin_and_apply_style(&mut style, ActiveSkin::AuroraDefault));
        assert_style_visuals_and_spacing_eq(&style, &legacy);
        assert_eq!(style.text_styles, legacy.text_styles);

        // Every one of the 13 surfaces reports skin_active == false under AuroraDefault.
        for surface in SteamSkinSurface::ALL {
            assert!(!switcher.is_surface_skinned(surface));
        }

        // Cross-check canonical sp.css palette parity across steam_skin, steam_sp_tokens, and switch.
        let sp_tokens = super::super::steam_skin::SteamSkinTokens::steam_game_mode();
        assert_eq!(steam_palette::BG_MENU, super::super::steam_sp_tokens::SpPalette::GREYNEUTRAL_2);
        assert_eq!(steam_palette::BG_BASE, super::super::steam_sp_tokens::SpPalette::GREYNEUTRAL_3);
        assert_eq!(steam_palette::BG_PANEL, super::super::steam_sp_tokens::SpPalette::GREYNEUTRAL_6);
        assert_eq!(steam_palette::BG_HOVER, super::super::steam_sp_tokens::SpPalette::GREYNEUTRAL_7);
        assert_eq!(steam_palette::BORDER_SUBTLE, super::super::steam_sp_tokens::SpPalette::GREYNEUTRAL_8);
        assert_eq!(steam_palette::ACCENT_BLUE, super::super::steam_sp_tokens::SpPalette::BLUE_8);
        assert_eq!(steam_palette::PLAY_GREEN, super::super::steam_sp_tokens::SpPalette::PLAY_GREEN);
        assert_eq!(steam_palette::FOCUS_WHITE, super::super::steam_sp_tokens::SpPalette::FOCUS_BG);
        assert_eq!(steam_palette::BG_BASE, sp_tokens.surfaces.canvas);
        assert_eq!(steam_palette::BG_PANEL, sp_tokens.surfaces.elevated_card);
        assert_eq!(steam_palette::BG_HOVER, sp_tokens.surfaces.elevated_card_hover);
        assert_eq!(steam_palette::BORDER_SUBTLE, sp_tokens.surfaces.divider);
        assert_eq!(steam_palette::ACCENT_BLUE, sp_tokens.interactive.install_blue);
        assert_eq!(steam_palette::PLAY_GREEN, sp_tokens.interactive.play_green);
        assert_eq!(steam_palette::FOCUS_WHITE, sp_tokens.interactive.focused_button_fill);
    }
}
