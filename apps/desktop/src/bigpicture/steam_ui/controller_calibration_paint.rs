//! Calibration readback visuals. Neither the software rasterizer nor this
//! painter owns a controller, a settings snapshot, focus, or write intents.

use super::{SpPalette, paint, w};
use egui::{Align2, CornerRadius, Painter, Rect, Stroke, pos2, vec2};

// The existing global readback remains distinct. TC-7 deep screens share
// this paint-only bridge after their host proves the provider scope.
#[path = "controller_deep_bridge.rs"]
pub(crate) mod controller_deep_bridge;

pub(crate) struct CalibrationReadbackLayout {
    pub(crate) back: Rect,
    view: Rect,
    left: f32,
    width: f32,
    top: f32,
    scale: f32,
    rows_top: f32,
    row_h: f32,
    compact: bool,
}

impl CalibrationReadbackLayout {
    pub(crate) fn new(view: Rect, top: f32, scale: f32) -> Self {
        let width = (view.width() * 0.90).min(800.0 * scale);
        let left = view.center().x - width * 0.5;
        let back = Rect::from_min_size(
            pos2(left, top + 78.0 * scale),
            vec2(
                width.min(220.0 * scale),
                (40.0 * scale).max(paint::MIN_HIT_TARGET_PX),
            ),
        );
        let compact = width < 300.0 * scale;
        Self {
            back,
            view,
            left,
            width,
            top,
            scale,
            rows_top: back.bottom() + 10.0 * scale,
            row_h: if compact { 50.0 } else { 42.0 } * scale,
            compact,
        }
    }

    /// Passive row-only section positioned inside an existing Steam controller page,
    /// sharing the exact same row geometry, separator stroke, and compact breakpoint.
    pub(crate) fn for_section(view: Rect, left: f32, width: f32, rows_top: f32, scale: f32) -> Self {
        let compact = width < 300.0 * scale;
        Self {
            back: Rect::NOTHING,
            view,
            left,
            width,
            top: rows_top,
            scale,
            rows_top,
            row_h: if compact { 50.0 } else { 42.0 } * scale,
            compact,
        }
    }

    /// Continue painting a passive readback section directly below `row_count`
    /// already-painted rows in the same column.
    pub(crate) fn after_rows(&self, row_count: usize) -> Self {
        Self {
            back: Rect::NOTHING,
            view: self.view,
            left: self.left,
            width: self.width,
            top: self.top,
            scale: self.scale,
            rows_top: self.rows_top + row_count as f32 * self.row_h,
            row_h: self.row_h,
            compact: self.compact,
        }
    }

    pub(crate) fn paint_header(&self, p: &Painter, title: &str, scope: &str) {
        let s = self.scale;
        let p = p.with_clip_rect(p.clip_rect().intersect(self.view));
        p.rect_filled(self.view, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
        paint::line(
            &p,
            pos2(self.left, self.top + 16.0 * s),
            Align2::LEFT_TOP,
            title,
            w::font_bold(24.0 * s),
            SpPalette::HIGH_EMPHASIS,
            self.width,
        );
        paint::line(
            &p,
            pos2(self.left, self.top + 48.0 * s),
            Align2::LEFT_TOP,
            scope,
            w::font(16.0 * s),
            SpPalette::GREYNEUTRAL_12,
            self.width,
        );
    }

    fn row_rect(&self, index: usize) -> Rect {
        Rect::from_min_size(
            pos2(self.left, self.rows_top + index as f32 * self.row_h),
            vec2(self.width, self.row_h),
        )
    }

    /// Deep-page adapter; the host supplies current scope and immutable
    /// evidence, never an input action. Only the same shared rows painter
    /// draws a confirmed or unavailable panel. No route is opened here.
    pub(crate) fn paint_deep_rows<'a>(
        &self,
        p: &Painter,
        page: controller_deep_bridge::DeepPage,
        current: controller_deep_bridge::ReadbackScope,
        readback: Option<&'a controller_deep_bridge::PageReadback<'a>>,
        labels: &controller_deep_bridge::PanelLabels<'a>,
    ) -> f32 {
        let rows = controller_deep_bridge::project(page, current, readback);
        self.paint_rows(p, &labels.display_rows(rows))
    }

    /// The saved configuration adapter intentionally cannot paint a live
    /// calibration result or open a configurator. Share the ordinary passive
    /// row geometry, with the saved-only source qualifier in the first row.
    pub(crate) fn paint_saved_summary(
        &self,
        p: &Painter,
        summary: controller_deep_bridge::SavedSummary<'_>,
        labels: &controller_deep_bridge::SavedSummaryLabels<'_>,
    ) -> f32 {
        self.paint_rows(p, &labels.display_rows(summary))
    }

    pub(crate) fn paint_rows(&self, p: &Painter, rows: &[(&str, impl AsRef<str>)]) -> f32 {
        let s = self.scale;
        let clip = p.clip_rect().intersect(self.view);
        for (index, (name, value)) in rows.iter().enumerate() {
            let rect = self.row_rect(index);
            let row_clip = rect.intersect(clip);
            if !row_clip.is_positive() {
                continue;
            }
            let row = p.with_clip_rect(row_clip);
            row.line_segment(
                [rect.left_bottom(), rect.right_bottom()],
                Stroke::new(s.max(1.0), SpPalette::FIELD_SEPARATOR),
            );
            let (name_y, value_y, name_width, value_width) = if self.compact {
                (4.0, 28.0, self.width, self.width)
            } else {
                (12.0, 12.0, self.width * 0.60, self.width * 0.37)
            };
            paint::line(
                &row,
                pos2(rect.left(), rect.top() + name_y * s),
                Align2::LEFT_TOP,
                name,
                w::font(16.0 * s),
                SpPalette::HIGH_EMPHASIS,
                name_width,
            );
            paint::line(
                &row,
                pos2(rect.right(), rect.top() + value_y * s),
                Align2::RIGHT_TOP,
                value.as_ref(),
                w::font(16.0 * s),
                SpPalette::GREYNEUTRAL_12,
                value_width,
            );
        }

        self.rows_top + rows.len() as f32 * self.row_h - self.top + 18.0 * s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_panel_stale_scope_paints_status_not_the_old_binding() {
        use controller_deep_bridge as bridge;
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 600.0));
        let layout = CalibrationReadbackLayout::new(view, 0.0, 1.0);
        let page = bridge::DeepPage::Configurator(bridge::ConfiguratorPage::Summary);
        let scope = bridge::ReadbackScope::Configuration {
            owner: 1, app: 42, visit: 7, revision: 8,
        };
        let current = bridge::ReadbackScope::Configuration {
            owner: 1, app: 42, visit: 7, revision: 9,
        };
        let rows = [bridge::ReadbackRow { label: "Fixture", value: bridge::ReadbackValue::Observed("Fixture entry") }];
        let snapshot = bridge::PageReadback { page, scope, rows: &rows };
        let labels = bridge::PanelLabels {
            status: "Status", empty: "Empty", missing: "Unavailable",
            stale: "Stale", unknown: "Unknown", unsupported: "Unsupported",
        };
        for (bound, expected, rejected) in [(scope, "Fixture entry", "Stale"), (current, "Stale", "Fixture entry")] {
            let ctx = egui::Context::default();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), ..Default::default()
            }, |ui| {
                layout.paint_deep_rows(ui.painter(), page, bound, Some(&snapshot), &labels);
            });
            out.textures_delta.clear();
            let text: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            }).collect();
            assert!(text.contains(&expected));
            assert!(!text.contains(&rejected));
        }
    }

    fn painted_deep_rows<'a>(
        ctx: &egui::Context,
        page: controller_deep_bridge::DeepPage,
        scope: controller_deep_bridge::ReadbackScope,
        snapshot: Option<&'a controller_deep_bridge::PageReadback<'a>>,
    ) -> (f32, Vec<String>) {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 600.0));
        let layout = CalibrationReadbackLayout::new(view, 0.0, 1.0);
        let labels = controller_deep_bridge::PanelLabels {
            status: "Status",
            empty: "Empty",
            missing: "Unavailable",
            stale: "Stale",
            unknown: "Unknown",
            unsupported: "Unsupported",
        };
        let mut height = 0.0;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(view),
                ..Default::default()
            },
            |ui| height = layout.paint_deep_rows(ui.painter(), page, scope, snapshot, &labels),
        );
        out.textures_delta.clear();
        let text = out
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        (height, text)
    }

    #[test]
    fn controller_deep_readback_all_nineteen_paint_unavailable_without_provider() {
        use controller_deep_bridge::{
            CalibrationPage as K, ConfiguratorPage as C, DeepPage, ReadbackScope,
        };
        let cfg = ReadbackScope::Configuration {
            owner: 1,
            app: 42,
            visit: 7,
            revision: 9,
        };
        let pad = ReadbackScope::Device {
            owner: 1,
            app: 42,
            visit: 7,
            instance: 3,
            observation: 9,
        };
        let configurations = [
            C::Summary, C::Preview, C::ActionSets, C::Buttons, C::Dpad, C::Triggers,
            C::Sticks, C::Touchpads, C::Gyroscopes, C::VirtualMenus,
            C::ChooseConfiguration, C::ChooseCommunity,
        ];
        let calibrations = [
            K::LeftInputs, K::RightInputs, K::Trackpads, K::Gyro, K::Sensors, K::Outputs, K::Leds,
        ];
        let pages = configurations
            .into_iter()
            .map(|p| (DeepPage::Configurator(p), cfg, pad))
            .chain(
                calibrations
                    .into_iter()
                    .map(|p| (DeepPage::Calibration(p), pad, cfg)),
            );
        let ctx = egui::Context::default();
        for (page, valid, wrong_kind) in pages {
            let (missing_h, missing) = painted_deep_rows(&ctx, page, valid, None);
            assert_eq!(missing, ["Status", "Unavailable"], "{}", page.route_id());
            let rows = [controller_deep_bridge::ReadbackRow {
                label: "Do not display",
                value: controller_deep_bridge::ReadbackValue::Observed("not current"),
            }];
            let snapshot = controller_deep_bridge::PageReadback { page, scope: wrong_kind, rows: &rows };
            let (invalid_h, invalid) = painted_deep_rows(&ctx, page, wrong_kind, Some(&snapshot));
            assert_eq!(invalid, missing, "{}", page.route_id());
            assert_eq!(invalid_h, missing_h);
        }
    }

    #[test]
    fn controller_deep_readback_repaints_device_changes_without_old_values() {
        use controller_deep_bridge::{
            CalibrationPage, DeepPage, PageReadback, ReadbackRow, ReadbackScope, ReadbackValue,
        };
        let page = DeepPage::Calibration(CalibrationPage::Gyro);
        let scope = ReadbackScope::Device {
            owner: 1,
            app: 42,
            visit: 7,
            instance: 3,
            observation: 9,
        };
        let rows = [
            ReadbackRow { label: "Sample", value: ReadbackValue::Observed("0.000 dps") },
            ReadbackRow { label: "Sensor", value: ReadbackValue::Unknown },
            ReadbackRow { label: "Output", value: ReadbackValue::Unsupported },
        ];
        let snap = PageReadback { page, scope, rows: &rows };
        let ctx = egui::Context::default();
        let (observed_h, observed) = painted_deep_rows(&ctx, page, scope, Some(&snap));
        assert_eq!(observed, ["Sample", "0.000 dps", "Sensor", "Unknown", "Output", "Unsupported"]);
        for next in [
            ReadbackScope::Device { owner: 2, app: 42, visit: 7, instance: 3, observation: 9 },
            ReadbackScope::Device { owner: 1, app: 43, visit: 7, instance: 3, observation: 9 },
            ReadbackScope::Device { owner: 1, app: 42, visit: 8, instance: 3, observation: 9 },
            ReadbackScope::Device { owner: 1, app: 42, visit: 7, instance: 4, observation: 9 },
            ReadbackScope::Device { owner: 1, app: 42, visit: 7, instance: 3, observation: 10 },
        ] {
            let (stale_h, stale) = painted_deep_rows(&ctx, page, next, Some(&snap));
            assert_eq!(stale, ["Status", "Stale"]);
            assert!(stale_h < observed_h);
        }
    }

    #[test]
    fn saved_summary_paints_actual_counts_and_never_stale_rows() {
        use controller_deep_bridge::{SavedSummary, SavedSummaryFacts, SavedSummaryLabels};
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 600.0));
        let layout = CalibrationReadbackLayout::new(rect, 0.0, 1.0);
        let labels = SavedSummaryLabels {
            status: "Status", saved_only: "Saved layout",
            runtime_status: "Runtime bindings", runtime_unverified: "Not verified",
            title: "Title", native_action_pairs: "Native action pairs", legacy_mapped_controls: "Legacy controls",
            unknown: "Unknown", missing: "Unavailable", stale: "Stale", unsupported: "Unsupported",
        };
        let ctx = egui::Context::default();
        for (summary, expected) in [
            (SavedSummary::Ready(SavedSummaryFacts { title: Some("Selected local document"),
                native_action_pairs: 2, legacy_mapped_controls: 3 }),
                vec!["Status", labels.saved_only, labels.runtime_status, labels.runtime_unverified, "Title",
                    "Selected local document", "Native action pairs", "2", "Legacy controls", "3"]),
            (SavedSummary::Stale, vec!["Status", "Stale"]),
            (SavedSummary::Missing, vec!["Status", "Unavailable"]),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() },
                |ui| { layout.paint_saved_summary(ui.painter(), summary, &labels); });
            out.textures_delta.clear();
            let actual: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) => Some(t.galley.text()),
                _ => None,
            }).collect();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn compact_calibration_rows_do_not_change_back_hit_or_overlap() {
        let view = Rect::from_min_size(pos2(25.0, 10.0), vec2(250.0, 500.0));
        let narrow = CalibrationReadbackLayout::new(view, 20.0, 1.0);
        assert!(narrow.compact);
        assert_eq!(narrow.back.top(), 98.0);
        assert_eq!(narrow.back.height(), 44.0);
        assert_eq!(narrow.row_rect(0).top(), narrow.back.bottom() + 10.0);
        assert_eq!(narrow.row_rect(0).height(), 50.0);
        assert_eq!(narrow.row_rect(0).bottom(), narrow.row_rect(1).top());
        assert!(view.contains_rect(narrow.row_rect(6)));

        let wide = CalibrationReadbackLayout::new(
            Rect::from_min_size(view.min, vec2(900.0, 700.0)),
            30.0,
            1.25,
        );
        assert!(!wide.compact);
        assert_eq!(wide.row_rect(0).height(), 52.5);
        assert_eq!(wide.back.height(), 50.0);
        assert_eq!(wide.row_rect(0).width(), 810.0);
    }
}
