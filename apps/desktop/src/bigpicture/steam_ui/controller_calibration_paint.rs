//! Calibration readback visuals. Neither the software rasterizer nor this
//! painter owns a controller, a settings snapshot, focus, or write intents.

use super::{SpPalette, paint, w};
use egui::{Align2, CornerRadius, Painter, Rect, Stroke, pos2, vec2};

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
