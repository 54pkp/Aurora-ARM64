//! First M4 Quick Settings slice: reuse the live Do Not Disturb preference.
//! Keep the renderer from changing shared flags or notification state itself.

use egui::{Id, Rect, Ui};
use i18n::t;
use ui::{icons, widgets as w};
use crate::bigpicture::paint;

use super::super::super::focus::{Focus, Place};
use super::super::super::steam_skin_panels::{self, SteamSkinPalette};
use super::super::primitives;

#[derive(Clone, Copy, Debug)]
pub(crate) struct QuickSettingsModel {
    pub do_not_disturb: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuickSettingsAction {
    ToggleDoNotDisturb,
}

// The host's QAM navigation uses this same namespace for pointer and pad input.
fn row_id(key: &'static str) -> Id {
    Id::unique(("bp-qa", key))
}
fn dnd_id() -> Id {
    row_id("quick-dnd")
}

/// Keep the existing QAM row ID and emit only a UI intent. The caller owns
/// the shared preference, popup refresh, and confirmation sound.
pub(crate) fn draw(
    ui: &Ui,
    focus: &mut Focus,
    rect: Rect,
    clip: Rect,
    scale: f32,
    active: bool,
    model: &QuickSettingsModel,
) -> Option<QuickSettingsAction> {
    // A covered page may still be painted during transitions. It must not
    // register a second live D-pad target or consume the owning page's A edge.
    let active = active && ui.is_enabled();
    let mut passive = Focus::default();
    let focus = if active { focus } else { &mut passive };
    let hit = primitives::sp_row_toggle(
        ui,
        focus,
        if active {
            dnd_id()
        } else {
            dnd_id().with("passive-paint")
        },
        rect,
        if active {
            clip.intersect(ui.clip_rect())
        } else {
            Rect::NOTHING
        },
        t!("Do Not Disturb"),
        None,
        model.do_not_disturb,
        scale,
    );
    (active && hit.activated).then_some(QuickSettingsAction::ToggleDoNotDisturb)
}

/// Render typed, local page navigation only. Settings remains the sole owner
/// of page history and the controller configuration workflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuickSettingsNavigation {
    OpenControllerSettings,
    OpenGeneralSettings,
}

impl QuickSettingsNavigation {
    fn id(self) -> Id {
        row_id(match self {
            Self::OpenControllerSettings => "reorder-controllers",
            Self::OpenGeneralSettings => "settings",
        })
    }
}

// Prefer text over decorative bookends when the measured label cannot fit.
fn compact_navigation(width: f32, label_width: f32, value_width: f32, s: f32) -> bool {
    width < label_width + value_width + (32.0 + 28.0 + 8.0) * s
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_navigation(
    ui: &Ui,
    focus: &mut Focus,
    rect: Rect,
    clip: Rect,
    scale: f32,
    active: bool,
    place: Place,
    target: QuickSettingsNavigation,
) -> Option<QuickSettingsNavigation> {
    use QuickSettingsNavigation as N;
    let (icon, label) = match target {
        N::OpenControllerSettings => (icons::CONTROLLER, t!("Controller settings")),
        N::OpenGeneralSettings => (icons::GEAR, t!("Settings")),
    };
    let clip = clip.intersect(ui.clip_rect());
    let active = active && ui.is_enabled();
    let hit = active.then(|| focus.item(ui, target.id(), rect, clip, place));
    let focused = hit.as_ref().is_some_and(|h| h.focused);
    if focused {
        focus.hide_ring();
    } // The QAM row owns the focused surface.
    let visible = clip.intersect(rect);
    if visible.is_positive() {
        let p = ui.painter().with_clip_rect(visible);
        let s = primitives::sanitize_scale(scale);
        let font = w::font_medium(15.0 * s);
        let palette = SteamSkinPalette::steam_deck_dark();
        if compact_navigation(rect.width(), paint::text_width(&p, label, font.clone()),
            paint::text_width(&p, icons::CARET_RIGHT, w::font_medium(14.0 * s)), s)
        {
            steam_skin_panels::paint_qam_field_surface(&p, rect, focused, s);
            let inset = (8.0 * s).min(rect.width() * 0.1);
            let width = (rect.width() - 2.0 * inset).max(1.0);
            let mut job = egui::text::LayoutJob::simple(label.to_owned(), font.clone(), palette.text_primary, width);
            job.wrap.max_rows = 2;
            job.wrap.overflow_character = Some('…');
            let height = p.layout_job(job).size().y;
            if height <= rect.height() {
                paint::wrapped(&p, egui::pos2(rect.left() + inset, rect.center().y - height * 0.5),
                    label, font, palette.text_primary, width, 2);
            } else {
                paint::line(&p, egui::pos2(rect.left() + inset, rect.center().y),
                    egui::Align2::LEFT_CENTER, label, font, palette.text_primary, width);
            }
        } else {
            steam_skin_panels::paint_qam_action_row(&p, rect, icon, label, icons::CARET_RIGHT,
                focused, false, s, &palette);
        }
    }
    hit.is_some_and(|h| h.activated).then_some(target)
}

#[cfg(test)]
mod tests {
    use egui::{Pos2, vec2};

    use super::*;

    #[test]
    fn w27b_qam_navigation_changes_decoration_on_content_pressure_not_resolution() {
        for s in [0.8_f32, 1.0, 1.5, 2.0] {
            assert!(compact_navigation(140.0 * s, 105.0 * s, 10.0 * s, s));
            assert!(!compact_navigation(140.0 * s, 42.0 * s, 10.0 * s, s));
        }
    }

    #[test]
    fn m4_quick_settings_dnd_intent_respects_active_focus_and_confirm() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let rect = Rect::from_min_size(Pos2::new(390.0, 100.0), vec2(300.0, 48.0));
        for enabled in [false, true] {
            for (active, focused, pressed, expect_action) in [
                (true, true, true, true),
                (true, true, false, false),
                (true, false, true, false),
                (false, true, true, false),
            ] {
                let ctx = egui::Context::default();
                let mut focus = Focus::default();
                let model = QuickSettingsModel {
                    do_not_disturb: enabled,
                };
                let mut action = None;
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ui| {
                        focus.current = focused.then(|| Id::unique(("bp-qa", "quick-dnd")));
                        focus.begin(ui, None, pressed);
                        action = draw(ui, &mut focus, rect, screen, 1.0, active, &model);
                    },
                )
                .textures_delta
                .clear();
                assert_eq!(focus.exists(dnd_id()), active);
                assert_eq!(
                    action,
                    expect_action.then_some(QuickSettingsAction::ToggleDoNotDisturb),
                    "enabled={enabled}, active={active}, focused={focused}, pressed={pressed}",
                );
            }
        }
    }

    #[test]
    fn covered_duplicate_leaves_confirm_for_the_single_owning_navigation_row() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640., 360.));
        let target = QuickSettingsNavigation::OpenGeneralSettings;
        let mut f = Focus::default();
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                f.current = Some(target.id());
                f.begin(ui, None, true);
                let mut draw = |active| {
                    draw_navigation(ui, &mut f, screen, screen, 1., active, Place::Page, target)
                };
                assert_eq!(draw(false), None);
                assert_eq!(draw(true), Some(target));
                assert_eq!(draw(true), None);
            },
        )
        .textures_delta
        .clear();
    }

    #[test]
    fn m4_quick_settings_navigation_only_confirms_the_original_local_page_ids() {
        use QuickSettingsNavigation as N;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let rect = Rect::from_min_size(Pos2::new(380.0, 100.0), vec2(252.0, 48.0));
        for (key, target) in [
            ("reorder-controllers", N::OpenControllerSettings),
            ("settings", N::OpenGeneralSettings),
        ] {
            let id = Id::unique(("bp-qa", key));
            for (active, press, initial, expect) in [
                (true, true, id, Some(target)),
                (true, false, id, None),
                (false, true, id, None),
                (true, true, Id::unique(("bp-qa", "offline")), None),
            ] {
                let ctx = egui::Context::default();
                let mut focus = Focus::default();
                let mut action = None;
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ui| {
                        focus.current = Some(initial);
                        focus.begin(ui, None, press);
                        action = draw_navigation(
                            ui,
                            &mut focus,
                            rect,
                            screen,
                            1.0,
                            active,
                            Place::Page,
                            target,
                        );
                    },
                )
                .textures_delta
                .clear();
                assert_eq!(focus.exists(id), active);
                assert_eq!(action, expect);
            }
        }
    }
}
