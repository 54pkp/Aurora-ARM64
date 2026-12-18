//! First M4 Quick Settings slice: reuse the live Do Not Disturb preference.
//! Keep the renderer from changing shared flags or notification state itself.

use egui::{Id, Rect, Ui};
use i18n::t;

use super::super::super::focus::Focus;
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
}
