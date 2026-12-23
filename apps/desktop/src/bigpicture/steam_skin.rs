//! Canonical SteamOS Game Mode / Big Picture CSS design tokens extracted from
//! real `steamui/css/sp.css` and `steamui/css/virtualkeyboard.css`.
//!
//! This module is the single source of truth for [`SpPalette`] and [`SpOskPalette`].
//! SteamOS Game Mode uses a calibrated cool-neutral grey ramp (`#060a0e` through
//! `#b8bcbf`) rather than the desktop Steam client's navy `#1b2838` palette,
//! paired with crisp `#ffffff` focus surfaces (`#0e141b` ink).

use egui::Color32;

/// Verified neutral-grey ramp, focus tokens, and accent colors from `sp.css`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpPalette;

impl SpPalette {
    // -------------------------------------------------------------------------
    // Neutral-grey ramp: --color-greyneutral-1..12
    // -------------------------------------------------------------------------

    /// `--color-greyneutral-1`: `#060a0e` (deepest inset / backdrop floor).
    pub const GREYNEUTRAL_1: Color32 = Color32::from_rgb(0x06, 0x0a, 0x0e);
    /// `--color-greyneutral-2`: `#0e141b` (darkest chrome / ink on white focus).
    pub const GREYNEUTRAL_2: Color32 = Color32::from_rgb(0x0e, 0x14, 0x1b);
    /// `--color-greyneutral-3`: `#141a21` (primary Game Mode canvas).
    pub const GREYNEUTRAL_3: Color32 = Color32::from_rgb(0x14, 0x1a, 0x21);
    /// `--color-greyneutral-4`: `#171d25` (subtle alternating row / recess).
    pub const GREYNEUTRAL_4: Color32 = Color32::from_rgb(0x17, 0x1d, 0x25);
    /// `--color-greyneutral-5`: `#1d1f23` (weak widget fill).
    pub const GREYNEUTRAL_5: Color32 = Color32::from_rgb(0x1d, 0x1f, 0x23);
    /// `--color-greyneutral-6`: `#23262e` (elevated surface / drawer / OSK shell).
    pub const GREYNEUTRAL_6: Color32 = Color32::from_rgb(0x23, 0x26, 0x2e);
    /// `--color-greyneutral-7`: `#2d323d` (hovered / raised control surface).
    pub const GREYNEUTRAL_7: Color32 = Color32::from_rgb(0x2d, 0x32, 0x3d);
    /// `--color-greyneutral-8`: `#3d4450` (hairline border & gradient divider peak).
    pub const GREYNEUTRAL_8: Color32 = Color32::from_rgb(0x3d, 0x44, 0x50);
    /// `--color-greyneutral-9`: `#48505e` (emphasized border / secondary track).
    pub const GREYNEUTRAL_9: Color32 = Color32::from_rgb(0x48, 0x50, 0x5e);
    /// `--color-greyneutral-10`: `#67707b` (muted icon / disabled label).
    pub const GREYNEUTRAL_10: Color32 = Color32::from_rgb(0x67, 0x70, 0x7b);
    /// `--color-greyneutral-11`: `#8b929a` (secondary text).
    pub const GREYNEUTRAL_11: Color32 = Color32::from_rgb(0x8b, 0x92, 0x9a);
    /// `--color-greyneutral-12`: `#b8bcbf` (primary body text on dark surfaces).
    pub const GREYNEUTRAL_12: Color32 = Color32::from_rgb(0xb8, 0xbc, 0xbf);

    // -------------------------------------------------------------------------
    // High-emphasis / Focus
    // -------------------------------------------------------------------------

    /// High-emphasis text and focused control fill (`#ffffff`).
    pub const FOCUS_BG: Color32 = Color32::from_rgb(0xff, 0xff, 0xff);
    /// High-emphasis white ink (`#ffffff`).
    pub const HIGH_EMPHASIS: Color32 = Color32::from_rgb(0xff, 0xff, 0xff);
    /// Ink color rendered on top of `#ffffff` focus surfaces (`#0e141b`).
    pub const FOCUS_INK: Color32 = Self::GREYNEUTRAL_2;

    // -------------------------------------------------------------------------
    // Accents & semantic status colors
    // -------------------------------------------------------------------------

    /// Primary Steam accent blue (`--color-blue-8`: `#1a9fff`).
    pub const BLUE_8: Color32 = Color32::from_rgb(0x1a, 0x9f, 0xff);
    /// Hover/link Steam accent blue (`--color-blue-9`: `#3b9eff`).
    pub const BLUE_9: Color32 = Color32::from_rgb(0x3b, 0x9e, 0xff);
    /// Highlight Steam accent blue (`--color-blue-10`: `#56abff`).
    pub const BLUE_10: Color32 = Color32::from_rgb(0x56, 0xab, 0xff);

    /// Play button & active status green (`#59bf40`).
    pub const PLAY_GREEN: Color32 = Color32::from_rgb(0x59, 0xbf, 0x40);
    /// Store price / purchase green (`#5c7e10`).
    pub const STORE_GREEN: Color32 = Color32::from_rgb(0x5c, 0x7e, 0x10);

    /// Friend online indicator (`#57cbde`).
    pub const FRIEND_ONLINE: Color32 = Color32::from_rgb(0x57, 0xcb, 0xde);
    /// Friend in-game indicator (`#90ba3c`).
    pub const FRIEND_IN_GAME: Color32 = Color32::from_rgb(0x90, 0xba, 0x3c);
    /// Friend offline indicator (`#898989`).
    pub const FRIEND_OFFLINE: Color32 = Color32::from_rgb(0x89, 0x89, 0x89);

    /// Warning / caution amber (`#ffc53d`).
    pub const AMBER: Color32 = Color32::from_rgb(0xff, 0xc5, 0x3d);
    /// Secondary bright amber / yellow (`#ffca16`).
    pub const AMBER_BRIGHT: Color32 = Color32::from_rgb(0xff, 0xca, 0x16);

    /// Destructive / danger red (`#d94126`).
    pub const DANGER: Color32 = Color32::from_rgb(0xd9, 0x41, 0x26);

    // -------------------------------------------------------------------------
    // Stage 3 sp.css glass, footer, slider, settings focus & overlay tokens
    // -------------------------------------------------------------------------

    /// Radial glass viewport backdrop center stop (`rgb(44, 50, 61)`).
    pub const GLASS_RADIAL_CENTER: Color32 = Color32::from_rgb(44, 50, 61);
    /// Radial glass viewport backdrop outer edge stop (`rgb(21, 22, 22)`).
    pub const GLASS_RADIAL_EDGE: Color32 = Color32::from_rgb(21, 22, 22);

    /// Translucent `.BasicFooter` fill (`rgba(0, 0, 0, 0.55)`).
    #[cfg(test)]
    pub const FOOTER_TRANSLUCENT_BG: Color32 = Color32::from_rgba_unmultiplied_const(0, 0, 0, 140);
    /// Opaque `.QuickAccessFooter` / high-contrast footer fill (`#000000`).
    pub const FOOTER_QAM_BG: Color32 = Color32::BLACK;

    /// `.SliderTrack` unfilled bar color (`rgba(255, 255, 255, 0.15)`).
    pub const SLIDER_TRACK_UNFILLED: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 38);
    /// `.SliderTrack` focused vertical-line handle (`#99d4ff`).
    #[cfg(test)]
    pub const SLIDER_HANDLE_FOCUSED: Color32 = Color32::from_rgb(0x99, 0xd4, 0xff);

    /// `ItemFocusAnim-darkGreySettings` focused row end color (`#383a41`).
    pub const SETTINGS_FOCUS_END: Color32 = Color32::from_rgb(0x38, 0x3a, 0x41);

    // -------------------------------------------------------------------------
    // Canonical virtualkeyboard.css OSK tokens
    // -------------------------------------------------------------------------

    /// OSK outer shell background (`--background-color`: `#23262e`).
    pub const OSK_SHELL_BG: Color32 = Color32::from_rgb(0x23, 0x26, 0x2e);
    /// OSK standard alphanumeric key & spacebar background (`--key-background-color`: `#0e141b`).
    pub const OSK_KEY_BG: Color32 = Color32::from_rgb(0x0e, 0x14, 0x1b);
    /// OSK modifier / action key background (`--key-shift/caps/enter-background-color`: `#000000`).
    pub const OSK_MODIFIER_BG: Color32 = Color32::BLACK;
    /// OSK one-shot shift/modifier toggle background (`rgba(10, 70, 73, 0.439)`).
    pub const OSK_ONESHOT_BG: Color32 = Color32::from_rgba_unmultiplied_const(10, 70, 73, 112);

    // -------------------------------------------------------------------------
    // M1 empirical sp.css chrome, toggle, slider & telemetry tokens
    // -------------------------------------------------------------------------

    /// Verbatim `sp.css` `mod 30557` / `mod 11555` translucent top/bottom bar fill (`rgba(0, 0, 0, 0.5)`).
    pub const BAR_TRANSLUCENT_BG: Color32 = Color32::from_rgba_unmultiplied_const(0, 0, 0, 128);
    /// Verbatim `.BasicFooter` top 1px gradient peak (`rgba(255, 255, 255, 0.05)`).
    pub const FOOTER_TOP_HAIRLINE: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 13);
    /// Verbatim `hsla(0, 0%, 100%, 0.15)` translucent surface (toggle OFF track, slider focus halo).
    pub const SURFACE_TRANSLUCENT_15: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 38);
    /// Dark slate unfilled slider track when rendered over a `#ffffff` focused legacy row (`rgba(14, 20, 27, 0.28)`).
    pub const SLIDER_UNFILLED_ON_LIGHT: Color32 = Color32::from_rgba_unmultiplied_const(14, 20, 27, 72);
    /// Soft handle drop shadow (`0 0 5px rgba(0, 0, 0, 0.35)` on `ToggleSwitch` & `SliderHandle`).
    pub const SHADOW_SUBTLE: Color32 = Color32::from_rgba_unmultiplied_const(0, 0, 0, 90);
    /// Soft white label / idle icon ink (`#dcdedf`, `mod 2053 .FieldLabel`).
    pub const FIELD_LABEL: Color32 = Color32::from_rgb(0xdc, 0xde, 0xdf);
    /// Low battery warning yellow (`#ffc82c`, `mod 34544 .LowBattery`).
    pub const BATTERY_LOW_YELLOW: Color32 = Color32::from_rgb(0xff, 0xc8, 0x2c);
    /// Critical battery / destructive / recording indicator red (`#de3618`, `mod 34544 .ReallyLow` / `mod 6276`).
    pub const DESTRUCTIVE_RED: Color32 = Color32::from_rgb(0xde, 0x36, 0x18);

    // -------------------------------------------------------------------------
    // M2 empirical sp.css Home & Left Main Menu tokens (`mod 20566` / `18831` / `64617`)
    // -------------------------------------------------------------------------

    /// Verbatim `sp.css` `ItemFocusAnim-translucent-white-20` (`rgba(255, 255, 255, 0.20)`).
    /// Live caller: `steam_ui::main_menu` focused row highlight.
    pub const SURFACE_TRANSLUCENT_20: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 51);
    /// Verbatim `mod 20566` `.CarouselGameLabelWrapper` secondary text (`hsla(0, 0%, 100%, 0.5)`).
    /// Live callers: `steam_ui::home` below-card status metadata & `steam_ui::primitives::sp_tab_bar`.
    pub const LABEL_SUBTEXT: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 128);
    /// Verbatim `mod 20566` `.FeaturedSeparator` vertical light-pillar peak (`rgba(187, 187, 187, 0.933)`).
    /// Live caller: `steam_ui::home` separator between card `0` (`460:215`) and card `1` (`2:3`).
    pub const FEATURED_SEPARATOR: Color32 = Color32::from_rgba_unmultiplied_const(187, 187, 187, 238);
    /// Verbatim `mod 20566` `GoToLibrary` tile diagonal gradient start (`rgba(51, 51, 51, 0.67)`).
    /// Live caller: `steam_ui::home` tail `GoToLibrary` tile.
    pub const GO_TO_LIBRARY_START: Color32 = Color32::from_rgba_unmultiplied_const(51, 51, 51, 171);
    /// Verbatim `mod 20566` `GoToLibrary` tile diagonal gradient end (`rgba(85, 85, 85, 0.67)`).
    /// Live caller: `steam_ui::home` tail `GoToLibrary` tile.
    pub const GO_TO_LIBRARY_END: Color32 = Color32::from_rgba_unmultiplied_const(85, 85, 85, 171);

    // -------------------------------------------------------------------------
    // M3 empirical sp.css Library, Game Detail & Properties tokens
    // -------------------------------------------------------------------------

    /// Verbatim `mod 44658 .PlayButton` installed Play gradient start (`#70d61d`).
    /// Live caller: `steam_ui::primitives::sp_button` (`SpButtonKind::PlayGreen`).
    pub const PLAY_GRADIENT_START: Color32 = Color32::from_rgb(0x70, 0xd6, 0x1d);
    /// Verbatim `mod 44658 .PlayButton` installed Play gradient end (`#01a75b`).
    /// Live caller: `steam_ui::primitives::sp_button` (`SpButtonKind::PlayGreen`).
    pub const PLAY_GRADIENT_END: Color32 = Color32::from_rgb(0x01, 0xa7, 0x5b);
    /// Verbatim `mod 44658 .InstallButton` Install/Update gradient start (`#47bfff`).
    /// Live caller: `steam_ui::primitives::sp_button` (`SpButtonKind::InstallBlue`).
    pub const INSTALL_GRADIENT_START: Color32 = Color32::from_rgb(0x47, 0xbf, 0xff);
    /// Verbatim `mod 44658 .InstallButton` Install/Update gradient end (`#1a44c2`).
    /// Live caller: `steam_ui::primitives::sp_button` (`SpButtonKind::InstallBlue`).
    pub const INSTALL_GRADIENT_END: Color32 = Color32::from_rgb(0x1a, 0x44, 0xc2);
    /// Verbatim `mod 96821 .BasicUI .MenuButton` idle icon-square fill (`rgba(172, 178, 201, 0.141)`).
    /// Live caller: `steam_ui::primitives::sp_button` (`SpButtonKind::IconSquare`).
    pub const ICON_BTN_BG: Color32 = Color32::from_rgba_unmultiplied_const(172, 178, 201, 36);
    /// Verbatim `mod 2053 .Field.Classic` bottom separator hairline (`hsla(0, 0%, 100%, 0.10)`).
    /// Live callers: `steam_ui::primitives::{sp_row_action, sp_row_toggle, sp_row_info}`.
    pub const FIELD_SEPARATOR: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 26);
    /// Verbatim `mod 91371 .PagedSettingsDialog_PageListColumn` left-rail background (`#2b2d33`).
    /// Live caller: `steam_ui::game_menus::draw_properties`.
    pub const PROPERTIES_NAV_BG: Color32 = Color32::from_rgb(0x2b, 0x2d, 0x33);
    /// Verbatim `mod 91371 .PagedSettingDialog_ContentColumn` right-pane background (`#1a1c21`).
    /// Live caller: `steam_ui::game_menus::draw_properties`.
    pub const PROPERTIES_CONTENT_BG: Color32 = Color32::from_rgb(0x1a, 0x1c, 0x21);
    /// Verbatim `mod 6276` modal/context scrim (`rgba(0, 0, 0, 0.40)`).
    /// Live caller: `steam_ui::primitives::sp_modal_shell`.
    pub const MODAL_SCRIM_40: Color32 = Color32::from_rgba_unmultiplied_const(0, 0, 0, 102);
    /// Verbatim `mod 19390 .AppGridFilterHeader` hairline rule (`rgba(139, 146, 154, 0.40)`).
    /// Live caller: `steam_ui::library::draw`.
    pub const FILTER_LINE: Color32 = Color32::from_rgba_unmultiplied_const(139, 146, 154, 102);
    /// Verbatim `mod 91371 .PagedSettingsDialog_PageListItem.Active` gradient start (`rgba(26, 159, 255, 0.22)`).
    /// Live caller: `steam_ui::game_menus::draw_properties`.
    pub const ACTIVE_TAB_BLUE_22: Color32 = Color32::from_rgba_unmultiplied_const(26, 159, 255, 56);
    /// Verbatim `mod 91371 .PagedSettingsDialog_PageListItem:focus` gradient start (`rgba(26, 159, 255, 0.40)`).
    /// Live caller: `steam_ui::game_menus::draw_properties`.
    pub const ACTIVE_TAB_BLUE_40: Color32 = Color32::from_rgba_unmultiplied_const(26, 159, 255, 102);
}

/// Empirical SteamOS Game Mode logical pixel metrics (`1280px` logical width baseline = 1.0x).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct SpMetrics;

impl SpMetrics {
    /// `--gamepad-header-height: 40px` (`mod 30557`).
    pub const HEADER_HEIGHT: f32 = 40.0;
    /// `.BasicFooter { height: 40px }` (`mod 11555`).
    pub const FOOTER_HEIGHT: f32 = 40.0;
    /// `.FooterGlyphSize { height: 25px }` (`mod 35552`).
    pub const FOOTER_GLYPH_HEIGHT: f32 = 25.0;
    /// `.CurrentUserAvatar { width: 32px; height: 32px }` square avatar (`mod 30557`).
    pub const AVATAR_SIZE: f32 = 32.0;
    /// Header utility icon height (`18px`: search, bell, wifi — `mod 30557` / `mod 61651`).
    pub const HEADER_ICON_SIZE: f32 = 18.0;
    /// Header battery SVG height (`22px`, `mod 30557 .BatteryIcon`).
    pub const HEADER_BATTERY_HEIGHT: f32 = 22.0;
    /// Horizontal viewport safe gutter (`2.8vw`, `sp.css`).
    pub const PAGE_GUTTER_VW: f32 = 0.028;
    /// Standard sharp SteamOS control radius (`2px`: buttons, avatar, inputs, tabs).
    pub const RADIUS_SM: f32 = 2.0;
    /// Footer prompt / menu group end-cap radius (`6px`, `mod 35552 .ActionButtonLegend`).
    pub const RADIUS_MD: f32 = 6.0;
    /// Valve compact toggle width (`38px`, `mod 2053 .Toggle`).
    pub const TOGGLE_WIDTH: f32 = 38.0;
    /// Valve compact toggle height (`22px`, `mod 2053 .Toggle`).
    pub const TOGGLE_HEIGHT: f32 = 22.0;
    /// Valve toggle circular switch diameter (`22px`, `mod 2053 .ToggleSwitch`).
    pub const TOGGLE_THUMB_DIAMETER: f32 = 22.0;
    /// Valve toggle horizontal thumb travel (`16px` = `38 - 22`, `mod 2053`).
    pub const TOGGLE_TRAVEL_PX: f32 = 16.0;
    /// Valve slim slider track height (`6px`, `mod 52733 .SliderTrack`).
    pub const SLIDER_TRACK_HEIGHT: f32 = 6.0;
    /// Valve slim slider track corner radius (`3px`, `mod 52733 .SliderTrack`).
    pub const SLIDER_TRACK_RADIUS: f32 = 3.0;
    /// Valve circular slider handle diameter (`24px`, `mod 52733 .SliderHandle`).
    pub const SLIDER_HANDLE_DIAMETER: f32 = 24.0;
    /// Focused slider outer halo ring thickness (`3px`, `mod 52733`).
    pub const SLIDER_FOCUS_HALO_PX: f32 = 3.0;
    /// `.FocusRing` outline offset (`2px`, `mod 18402`).
    pub const FOCUS_RING_OFFSET: f32 = 2.0;
    /// Official SteamOS Home featured first capsule aspect ratio (`460:215` ≈ `2.1395:1`, `sp.js @ 10435123`).
    pub const HOME_FEATURED_ASPECT: f32 = 460.0 / 215.0;
    /// Official SteamOS vertical capsule aspect ratio (`2:3` = `600x900`, `mod 39287`).
    pub const CAPSULE_PORTRAIT_ASPECT: f32 = 2.0 / 3.0;
    /// Default Home portrait capsule width at `1280px` logical width (`172px`, `mod 39287`).
    pub const HOME_PORTRAIT_WIDTH: f32 = 172.0;
    /// Horizontal gap between Recent Games carousel capsules (`12px`, `mod 20566 ItemMarginRight`).
    pub const CAROUSEL_CARD_GAP: f32 = 12.0;
    /// Reserved height beneath carousel for focused `.CarouselGameLabelWrapper` (`52px`, `mod 20566`).
    pub const CAROUSEL_LABEL_HEIGHT: f32 = 52.0;
    /// Page content max width (`--gamepad-page-content-max-width: 1100px`, `sp.css`).
    pub const CONTENT_MAX_WIDTH: f32 = 1100.0;
    /// Left Steam Main Menu drawer width (`240px`, `mod 18831 .Menu`).
    pub const MAIN_MENU_WIDTH: f32 = 240.0;
    /// Left Steam Main Menu item height (`--menu-item-height: 48px`, `mod 64617`).
    pub const MAIN_MENU_ITEM_HEIGHT: f32 = 48.0;
    /// Left Steam Main Menu icon size (`--menu-icon-size: 20px`, `mod 64617`).
    pub const MAIN_MENU_ICON_SIZE: f32 = 20.0;
    /// Library `.TabHeaderRowWrapper` height (`58px`, `mod 62645`).
    pub const LIBRARY_TAB_BAR_HEIGHT: f32 = 58.0;
    /// Slide-over right Library Filter & Sort Drawer width (`348px`, matching QAM drawer geometry).
    pub const LIBRARY_DRAWER_WIDTH: f32 = 348.0;
    /// Game Detail `.BasicUI .Header` max Hero height (`406px`, `mod 20297`).
    pub const DETAIL_HERO_HEIGHT: f32 = 406.0;
    /// Game Detail `.TopGradient` top safe gradient height (`75px`, `mod 4527`).
    pub const DETAIL_TOP_GRADIENT_HEIGHT: f32 = 75.0;
    /// Game Detail `.BasicUI .PlayButtonContainer` min width (`218px`, `mod 44658`).
    pub const DETAIL_PLAY_MIN_WIDTH: f32 = 218.0;
    /// Game Detail `.BasicUI .PlayButtonContainer` height (`48px`, `mod 44658`).
    pub const DETAIL_PLAY_HEIGHT: f32 = 48.0;
    /// Game Detail `.BasicUI .MenuButton` / icon square size (`48×48px`, `mod 96821`).
    pub const DETAIL_ICON_BTN_SIZE: f32 = 48.0;
    /// `BasicContextMenuModal` minimum width (`280px`, `mod 6276`).
    pub const CONTEXT_MENU_MIN_WIDTH: f32 = 280.0;
    /// `PagedSettingsDialog` left navigation column width (`240px`, `mod 91371`).
    pub const PROPERTIES_NAV_WIDTH: f32 = 240.0;
    /// Standard `Field.Classic` flat row height (`48px`, floored at `MIN_HIT_TARGET_PX = 44px`).
    pub const FIELD_ROW_HEIGHT: f32 = 48.0;
    /// M4 official 348px right sidebar: 48px left icon rail and 300px content.
    pub const QAM_TOTAL_WIDTH: f32 = 348.0;
    pub const QAM_RAIL_WIDTH: f32 = 48.0;
    /// Native QAM header region above the divider (approximately 122px at 1.90x).
    pub const QAM_HEADER_HEIGHT: f32 = 64.0;
    pub const QAM_RAIL_TAB_HEIGHT: f32 = 64.0;
}

/// Empirical SteamOS Game Mode typography scale (logical `px` at 1.0x).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct SpTypography;

impl SpTypography {
    /// Top bar clock & battery percentage (`16px` medium tabular-nums, `mod 30557`).
    pub const HEADER_STATUS: f32 = 16.0;
    /// Top bar search placeholder / page title (`15px`, `mod 61651`).
    pub const HEADER_SEARCH: f32 = 15.0;
    /// Bottom `.ActionButtonLabel` (`12px` bold uppercase, `0.5px` tracking, `mod 35552`).
    pub const FOOTER_LABEL: f32 = 12.0;
    /// Compact status badge / download % (`10px` bold, `mod 52733`).
    pub const BADGE_TINY: f32 = 10.0;
    /// Left Steam Main Menu item label & Home focused carousel title (`18px`, `mod 64617 .ItemLabel`).
    pub const MENU_ITEM: f32 = 18.0;
    /// Activity / card date & secondary metadata (`14px`, `mod 17076`).
    pub const ACTIVITY_META: f32 = 14.0;
    /// Tab bar label (`12px` bold uppercase, `0.5px` tracking, `mod 62645 .Tab`).
    pub const TAB_LABEL: f32 = 12.0;
    /// `PagedSettingsDialog_Title` / modal header (`22px` bold, `mod 91371`).
    pub const PAGE_TITLE: f32 = 22.0;
    /// Game Detail Play/Install primary button text (`20px` uppercase, `1px` tracking, `mod 44658`).
    pub const PLAY_BUTTON: f32 = 20.0;
    /// `FieldLabel` / `PageListItem` standard row text (`16px`, `mod 2053` / `mod 91371`).
    pub const FIELD_LABEL: f32 = 16.0;
    /// `FieldDescription` / uppercase section header / metadata label (`12px`, `mod 2053`).
    pub const FIELD_DESC: f32 = 12.0;
}

/// Empirical SteamOS Game Mode motion durations (seconds; collapse to `0.0` under `reduced_motion`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct SpMotion;

impl SpMotion {
    /// Top header search bar expand animation (`160ms`, `mod 61651`).
    pub const SEARCH_EXPAND_SECS: f32 = 0.16;
    /// Toggle switch travel transition (`200ms`, `mod 2053 .ToggleSwitch`).
    pub const TOGGLE_SECS: f32 = 0.20;
    /// Left Steam Main Menu slide open/close duration (`300ms`, `mod 18831 mainMenuCloseDurationMS`).
    pub const MAIN_MENU_SLIDE_SECS: f32 = 0.30;
    /// Left Steam Main Menu item focus `1.1x` scale transition (`320ms`, `mod 64617`).
    pub const ITEM_SCALE_SECS: f32 = 0.32;
    /// Home carousel `.CarouselCapsuleBackgroundGlow` fade duration (`400ms`, `mod 20566`).
    pub const CAROUSEL_GLOW_SECS: f32 = 0.40;
    /// Home carousel `.CarouselGameLabelWrapper` focus reveal delay/fade (`140ms`, `mod 20566`).
    pub const CAROUSEL_LABEL_DELAY_SECS: f32 = 0.14;
}

/// Verified on-screen keyboard colors from `virtualkeyboard.css`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpOskPalette;

impl SpOskPalette {
    /// OSK outer shell background (`#23262e`).
    pub const SHELL: Color32 = SpPalette::OSK_SHELL_BG;
    /// Standard alphanumeric key cap (`#0e141b`).
    pub const NORMAL_KEY: Color32 = SpPalette::OSK_KEY_BG;
    /// Modifier / action key cap (`#000000`).
    pub const MODIFIER_KEY: Color32 = SpPalette::OSK_MODIFIER_BG;
    /// One-shot shift/modifier key cap (`rgba(10, 70, 73, 0.439)`).
    pub const ONESHOT_KEY: Color32 = SpPalette::OSK_ONESHOT_BG;
    /// Default one-shot Shift ink (--key-toggleoneshot-color).
    pub const ONESHOT_KEY_INK: Color32 = SpPalette::BLUE_8;
    /// Default secondary shift-symbol ink on ordinary key caps.
    pub const SHIFT_LABEL_INK: Color32 = Color32::WHITE;
    /// Default secondary shift-symbol ink on focused key caps.
    pub const FOCUSED_SHIFT_LABEL_INK: Color32 = Color32::BLACK;
    /// Focused key cap background (`#ffffff`).
    pub const FOCUSED_KEY: Color32 = SpPalette::FOCUS_BG;
    /// Ink color on focused key cap (`#0e141b`).
    pub const FOCUSED_KEY_INK: Color32 = SpPalette::FOCUS_INK;
    /// Default touch-down fill (--key-touched-background-color).
    pub const TOUCHED_KEY: Color32 = Color32::WHITE;
    /// Default touch-down ink (--key-touched-color).
    pub const TOUCHED_KEY_INK: Color32 = Color32::BLACK;
    /// High-contrast dark ink on bright accent surfaces (`#0e141b`, `>= 6.8:1` WCAG AA on `#1a9fff`).
    pub const DARK_TEXT: Color32 = SpPalette::FOCUS_INK;
    /// Active toggle key cap (Shift / Caps / Sym active, `#1a9fff`).
    pub const ACTIVE_TOGGLE: Color32 = SpPalette::BLUE_8;
    /// Standard key glyph ink (`#ffffff`).
    pub const KEY_INK: Color32 = SpPalette::HIGH_EMPHASIS;
}

/// Desktop Steam navy (`#1b2838`), kept strictly as a test sentinel so tests
/// can assert Game Mode visuals never regress to desktop blue.
#[cfg(test)]
pub(crate) const DESKTOP_NAVY_SENTINEL: Color32 = Color32::from_rgb(0x1b, 0x28, 0x38);

/// WCAG 2.1 relative luminance for an opaque sRGB `Color32`.
#[cfg(test)]
pub(crate) fn relative_luminance(color: Color32) -> f64 {
    fn channel(c: u8) -> f64 {
        let s = f64::from(c) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
}

/// WCAG 2.1 contrast ratio between two opaque colors (always in `[1.0, 21.0]`).
#[cfg(test)]
pub(crate) fn wcag_contrast_ratio(a: Color32, b: Color32) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_hex(c: Color32) -> u32 {
        (u32::from(c.r()) << 16) | (u32::from(c.g()) << 8) | u32::from(c.b())
    }

    #[test]
    fn greyneutral_ramp_matches_verified_sp_css_hex_values() {
        let ramp: [Color32; 12] = [
            SpPalette::GREYNEUTRAL_1,
            SpPalette::GREYNEUTRAL_2,
            SpPalette::GREYNEUTRAL_3,
            SpPalette::GREYNEUTRAL_4,
            SpPalette::GREYNEUTRAL_5,
            SpPalette::GREYNEUTRAL_6,
            SpPalette::GREYNEUTRAL_7,
            SpPalette::GREYNEUTRAL_8,
            SpPalette::GREYNEUTRAL_9,
            SpPalette::GREYNEUTRAL_10,
            SpPalette::GREYNEUTRAL_11,
            SpPalette::GREYNEUTRAL_12,
        ];
        let expected: [u32; 12] = [
            0x060a0e, 0x0e141b, 0x141a21, 0x171d25, 0x1d1f23, 0x23262e,
            0x2d323d, 0x3d4450, 0x48505e, 0x67707b, 0x8b929a, 0xb8bcbf,
        ];

        for (idx, (&color, &hex)) in ramp.iter().zip(expected.iter()).enumerate() {
            let stop = idx + 1;
            assert_eq!(to_hex(color), hex, "mismatch at --color-greyneutral-{stop}");
            assert_eq!(color.a(), 255, "greyneutral-{stop} must be opaque");
            assert_ne!(color, DESKTOP_NAVY_SENTINEL, "greyneutral-{stop} must not be desktop navy");
        }

        for pair in ramp.windows(2) {
            assert!(
                relative_luminance(pair[0]) < relative_luminance(pair[1]),
                "greyneutral ramp must be strictly monotonic in luminance"
            );
        }
    }

    #[test]
    fn accent_and_osk_tokens_match_verified_css_hex_values() {
        assert_eq!(to_hex(SpPalette::FOCUS_BG), 0xffffff);
        assert_eq!(to_hex(SpPalette::FOCUS_INK), 0x0e141b);
        assert_eq!(to_hex(SpPalette::BLUE_8), 0x1a9fff);
        assert_eq!(to_hex(SpPalette::BLUE_9), 0x3b9eff);
        assert_eq!(to_hex(SpPalette::BLUE_10), 0x56abff);
        assert_eq!(to_hex(SpPalette::PLAY_GREEN), 0x59bf40);
        assert_eq!(to_hex(SpPalette::STORE_GREEN), 0x5c7e10);
        assert_eq!(to_hex(SpPalette::FRIEND_ONLINE), 0x57cbde);
        assert_eq!(to_hex(SpPalette::FRIEND_IN_GAME), 0x90ba3c);
        assert_eq!(to_hex(SpPalette::FRIEND_OFFLINE), 0x898989);
        assert_eq!(to_hex(SpPalette::AMBER), 0xffc53d);
        assert_eq!(to_hex(SpPalette::AMBER_BRIGHT), 0xffca16);
        assert_eq!(to_hex(SpPalette::DANGER), 0xd94126);

        assert_eq!(to_hex(SpOskPalette::SHELL), 0x23262e);
        assert_eq!(to_hex(SpOskPalette::NORMAL_KEY), 0x0e141b);
        assert_eq!(to_hex(SpOskPalette::MODIFIER_KEY), 0x000000);
        assert_eq!(SpOskPalette::ONESHOT_KEY, SpPalette::OSK_ONESHOT_BG);
        assert_eq!(to_hex(SpOskPalette::FOCUSED_KEY), 0xffffff);
        assert_eq!(to_hex(SpOskPalette::FOCUSED_KEY_INK), 0x0e141b);
        assert_eq!(to_hex(SpOskPalette::DARK_TEXT), 0x0e141b);
        assert_eq!(to_hex(SpOskPalette::ACTIVE_TOGGLE), 0x1a9fff);
        assert_eq!(to_hex(SpOskPalette::KEY_INK), 0xffffff);
        assert!(
            wcag_contrast_ratio(SpOskPalette::DARK_TEXT, SpOskPalette::ACTIVE_TOGGLE) >= 6.5,
            "SpOskPalette::DARK_TEXT on ACTIVE_TOGGLE must meet >= 6.5:1 WCAG AA"
        );
    }

    #[test]
    fn contract_b1_sp_css_and_virtualkeyboard_tokens_exact() {
        assert_eq!(SpPalette::GLASS_RADIAL_CENTER, Color32::from_rgb(44, 50, 61));
        assert_eq!(SpPalette::GLASS_RADIAL_EDGE, Color32::from_rgb(21, 22, 22));
        assert_eq!(
            SpPalette::FOOTER_TRANSLUCENT_BG,
            Color32::from_rgba_unmultiplied(0, 0, 0, 140)
        );
        assert_eq!(SpPalette::FOOTER_QAM_BG, Color32::BLACK);
        assert_eq!(
            SpPalette::SLIDER_TRACK_UNFILLED,
            Color32::from_rgba_unmultiplied(255, 255, 255, 38)
        );
        assert_eq!(SpPalette::SLIDER_HANDLE_FOCUSED, Color32::from_rgb(0x99, 0xd4, 0xff));
        assert_eq!(SpPalette::SETTINGS_FOCUS_END, Color32::from_rgb(0x38, 0x3a, 0x41));
        assert_eq!(SpPalette::OSK_SHELL_BG, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(SpPalette::OSK_KEY_BG, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(SpPalette::OSK_MODIFIER_BG, Color32::BLACK);
        assert_eq!(
            SpPalette::OSK_ONESHOT_BG,
            Color32::from_rgba_unmultiplied(10, 70, 73, 112)
        );

        assert_eq!(SpPalette::OSK_SHELL_BG, SpPalette::GREYNEUTRAL_6);
        assert_eq!(SpPalette::OSK_KEY_BG, SpPalette::GREYNEUTRAL_2);
        assert_eq!(SpPalette::OSK_SHELL_BG, SpOskPalette::SHELL);
        assert_eq!(SpPalette::OSK_KEY_BG, SpOskPalette::NORMAL_KEY);
        assert_eq!(SpPalette::OSK_MODIFIER_BG, SpOskPalette::MODIFIER_KEY);
    }

    #[test]
    fn wcag_2_1_contrast_ratios_match_expected_thresholds() {
        let focus_ratio = wcag_contrast_ratio(SpPalette::FOCUS_INK, SpPalette::FOCUS_BG);
        assert!(focus_ratio >= 15.0, "expected #0e141b on #ffffff >= 15:1, got {focus_ratio:.2}:1");

        let body_ratio = wcag_contrast_ratio(SpPalette::GREYNEUTRAL_12, SpPalette::GREYNEUTRAL_3);
        assert!(body_ratio >= 7.0, "expected #b8bcbf on #141a21 >= 7:1, got {body_ratio:.2}:1");

        let white_on_blue = wcag_contrast_ratio(SpPalette::HIGH_EMPHASIS, SpPalette::BLUE_8);
        assert!((2.80..2.85).contains(&white_on_blue));
        let dark_on_blue = wcag_contrast_ratio(SpPalette::FOCUS_INK, SpPalette::BLUE_8);
        assert!(dark_on_blue >= 4.5);

        let white_on_green = wcag_contrast_ratio(SpPalette::HIGH_EMPHASIS, SpPalette::PLAY_GREEN);
        assert!((2.30..2.40).contains(&white_on_green));
        let dark_on_green = wcag_contrast_ratio(SpPalette::FOCUS_INK, SpPalette::PLAY_GREEN);
        assert!(dark_on_green >= 7.0);

        assert!(wcag_contrast_ratio(SpPalette::GREYNEUTRAL_11, SpPalette::GREYNEUTRAL_3) >= 4.5);
        assert!(wcag_contrast_ratio(SpPalette::GREYNEUTRAL_11, SpPalette::GREYNEUTRAL_6) >= 4.5);
        assert!(wcag_contrast_ratio(SpPalette::GREYNEUTRAL_12, SpPalette::GREYNEUTRAL_6) >= 4.5);
        assert!(wcag_contrast_ratio(SpPalette::BLUE_8, SpPalette::GREYNEUTRAL_3) >= 3.0);
        assert!(wcag_contrast_ratio(SpPalette::BLUE_8, SpPalette::GREYNEUTRAL_6) >= 3.0);
        assert!(wcag_contrast_ratio(SpPalette::PLAY_GREEN, SpPalette::GREYNEUTRAL_3) >= 3.0);
        assert!(wcag_contrast_ratio(SpPalette::PLAY_GREEN, SpPalette::GREYNEUTRAL_6) >= 3.0);
    }

    #[test]
    fn m1_empirical_metrics_typography_and_motion_exact() {
        assert_eq!(SpMetrics::HEADER_HEIGHT, 40.0);
        assert_eq!(SpMetrics::FOOTER_HEIGHT, 40.0);
        assert_eq!(SpMetrics::FOOTER_GLYPH_HEIGHT, 25.0);
        assert_eq!(SpMetrics::AVATAR_SIZE, 32.0);
        assert_eq!(SpMetrics::HEADER_ICON_SIZE, 18.0);
        assert_eq!(SpMetrics::HEADER_BATTERY_HEIGHT, 22.0);
        assert!((SpMetrics::PAGE_GUTTER_VW - 0.028).abs() < 1e-6);
        assert_eq!(SpMetrics::RADIUS_SM, 2.0);
        assert_eq!(SpMetrics::RADIUS_MD, 6.0);
        assert_eq!(SpMetrics::TOGGLE_WIDTH, 38.0);
        assert_eq!(SpMetrics::TOGGLE_HEIGHT, 22.0);
        assert_eq!(SpMetrics::TOGGLE_THUMB_DIAMETER, 22.0);
        assert_eq!(SpMetrics::TOGGLE_TRAVEL_PX, 16.0);
        assert_eq!(SpMetrics::SLIDER_TRACK_HEIGHT, 6.0);
        assert_eq!(SpMetrics::SLIDER_TRACK_RADIUS, 3.0);
        assert_eq!(SpMetrics::SLIDER_HANDLE_DIAMETER, 24.0);
        assert_eq!(SpMetrics::SLIDER_FOCUS_HALO_PX, 3.0);
        assert_eq!(SpMetrics::FOCUS_RING_OFFSET, 2.0);

        assert_eq!(SpTypography::HEADER_STATUS, 16.0);
        assert_eq!(SpTypography::HEADER_SEARCH, 15.0);
        assert_eq!(SpTypography::FOOTER_LABEL, 12.0);
        assert_eq!(SpTypography::BADGE_TINY, 10.0);

        assert!((SpMotion::SEARCH_EXPAND_SECS - 0.16).abs() < 1e-6);
        assert!((SpMotion::TOGGLE_SECS - 0.20).abs() < 1e-6);

        assert_eq!(
            SpPalette::BAR_TRANSLUCENT_BG,
            Color32::from_rgba_unmultiplied(0, 0, 0, 128)
        );
        assert_eq!(
            SpPalette::FOOTER_TOP_HAIRLINE,
            Color32::from_rgba_unmultiplied(255, 255, 255, 13)
        );
        assert_eq!(
            SpPalette::SURFACE_TRANSLUCENT_15,
            Color32::from_rgba_unmultiplied(255, 255, 255, 38)
        );
        assert_eq!(
            SpPalette::SLIDER_UNFILLED_ON_LIGHT,
            Color32::from_rgba_unmultiplied(14, 20, 27, 72)
        );
        assert_eq!(
            SpPalette::SHADOW_SUBTLE,
            Color32::from_rgba_unmultiplied(0, 0, 0, 90)
        );
        assert_eq!(to_hex(SpPalette::FIELD_LABEL), 0xdcdedf);
        assert_eq!(to_hex(SpPalette::BATTERY_LOW_YELLOW), 0xffc82c);
        assert_eq!(to_hex(SpPalette::DESTRUCTIVE_RED), 0xde3618);
    }

    #[test]
    fn m2_empirical_home_and_main_menu_tokens_exact() {
        assert!((SpMetrics::HOME_FEATURED_ASPECT - (460.0 / 215.0)).abs() < 1e-6);
        assert!((SpMetrics::CAPSULE_PORTRAIT_ASPECT - (2.0 / 3.0)).abs() < 1e-6);
        assert_eq!(SpMetrics::HOME_PORTRAIT_WIDTH, 172.0);
        assert_eq!(SpMetrics::CAROUSEL_CARD_GAP, 12.0);
        assert_eq!(SpMetrics::CAROUSEL_LABEL_HEIGHT, 52.0);
        assert_eq!(SpMetrics::CONTENT_MAX_WIDTH, 1100.0);
        assert_eq!(SpMetrics::MAIN_MENU_WIDTH, 240.0);
        assert_eq!(SpMetrics::MAIN_MENU_ITEM_HEIGHT, 48.0);
        assert_eq!(SpMetrics::MAIN_MENU_ICON_SIZE, 20.0);

        assert_eq!(SpTypography::MENU_ITEM, 18.0);
        assert_eq!(SpTypography::ACTIVITY_META, 14.0);
        assert_eq!(SpTypography::TAB_LABEL, 12.0);

        assert!((SpMotion::MAIN_MENU_SLIDE_SECS - 0.30).abs() < 1e-6);
        assert!((SpMotion::ITEM_SCALE_SECS - 0.32).abs() < 1e-6);
        assert!((SpMotion::CAROUSEL_GLOW_SECS - 0.40).abs() < 1e-6);
        assert!((SpMotion::CAROUSEL_LABEL_DELAY_SECS - 0.14).abs() < 1e-6);

        assert_eq!(
            SpPalette::SURFACE_TRANSLUCENT_20,
            Color32::from_rgba_unmultiplied(255, 255, 255, 51)
        );
        assert_eq!(
            SpPalette::LABEL_SUBTEXT,
            Color32::from_rgba_unmultiplied(255, 255, 255, 128)
        );
        assert_eq!(
            SpPalette::FEATURED_SEPARATOR,
            Color32::from_rgba_unmultiplied(187, 187, 187, 238)
        );
        assert_eq!(
            SpPalette::GO_TO_LIBRARY_START,
            Color32::from_rgba_unmultiplied(51, 51, 51, 171)
        );
        assert_eq!(
            SpPalette::GO_TO_LIBRARY_END,
            Color32::from_rgba_unmultiplied(85, 85, 85, 171)
        );
    }

    #[test]
    fn m3_empirical_library_detail_properties_tokens_exact() {
        assert_eq!(to_hex(SpPalette::PLAY_GRADIENT_START), 0x70d61d);
        assert_eq!(to_hex(SpPalette::PLAY_GRADIENT_END), 0x01a75b);
        assert_eq!(to_hex(SpPalette::INSTALL_GRADIENT_START), 0x47bfff);
        assert_eq!(to_hex(SpPalette::INSTALL_GRADIENT_END), 0x1a44c2);
        assert_eq!(
            SpPalette::ICON_BTN_BG,
            Color32::from_rgba_unmultiplied(172, 178, 201, 36)
        );
        assert_eq!(
            SpPalette::FIELD_SEPARATOR,
            Color32::from_rgba_unmultiplied(255, 255, 255, 26)
        );
        assert_eq!(to_hex(SpPalette::PROPERTIES_NAV_BG), 0x2b2d33);
        assert_eq!(to_hex(SpPalette::PROPERTIES_CONTENT_BG), 0x1a1c21);
        assert_eq!(
            SpPalette::MODAL_SCRIM_40,
            Color32::from_rgba_unmultiplied(0, 0, 0, 102)
        );
        assert_eq!(
            SpPalette::FILTER_LINE,
            Color32::from_rgba_unmultiplied(139, 146, 154, 102)
        );
        assert_eq!(
            SpPalette::ACTIVE_TAB_BLUE_22,
            Color32::from_rgba_unmultiplied(26, 159, 255, 56)
        );
        assert_eq!(
            SpPalette::ACTIVE_TAB_BLUE_40,
            Color32::from_rgba_unmultiplied(26, 159, 255, 102)
        );

        assert_eq!(SpMetrics::LIBRARY_TAB_BAR_HEIGHT, 58.0);
        assert_eq!(SpMetrics::LIBRARY_DRAWER_WIDTH, 348.0);
        assert_eq!(SpMetrics::DETAIL_HERO_HEIGHT, 406.0);
        assert_eq!(SpMetrics::DETAIL_TOP_GRADIENT_HEIGHT, 75.0);
        assert_eq!(SpMetrics::DETAIL_PLAY_MIN_WIDTH, 218.0);
        assert_eq!(SpMetrics::DETAIL_PLAY_HEIGHT, 48.0);
        assert_eq!(SpMetrics::DETAIL_ICON_BTN_SIZE, 48.0);
        assert_eq!(SpMetrics::CONTEXT_MENU_MIN_WIDTH, 280.0);
        assert_eq!(SpMetrics::PROPERTIES_NAV_WIDTH, 240.0);
        assert_eq!(SpMetrics::FIELD_ROW_HEIGHT, 48.0);

        assert_eq!(SpTypography::PAGE_TITLE, 22.0);
        assert_eq!(SpTypography::PLAY_BUTTON, 20.0);
        assert_eq!(SpTypography::FIELD_LABEL, 16.0);
        assert_eq!(SpTypography::FIELD_DESC, 12.0);
    }
}
