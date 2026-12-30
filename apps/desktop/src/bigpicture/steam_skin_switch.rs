//! Steam Game Mode selection and scoped style for Big Picture.
//!
//! Legacy persisted input is migrated on decode. Desktop style restoration
//! uses a snapshot, not an alternative Game Mode skin.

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
    /// Distinct compatibility token, never a live production selection.
    #[doc(hidden)]
    #[serde(rename = "aurora_default", skip_deserializing)]
    #[cfg_attr(not(test), serde(skip_serializing))]
    LegacyCompatibility,
    /// Valve SteamOS / Steam Deck Game Mode visual skin (sole runtime selection).
    #[default]
    #[serde(alias = "aurora_default")]
    SteamGameMode,
}

impl ActiveSkin {
    /// Preserve older callers and fixture matching until their migration.
    /// Keep the token distinct for desktop style restoration and visual fixtures;
    /// live Game Mode adapters must not use it to select a second palette.
    #[allow(non_upper_case_globals)]
    pub const AuroraDefault: Self = Self::LegacyCompatibility;

    const fn canonical_game_mode(self) -> Self {
        match self {
            Self::LegacyCompatibility => Self::SteamGameMode,
            Self::SteamGameMode => self,
        }
    }

    /// Legacy visual regression fixtures only; production has no skin selector.
    #[cfg(test)]
    pub const ALL: [Self; 2] = [Self::AuroraDefault, Self::SteamGameMode];

    /// Returns `true` when the Steam Game Mode skin is active.
    pub const fn is_steam_game_mode(self) -> bool {
        matches!(self, Self::SteamGameMode)
    }

    /// Returns true when the explicit legacy visual fixture is active.
    #[cfg(test)]
    pub const fn is_aurora_default(self) -> bool {
        matches!(self, Self::LegacyCompatibility)
    }

    /// Legacy fixture description.
    #[cfg(test)]
    pub const fn description_zh_cn(self) -> &'static str {
        self.description_for_lang(i18n::Lang::SimplifiedChinese)
    }

    /// English source copy for fixtures.
    #[cfg(test)]
    pub const fn description_en(self) -> &'static str {
        self.description_for_lang(i18n::Lang::English)
    }

    /// Resolve a fixture description without changing the process-wide UI language.
    #[cfg(test)]
    pub const fn description_for_lang(self, lang: i18n::Lang) -> &'static str {
        use crate::bigpicture::system::accessibility::const_label;
        match self {
            Self::LegacyCompatibility => const_label!(lang, t!("Use Aurora's native Big Picture theme and spacing.")),
            Self::SteamGameMode => const_label!(lang, t!("Switch live to Steam Game Mode visuals without restarting.")),
        }
    }
}

/// Only legacy visual regression fixtures can opt out of Game Mode. Production
/// normalizes the typed request at the Game Mode selection boundary.
const fn live_skin(requested: ActiveSkin) -> ActiveSkin {
    #[cfg(test)]
    {
        requested
    }
    #[cfg(not(test))]
    {
        requested.canonical_game_mode()
    }
}

/// Key shared by the frame publisher and all secondary contexts.
pub(crate) const ACTIVE_SKIN_CTX_KEY: &str = "aurora_active_skin";

/// Publish an explicit choice; an unpublished context must resolve to Game Mode.
pub(crate) fn publish_active_skin(ctx: &egui::Context, skin: ActiveSkin) {
    let skin = live_skin(skin);
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(ACTIVE_SKIN_CTX_KEY), skin));
}

/// Returns `true` when [`ActiveSkin::SteamGameMode`] is active in `ctx` temp storage.
/// Missing temp storage (e.g. frame-0 on a fresh secondary/layer `egui::Context`
/// before frame-1 sync) defaults to [`ActiveSkin::SteamGameMode`].
#[inline]
pub(crate) fn is_steam_skin_ctx(ctx: &egui::Context) -> bool {
    live_skin(requested_context_skin(ctx)).is_steam_game_mode()
}

fn requested_context_skin(ctx: &egui::Context) -> ActiveSkin {
    ctx.data(|d| {
        d.get_temp::<ActiveSkin>(egui::Id::unique(ACTIVE_SKIN_CTX_KEY))
            .unwrap_or_default()
    })
}

/// Derives the canonical dark Steam Game Mode [`ui::Theme`] from [`super::steam_skin::SpPalette`],
/// preserving typography/metrics from `base` without mutating `base` or `app.prefs.theme`.
///
/// Applied strictly to the scoped Big Picture `Frame.t` while [`ActiveSkin::SteamGameMode`] is
/// active so Light Aurora themes can never leak dark-on-dark text into Steam sub-surfaces.
pub(crate) fn steam_frame_theme(base: &ui::Theme) -> ui::Theme {
    use super::steam_skin::SpPalette;

    ui::Theme {
        name: "Steam Game Mode".to_string(),
        dark: true,
        bg: SpPalette::GREYNEUTRAL_3,
        chrome: SpPalette::GREYNEUTRAL_2,
        surface: SpPalette::GREYNEUTRAL_6,
        surface_hover: SpPalette::GREYNEUTRAL_7,
        raised: SpPalette::GREYNEUTRAL_5,
        border: SpPalette::GREYNEUTRAL_8,
        text: SpPalette::HIGH_EMPHASIS,
        text_dim: SpPalette::GREYNEUTRAL_12,
        text_faint: SpPalette::GREYNEUTRAL_11,
        accent: SpPalette::BLUE_8,
        accent_2: SpPalette::BLUE_10,
        on_accent: SpPalette::FOCUS_INK,
        play: SpPalette::PLAY_GREEN,
        online: SpPalette::FRIEND_ONLINE,
        in_game: SpPalette::FRIEND_IN_GAME,
        away: SpPalette::AMBER,
        danger: SpPalette::DANGER,
        discount: SpPalette::STORE_GREEN,
        radius: 4,
        weight_preset: base.weight_preset,
        widget_style: base.widget_style,
        native_metrics: base.native_metrics.clone(),
        font_scale: base.font_scale,
    }
}

/// Resolves the scoped Big Picture `Frame.t` for `skin` without mutating `base`.
///
/// In production every request resolves to Steam Game Mode. Explicit Aurora
/// selections remain available to legacy visual regression fixtures only.
pub(crate) fn resolved_frame_theme(base: &ui::Theme, _skin: ActiveSkin) -> ui::Theme {
    #[cfg(test)]
    if _skin.is_aurora_default() {
        return base.clone();
    }
    steam_frame_theme(base)
}

const fn default_schema_version() -> u32 {
    SKIN_PREFERENCE_SCHEMA_VERSION
}

/// Reads the existing JSON schema. Historical wire values are accepted by
/// the decoder, never as a separate persisted live preference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SkinPreferenceStore {
    #[serde(default = "default_schema_version")]
    pub(crate) schema_version: u32,
    #[serde(default)]
    active_skin: ActiveSkin,
}

impl Default for SkinPreferenceStore {
    fn default() -> Self {
        Self {
            schema_version: SKIN_PREFERENCE_SCHEMA_VERSION,
            active_skin: ActiveSkin::SteamGameMode,
        }
    }
}

impl SkinPreferenceStore {
    /// Currently selected skin.
    pub(crate) const fn active_skin(&self) -> ActiveSkin {
        live_skin(self.active_skin)
    }

    /// Returns whether the live selection actually changed.
    pub(crate) fn set_active_skin(&mut self, skin: ActiveSkin) -> bool {
        self.replace_active_skin(live_skin(skin))
    }

    fn replace_active_skin(&mut self, skin: ActiveSkin) -> bool {
        if self.active_skin == skin {
            return false;
        }
        self.active_skin = skin;
        true
    }

    /// Serializes preferences to pretty-printed JSON.
    pub(crate) fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Deserializes preferences from JSON, migrating any legacy `"aurora_default"`
    /// payload to [`ActiveSkin::SteamGameMode`].
    pub(crate) fn from_json(raw: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(raw)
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

    /// Loads preferences from [`Self::default_path()`], defaulting to [`ActiveSkin::SteamGameMode`]
    /// if the file does not exist or cannot be parsed, and migrating any legacy persisted
    /// `"aurora_default"` to [`ActiveSkin::SteamGameMode`].
    pub(crate) fn load_default() -> Self {
        Self::default_path()
            .and_then(|path| Self::load_from_path(&path).ok())
            .unwrap_or_default()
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

/// Steam Game Mode visual palette constants sourced directly from canonical
/// [`super::steam_skin::SpPalette`] (single source of truth).
mod steam_palette {
    use egui::Color32;

    use super::super::steam_skin::SpPalette;

    pub(super) const BG_EXTREME: Color32 = SpPalette::GREYNEUTRAL_1;
    pub(super) const BG_BASE: Color32 = SpPalette::GREYNEUTRAL_3;
    pub(super) const BG_SIDEBAR: Color32 = SpPalette::GREYNEUTRAL_4;
    pub(super) const BG_WELL: Color32 = SpPalette::GREYNEUTRAL_5;
    pub(super) const BG_PANEL: Color32 = SpPalette::GREYNEUTRAL_6;
    pub(super) const BG_HOVER: Color32 = SpPalette::GREYNEUTRAL_7;
    pub(super) const BORDER_SUBTLE: Color32 = SpPalette::GREYNEUTRAL_8;
    pub(super) const ACCENT_BLUE: Color32 = SpPalette::BLUE_8;
    pub(super) const ACCENT_LINK: Color32 = SpPalette::BLUE_10;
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

/// Scoped Steam style patch. Only the presence of a native desktop snapshot
/// tracks whether it is installed; restoring desktop is not a skin switch.
#[derive(Clone, Default)]
pub(crate) struct SkinStylePatch {
    baseline: Option<StyleBaseline>,
}

impl SkinStylePatch {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) const fn applied_skin(&self) -> ActiveSkin {
        if self.baseline.is_some() {
            ActiveSkin::SteamGameMode
        } else {
            ActiveSkin::AuroraDefault
        }
    }

    #[cfg(test)]
    pub(crate) fn has_baseline(&self) -> bool {
        self.baseline.is_some()
    }

    /// Capture the pre-Game Mode visuals and spacing, then apply Steam tokens.
    pub(crate) fn apply_to_style(&mut self, style: &mut egui::Style, _skin: ActiveSkin) {
        #[cfg(test)]
        if _skin.is_aurora_default() {
            self.restore_style_baseline(style);
            return;
        }
        if self.baseline.is_none() {
            self.baseline = Some(StyleBaseline {
                visuals: style.visuals.clone(),
                spacing: style.spacing.clone(),
            });
        }
        Self::write_steam_visuals(&mut style.visuals);
        Self::write_steam_spacing(&mut style.spacing);
    }

    fn restore_style_baseline(&mut self, style: &mut egui::Style) {
        if let Some(baseline) = self.baseline.take() {
            style.visuals = baseline.visuals;
            style.spacing = baseline.spacing;
        }
    }

    /// Fast-path as a no-op when the canonical patch is already active.
    pub(crate) fn apply_to_ctx(&mut self, ctx: &egui::Context, skin: ActiveSkin) {
        #[cfg(test)]
        if skin.is_aurora_default() {
            self.restore_ctx_baseline(ctx);
            return;
        }
        if self.baseline.is_none() {
            ctx.global_style_mut(|style| self.apply_to_style(style, skin));
        }
    }

    fn restore_ctx_baseline(&mut self, ctx: &egui::Context) {
        if self.baseline.is_some() {
            ctx.global_style_mut(|style| self.restore_style_baseline(style));
        }
    }

    fn write_steam_visuals(v: &mut egui::Visuals) {
        use super::steam_skin::SpMetrics;

        // Panels retain their 4px window geometry; fallback interactive
        // controls use the same 2px radius as the custom Steam controls.
        let panel_radius = CornerRadius::same(4);
        let control_radius = CornerRadius::same(SpMetrics::RADIUS_SM as u8);
        *v = Visuals::dark();
        v.dark_mode = true;
        v.override_text_color = Some(steam_palette::TEXT_PRIMARY);
        v.panel_fill = steam_palette::BG_BASE;
        v.window_fill = steam_palette::BG_PANEL;
        v.window_stroke = Stroke::new(1.0, steam_palette::BORDER_SUBTLE);
        v.window_corner_radius = panel_radius;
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
        v.menu_corner_radius = panel_radius;
        v.extreme_bg_color = steam_palette::BG_EXTREME;
        v.faint_bg_color = steam_palette::BG_SIDEBAR;
        v.code_bg_color = steam_palette::BG_WELL;
        v.hyperlink_color = steam_palette::ACCENT_LINK;
        v.selection.bg_fill = steam_palette::ACCENT_BLUE.linear_multiply(0.35);
        v.selection.stroke = Stroke::new(1.5, steam_palette::FOCUS_WHITE);
        v.text_cursor.stroke = Stroke::new(2.0, steam_palette::ACCENT_BLUE);

        let w = &mut v.widgets;
        w.noninteractive.bg_fill = steam_palette::BG_PANEL;
        w.noninteractive.weak_bg_fill = steam_palette::BG_PANEL;
        w.noninteractive.bg_stroke = Stroke::new(1.0, steam_palette::BORDER_SUBTLE);
        w.noninteractive.fg_stroke = Stroke::new(1.0, steam_palette::TEXT_SECONDARY);
        w.noninteractive.corner_radius = panel_radius;
        w.noninteractive.expansion = 0.0;

        w.inactive.bg_fill = steam_palette::BG_WELL;
        w.inactive.weak_bg_fill = steam_palette::BG_WELL;
        w.inactive.bg_stroke = Stroke::NONE;
        w.inactive.fg_stroke = Stroke::new(1.0, steam_palette::TEXT_PRIMARY);
        w.inactive.corner_radius = control_radius;
        w.inactive.expansion = 0.0;

        w.hovered.bg_fill = steam_palette::BG_HOVER;
        w.hovered.weak_bg_fill = steam_palette::BG_HOVER;
        w.hovered.bg_stroke = Stroke::new(2.0, steam_palette::FOCUS_WHITE);
        w.hovered.fg_stroke = Stroke::new(1.5, steam_palette::FOCUS_WHITE);
        w.hovered.corner_radius = control_radius;
        w.hovered.expansion = 1.0;

        w.active.bg_fill = steam_palette::FOCUS_WHITE;
        w.active.weak_bg_fill = steam_palette::FOCUS_WHITE;
        w.active.bg_stroke = Stroke::new(2.0, steam_palette::FOCUS_WHITE);
        w.active.fg_stroke = Stroke::new(2.0, steam_palette::FOCUS_INK);
        w.active.corner_radius = control_radius;
        w.active.expansion = 0.0;

        w.open.bg_fill = steam_palette::BG_HOVER;
        w.open.weak_bg_fill = steam_palette::BG_HOVER;
        w.open.bg_stroke = Stroke::new(1.5, steam_palette::ACCENT_BLUE);
        w.open.fg_stroke = Stroke::new(1.5, steam_palette::TEXT_PRIMARY);
        w.open.corner_radius = control_radius;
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

/// High-level Big Picture integration facade combining [`SkinPreferenceStore`]
/// and [`SkinStylePatch`].
#[derive(Clone)]
pub(crate) struct SteamSkinSwitcher {
    store: SkinPreferenceStore,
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
        Self {
            store,
            style_patch: SkinStylePatch::new(),
            change_revision: 0,
        }
    }

    /// Creates a switcher loaded from [`SkinPreferenceStore::load_default()`],
    /// defaulting to [`ActiveSkin::SteamGameMode`] and migrating any legacy
    /// persisted `"aurora_default"` to [`ActiveSkin::SteamGameMode`].
    pub(crate) fn load_default() -> Self {
        Self::new(SkinPreferenceStore::load_default())
    }

    /// Currently active skin.
    pub(crate) const fn active_skin(&self) -> ActiveSkin {
        self.store.active_skin()
    }

    /// Read-only access to the `egui` style patcher.
    #[cfg(test)]
    pub(crate) const fn style_patch(&self) -> &SkinStylePatch {
        &self.style_patch
    }

    /// Monotonic counter incremented whenever the active skin changes.
    pub(crate) const fn change_revision(&self) -> u64 {
        self.change_revision
    }

    /// Applies a live selection request. Production compatibility requests are no-ops.
    pub(crate) fn set_skin(&mut self, skin: ActiveSkin) -> bool {
        let changed = self.store.set_active_skin(skin);
        if changed {
            self.change_revision = self.change_revision.saturating_add(1);
        }
        changed
    }

    /// Sets the active skin and immediately patches `style`.
    #[cfg(test)]
    pub(crate) fn set_skin_and_apply_style(
        &mut self,
        style: &mut egui::Style,
        skin: ActiveSkin,
    ) -> bool {
        let changed = self.set_skin(skin);
        self.style_patch.apply_to_style(style, self.active_skin());
        changed
    }

    /// Sets the active skin and immediately patches `ctx`'s global `egui::Style`.
    #[cfg(test)]
    pub(crate) fn set_skin_and_apply_ctx(
        &mut self,
        ctx: &egui::Context,
        skin: ActiveSkin,
    ) -> bool {
        let changed = self.set_skin(skin);
        self.style_patch.apply_to_ctx(ctx, self.active_skin());
        changed
    }

    /// Ensures `ctx`'s global style matches the switcher's active skin.
    pub(crate) fn sync_ctx(&mut self, ctx: &egui::Context) {
        self.style_patch.apply_to_ctx(ctx, self.active_skin());
    }

    /// Idempotently applies the scoped Game Mode patch.
    pub(crate) fn sync_egui_style(&mut self, ctx: &egui::Context) {
        self.sync_ctx(ctx);
    }

    /// Restores the snapshotted Aurora desktop `egui::Style` when leaving Big Picture,
    /// without altering the persisted active skin preference.
    pub(crate) fn restore_ctx_baseline(&mut self, ctx: &egui::Context) {
        self.style_patch.restore_ctx_baseline(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::steam_skin::{DESKTOP_NAVY_SENTINEL, SpPalette};

    #[test]
    fn descriptions_are_catalogued_in_each_selectable_language() {
        use i18n::Lang::*;
        for (lang, native, steam) in [
            (
                Spanish,
                "Usa el tema y el espaciado propios del modo Big Picture de Aurora.",
                "Cambia al estilo visual del modo de juego de Steam sin reiniciar el cliente.",
            ),
            (
                French,
                "Utilise le thème et l’espacement natifs du mode Big Picture d’Aurora.",
                "Passe au style visuel du mode Jeu de Steam sans redémarrer le client.",
            ),
            (
                Russian,
                "Использует оформление и интервалы режима Big Picture по умолчанию в Aurora.",
                "Переключает на оформление игрового режима Steam без перезапуска клиента.",
            ),
        ] {
            assert_eq!(ActiveSkin::AuroraDefault.description_for_lang(lang), native);
            assert_eq!(ActiveSkin::SteamGameMode.description_for_lang(lang), steam);
        }
    }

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
    fn re8_g1_sole_steam_game_mode_default_legacy_clamp_and_frame0_ctx() {
        // (a) Canonical default is SteamGameMode.
        assert_eq!(ActiveSkin::default(), ActiveSkin::SteamGameMode);
        assert_eq!(SkinPreferenceStore::default().active_skin(), ActiveSkin::SteamGameMode);
        assert_eq!(SteamSkinSwitcher::default().active_skin(), ActiveSkin::SteamGameMode);

        // (b) Loading persisted legacy "aurora_default" JSON or disk file clamps/migrates to SteamGameMode.
        let legacy_json = r#"{"schema_version":1,"active_skin":"aurora_default"}"#;
        let migrated = SkinPreferenceStore::from_json(legacy_json)
            .expect("legacy aurora_default json should parse and migrate");
        assert_eq!(migrated.active_skin(), ActiveSkin::SteamGameMode);

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("skin_preference.json");
        std::fs::write(&path, legacy_json).expect("write legacy preference");
        let loaded = SkinPreferenceStore::load_from_path(&path)
            .expect("load legacy preference from disk");
        assert_eq!(loaded.active_skin(), ActiveSkin::SteamGameMode);

        // (c) Missing temp storage on a fresh egui::Context defaults to SteamGameMode (frame-0 safe).
        let fresh_ctx = egui::Context::default();
        assert!(is_steam_skin_ctx(&fresh_ctx));

        // Explicit AuroraDefault temp entry remains respected for unit-test isolation.
        fresh_ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::AuroraDefault);
        });
        assert!(!is_steam_skin_ctx(&fresh_ctx));

        fresh_ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
        });
        assert!(is_steam_skin_ctx(&fresh_ctx));
    }

    #[test]
    fn re8_g1_production_policy_rejects_explicit_legacy_skin_requests() {
        // Exercise the same production normalizer on stale typed context data.
        let ctx = egui::Context::default();
        assert_eq!(
            requested_context_skin(&ctx).canonical_game_mode(),
            ActiveSkin::SteamGameMode
        );
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique(ACTIVE_SKIN_CTX_KEY), ActiveSkin::AuroraDefault);
        });
        let token = requested_context_skin(&ctx);
        assert_eq!(token, ActiveSkin::AuroraDefault);
        assert_ne!(token, ActiveSkin::SteamGameMode);
        assert_eq!(token.canonical_game_mode(), ActiveSkin::SteamGameMode);

        let mut store = SkinPreferenceStore::default();
        assert!(!store.replace_active_skin(token.canonical_game_mode()));
        let mut stale = SkinPreferenceStore {
            schema_version: SKIN_PREFERENCE_SCHEMA_VERSION,
            active_skin: token,
        };
        assert!(stale.replace_active_skin(token.canonical_game_mode()));
        assert_eq!(stale.active_skin(), ActiveSkin::SteamGameMode);
        assert!(!stale.replace_active_skin(ActiveSkin::SteamGameMode));
        assert!(stale.to_json_pretty().unwrap().contains("steam_game_mode"));
    }

    #[test]
    fn persisted_skin_decodes_before_live_selection_even_without_store_helper() {
        assert_eq!(
            serde_json::from_str::<ActiveSkin>(r#""aurora_default""#).unwrap(),
            ActiveSkin::SteamGameMode
        );
        let store = serde_json::from_str::<SkinPreferenceStore>(
            r#"{"schema_version":1,"active_skin":"aurora_default"}"#,
        )
        .unwrap();
        assert_eq!(store.active_skin(), ActiveSkin::SteamGameMode);
        let saved = store.to_json_pretty().unwrap();
        assert!(saved.contains(r#""steam_game_mode""#));
        assert!(!saved.contains(r#""aurora_default""#));
        assert!(
            serde_json::from_str::<SkinPreferenceStore>(r#"{"active_skin":"unknown"}"#).is_err()
        );
    }

    #[test]
    fn preference_store_serde_round_trip_and_disk_persistence() {
        let original = SkinPreferenceStore::default();
        assert_eq!(original.active_skin(), ActiveSkin::SteamGameMode);
        let pretty = original.to_json_pretty().expect("pretty json serialization");
        let from_pretty =
            SkinPreferenceStore::from_json(&pretty).expect("pretty json deserialization");
        assert_eq!(from_pretty, original);

        // Persisted legacy AuroraDefault payloads migrate to SteamGameMode on load.
        let mut legacy = SkinPreferenceStore::default();
        assert!(legacy.set_active_skin(ActiveSkin::AuroraDefault));
        let legacy_pretty = legacy.to_json_pretty().expect("legacy json serialization");
        let migrated = SkinPreferenceStore::from_json(&legacy_pretty)
            .expect("legacy json deserialization");
        assert_eq!(migrated.active_skin(), ActiveSkin::SteamGameMode);

        let minimal = SkinPreferenceStore::from_json(r#"{}"#)
            .expect("empty json should default to SteamGameMode");
        assert_eq!(minimal.schema_version, SKIN_PREFERENCE_SCHEMA_VERSION);
        assert_eq!(minimal.active_skin(), ActiveSkin::SteamGameMode);

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("skin_pref.json");
        let store = SkinPreferenceStore::default();
        store.save_to_path(&path).expect("save skin preference");
        let loaded = SkinPreferenceStore::load_from_path(&path).expect("load skin preference");
        assert_eq!(loaded, store);
    }

    #[test]
    fn steam_fallback_controls_use_small_radius_without_changing_panel_or_aurora_radius() {
        let baseline = custom_aurora_baseline_style();
        let mut style = baseline.clone();
        let mut patch = SkinStylePatch::new();

        patch.apply_to_style(&mut style, ActiveSkin::SteamGameMode);
        let v = &style.visuals;
        assert_eq!(v.window_corner_radius, CornerRadius::same(4));
        assert_eq!(v.menu_corner_radius, CornerRadius::same(4));
        assert_eq!(v.widgets.noninteractive.corner_radius, CornerRadius::same(4));
        for widget in [&v.widgets.inactive, &v.widgets.hovered, &v.widgets.active, &v.widgets.open] {
            assert_eq!(widget.corner_radius, CornerRadius::same(2));
        }

        patch.apply_to_style(&mut style, ActiveSkin::AuroraDefault);
        assert_style_visuals_and_spacing_eq(&style, &baseline);
    }

    #[test]
    fn style_patch_switches_idempotently_and_restores_exact_baseline() {
        let baseline = custom_aurora_baseline_style();
        let mut style = baseline.clone();
        let mut patch = SkinStylePatch::new();

        patch.apply_to_style(&mut style, ActiveSkin::AuroraDefault);
        assert!(!patch.has_baseline());
        assert_eq!(patch.applied_skin(), ActiveSkin::AuroraDefault);
        assert_style_visuals_and_spacing_eq(&style, &baseline);

        patch.apply_to_style(&mut style, ActiveSkin::SteamGameMode);
        assert!(patch.has_baseline());
        assert_eq!(patch.applied_skin(), ActiveSkin::SteamGameMode);
        assert!(style.visuals.dark_mode);
        assert_eq!(style.visuals.panel_fill, steam_palette::BG_BASE);
        assert_eq!(style.visuals.window_fill, steam_palette::BG_PANEL);
        assert_eq!(style.spacing.item_spacing, vec2(10.0, 10.0));
        assert_eq!(style.spacing.button_padding, vec2(16.0, 10.0));
        assert_eq!(style.spacing.interact_size, vec2(44.0, 44.0));

        // Never regress to desktop Steam navy (#1b2838).
        for fill in [
            style.visuals.panel_fill,
            style.visuals.window_fill,
            style.visuals.extreme_bg_color,
            style.visuals.faint_bg_color,
            style.visuals.code_bg_color,
        ] {
            assert_ne!(fill, DESKTOP_NAVY_SENTINEL);
        }

        let steam_snapshot = style.clone();
        patch.apply_to_style(&mut style, ActiveSkin::SteamGameMode);
        patch.apply_to_style(&mut style, ActiveSkin::SteamGameMode);
        assert_style_visuals_and_spacing_eq(&style, &steam_snapshot);

        patch.apply_to_style(&mut style, ActiveSkin::AuroraDefault);
        assert!(!patch.has_baseline());
        assert_eq!(patch.applied_skin(), ActiveSkin::AuroraDefault);
        assert_style_visuals_and_spacing_eq(&style, &baseline);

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
        assert_eq!(switcher.active_skin(), ActiveSkin::SteamGameMode);
        assert_eq!(switcher.change_revision(), 0);

        // Initial sync captures Aurora desktop baseline and patches Steam Game Mode style.
        switcher.sync_egui_style(&ctx);
        assert_eq!(ctx.global_style().visuals.panel_fill, steam_palette::BG_BASE);
        assert_eq!(ctx.global_style().spacing.interact_size, vec2(44.0, 44.0));

        assert!(!switcher.set_skin_and_apply_ctx(&ctx, ActiveSkin::SteamGameMode));
        assert_eq!(switcher.change_revision(), 0);

        assert!(switcher.set_skin_and_apply_ctx(&ctx, ActiveSkin::AuroraDefault));
        assert_eq!(switcher.change_revision(), 1);
        assert_style_visuals_and_spacing_eq(&ctx.global_style(), &baseline);

        assert!(switcher.set_skin(ActiveSkin::SteamGameMode));
        assert_eq!(switcher.change_revision(), 2);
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
    fn leaving_game_mode_restores_each_desktop_baseline_without_changing_selection() {
        let ctx = egui::Context::default();
        let mut switcher = SteamSkinSwitcher::default();
        let mut desktop = custom_aurora_baseline_style();

        for corner in [12, 18] {
            desktop.visuals.window_corner_radius = CornerRadius::same(corner);
            ctx.global_style_mut(|style| *style = desktop.clone());
            switcher.sync_egui_style(&ctx);
            assert_eq!(ctx.global_style().visuals.panel_fill, steam_palette::BG_BASE);
            switcher.restore_ctx_baseline(&ctx);
            switcher.restore_ctx_baseline(&ctx);
            assert_style_visuals_and_spacing_eq(&ctx.global_style(), &desktop);
            assert_eq!(ctx.global_style().text_styles, desktop.text_styles);
            assert_eq!(switcher.active_skin(), ActiveSkin::SteamGameMode);
            assert_eq!(switcher.change_revision(), 0);
        }
    }

    #[test]
    fn aurora_default_leaves_legacy_theme_tokens_unmodified() {
        let ctx = egui::Context::default();
        let legacy = custom_aurora_baseline_style();
        ctx.global_style_mut(|s| {
            *s = legacy.clone();
        });

        let mut switcher = SteamSkinSwitcher::new(SkinPreferenceStore {
            schema_version: SKIN_PREFERENCE_SCHEMA_VERSION,
            active_skin: ActiveSkin::AuroraDefault,
        });
        assert_eq!(switcher.active_skin(), ActiveSkin::AuroraDefault);
        assert!(switcher.active_skin().is_aurora_default());
        assert!(!switcher.active_skin().is_steam_game_mode());
        assert!(!switcher.style_patch().has_baseline());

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

        // Cross-check canonical sp.css palette parity with steam_skin::SpPalette.
        assert_eq!(steam_palette::BG_EXTREME, SpPalette::GREYNEUTRAL_1);
        assert_eq!(steam_palette::BG_BASE, SpPalette::GREYNEUTRAL_3);
        assert_eq!(steam_palette::BG_SIDEBAR, SpPalette::GREYNEUTRAL_4);
        assert_eq!(steam_palette::BG_WELL, SpPalette::GREYNEUTRAL_5);
        assert_eq!(steam_palette::BG_PANEL, SpPalette::GREYNEUTRAL_6);
        assert_eq!(steam_palette::BG_HOVER, SpPalette::GREYNEUTRAL_7);
        assert_eq!(steam_palette::BORDER_SUBTLE, SpPalette::GREYNEUTRAL_8);
        assert_eq!(steam_palette::ACCENT_BLUE, SpPalette::BLUE_8);
        assert_eq!(steam_palette::ACCENT_LINK, SpPalette::BLUE_10);
        assert_eq!(steam_palette::FOCUS_WHITE, SpPalette::FOCUS_BG);
        assert_eq!(steam_palette::FOCUS_INK, SpPalette::FOCUS_INK);
        assert_eq!(steam_palette::TEXT_PRIMARY, SpPalette::GREYNEUTRAL_12);
        assert_eq!(steam_palette::TEXT_SECONDARY, SpPalette::GREYNEUTRAL_11);
    }

    #[test]
    fn steam_frame_theme_blocks_light_leak_and_preserves_aurora_default_invariance() {
        use super::super::steam_skin::wcag_contrast_ratio;

        let light_base = ui::Theme::daylight();
        let light_snapshot = light_base.clone();

        // AuroraDefault must return an exact clone of the user's theme (pixel-identical).
        let aurora_frame = resolved_frame_theme(&light_base, ActiveSkin::AuroraDefault);
        assert_eq!(aurora_frame, light_snapshot);
        assert!(!aurora_frame.dark);

        // SteamGameMode overrides all palette tokens to dark SpPalette without mutating base.
        let steam_frame = resolved_frame_theme(&light_base, ActiveSkin::SteamGameMode);
        assert_eq!(light_base, light_snapshot, "app.prefs.theme base must never be mutated");
        assert!(steam_frame.dark);
        assert_eq!(steam_frame.bg, SpPalette::GREYNEUTRAL_3);
        assert_eq!(steam_frame.chrome, SpPalette::GREYNEUTRAL_2);
        assert_eq!(steam_frame.surface, SpPalette::GREYNEUTRAL_6);
        assert_eq!(steam_frame.raised, SpPalette::GREYNEUTRAL_5);
        assert_eq!(steam_frame.border, SpPalette::GREYNEUTRAL_8);
        assert_eq!(steam_frame.accent, SpPalette::BLUE_8);
        assert_eq!(steam_frame.radius, 4);
        assert_eq!(steam_frame.font_scale, light_base.font_scale);
        assert_eq!(steam_frame.weight_preset, light_base.weight_preset);
        assert_eq!(steam_frame.widget_style, light_base.widget_style);
        assert_ne!(steam_frame.bg, DESKTOP_NAVY_SENTINEL);
        assert_ne!(steam_frame.surface, DESKTOP_NAVY_SENTINEL);

        // WCAG AA contrast (>= 4.5:1) for text on bg/surface and on_accent on accent.
        assert!(
            wcag_contrast_ratio(steam_frame.text, steam_frame.bg) >= 4.5,
            "primary text on bg must meet WCAG AA"
        );
        assert!(
            wcag_contrast_ratio(steam_frame.text, steam_frame.surface) >= 4.5,
            "primary text on surface must meet WCAG AA"
        );
        assert!(
            wcag_contrast_ratio(steam_frame.text_dim, steam_frame.surface) >= 4.5,
            "secondary text on surface must meet WCAG AA"
        );
        assert!(
            wcag_contrast_ratio(steam_frame.text_faint, steam_frame.surface) >= 4.5,
            "faint text on surface must meet WCAG AA"
        );
        assert!(
            wcag_contrast_ratio(steam_frame.on_accent, steam_frame.accent) >= 4.5,
            "on_accent ink on Steam blue must meet WCAG AA"
        );
    }
}
