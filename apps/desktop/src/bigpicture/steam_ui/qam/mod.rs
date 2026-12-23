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
        steam_mode: bool,
    ) -> Option<Self> {
        if !steam_mode || !super::primitives::rect_is_finite(full)
            || !super::primitives::rect_is_finite(drawer) || !drawer.is_positive()
            || !full.is_positive() || !pixels_per_point.is_finite() || pixels_per_point <= 0.0
            || !scale.is_finite() || scale <= 0.0
        { return None; }
        // Logical units follow UI zoom, not a particular capture size or physical density.
        let u = (scale / 1.495).max(crate::bigpicture::paint::MIN_HIT_TARGET_PX / 76.0);
        Some(Self(u))
    }

    pub(crate) fn px(self, n: f32) -> f32 { n * self.0 }

    pub(crate) fn span(self, pane: egui::Rect) -> egui::Rangef {
        egui::Rangef::new(pane.left() + self.px(32.0).min(pane.width() * 0.12),
            pane.right() - self.px(29.0).min(pane.width() * 0.12))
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
        // dsh45 Soundtrack and Help: the 268x40 CSS-px direct actions
        // use centered 16px regular captions. The existing reference-width
        // scale maps that to ~30px, with zero layout or target changes.
        let high_contrast = rows.ui.ctx().data(|d| {
            d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
        });
        let font = if hit.focused || high_contrast {
            w::font_medium(self.px(30.0))
        } else {
            w::font(self.px(30.0))
        };
        paint::line(&p, rect.center(), Align2::CENTER_CENTER, title,
            font, fg, (rect.width() - self.px(24.0)).max(1.0));
        rows.active && hit.activated
    }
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
    fn tb2_qam_stock_direct_action_unfocused_caption_is_regular_and_keeps_hit_geometry() {
        use crate::bigpicture::{focus::{Focus, Place}, steam_skin::SpPalette};
        use ui::{Theme, widgets as w};
        let full = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let gap = Gap12::for_surface(full, full, 1.0, 1.495, true).unwrap();
        let id = egui::Id::unique(("bp-qa", "browse-soundtracks"));
        let other = egui::Id::unique("other-focus");
        let row = Rect::from_min_max(pos2(1382.0, 213.0), pos2(1891.0, 289.0));
        for (focused, contrast) in [(false, false), (false, true), (true, false)] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_decky_live_high_contrast"), contrast));
            let mut focus = Focus::default();
            let theme = Theme::daylight();
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(full), ..Default::default()
            }, |ui| {
                focus.current = Some(if focused { id } else { other });
                focus.begin(ui, None, false);
                let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: full,
                    span: egui::Rangef::new(row.left(), row.right()), y: row.top(), s: 1.495,
                    active: true, place: Place::Page, open_style: true };
                assert!(!gap.action(&mut rows, id, "Browse"));
                assert_eq!(rows.y, 327.0);
                assert!(rows.focus.exists(id));
            });
            output.textures_delta.clear();
            let (text, clip) = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == "Browse" => Some((t, shape.clip_rect)),
                _ => None,
            }).expect("painted stock action");
            let format = &text.galley.job.sections[0].format;
            assert_eq!(format.font_id, if focused || contrast { w::font_medium(30.0) } else { w::font(30.0) });
            assert_eq!(format.color, if focused { SpPalette::FOCUS_INK } else { SpPalette::FIELD_LABEL });
            assert_eq!(clip, row);
            assert!(row.contains_rect(Rect::from_min_size(text.pos, text.galley.size())));
        }
    }

    #[test]
    fn qam_metrics_follow_mode_and_scale_not_screenshot_resolution() {
        for (width, height) in [(800.0, 600.0), (1280.0, 720.0), (1920.0, 1080.0), (3440.0, 1440.0)] {
            let full = Rect::from_min_size(pos2(7.0, 13.0), vec2(width, height));
            let drawer = full.shrink(5.0);
            for (density, scale) in [(1.0, 1.495), (1.25, 1.2), (2.0, 0.8)] {
                let style = Gap12::for_surface(full, drawer, density, scale, true).unwrap();
                assert!(style.px(76.0) >= crate::bigpicture::paint::MIN_HIT_TARGET_PX);
                assert!(Gap12::for_surface(full, drawer, density, scale, false).is_none());
            }
            assert!(Gap12::for_surface(full, drawer, f32::NAN, 1.0, true).is_none());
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
