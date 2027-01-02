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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_text_scale_normalizes_all_byte_values_without_changing_valid_preferences() {
        assert_eq!(DEFAULT_UI_TEXT_SCALE_PCT, 100);
        assert_eq!(MIN_UI_TEXT_SCALE_PCT, 100);
        assert_eq!(MAX_UI_TEXT_SCALE_PCT, 150);
        for pct in u8::MIN..=u8::MAX {
            let expected = pct.clamp(100, 150);
            let normalized = clamp_ui_text_scale_pct(pct);
            assert_eq!(normalized, expected, "stored text scale {pct}");
            assert_eq!(clamp_ui_text_scale_pct(normalized), expected);
        }
    }
}
