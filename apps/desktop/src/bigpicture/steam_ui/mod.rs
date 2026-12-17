//! SteamOS Game Mode 1:1 UI subsystem (`sp.css` / `sp.js` empirical spec).
//!
//! M1–M2 modules:
//! - [`glyphs`]: Vector-drawn `25px` SteamOS gamepad glyph engine.
//! - [`primitives`]: Custom `egui::Painter` SteamOS controls (`38x22` toggle,
//!   `6px + 24px` slim slider, `.FocusRing`, gradient hairline, capsule card,
//!   tab bar, slide drawer, scroll fades).
//! - [`chrome`]: `40px` Global Top Bar (zero Aurora tabs, `32x32` square avatar)
//!   and `40px` Global Bottom Action Bar.
//! - [`home`]: 1:1 SteamOS Home Screen (`460:215` featured + `2:3` carousel,
//!   `GoToLibrary` tile, `52px` focused label, 3 lower tabs with `LB`/`RB`).
//! - [`main_menu`]: 1:1 SteamOS `240px` Left Main Menu between `40px` chrome bars.

pub(crate) mod chrome;
pub(crate) mod glyphs;
pub(crate) mod home;
pub(crate) mod main_menu;
pub(crate) mod primitives;
