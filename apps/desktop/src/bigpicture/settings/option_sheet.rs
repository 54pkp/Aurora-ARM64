//! The explicitly evidenced native Settings option-list family. Keep the
//! stable row scope here, independent of localized title, user data and value.
use super::{ACCESSIBILITY, AUDIO, COMPATIBILITY, DISPLAY, DOWNLOADS, NOTIFICATIONS};
use egui::{Id, Rect};

pub(super) fn applies(section: usize, row: Id) -> bool {
    [
        (COMPATIBILITY, "compat-tool"),
        (AUDIO, "audio-output-device"),
        (AUDIO, "audio-input-source"),
        (DOWNLOADS, "dl-region"),
        (ACCESSIBILITY, "disp-acc-colorblind"),
        (ACCESSIBILITY, "disp-reader-language"),
        (DISPLAY, "disp-max-game-resolution"),
        (NOTIFICATIONS, "notif-toast-corner"),
    ].into_iter().any(|(owner, key)| {
        owner == section && row == Id::unique(("bp-set-row", owner, key))
    })
}

pub(super) fn css_unit(view: Rect, scale: f32, pixels_per_point: f32) -> f32 {
    crate::bigpicture::steam_ui::chrome::steam_launcher_css_scale(view, scale, pixels_per_point)
}

/// Only the checklist needs a compact short-viewport presentation. Preserve
/// the selected scale on normal screens and reserve a title plus at least
/// one real 48-point row on narrow/short ones; do not change global option lists.
pub(super) fn checklist_fit_scale(view: Rect, requested: f32) -> f32 {
    requested.min(view.height() * 0.90 / 112.0)
        .min(view.width() * 0.94 / 120.0).max(0.01)
}

pub(super) fn checklist_reveal(offset: f32, top: f32, height: f32, body: f32, total: f32) -> f32 {
    let next = if top < offset { top }
        else if top + height > offset + body { top + height - body }
        else { offset };
    next.clamp(0.0, (total - body).max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    // The six original rows must retain their exact admission contract.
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

    #[test]
    fn w52_settings_option_sheet_catalogue_only_admits_exact_two_new_rows() {
        for (section, key) in [
            (DISPLAY,"disp-max-game-resolution"), (NOTIFICATIONS,"notif-toast-corner"),
        ] {
            let row=Id::unique(("bp-set-row",section,key));
            assert!(applies(section,row));
            assert!(!applies(section+100,row));
            assert!(!applies(section,Id::unique(key)));
        }
        for (section,key) in [
            (DISPLAY,"disp-resolution"), (DISPLAY,"disp-dock-mode"),
            (NOTIFICATIONS,"notif-popup-schedule"), (NOTIFICATIONS,"notif-master-sound"),
            (super::super::KEYBOARD,"osk-theme"),
            (super::super::POWER,"power-charge-limit"),
        ] {
            assert!(!applies(section,Id::unique(("bp-set-row",section,key))));
        }
    }
}
