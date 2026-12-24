//! First M4 Performance slice: show the existing read-only thermal snapshot.

use egui::{Align2, Color32, Painter, Pos2, Rect, Stroke, Ui, pos2};
use i18n::t;
use ui::{icons, widgets as w};

use super::super::super::{
    focus::{Dir, Focus},
    input::Press,
    paint,
    steam_skin::{SpMetrics, SpPalette, SpTypography},
    steam_skin_panels::{SteamSkinPalette, paint_qam_focused_surface},
};
use super::super::primitives;

#[derive(Debug)]
pub(crate) struct PerformanceModel {
    /// Existing perf_status formatter output; do not query a sensor here.
    pub thermal_status: String,
}

/// Render one info row. The caller retains the existing QAM focus/scroll
/// registration and telemetry lifecycle. No action, sampler or setting is owned here.
pub(crate) fn draw(ui: &Ui, rect: Rect, clip: Rect, scale: f32, model: &PerformanceModel) {
    let visible = rect.intersect(clip).intersect(ui.clip_rect());
    if !visible.is_positive() {
        return;
    }
    let s = primitives::sanitize_scale(scale);
    let p = ui.painter().with_clip_rect(visible);
    let pad = (14.0 * s).min(rect.width() * 0.08);
    let x = rect.left() + pad;
    let width = (rect.width() - 2.0 * pad).max(1.0);
    paint::line(
        &p,
        pos2(x, rect.top() + 6.0 * s),
        Align2::LEFT_TOP,
        t!("Thermals"),
        w::font_medium(SpTypography::FIELD_LABEL * s),
        SpPalette::FIELD_LABEL,
        width,
    );

    let size = SpTypography::ACTIVITY_META * s;
    let value = model.thermal_status.trim();
    let value = if value.is_empty() { t!("Unavailable") } else { value };
    let fg = SpPalette::HIGH_EMPHASIS;
    let combined = p.layout_no_wrap(value.to_owned(), w::font(size), fg);
    let value_top = rect.top() + 27.0 * s;
    if combined.size().x <= width {
        p.galley(pos2(x, value_top), combined, fg);
    } else if let Some((cpu, gpu)) = value.split_once(" · ") {
        // Keep both measurements together as label/value/unit groups when the
        // pane narrows; never trade the second measurement for an ellipsis.
        let first_h = paint_value(&p, pos2(x, value_top), cpu, size, width, fg);
        paint_value(&p, pos2(x, value_top + first_h), gpu, size, width, fg);
    } else {
        paint_value(&p, pos2(x, value_top), value, size, width, fg);
    }

    let ppp = ui.ctx().pixels_per_point().max(1.0);
    let sep_y = ((rect.bottom() * ppp - 0.55).floor() + 0.5) / ppp;
    p.line_segment(
        [pos2(rect.left(), sep_y), pos2(rect.right(), sep_y)],
        Stroke::new(1.0 / ppp, SpPalette::FIELD_SEPARATOR),
    );
}

fn paint_value(p: &Painter, pos: Pos2, value: &str, size: f32, width: f32, color: Color32) -> f32 {
    let mut line = p.layout_no_wrap(value.to_owned(), w::font(size), color);
    let measured = line.size().x;
    if measured > width {
        let fit = (width / measured).clamp(0.72, 1.0);
        line = p.layout_no_wrap(value.to_owned(), w::font(size * fit), color);
    }
    let height = line.size().y;
    p.galley(pos, line, color);
    height
}

/// Values already resolved by the host telemetry panel. No sampling here.
pub(crate) struct BatteryHero<'a> {
    pub percent: Option<u8>,
    pub full: bool,
    pub charging: bool,
    pub fault: bool,
    pub detail: &'a str,
    /// Prioritize the complete power/temperature pair when the full battery status will not fit.
    pub compact_detail: Option<&'a str>,
}

impl BatteryHero<'_> {
    fn visual(&self) -> (String, Option<f32>, Color32, bool) {
        let percent = self.percent.map(|p| p.min(100));
        let low = percent.is_some_and(|p| p <= 15);
        let full = self.full && !self.fault && percent.is_none_or(|p| p >= 95);
        let primary = if self.fault {
            t!("Battery fault").to_owned()
        } else if full {
            t!("Fully charged").to_owned()
        } else if let Some(p) = percent {
            format!("{p}%")
        } else if self.charging {
            t!("Charging").to_owned()
        } else {
            t!("Unavailable").to_owned()
        };
        let color = if self.fault || low {
            SpPalette::DESTRUCTIVE_RED
        } else if full || self.charging {
            SpPalette::FRIEND_IN_GAME
        } else {
            SpPalette::HIGH_EMPHASIS
        };
        let fraction = percent.map(|p| f32::from(p) * 0.01).or(full.then_some(1.0));
        (primary, fraction, color, (full || self.charging) && !self.fault)
    }
}

/// Native Steam Performance starts with a prominent, flat battery summary.
/// This painter uses the existing read-only row; it does not own focus or actions.
pub(crate) fn draw_battery_hero(
    ui: &Ui,
    rect: Rect,
    clip: Rect,
    scale: f32,
    focused: bool,
    model: &BatteryHero<'_>,
) {
    let visible = rect.intersect(clip).intersect(ui.clip_rect());
    if !primitives::rect_is_finite(rect) || !visible.is_positive() {
        return;
    }
    let s = primitives::sanitize_scale(scale);
    let p = ui.painter().with_clip_rect(visible);
    if focused {
        paint_qam_focused_surface(&p, rect, egui::CornerRadius::ZERO, s);
    }
    let (primary, fraction, fill, charging) = model.visual();
    // o-70 measured a 43x76px battery outline (including its tip) in
    // the 510px body; R10 painted 27x49px. Interpolate only the ink in
    // this QAM row. A compact or zoomed pane keeps the original fit.
    let native_mix = ((rect.width() / (300.0 * s) - 1.0) / 0.135).clamp(0.0, 1.0);
    let outer_pad = ((7.0 - 5.5 * native_mix) * s).min(rect.width() * 0.10);
    let width = ((18.0 + 10.5 * native_mix) * s).min(rect.width() * 0.18);
    let height = ((30.0 + 18.0 * native_mix) * s).min(rect.height() * (0.58 + 0.18 * native_mix));
    let tip_h = (2.5 * s).min(height * 0.24);
    let lift = ((1.0 - 8.0 * native_mix) * s).max((height - rect.height()) * 0.5 + tip_h);
    let icon = Rect::from_center_size(
        pos2(rect.left() + outer_pad + width * 0.5, rect.center().y + lift),
        egui::vec2(width, height),
    );
    let rim = ((1.25 + 0.85 * native_mix) * s).min(width.min(height) * 0.18);
    p.rect_stroke(icon, 1.0, Stroke::new(rim, SpPalette::HIGH_EMPHASIS), egui::StrokeKind::Inside);
    let tip = Rect::from_center_size(
        pos2(icon.center().x, icon.top() - (1.25 * s).min(height * 0.12)),
        egui::vec2(width * 0.45, tip_h),
    );
    p.rect_filled(tip, 0.0, SpPalette::HIGH_EMPHASIS);
    let well = icon.shrink(2.0 * rim);
    if let Some(level) = fraction.filter(|&level| level > 0.0) {
        let top = well.bottom() - level * well.height();
        p.rect_filled(
            Rect::from_min_max(pos2(well.left(), top), well.max),
            0.0,
            fill,
        );
    }
    if charging && height >= 17.0 {
        let c = icon.center();
        let line = Stroke::new(1.25 * s, SpPalette::FOCUS_INK);
        p.line(
            vec![
                c + egui::vec2(2.5, -6.0) * s,
                c + egui::vec2(-2.5, 0.0) * s,
                c + egui::vec2(2.0, 0.0) * s,
                c + egui::vec2(-2.5, 6.0) * s,
            ],
            line,
        );
    }
    let x = icon.right() + ((11.0 + 2.5 * native_mix) * s).min(rect.width() * 0.1);
    let w = (rect.right() - outer_pad - x).max(1.0);
    let title_y = rect.top() + (5.0 - 3.0 * native_mix) * s;
    let detail_y = rect.top() + (43.0 + 6.0 * native_mix) * s;
    let ink = if model.fault || model.percent.is_some_and(|p| p <= 15) {
        SpPalette::DESTRUCTIVE_RED
    } else {
        SpPalette::HIGH_EMPHASIS
    };
    let mut title_size = (28.0 + 12.0 * native_mix) * s;
    if native_mix > 0.0 {
        // Fit localized status text without trading away the real readback
        // below it (percent, charge state and reported temperature).
        let title = p.layout_no_wrap(primary.clone(), w::font_medium(title_size), ink);
        let fit = (w / title.size().x.max(1.0))
            .min((detail_y - title_y - s).max(1.0) / title.size().y.max(1.0))
            .min(1.0);
        title_size = (title_size * fit).max(28.0 * s);
    }
    paint::line(
        &p, pos2(x, title_y), Align2::LEFT_TOP, &primary,
        w::font_medium(title_size), ink, w,
    );
    if model.detail != primary {
        let font = w::font(13.0 * s);
        let color = SpPalette::GREYNEUTRAL_12;
        let full = p.layout_no_wrap(model.detail.to_owned(), font.clone(), color);
        if full.size().x > w && let Some(metrics) = model.compact_detail {
            // Both measurements and their no-break units stay in one galley.
            let compact = p.layout_no_wrap(metrics.to_owned(), font, color);
            let fit = (w / compact.size().x.max(1.0)).min(1.0);
            let line = p.layout_no_wrap(metrics.to_owned(), w::font(13.0 * s * fit), color);
            p.galley(pos2(x, detail_y), line, color);
        } else {
            paint::line(&p, pos2(x, detail_y), Align2::LEFT_TOP, model.detail, font, color, w);
        }
    }
    p.hline(rect.x_range(), rect.bottom() - 0.5 * s, Stroke::new(s, SpPalette::FIELD_SEPARATOR));
}

/// Read-only row kinds, using existing resolved host values and stable host IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadoutKind {
    AppliedProfile,
    SystemDraw,
    GlobalProfile,
    PerGameProfile,
    Battery,
    NativeFps,
    OutputFps,
    FrameGeneration,
    Compositor,
    DirectScanout,
}

pub(crate) struct PerformanceReadout<'a> {
    pub kind: ReadoutKind,
    pub value: &'a str,
    pub alert: bool,
}

/// Paint one already-present row. The caller still owns Focus registration,
/// the sampled/unknown state, battery ETA notes and every refresh/action.
pub(crate) fn draw_readout(
    ui: &Ui,
    rect: Rect,
    clip: Rect,
    scale: f32,
    focused: bool,
    model: &PerformanceReadout<'_>,
) {
    use ReadoutKind as K;
    let Some(visible) = super::rail::visible_row(rect, clip, ui.clip_rect()) else { return };
    let (icon, label) = match model.kind {
        K::AppliedProfile => (icons::SLIDERS, t!("Armada profile readback")),
        K::SystemDraw => (icons::LIGHTNING, t!("System draw (estimate)")),
        K::GlobalProfile => (icons::GLOBE, t!("Active profile")),
        K::PerGameProfile => (icons::SLIDERS, t!("Active profile")),
        K::Battery => (icons::LIGHTNING, t!("Battery")),
        K::FrameGeneration => (icons::SPARKLE, crate::bigpicture::quick_access::framegen_status::framegen_row_label()),
        K::NativeFps => (icons::CHART_BAR, t!("Native FPS")),
        K::OutputFps => (icons::CHART_BAR, t!("Output FPS")),
        K::Compositor => (icons::STACK, t!("Compositor")),
        K::DirectScanout => (icons::EYE, t!("Direct scanout")),
    };
    let s = primitives::sanitize_scale(scale);
    let p = ui.painter().with_clip_rect(visible);
    let palette = SteamSkinPalette::steam_deck_dark();
    let (bg, title_fg, value_fg, icon_fg) = if focused {
        (
            palette.focus_fill,
            palette.focus_subtext,
            palette.focus_text,
            palette.focus_text,
        )
    } else {
        let value_fg = if model.alert {
            SpPalette::DESTRUCTIVE_RED
        } else {
            SpPalette::HIGH_EMPHASIS
        };
        let icon_fg = if model.alert {
            SpPalette::DESTRUCTIVE_RED
        } else if model.kind == K::PerGameProfile {
            SpPalette::FRIEND_IN_GAME
        } else {
            SpPalette::BLUE_8
        };
        (
            palette.value_pill_bg,
            SpPalette::FIELD_LABEL,
            value_fg,
            icon_fg,
        )
    };
    p.rect_filled(rect, primitives::corner_radius(2.0 * s), bg);
    p.text(
        rect.left_center() + egui::vec2(22.0 * s, 0.0),
        Align2::CENTER_CENTER,
        icon,
        w::font(20.0 * s),
        icon_fg,
    );
    let left = rect.left() + (42.0 * s).min(rect.width() * 0.25);
    let width = (rect.right() - 10.0 * s - left).max(1.0);
    let font_size = SpTypography::ACTIVITY_META * s;
    let title_width = paint::text_width(&p, label, w::font_semibold(font_size));
    let value_width = paint::text_width(&p, model.value, w::font_medium(font_size));
    if !model.value.contains('\n') && inline_readout(width, title_width, value_width, s) {
        let y = rect.center().y;
        paint::line(&p, pos2(left, y), Align2::LEFT_CENTER, label,
            w::font_semibold(font_size), title_fg, width - value_width - 8.0*s);
        paint::line(&p, pos2(left + width, y), Align2::RIGHT_CENTER, model.value,
            w::font_medium(font_size), value_fg, value_width + 1.0);
        return;
    }
    paint::line(
        &p,
        pos2(left, rect.top() + 7.0 * s),
        Align2::LEFT_TOP,
        label,
        w::font_semibold(stacked_label_size(font_size, width, title_width)),
        title_fg,
        width,
    );
    paint::wrapped(
        &p,
        pos2(left, rect.top() + 28.0 * s),
        model.value,
        w::font_medium(SpTypography::ACTIVITY_META * s),
        value_fg,
        width,
        2,
    );
}

fn stacked_label_size(size: f32, available: f32, measured: f32) -> f32 {
    size * (available / measured.max(1.0)).clamp(0.78, 1.0)
}

fn inline_readout(available: f32, label: f32, value: f32, scale: f32) -> bool {
    label + value + 12.0 * scale <= available
}

fn preset_preview_scale(screen: Rect, scale: f32) -> Option<f32> {
    if !primitives::rect_is_finite(screen) {
        return None;
    }
    // Match the shared picker's header + list padding and 85% height
    // budget. Preserve at least one *whole* row so compact-window
    // traversal cannot hide Cancel behind the read-only header.
    let chrome = 64.0;
    let min_row = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, 0.5);
    let height = screen.height() * 0.85;
    let s = primitives::sanitize_scale(scale)
        .min(height / (chrome + SpMetrics::FIELD_ROW_HEIGHT))
        .min((height - min_row) / chrome);
    (s >= 0.5 && screen.width() * 0.90 - 16.0 * s >= min_row).then_some(s)
}

/// Native centered preset browser. The provider supplies the current value;
/// browsing never returns a selection to the profile or hardware writer.
#[derive(Default)]
pub(crate) struct PresetPreview {
    checked: Option<usize>,
    focus: Focus,
    dir: Option<Dir>,
    confirm: bool,
}

impl PresetPreview {
    pub(crate) fn open(&mut self, checked: usize) {
        *self = Self { checked: Some(checked), ..Default::default() };
    }

    pub(crate) fn is_open(&self) -> bool {
        self.checked.is_some()
    }

    pub(crate) fn dismiss(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn input(&mut self, press: Press) {
        match press {
            Press::Move(dir @ (Dir::Up | Dir::Down)) => {
                self.dir = Some(dir);
                self.confirm = false;
            }
            Press::A => self.confirm = self.dir.is_none(),
            _ => {}
        }
    }

    pub(crate) fn draw(&mut self, ui: &Ui, screen: Rect, scale: f32, presets: [&str; 3]) -> bool {
        let Some(checked) = self.checked else { return false; };
        let Some(scale) = preset_preview_scale(screen, scale) else {
            self.dismiss();
            return true;
        };
        let [eco, balanced, performance] = presets;
        let options = [eco, balanced, performance, t!("Cancel")];
        self.focus.begin(ui, self.dir.take(), std::mem::take(&mut self.confirm));
        let outcome = primitives::sp_dropdown_overlay(
            ui, &mut self.focus, screen, t!("Read-only"), &options, checked, scale,
        );
        // Pressing A on a preset never silently substitutes for an explicit
        // change. Only the separate Cancel option or outside/Back dismisses.
        if matches!(outcome, primitives::SpDropdownOutcome::Selected(3) | primitives::SpDropdownOutcome::Cancelled) {
            self.dismiss();
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use egui::{Id, Pos2, Shape, vec2};

    use super::*;

    #[test]
    fn preset_browser_only_dismisses_and_does_not_change_the_checked_preset() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1024., 640.));
        let mut menu = PresetPreview::default();
        menu.open(1);
        let frame = |menu: &mut PresetPreview, input: Option<Press>| {
            if let Some(input) = input {
                menu.input(input);
            }
            let mut closed = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                closed = menu.draw(ui, screen, 1.0, ["Eco", "Balanced", "Performance"]);
            });
            out.textures_delta.clear();
            closed
        };
        assert!(!frame(&mut menu, None));
        assert!(!frame(&mut menu, Some(Press::Move(Dir::Down))));
        assert!(!frame(&mut menu, Some(Press::A)));
        assert_eq!(menu.checked, Some(1));
        assert!(!frame(&mut menu, Some(Press::Move(Dir::Down))));
        assert!(frame(&mut menu, Some(Press::A)));
        assert!(!menu.is_open());
    }

    #[test]
    fn preset_browser_keeps_cancel_reachable_in_a_short_view() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(420.0, 180.0));
        assert!(preset_preview_scale(screen, 3.0).is_some_and(|s| s < 3.0));
        let mut menu = PresetPreview::default();
        menu.open(1);
        let frame = |menu: &mut PresetPreview, screen, input| {
            if let Some(input) = input {
                menu.input(input);
            }
            let mut closed = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                closed = menu.draw(ui, screen, 3.0, ["Eco", "Balanced", "Performance"]);
            });
            out.textures_delta.clear();
            closed
        };
        assert!(!frame(&mut menu, screen, None));
        assert!(!frame(&mut menu, screen, Some(Press::Move(Dir::Down))));
        assert!(!frame(&mut menu, screen, Some(Press::A)));
        assert_eq!(menu.checked, Some(1));
        assert!(!frame(&mut menu, screen, Some(Press::Move(Dir::Down))));
        assert!(frame(&mut menu, screen, Some(Press::A)));
        assert!(!menu.is_open());

        let too_short = Rect::from_min_size(Pos2::ZERO, vec2(420.0, 50.0));
        menu.open(1);
        assert!(frame(&mut menu, too_short, None));
        assert!(!menu.is_open());
    }

    #[test]
    fn wave35a_localized_label_fits_before_elision_without_shrinking_short_labels() {
        assert_eq!(stacked_label_size(16., 200., 100.), 16.);
        assert!((stacked_label_size(16., 90., 100.) - 14.4).abs() < 0.001);
        assert!(stacked_label_size(16., 80., 500.) > 12.);
    }

    #[test]
    fn w25_readout_uses_inline_only_when_both_complete_strings_fit() {
        for s in [0.85, 1.0, 1.5] {
            assert!(inline_readout(202.0*s, 110.0*s, 79.0*s, s));
            assert!(!inline_readout(200.0*s, 110.0*s, 79.0*s, s));
        }
    }

    #[test]
    fn w41a_battery_focus_frame_is_inside_the_unchanged_hero_rect() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920., 1080.));
        let s = 1.495;
        let rect = Rect::from_min_size(pos2(1380., 224.), vec2(509.2, 66.0 * s));
        for focused in [false, true] {
            let ctx = egui::Context::default();
            let mut fonts = egui::FontDefinitions::default();
            let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
            fonts.families.insert(w::font_medium(14.).family, fallback);
            ctx.set_fonts(fonts);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                draw_battery_hero(ui, rect, rect, s, focused, &BatteryHero {
                    percent: Some(75), full: false, charging: false, fault: false, detail: "75%", compact_detail: None,
                });
            });
            out.textures_delta.clear();
            let mut fills = 0;
            let mut edges = 0;
            for entry in &out.shapes {
                let Shape::Rect(r) = &entry.shape else { continue };
                if r.fill == SpPalette::GREYNEUTRAL_8 && r.rect == rect {
                    fills += 1;
                }
                if r.rect == rect && r.stroke.width > 0.0 && r.stroke.color == SpPalette::FOCUS_BG {
                    assert_eq!(r.stroke.width, (2.0 * s).max(1.5));
                    assert_eq!(r.stroke_kind, egui::StrokeKind::Inside);
                    assert_eq!(r.corner_radius, egui::CornerRadius::ZERO);
                    assert!(entry.clip_rect.contains_rect(rect));
                    edges += 1;
                }
            }
            assert_eq!((fills, edges), if focused { (1, 1) } else { (0, 0) });
        }
    }

    #[test]
    fn w13_battery_hero_does_not_turn_unknown_or_faults_into_a_full_battery() {
        let mut model = BatteryHero { percent: None, full: false, charging: false, fault: false, detail: "", compact_detail: None };
        let (label, fraction, color, lightning) = model.visual();
        assert_eq!(label, t!("Unavailable"));
        assert_eq!(fraction, None);
        assert_ne!(color, SpPalette::FRIEND_IN_GAME);
        assert!(!lightning);
        model.full = true;
        assert_eq!(model.visual().0, t!("Fully charged"));
        assert_eq!(model.visual().1, Some(1.0));
        model.percent = Some(8);
        let (label, fraction, color, _) = model.visual();
        assert_eq!(label, "8%");
        assert!((fraction.unwrap() - 0.08).abs() < 0.0001);
        assert_eq!(color, SpPalette::DESTRUCTIVE_RED);
        model.fault = true;
        let (label, _, color, lightning) = model.visual();
        assert_eq!(label, t!("Battery fault"));
        assert_eq!(color, SpPalette::DESTRUCTIVE_RED);
        assert!(!lightning);
    }

    #[test]
    fn w13_battery_hero_paints_real_summary_and_secondary_readback_without_clipping() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 680.0));
        let pane = Rect::from_min_size(Pos2::new(290.0, 90.0), vec2(450.0, 99.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            draw_battery_hero(ui, pane, pane, 1.5, false, &BatteryHero {
                percent: Some(100), full: true, charging: false, fault: false, detail: "100%  35 C", compact_detail: None,
            });
        });
        out.textures_delta.clear();
        let mut labels = Vec::new();
        for s in &out.shapes {
            if let Shape::Text(sh) = &s.shape {
                labels.push(sh.galley.text());
                assert!(s.clip_rect.expand(0.01).contains_rect(Rect::from_min_size(sh.pos, sh.galley.size())));
            }
        }
        assert!(labels.contains(&t!("Fully charged")));
        assert!(labels.contains(&"100%  35 C"));
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, Shape::Rect(shape) if shape.fill == SpPalette::FRIEND_IN_GAME)));
    }

    #[test]
    fn w22_qam_battery_hero_scales_ink_without_reflow_or_losing_readback() {
        let s = 1.495;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let status = "100%  35 C";
        for (width, is_wide) in [(509.2, true), (300.0 * s, false), (155.0, false)] {
            let rect = Rect::from_min_size(pos2(1380.4, 224.51), vec2(width, 66.0 * s));
            let ctx = egui::Context::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                draw_battery_hero(ui, rect, rect, s, false, &BatteryHero {
                    percent: Some(100), full: true, charging: false, fault: false, detail: status, compact_detail: None,
                });
            });
            out.textures_delta.clear();
            let shell = out.shapes.iter().find_map(|entry| match &entry.shape {
                Shape::Rect(r) if r.stroke.color == SpPalette::HIGH_EMPHASIS => Some(r.rect),
                _ => None,
            }).expect("read-only battery shell painted");
            let tip = out.shapes.iter().find_map(|entry| match &entry.shape {
                Shape::Rect(r) if r.fill == SpPalette::HIGH_EMPHASIS && r.rect.bottom() <= shell.top() + 0.01 => Some(r.rect),
                _ => None,
            }).expect("battery tip preserved");
            let icon = shell.union(tip);
            assert!(rect.expand(0.01).contains_rect(icon));
            let text = |label| out.shapes.iter().find_map(|entry| match &entry.shape {
                Shape::Text(t) if t.galley.text() == label => Some(Rect::from_min_size(t.pos, t.galley.size())),
                _ => None,
            }).expect("real charge status and secondary readback remain visible");
            let primary = text(t!("Fully charged"));
            let secondary = text(status);
            assert!(rect.expand(0.01).contains_rect(primary));
            assert!(rect.expand(0.01).contains_rect(secondary));
            assert!(primary.bottom() <= secondary.top() + 0.01);
            if is_wide {
                assert!((41.0..=44.5).contains(&icon.width()));
                assert!((73.0..=77.0).contains(&icon.height()));
                assert!(primary.height() >= 51.0);
            } else {
                assert!((icon.width() - 18.0 * s).abs() < 0.01);
                assert!((icon.height() - 32.5 * s).abs() < 0.01);
            }
        }
    }

    fn has_full_visible_text(shape: &Shape, clip: Rect, expected: &str) -> bool {
        match shape {
            Shape::Text(text) => {
                text.galley.job.text == expected
                    && !text.galley.elided
                    && clip.contains_rect(Rect::from_min_size(text.pos, text.galley.size()))
            }
            Shape::Vec(children) => children
                .iter()
                .any(|child| has_full_visible_text(child, clip, expected)),
            _ => false,
        }
    }

    #[test]
    fn narrow_qam_hero_keeps_live_watts_and_pack_temperature_together() {
        let ctx = egui::Context::default();
        let pane = Rect::from_min_size(Pos2::ZERO, vec2(155.0, 70.0));
        let pair = "↑7.4\u{00a0}W · 32.1\u{00a0}°C";
        let detail = format!("80% · {} · {pair} · 2h 05m", t!("Charging"));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(pane), ..Default::default() }, |ui| {
            draw_battery_hero(ui, pane, pane, 1.0, false, &BatteryHero {
                percent: Some(80), full: false, charging: true, fault: false,
                detail: &detail, compact_detail: Some(pair),
            });
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|item| has_full_visible_text(&item.shape, item.clip_rect, pair)));
    }

    #[test]
    fn narrow_full_battery_hero_keeps_external_input_and_temperature_visible() {
        let ctx = egui::Context::default();
        let pane = Rect::from_min_size(Pos2::ZERO, vec2(155.0, 70.0));
        let pair = "4.9\u{00a0}W · 32.0\u{00a0}°C";
        let detail = format!("100% · {} · {pair}", t!("Fully charged"));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(pane), ..Default::default() }, |ui| {
            draw_battery_hero(ui, pane, pane, 1.0, false, &BatteryHero {
                percent: Some(100), full: true, charging: false, fault: false,
                detail: &detail, compact_detail: Some(pair),
            });
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|item| has_full_visible_text(&item.shape, item.clip_rect, pair)));
    }

    #[test]
    fn m4_performance_uses_injected_thermal_status_without_registering_an_action() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let rect = Rect::from_min_size(Pos2::new(320.0, 100.0), vec2(252.0, 66.0));
        let row_id = Id::unique(("bp-qa", "perf-thermals"));
        for thermal_status in ["CPU 48.3 °C · GPU 52.4 °C", t!("Unavailable")] {
            let ctx = egui::Context::default();
            let model = PerformanceModel {
                thermal_status: thermal_status.to_owned(),
            };
            let frame = |clip| {
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ui| draw(ui, rect, clip, 1.0, &model),
                )
            };

            let mut visible = frame(screen);
            assert!(visible.shapes.iter().any(|item| has_full_visible_text(
                &item.shape,
                item.clip_rect,
                thermal_status
            )));
            assert!(
                ctx.read_response(row_id).is_none(),
                "the renderer must not add a second, actionable row"
            );
            visible.textures_delta.clear();

            let mut clipped = frame(Rect::NOTHING);
            assert!(!clipped.shapes.iter().any(|item| has_full_visible_text(
                &item.shape,
                item.clip_rect,
                thermal_status
            )));
            clipped.textures_delta.clear();
        }
    }

    #[test]
    fn m4_performance_narrow_thermals_keep_both_complete_value_groups() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let rect = Rect::from_min_size(Pos2::new(320.0, 100.0), vec2(116.0, 66.0));
        let ctx = egui::Context::default();
        let model = PerformanceModel {
            thermal_status: "CPU 48.3 °C · GPU 52.4 °C".to_owned(),
        };
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| draw(ui, rect, screen, 1.0, &model),
        );
        for value in ["CPU 48.3 °C", "GPU 52.4 °C"] {
            assert!(
                output.shapes.iter().any(|item| has_full_visible_text(
                    &item.shape,
                    item.clip_rect,
                    value
                )),
                "missing or clipped temperature group: {value}"
            );
        }
        output.textures_delta.clear();
    }

    #[test]
    fn m4_performance_readouts_keep_profile_values_and_capability_truth_without_actions() {
        use ReadoutKind as K;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let status_rect = Rect::from_min_size(Pos2::new(320.0, 100.0), vec2(252.0, 66.0));
        let scope_rect = Rect::from_min_size(status_rect.min, vec2(252.0, 64.0));
        for (row, rect, kind, value, alert) in [
            (
                "perf-profile-scope",
                scope_rect,
                K::GlobalProfile,
                "Global profile",
                false,
            ),
            (
                "perf-profile-scope",
                scope_rect,
                K::PerGameProfile,
                "Per-game · Fixture (\x2342)",
                false,
            ),
            (
                "perf-battery",
                status_rect,
                K::Battery,
                "4% · Discharging",
                true,
            ),
            (
                "perf-battery",
                status_rect,
                K::Battery,
                "Unavailable",
                false,
            ),
            ("perf-compositor", status_rect, K::Compositor, "Sway", false),
            (
                "perf-scanout",
                status_rect,
                K::DirectScanout,
                "Virtual output",
                false,
            ),
            (
                "perf-scanout",
                status_rect,
                K::DirectScanout,
                "No presentation feedback",
                false,
            ),
        ] {
            for focused in [false, true] {
                let ctx = egui::Context::default();
                let model = PerformanceReadout { kind, value, alert };
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ui| draw_readout(ui, rect, screen, 1.0, focused, &model),
                );
                assert!(
                    output.shapes.iter().any(|item| has_full_visible_text(
                        &item.shape,
                        item.clip_rect,
                        value
                    )),
                    "{row} dropped host value {value:?}"
                );
                assert!(ctx.read_response(Id::unique(("bp-qa", row))).is_none());
                output.textures_delta.clear();
            }
        }
    }
}
