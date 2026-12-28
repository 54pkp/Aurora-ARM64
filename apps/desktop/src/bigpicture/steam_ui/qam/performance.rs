//! Native QAM Performance read-only summary and diagnostic painters.

use egui::{Align2, Color32, Painter, Pos2, Rangef, Rect, Ui, pos2};
use i18n::t;
use ui::{icons, widgets as w};

use super::super::super::{
    focus::{Dir, Focus},
    input::Press,
    paint,
    steam_skin::{SpMetrics, SpPalette, SpTypography},
    steam_skin_panels::{SteamSkinPalette, paint_qam_focused_surface},
};
use super::panel_paint::{BatterySummary, QamPalette, paint_battery_summary};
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
    let sep_h = (1.0 * s).max(1.0 / ppp);
    p.rect_filled(
        Rect::from_min_max(pos2(rect.left(), rect.bottom() - sep_h), rect.max),
        0.0,
        SpPalette::FIELD_SEPARATOR,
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

/// Exact kernel frequency formatting. Do not round a sparse/nonintegral
/// OPP to a managed integer-MHz target or display a provider target as cur_freq.
pub(crate) fn gpu_hz_label(hz: u64) -> String {
    let whole = hz / 1_000_000;
    let fraction = hz % 1_000_000;
    if fraction == 0 { format!("{whole} MHz") }
    else {
        let decimal = format!("{fraction:06}");
        format!("{whole}.{} MHz", decimal.trim_end_matches('0'))
    }
}

/// Only an exact legal value has a notch. A saved candidate which is not in
/// the newly observed set remains a candidate, never an automatically rounded write.
pub(crate) fn gpu_exact_notch(legal_mhz: &[u16], candidate: u16) -> Option<usize> {
    if legal_mhz.is_empty() || legal_mhz.iter().any(|&mhz| mhz == 0)
        || legal_mhz.windows(2).any(|pair| pair[0] >= pair[1]) { return None; }
    legal_mhz.binary_search(&candidate).ok()
}
pub(crate) fn gpu_notch_target(legal_mhz: &[u16], index: usize) -> Option<u16> {
    let value = *legal_mhz.get(index)?;
    (gpu_exact_notch(legal_mhz, value) == Some(index)).then_some(value)
}

/// Values already resolved by the host telemetry panel. No sampling here.
pub(crate) struct BatteryHero {
    pub percent: Option<u8>,
    pub full: bool,
    pub charging: bool,
    pub fault: bool,
}

impl BatteryHero {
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
            QamPalette::BATTERY_GREEN
        } else {
            QamPalette::WHITE
        };
        let fraction = if self.fault {
            None
        } else {
            percent.map(|p| f32::from(p) * 0.01).or(full.then_some(1.0))
        };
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
    model: &BatteryHero,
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
    let ink = if model.fault || model.percent.is_some_and(|p| p <= 15) {
        SpPalette::DESTRUCTIVE_RED
    } else {
        QamPalette::WHITE
    };
    // DrawerRows already insets the content rect. Don't add a second left pad,
    // move any host target, or paint a diagnostics line in the main view.
    let ancestor = clip.intersect(ui.clip_rect());
    paint_battery_summary(
        &ui.painter().with_clip_rect(ancestor),
        rect,
        Rangef::new(rect.left(), rect.right()),
        s,
        &BatterySummary { label: &primary, level: fraction, fill, ink, lightning: charging },
    );
}

/// Keep the allocated layout row and its outer breathing space separate
/// from the actual mode-switch face (reference: a 40-point button).
pub(crate) const VIEW_MODE_ROW_HEIGHT: f32 = 48.0;
const VIEW_MODE_FACE_HEIGHT: f32 = 40.0;

/// The same rect is used for focus, pointer/touch clipping and painting.
/// Offscreen faces remain navigable by the host, never by a larger hit row.
pub(crate) fn view_mode_button_face(row: Rect, scale: f32) -> Option<Rect> {
    if !primitives::rect_is_finite(row) || !row.is_positive() { return None; }
    let s = primitives::sanitize_scale(scale);
    let height = (VIEW_MODE_FACE_HEIGHT * s).min(row.height());
    Some(Rect::from_center_size(row.center(), egui::vec2(row.width(), height)))
}

/// The mode switch owns no state; the host retains the stable focus item.
/// The caller passes the actual face, not the allocated layout rectangle.
pub(crate) fn draw_view_mode_button(ui: &Ui, face: Rect, clip: Rect, scale: f32, focused: bool, label: &str) {
    let visible = face.intersect(clip).intersect(ui.clip_rect());
    if !primitives::rect_is_finite(face) || !visible.is_positive() { return; }
    let s = primitives::sanitize_scale(scale);
    let p = ui.painter().with_clip_rect(visible);
    let palette = SteamSkinPalette::steam_deck_dark();
    p.rect_filled(face, paint::radius(2.0 * s), if focused { palette.focus_fill } else { palette.value_pill_bg });
    let ink = if focused { egui::Color32::from_rgb(23, 27, 32) } else { SpPalette::HIGH_EMPHASIS };
    paint::line(&p, face.center(), Align2::CENTER_CENTER, label,
        w::font_medium(SpTypography::FIELD_LABEL * s), ink, (face.width() - 12.0 * s).max(1.0));
}

/// Reserve a right-side passive information badge before laying out the
/// localized heading; never let its shape overlap title glyphs or the divider.
fn performance_title_parts(rect: Rect, scale: f32) -> (Rect, Option<Rect>) {
    let s = primitives::sanitize_scale(scale);
    let badge_width = 22.0 * s;
    let gap = 6.0 * s;
    if rect.width() <= badge_width + gap + 1.0 || rect.height() < 18.0 * s {
        return (rect, None);
    }
    let badge = Rect::from_min_max(pos2(rect.right() - badge_width, rect.top()), rect.right_bottom());
    let title = Rect::from_min_max(rect.min, pos2(badge.left() - gap, rect.bottom()));
    (title, Some(badge))
}

/// Performance settings' reference info graphic is decoration alongside the
/// existing explanatory rows. It has no separate widget, ID, or action.
pub(crate) fn draw_performance_settings_title(ui: &Ui, rect: Rect, clip: Rect, scale: f32, title: &str) {
    let visible = rect.intersect(clip).intersect(ui.clip_rect());
    if !primitives::rect_is_finite(rect) || !visible.is_positive() { return; }
    let s = primitives::sanitize_scale(scale);
    let p = ui.painter().with_clip_rect(visible);
    let (title_rect, badge) = performance_title_parts(rect, s);
    primitives::sp_section_header(&p, title_rect, title, s);
    let hairline_y = (rect.bottom() - s).max(rect.top());
    p.line_segment([pos2(rect.left(), hairline_y), pos2(rect.right(), hairline_y)],
        egui::Stroke::new(s, SpPalette::FIELD_SEPARATOR));
    if let Some(badge) = badge {
        let center = badge.center();
        let radius = 8.75 * s;
        let dark = Color32::from_rgb(17, 23, 30);
        let badge_clip = badge.intersect(visible);
        if !badge_clip.is_positive() { return; }
        let painter = p.with_clip_rect(badge_clip);
        painter.circle_filled(center, radius, SpPalette::HIGH_EMPHASIS);
        painter.circle_filled(center + egui::vec2(0.0, -4.0 * s), 1.35 * s, dark);
        painter.line_segment([center + egui::vec2(0.0, -0.5 * s), center + egui::vec2(0.0, 4.5 * s)],
            egui::Stroke::new(2.5 * s, dark));
    }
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
    fn w17_mode_switch_face_excludes_layout_margins_at_all_scales() {
        for s in [0.85_f32, 1.0, 1.5] {
            let row = Rect::from_min_size(pos2(20., 100.), vec2(160., VIEW_MODE_ROW_HEIGHT * s));
            let face = view_mode_button_face(row, s).unwrap();
            assert!(face.center().distance(row.center()) < 0.001);
            assert!((face.height() - 40.0 * s).abs() < 0.001);
            assert_eq!(face.left(), row.left());
            assert_eq!(face.right(), row.right());
            assert!(!face.contains(pos2(row.center().x, row.top() + s)));
            assert!(!face.contains(pos2(row.center().x, row.bottom() - s)));
            let viewport = Rect::from_min_max(row.min, pos2(row.right(), face.center().y));
            let visible = face.intersect(viewport);
            assert!((visible.height() - 20.0 * s).abs() < 0.001);
            assert!(!visible.contains(pos2(face.center().x, face.bottom() - s)));
        }
        assert!(view_mode_button_face(Rect::NOTHING, 1.0).is_none());
    }

    #[test]
    fn w17_performance_heading_reserves_hint_without_overlap() {
        for s in [0.85_f32, 1.0, 1.5] {
            let rect = Rect::from_min_size(pos2(0., 0.), vec2(160., 26. * s));
            let (title, badge) = performance_title_parts(rect, s);
            let badge = badge.unwrap();
            assert!(rect.contains_rect(title) && rect.contains_rect(badge));
            assert!(!title.intersects(badge));
            assert!((badge.left() - title.right() - 6. * s).abs() < 0.001);
            assert!((badge.width() - 22. * s).abs() < 0.001);
            let tiny = Rect::from_min_size(rect.min, vec2(12. * s, rect.height()));
            assert_eq!(performance_title_parts(tiny, s), (tiny, None));
        }
    }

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
                    percent: Some(75), full: false, charging: false, fault: false,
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
        let mut model = BatteryHero { percent: None, full: false, charging: false, fault: false };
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
    fn w06_battery_summary_matches_scale_and_keeps_diagnostics_out_of_primary() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for width in [382.0, 155.0] {
            let ctx = egui::Context::default();
            let scale = 1.42;
            let pane = Rect::from_min_size(pos2(1518.0, 141.0), vec2(width, 66.0 * scale));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                draw_battery_hero(ui, pane, pane, scale, false, &BatteryHero {
                    percent: Some(100), full: true, charging: false, fault: false,
                });
            });
            out.textures_delta.clear();
            assert!(out.shapes.iter().any(|item| has_full_visible_text(
                &item.shape, item.clip_rect.expand(0.01), t!("Fully charged"),
            )));
            let shell = out.shapes.iter().find_map(|entry| match &entry.shape {
                Shape::Rect(r) if r.stroke.color == QamPalette::WHITE => Some(r.rect),
                _ => None,
            }).expect("real battery shell");
            assert!((shell.left() - pane.left()).abs() < 0.01);
            assert!((shell.width() - 23.8 * scale).abs() < 0.01);
            assert!((shell.height() - 37.0 * scale).abs() < 0.01);
            for entry in &out.shapes {
                if let Shape::Text(text) = &entry.shape {
                    assert!(!text.galley.text().contains("35 C"));
                    assert!(!text.galley.text().contains("4.2 W"));
                    assert_eq!(text.galley.text(), t!("Fully charged"), "primary has no supplemental diagnostic text");
                }
            }
            assert!(out.shapes.iter().any(|entry| matches!(&entry.shape,
                Shape::Rect(r) if r.fill == QamPalette::BATTERY_GREEN)));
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
    fn w06_battery_summary_keeps_unknown_and_fault_visible_without_fake_fill() {
        let pane = Rect::from_min_size(Pos2::ZERO, vec2(155.0, 70.0));
        for (percent, fault, expected) in [
            (None, false, t!("Unavailable")),
            (Some(100), true, t!("Battery fault")),
        ] {
            let ctx = egui::Context::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(pane), ..Default::default() }, |ui| {
                draw_battery_hero(ui, pane, pane, 1.0, false, &BatteryHero {
                    percent, full: fault, charging: false, fault,
                });
            });
            out.textures_delta.clear();
            assert!(out.shapes.iter().any(|item| has_full_visible_text(
                &item.shape, item.clip_rect.expand(0.01), expected,
            )));
            assert!(!out.shapes.iter().any(|entry| matches!(&entry.shape,
                Shape::Rect(r) if r.fill == QamPalette::BATTERY_GREEN)));
        }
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

#[cfg(test)]
mod w14_gpu_discrete_paint_contract {
    use super::*;
    #[test]
    fn exact_sparse_notches_never_round_and_physical_hz_preserves_units() {
        let legal = [259,345,515,645,724,796,900,975,1075,1150];
        assert_eq!(gpu_exact_notch(&legal, 724), Some(4));
        assert_eq!(gpu_exact_notch(&legal, 725), None);
        assert_eq!(gpu_exact_notch(&legal, 1100), None);
        assert_eq!(gpu_notch_target(&legal, 9), Some(1150));
        assert_eq!(gpu_notch_target(&legal, 10), None);
        assert_eq!(gpu_notch_target(&[515], 1), None);
        assert_eq!(gpu_notch_target(&[515,515], 0), None);
        assert_eq!(gpu_hz_label(368_640_000), "368.64 MHz");
        assert_eq!(gpu_hz_label(0), "0 MHz");
        assert_eq!(gpu_hz_label(1_150_000_000), "1150 MHz");
    }
}
