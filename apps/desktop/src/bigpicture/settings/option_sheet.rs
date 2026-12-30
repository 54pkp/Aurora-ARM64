//! The explicitly evidenced native Settings option-list family. Keep the
//! stable row scope here, independent of localized title, user data and value.
use super::{ACCESSIBILITY, AUDIO, DISPLAY, DOWNLOADS, NOTIFICATIONS};
#[cfg(target_os = "linux")]
use super::COMPATIBILITY;
use egui::{Color32, FontId, Galley, Id, Painter, Rect};
use std::sync::Arc;

// Compatibility is a real Linux-only page. On the other platforms the
// same numeric rail position is SYSTEM, not a native compatibility source.
pub(super) fn compatibility_tool(section: usize, row: Id) -> bool {
    #[cfg(target_os = "linux")]
    { section == COMPATIBILITY && row == Id::unique(("bp-set-row", COMPATIBILITY, "compat-tool")) }
    #[cfg(not(target_os = "linux"))]
    { let _ = (section, row); false }
}

pub(super) fn reader_language(section: usize, row: Id) -> bool {
    section == ACCESSIBILITY && row == Id::unique(("bp-set-row", ACCESSIBILITY, "disp-reader-language"))
}

pub(super) fn applies(section: usize, row: Id) -> bool {
    compatibility_tool(section, row) || reader_language(section, row) || [
        (AUDIO, "audio-output-device"),
        (AUDIO, "audio-input-source"),
        (DOWNLOADS, "dl-region"),
        (ACCESSIBILITY, "disp-acc-colorblind"),
        (DISPLAY, "disp-max-game-resolution"),
        (NOTIFICATIONS, "notif-toast-corner"),
    ].into_iter().any(|(owner, key)| {
        owner == section && row == Id::unique(("bp-set-row", owner, key))
    })
}

pub(super) fn css_unit(view: Rect, scale: f32, pixels_per_point: f32) -> f32 {
    crate::bigpicture::steam_ui::chrome::steam_launcher_css_scale(view, scale, pixels_per_point)
}

/// Prefer full-size wrapping; compact only a label whose ink exceeds its
/// dedicated band. Never borrow the neighboring control's paint or hit area.
pub(super) fn fitted_label(
    painter: &Painter, text: &str, mut font: FontId, color: Color32, width: f32, room: f32,
) -> Arc<Galley> {
    let width = width.max(1.0);
    let room = room.max(1.0);
    let min_size = font.size.min(4.0);
    let mut galley = painter.layout(text.to_owned(), font.clone(), color, width);
    for _ in 0..8 {
        let size = galley.size();
        if (size.y <= room + 0.25 && size.x <= width + 0.25) || font.size <= min_size {
            break;
        }
        let factor = (room / size.y.max(1.0)).min(width / size.x.max(1.0));
        font.size = (font.size * factor.clamp(0.5, 0.92)).max(min_size);
        galley = painter.layout(text.to_owned(), font.clone(), color, width);
    }
    galley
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

    // All original rows on this platform retain their exact admission contract.
    #[test]
    fn w52_settings_option_sheet_only_six_exact_section_row_ids() {
        for (section, key) in [
            #[cfg(target_os = "linux")]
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
            #[cfg(target_os = "linux")]
            (COMPATIBILITY, "compat-show-all"),
            (AUDIO, "audio-mic-volume"),
            (DOWNLOADS, "dl-speed"), (ACCESSIBILITY, "disp-acc-text-scale"),
            (super::super::GENERAL, "gen-lang"), (super::super::DISPLAY, "disp-resolution"),
        ] {
            assert!(!applies(section, Id::unique(("bp-set-row", section, key))));
        }
    }

    #[test]
    fn w52_compatibility_option_sheet_does_not_alias_system_on_any_platform() {
        let system = super::super::SYSTEM;
        let stale = Id::unique(("bp-set-row", system, "compat-tool"));
        assert!(!compatibility_tool(system, stale));
        assert!(!applies(system, stale));
        #[cfg(target_os = "linux")]
        {
            assert_ne!(COMPATIBILITY, system);
            let real = Id::unique(("bp-set-row", COMPATIBILITY, "compat-tool"));
            assert!(compatibility_tool(COMPATIBILITY, real));
            assert!(applies(COMPATIBILITY, real));
            assert!(!compatibility_tool(system, real));
            assert!(!compatibility_tool(COMPATIBILITY, stale));
        }
        #[cfg(not(target_os = "linux"))]
        {
            // No synthetic compatibility section: this is the real System
            // route on Windows, at the former Linux-only rail position.
            assert_eq!(system, 9);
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
