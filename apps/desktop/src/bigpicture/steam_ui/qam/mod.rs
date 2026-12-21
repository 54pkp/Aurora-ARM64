//! SteamSkin QAM renderers for the integrated M4 rows only.
pub(crate) mod activity;
pub(crate) mod help;
pub(crate) mod performance;
pub(crate) mod quick_settings;
pub(crate) mod rail;

use crate::bigpicture::menu::DrawerRows;
use crate::bigpicture::steam_skin::SpMetrics;
use crate::builtin::settings::SharedFlags;
use quick_settings::{QuickSettingsAction, QuickSettingsModel};

/// Only scalar measurements are transferred from the six gap12 launcher pages.
/// Coordinates are physical-reference pixels translated to *this* egui surface.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Gap12(f32);

impl Gap12 {
    pub(crate) fn for_surface(
        full: egui::Rect, drawer: egui::Rect, pixels_per_point: f32, scale: f32,
        reference_scene: bool,
    ) -> Option<Self> {
        let u = full.width() / 1920.0;
        // Do not infer an Odin session from its window size. Fail closed on a
        // different output, UI density, cropped/PiP surface, or accessibility mode.
        if !reference_scene || !super::primitives::rect_is_finite(full)
            || !super::primitives::rect_is_finite(drawer) || !u.is_finite()
            || !pixels_per_point.is_finite() || !scale.is_finite() || u <= 0.0
            || 76.0 * u < crate::bigpicture::paint::MIN_HIT_TARGET_PX
            || (full.width() * pixels_per_point - 1920.0).abs() > 1.0
            || (full.height() * pixels_per_point - 1080.0).abs() > 1.0
            || (drawer.width() - full.width()).abs() > u
            || (drawer.left() - full.left()).abs() > u || (drawer.top() - full.top()).abs() > u
            || !(995.0..=1081.0).contains(&(drawer.height() / u))
            || !(1.45..=1.55).contains(&(scale / u))
        { return None; }
        Some(Self(u))
    }

    pub(crate) fn px(self, n: f32) -> f32 { n * self.0 }

    pub(crate) fn span(self, pane: egui::Rect) -> egui::Rangef {
        egui::Rangef::new(pane.left() + self.px(32.0), pane.right() - self.px(29.0))
    }

    /// Direct actions use one button and one existing recipient. Label and hit
    /// geometry scroll together; no overlay with a second, stale hit target.
    pub(crate) fn action(self, rows: &mut DrawerRows<'_>, id: egui::Id, title: &str) -> bool {
        use crate::bigpicture::{paint, steam_skin::SpPalette};
        use egui::{Align2, Color32, Rect, pos2};
        use ui::widgets as w;
        let rect = Rect::from_min_max(pos2(rows.span.min, rows.y),
            pos2(rows.span.max, rows.y + self.px(76.0)));
        rows.y = rect.bottom() + self.px(38.0);
        let clip = if rows.active { rows.clip } else { Rect::NOTHING };
        let hit = rows.focus.item(rows.ui, id, rect, clip, rows.place);
        let p = rows.ui.painter().with_clip_rect(rows.clip.intersect(rect));
        let (bg, fg) = if hit.focused {
            (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
        } else {
            (Color32::from_rgb(50, 55, 61), SpPalette::FIELD_LABEL)
        };
        p.rect_filled(rect, 0.0, bg);
        if hit.focused { rows.focus.hide_ring(); }
        paint::line(&p, rect.center(), Align2::CENTER_CENTER, title,
            w::font_medium(self.px(30.0)), fg, (rect.width() - self.px(24.0)).max(1.0));
        rows.active && hit.activated
    }
}

pub(in crate::bigpicture) fn gap12_odin_session() -> bool {
    super::chrome::verified_odin_chrome_session()
}

#[cfg(test)]
mod w194_gap12_tests {
    use super::*;
    use egui::{Rect, pos2, vec2};

    #[test]
    fn w194_gap12_action_keeps_one_real_target_and_blocks_inactive_input() {
        use crate::bigpicture::focus::{Focus, Place};
        use ui::Theme;
        let full = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let gap = Gap12::for_surface(full, full, 1.0, 1.495, true).unwrap();
        let id = egui::Id::unique(("bp-qa", "browse-soundtracks"));
        for active in [true, false] {
            let ctx = egui::Context::default();
            let mut focus = Focus::default();
            let theme = Theme::daylight();
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                focus.current = Some(id);
                focus.begin(ui, None, true);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: full,
                    span: egui::Rangef::new(1382.0, 1891.0), y: 213.0, s: 1.495,
                    active, place: Place::Page, open_style: true };
                assert_eq!(gap.action(&mut rows, id, "Synthetic route"), active);
                assert_eq!(rows.y, 327.0);
                assert!(rows.focus.exists(id));
            });
            output.textures_delta.clear();
        }
    }

    #[test]
    fn w194_gap12_native_frame_is_density_independent_and_rejects_mismatches() {
        let too_dense = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0, 540.0));
        assert!(Gap12::for_surface(too_dense, too_dense, 2.0, 1.495 / 2.0, true).is_none());
        for ppp in [1.0, 1.25, 1.5] {
            let full = Rect::from_min_size(pos2(7.0, 13.0), vec2(1920.0 / ppp, 1080.0 / ppp));
            let drawer = Rect::from_min_max(full.min, full.max - vec2(0.0, 76.0 / ppp));
            let s = 1.495 / ppp;
            let style = Gap12::for_surface(full, drawer, ppp, s, true).unwrap();
            let pane = Rect::from_min_max(drawer.min + vec2(1350.0 / ppp, 0.0), drawer.max);
            let span = style.span(pane);
            assert!(((span.min - full.left()) * ppp - 1382.0).abs() < 0.01);
            assert!(((span.max - full.left()) * ppp - 1891.0).abs() < 0.01);
            for (frame, density, scale, scene) in [
                (drawer, ppp, s, false), (drawer, ppp, s * 1.25, true),
                (drawer.shrink(10.0), ppp, s, true), (drawer, f32::NAN, s, true),
                (drawer, ppp * 0.75, s, true),
            ] {
                assert!(Gap12::for_surface(full, frame, density, scale, scene).is_none());
            }
        }
    }
}


/// The renderer emits a typed intent. Apply it to the existing shared app
/// preference so notifications and the Settings page have one source of truth.
pub(in crate::bigpicture) fn render_do_not_disturb(rows: &mut DrawerRows<'_>, shared: &SharedFlags) -> bool {
    let model = QuickSettingsModel {
        do_not_disturb: shared.lock().unwrap_or_else(|e| e.into_inner()).do_not_disturb,
    };
    let rect = rows.next_rect(SpMetrics::FIELD_ROW_HEIGHT);
    let action = quick_settings::draw(rows.ui, rows.focus, rect, rows.clip, rows.s, rows.active, &model);
    let Some(QuickSettingsAction::ToggleDoNotDisturb) = action else {
        return false;
    };
    shared.lock().unwrap_or_else(|e| e.into_inner()).do_not_disturb = !model.do_not_disturb;
    true
}
