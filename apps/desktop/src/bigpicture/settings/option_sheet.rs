//! The explicitly evidenced native Settings option-list family. Keep the
//! stable row scope here, independent of localized title, user data and value.
use super::{ACCESSIBILITY, AUDIO, COMPATIBILITY, DOWNLOADS};
use egui::{Id, Rect};

pub(super) fn applies(section: usize, row: Id) -> bool {
    [
        (COMPATIBILITY, "compat-tool"),
        (AUDIO, "audio-output-device"),
        (AUDIO, "audio-input-source"),
        (DOWNLOADS, "dl-region"),
        (ACCESSIBILITY, "disp-acc-colorblind"),
        (ACCESSIBILITY, "disp-reader-language"),
    ].into_iter().any(|(owner, key)| {
        owner == section && row == Id::unique(("bp-set-row", owner, key))
    })
}

pub(super) fn css_unit(view: Rect, scale: f32, pixels_per_point: f32) -> f32 {
    crate::bigpicture::steam_ui::chrome::steam_launcher_css_scale(view, scale, pixels_per_point)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_settings_option_sheet_only_six_exact_section_row_ids() {
        for (section, key) in [
            (COMPATIBILITY, "compat-tool"),
            (AUDIO, "audio-output-device"),
            (AUDIO, "audio-input-source"),
            (DOWNLOADS, "dl-region"),
            (ACCESSIBILITY, "disp-acc-colorblind"),
            (ACCESSIBILITY, "disp-reader-language"),
        ] {
            let row = Id::unique(("bp-set-row", section, key));
            assert!(applies(section, row));
            assert!(!applies(section + 100, row));
            assert!(!applies(section, Id::unique(key)));
        }
        for (section, key) in [
            (COMPATIBILITY, "compat-show-all"), (AUDIO, "audio-mic-volume"),
            (DOWNLOADS, "dl-speed"), (ACCESSIBILITY, "disp-acc-text-scale"),
            (super::super::GENERAL, "gen-lang"), (super::super::DISPLAY, "disp-resolution"),
        ] {
            assert!(!applies(section, Id::unique(("bp-set-row", section, key))));
        }
    }
}
