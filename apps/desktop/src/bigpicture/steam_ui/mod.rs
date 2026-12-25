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
pub(in crate::bigpicture) mod content_transition;
pub(crate) mod controller;
pub(crate) mod controller_overview_paint;
pub(crate) mod detail;
mod detail_body_paint;
mod library_backplate_paint;
mod library_material_paint;
mod main_menu_row_paint;
mod tab_band_paint;
mod footer_wash;
pub(crate) mod game_menus;
pub(crate) mod gap5_geometry;
pub(crate) mod gap5_picker;
pub(crate) mod gap14;
pub(crate) mod glyphs;
pub(crate) mod home;
pub(crate) mod library;
pub(crate) mod main_menu;
pub(crate) mod modal_backdrop_gl;
pub(crate) mod modal_backdrop_paint;
pub(crate) mod modals;
pub(crate) mod osk;
pub(crate) mod primitives;
pub(crate) mod qam;
pub(crate) mod settings_paint;

use super::paint;
use super::steam_skin::{SpMetrics, SpPalette, SpTypography};
use ui::{icons, widgets as w};

/// Wide detail uses the available logical size, independent of monitor model or density.
pub(in crate::bigpicture) fn gap2_wide(view: egui::Rect, scale: f32) -> bool {
    primitives::rect_is_finite(view) && scale.is_finite() && scale > 0.0
        && view.width() >= 760.0*scale && view.height() >= 360.0*scale
        && view.width() >= view.height()
}

pub(in crate::bigpicture) fn gap2_settings_display(view: egui::Rect, scale: f32) -> bool {
    gap2_wide(view, scale)
}

/// Use the launch card when the active skin, accessibility settings and layout permit it.
pub(crate) fn gap17_launch_reference(bp: &mut super::BigPicture, ctx: &egui::Context, scale: f32) -> bool {
    if bp.in_game() || !bp.is_steam_skin() { return false; }
    let view = ctx.content_rect();
    let acc = bp.settings.ensure_accessibility_loaded();
    let live_contrast = ctx.data(|d| d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false));
    !live_contrast && !acc.high_contrast && acc.ui_text_scale_pct == 100
        && super::steam_skin_views::launch_preparation_fits(view,scale)
}
