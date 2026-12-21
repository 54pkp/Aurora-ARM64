//! First M4 Quick Settings slice: reuse the live Do Not Disturb preference.
//! Keep the renderer from changing shared flags or notification state itself.

use egui::{Id, Rect, Ui};
use i18n::t;
use ui::icons;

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

fn dnd_id() -> Id {
    Id::unique(("bp-qa", "quick-dnd"))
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
    let hit = primitives::sp_row_toggle(
        ui,
        focus,
        dnd_id(),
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
    let (key, icon, label) = match target {
        N::OpenControllerSettings => (
            "reorder-controllers",
            icons::CONTROLLER,
            t!("Controller settings"),
        ),
        N::OpenGeneralSettings => ("settings", icons::GEAR, t!("Settings")),
    };
    let clip = clip.intersect(ui.clip_rect());
    let hit = focus.item(
        ui,
        Id::unique(("bp-qa", key)),
        rect,
        if active { clip } else { Rect::NOTHING },
        place,
    );
    let visible = clip.intersect(rect);
    if visible.is_positive() {
        steam_skin_panels::paint_qam_action_row(
            &ui.painter().with_clip_rect(visible),
            rect,
            icon,
            label,
            icons::CARET_RIGHT,
            hit.focused,
            false,
            primitives::sanitize_scale(scale),
            &SteamSkinPalette::steam_deck_dark(),
        );
    }
    (active && hit.activated).then_some(target)
}

#[cfg(test)]
mod tests {
    use egui::{Pos2, vec2};

    use super::*;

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
                assert_eq!(
                    action,
                    expect_action.then_some(QuickSettingsAction::ToggleDoNotDisturb),
                    "enabled={enabled}, active={active}, focused={focused}, pressed={pressed}",
                );
            }
        }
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
                assert!(focus.exists(id));
                assert_eq!(action, expect);
            }
        }
    }
}
