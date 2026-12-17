//! SteamOS Game Mode 1:1 UI subsystem (`sp.css` / `sp.js` empirical spec).
//!
//! M1 modules:
//! - [`glyphs`]: Vector-drawn `25px` SteamOS gamepad glyph engine.
//! - [`primitives`]: Custom `egui::Painter` SteamOS controls (`38x22` toggle,
//!   `6px + 24px` slim slider, `.FocusRing`, gradient hairline).
//! - [`chrome`]: `40px` Global Top Bar (zero Aurora tabs, `32x32` square avatar)
//!   and `40px` Global Bottom Action Bar.

pub(crate) mod chrome;
pub(crate) mod glyphs;
pub(crate) mod primitives;
