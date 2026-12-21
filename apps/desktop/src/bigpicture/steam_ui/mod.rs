//! SteamOS Game Mode 1:1 UI subsystem (`sp.css` / `sp.js` empirical spec).
//!
//! M1–M3 modules:
//! - [`glyphs`]: Vector-drawn `25px` SteamOS gamepad glyph engine.
//! - [`primitives`]: Custom `egui::Painter` SteamOS controls (`38x22` toggle,
//!   `6px + 24px` slim slider, `.FocusRing`, gradient hairline, capsule card,
//!   tab bar, slide drawer, scroll fades, buttons, `Field.Classic` rows, modals,
//!   dropdown overlays).
//! - [`chrome`]: `40px` Global Top Bar (zero Aurora tabs, `32x32` square avatar)
//!   and `40px` Global Bottom Action Bar.
//! - [`home`]: 1:1 SteamOS Home Screen (`460:215` featured + `2:3` carousel,
//!   `GoToLibrary` tile, `52px` focused label, 3 lower tabs with `LB`/`RB`).
//! - [`main_menu`]: 1:1 SteamOS `240px` Left Main Menu between `40px` chrome bars.
//! - [`library`]: 1:1 SteamOS Library (`58px` 8-tab bar, `2:3` two-pass grid,
//!   `348px` right Slide-Over Filter Drawer, 2×2 Collections collage).
//! - [`detail`]: 1:1 SteamOS Game Detail (`406px` full-bleed hero, strictly 1
//!   action row, 4 lower tabs with `LB`/`RB`, Soundtrack-safe).
//! - [`game_menus`]: 1:1 SteamOS `⚙` Gear Context Menu & 11-tab 2-column
//!   Game Properties Modal (`PagedSettingsDialog`).

pub(crate) mod chrome;
pub(crate) mod controller;
pub(crate) mod detail;
pub(crate) mod game_menus;
pub(crate) mod gap5_geometry;
pub(crate) mod gap5_picker;
pub(crate) mod gap14;
pub(crate) mod glyphs;
pub(crate) mod home;
pub(crate) mod library;
pub(crate) mod main_menu;
pub(crate) mod modals;
pub(crate) mod osk;
pub(crate) mod primitives;
pub(crate) mod qam;

/// Geometry budget of the landscape reference, in UI points after scale. An
/// ultrawide, tiny window or zoomed accessibility view retains its old layout.
pub(in crate::bigpicture) fn gap2_wide(view: egui::Rect, scale: f32) -> bool {
    primitives::rect_is_finite(view) && scale.is_finite() && scale > 0.0
        && (920.0..=1240.0).contains(&(view.width() / scale))
        && (430.0..=680.0).contains(&(view.height() / scale))
        && (1.60..=2.20).contains(&(view.width() / view.height()))
}

pub(in crate::bigpicture) fn gap2_settings_display(view: egui::Rect, scale: f32) -> bool {
    chrome::verified_odin_chrome_session() && gap2_wide(view, scale)
}

/// Only use the captured launch geometry on the original landscape profile.
pub(crate) fn gap17_launch_reference(bp: &mut super::BigPicture, ctx: &egui::Context, scale: f32) -> bool {
    if !chrome::verified_odin_chrome_session() || bp.in_game() || !bp.is_steam_skin() { return false; }
    let view = ctx.content_rect();
    let acc = bp.settings.ensure_accessibility_loaded();
    let live_contrast = ctx.data(|d| d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false));
    gap5_geometry::reference_unit(view.width(), view.height(), ctx.pixels_per_point(), scale, true,
        live_contrast || acc.high_contrast || acc.ui_text_scale_pct != 100)
        .is_some_and(|unit| (view.height() / unit - 1080.0).abs() <= 24.0)
}
