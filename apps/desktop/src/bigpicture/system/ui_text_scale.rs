//! Canonical pure UI text scale T policy shared by native and headless paint.

/// Minimum supported Big Picture UI text scale percentage.
pub const MIN_UI_TEXT_SCALE_PCT: u8 = 100;
/// Maximum supported Big Picture UI text scale percentage.
pub const MAX_UI_TEXT_SCALE_PCT: u8 = 150;
/// Default Big Picture UI text scale percentage.
pub const DEFAULT_UI_TEXT_SCALE_PCT: u8 = 100;

/// Clamp UI text scale percentage to `100..=150`.
pub const fn clamp_ui_text_scale_pct(pct: u8) -> u8 {
    if pct < MIN_UI_TEXT_SCALE_PCT {
        MIN_UI_TEXT_SCALE_PCT
    } else if pct > MAX_UI_TEXT_SCALE_PCT {
        MAX_UI_TEXT_SCALE_PCT
    } else {
        pct
    }
}
