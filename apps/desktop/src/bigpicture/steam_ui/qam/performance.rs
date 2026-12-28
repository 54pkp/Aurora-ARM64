//! Native QAM Performance read-only summary and diagnostic painters.

use egui::{Align2, Color32, Painter, Pos2, Rangef, Rect, Ui, pos2};
use i18n::t;
use ui::{icons, widgets as w};

use super::super::super::{
    focus::{Dir, Focus},
    input::Press,
    paint,
    steam_skin::{SpMetrics, SpPalette, SpTypography},
    steam_skin_panels::{SteamSkinPalette, paint_qam_field_surface, paint_qam_focused_surface},
};
use super::panel_paint::{
    BatterySummary, PERFORMANCE_MODE_ROW_HEIGHT_CSS, PerformanceToggleColumns, QamPalette,
    SECTION_GAP_CSS, paint_battery_summary, performance_toggle_columns,
};
use super::super::primitives;

#[derive(Debug)]
pub(crate) struct PerformanceModel {
    /// Existing perf_status formatter output; do not query a sensor here.
    pub thermal_status: String,
}

const MIN_READOUT_ROW: f32 = 66.0;

struct ThermalReadout {
    pad: f32,
    title: std::sync::Arc<egui::Galley>,
    primary: std::sync::Arc<egui::Galley>,
    secondary: Option<std::sync::Arc<egui::Galley>>,
    value_y: f32,
    height: f32,
}

fn measure_thermals(p: &Painter, row_width: f32, scale: f32, value: &str) -> ThermalReadout {
    let s = primitives::sanitize_scale(scale);
    let pad = (14.0 * s).min(row_width * 0.08);
    let width = (row_width - 2.0 * pad).max(1.0);
    let ink = Color32::PLACEHOLDER;
    let title = wrap_performance_field(
        p, t!("Thermals"), w::font_medium(SpTypography::FIELD_LABEL * s), ink, width,
    );
    let font = w::font(SpTypography::ACTIVITY_META * s);
    let value = value.trim();
    let value = if value.is_empty() { t!("Unavailable") } else { value };
    let combined = p.layout_no_wrap(value.to_owned(), font.clone(), ink);
    let (primary, secondary) = if combined.size().x <= width {
        (combined, None)
    } else if let Some((cpu, gpu)) = value.split_once(" · ") {
        // Keep each sample and its unit together when it fits, and always
        // preserve the second sample. Both galleys also size the actual row.
        (
            wrap_performance_field(p, cpu, font.clone(), ink, width),
            Some(wrap_performance_field(p, gpu, font, ink, width)),
        )
    } else {
        (wrap_performance_field(p, value, font, ink, width), None)
    };
    let value_y = (27.0 * s).max(6.0 * s + title.size().y + 4.0 * s);
    let content_bottom = value_y + primary.size().y + secondary.as_ref().map_or(0.0, |g| g.size().y);
    let height = MIN_READOUT_ROW.max((content_bottom / s + 8.0).ceil());
    ThermalReadout { pad, title, primary, secondary, value_y, height }
}

pub(crate) fn thermal_row_height(p: &Painter, width: f32, scale: f32, value: &str) -> f32 {
    measure_thermals(p, width, scale, value).height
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
    let layout = measure_thermals(&p, rect.width(), s, &model.thermal_status);
    let x = rect.left() + layout.pad;
    p.galley(pos2(x, rect.top() + 6.0 * s), layout.title, SpPalette::FIELD_LABEL);
    let value_top = rect.top() + layout.value_y;
    let primary_h = layout.primary.size().y;
    p.galley(pos2(x, value_top), layout.primary, SpPalette::HIGH_EMPHASIS);
    if let Some(secondary) = layout.secondary {
        p.galley(pos2(x, value_top + primary_h), secondary, SpPalette::HIGH_EMPHASIS);
    }

    let ppp = ui.ctx().pixels_per_point().max(1.0);
    let sep_h = (1.0 * s).max(1.0 / ppp);
    p.rect_filled(
        Rect::from_min_max(pos2(rect.left(), rect.bottom() - sep_h), rect.max),
        0.0,
        SpPalette::FIELD_SEPARATOR,
    );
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
pub(crate) const VIEW_MODE_ROW_HEIGHT: f32 = PERFORMANCE_MODE_ROW_HEIGHT_CSS;
/// Layout space before the advanced section, shared with the QAM reference painter.
pub(crate) const PERFORMANCE_SETTINGS_SECTION_GAP: f32 = SECTION_GAP_CSS;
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

/// A disabled Performance field measured before the live drawer allocates its
/// row. Both lines are passive; this painter creates no focus/hit target and
/// never interprets a missing readback as Off.
pub(crate) struct DisabledToggleRow {
    scale: f32,
    columns: PerformanceToggleColumns,
    label: std::sync::Arc<egui::Galley>,
    reason: std::sync::Arc<egui::Galley>,
    label_y: f32,
    reason_y: f32,
    control_y: f32,
    height: f32,
}

fn wrap_performance_field(
    p: &Painter,
    text: &str,
    font: egui::FontId,
    ink: Color32,
    width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = width.max(1.0);
    // Retain normal word wrapping; only split an oversized unbroken label.
    job.wrap.break_anywhere = text.split_whitespace().any(|word| {
        paint::text_width(p, word, font.clone()) > job.wrap.max_width
    });
    job.append(text, 0.0, egui::text::TextFormat { font_id: font, color: ink, ..Default::default() });
    p.layout_job(job)
}

impl DisabledToggleRow {
    pub(crate) fn measure(p: &Painter, field_width: f32, scale: f32, icon: &str, label: &str, reason: &str) -> Self {
        let scale = primitives::sanitize_scale(scale);
        let palette = SteamSkinPalette::steam_deck_dark();
        let columns = performance_toggle_columns(field_width, scale, !icon.is_empty());
        let width = columns.text.span();
        let contrast = p.ctx().data(|d| {
            d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
        });
        let label_font = if contrast { w::font_semibold(16.0 * scale) } else { w::font(16.0 * scale) };
        let label_ink = if contrast { palette.text_primary } else { SpPalette::FIELD_LABEL };
        let line_height = p.fonts_mut(|fonts| fonts.row_height(&label_font));
        let label = wrap_performance_field(p, label, label_font, label_ink, width);
        let reason = wrap_performance_field(p, reason, w::font_medium(12.0 * scale), palette.text_secondary, width);
        // The leading glyph/switch are aligned with the first line, never
        // centered on the total height of a wrapped explanation.
        let padding = 8.0 * scale;
        let control_height = line_height.max(SpMetrics::TOGGLE_HEIGHT * scale);
        let control_y = padding + control_height * 0.5;
        let label_y = control_y - line_height * 0.5;
        let reason_y = (label_y + label.size().y).max(padding + control_height) + 4.0 * scale;
        let height = ((reason_y + reason.size().y + padding) / scale).ceil().max(48.0);
        Self { scale, columns, label, reason, label_y, reason_y, control_y, height }
    }

    /// Logical/CSS height for DrawerRows allocation, not physical pixel height.
    pub(crate) fn height(&self) -> f32 {
        self.height
    }

    pub(crate) fn paint(&self, painter: &Painter, rect: Rect, icon: &str, selected: Option<bool>, opacity: f32) {
        let visible = rect.intersect(painter.clip_rect());
        if !primitives::rect_is_finite(rect) || !visible.is_positive() {
            return;
        }
        let s = self.scale;
        let p = painter.with_clip_rect(visible);
        let mut dim = p.clone();
        dim.set_opacity(opacity * 0.55);
        let palette = SteamSkinPalette::steam_deck_dark();
        paint_qam_field_surface(&p, rect, false, s);
        if let Some(glyph) = self.columns.icon {
            let slot = Rect::from_min_max(
                pos2(rect.left() + glyph.min, rect.top()),
                pos2(rect.left() + glyph.max, rect.bottom()),
            ).intersect(visible);
            if slot.is_positive() {
                dim.with_clip_rect(slot).text(pos2(rect.left() + glyph.center(), rect.top() + self.control_y),
                    Align2::CENTER_CENTER, icon, w::font(20.0 * s), palette.text_secondary);
            }
        }
        let text = self.columns.text;
        let x = rect.left() + text.min;
        let text_clip = Rect::from_min_max(pos2(x, rect.top()), pos2(rect.left() + text.max, rect.bottom()))
            .intersect(visible);
        if text_clip.is_positive() {
            dim.with_clip_rect(text_clip).galley(pos2(x, rect.top() + self.label_y), self.label.clone(), palette.text_primary);
            p.with_clip_rect(text_clip).galley(pos2(x, rect.top() + self.reason_y), self.reason.clone(), palette.text_secondary);
        }
        let switch = self.columns.switch;
        if switch.span() > 0.0 {
            let pill_height = (SpMetrics::TOGGLE_HEIGHT * s).min(switch.span() * SpMetrics::TOGGLE_HEIGHT / SpMetrics::TOGGLE_WIDTH);
            let cy = rect.top() + self.control_y;
            let pill = Rect::from_min_max(
                pos2(rect.left() + switch.min, cy - pill_height * 0.5),
                pos2(rect.left() + switch.max, cy + pill_height * 0.5),
            );
            let clip = visible.intersect(pill);
            if clip.is_positive() {
                let pill_painter = dim.with_clip_rect(clip);
                if let Some(on) = selected {
                    let pill_scale = s.min(switch.span() / SpMetrics::TOGGLE_WIDTH);
                    primitives::sp_toggle(&pill_painter, pill, on, false, if on { 1.0 } else { 0.0 }, pill_scale);
                } else {
                    pill_painter.rect_filled(pill, pill_height * 0.5, palette.text_secondary.gamma_multiply(0.35));
                }
            }
        }
    }
}

/// The passive Performance slider's reason stays readable without sharing
/// a tight horizontal lane with the title or borrowing the active rail.
pub(crate) struct DisabledSliderCaption {
    s: f32,
    pad: f32,
    title: std::sync::Arc<egui::Galley>,
    reason: std::sync::Arc<egui::Galley>,
    stacked: bool,
}

impl DisabledSliderCaption {
    pub(crate) fn measure(p: &Painter, width: f32, s: f32, title: &str, reason: &str) -> Self {
        let s = primitives::sanitize_scale(s);
        let pad = (16.0 * s).min(width * 0.16);
        let text_width = (width - 2.0 * pad).max(1.0);
        let palette = SteamSkinPalette::steam_deck_dark();
        let title_font = w::font_semibold(16.0 * s);
        let reason_font = w::font_medium(11.0 * s);
        let one_title = p.layout_no_wrap(title.to_owned(), title_font.clone(), palette.text_primary);
        let one_reason = p.layout_no_wrap(reason.to_owned(), reason_font.clone(), palette.text_secondary);
        let stacked = one_title.size().x + 6.0 * s + one_reason.size().x > text_width;
        let (title, reason) = if stacked {
            (
                wrap_performance_field(p, title, title_font, palette.text_primary, text_width),
                wrap_performance_field(p, reason, reason_font, palette.text_secondary, text_width),
            )
        } else {
            (one_title, one_reason)
        };
        Self { s, pad, title, reason, stacked }
    }

    fn reason_top(&self) -> f32 {
        11.0 * self.s + self.title.size().y
    }

    fn stacked_caption_end(&self) -> f32 {
        self.reason_top() + self.reason.size().y + 3.0 * self.s
    }

    pub(crate) fn extra_height(&self) -> f32 {
        if !self.stacked {
            return 0.0;
        }
        // With no focus halo, the existing 64/76-point passive slider starts
        // painting after 26 points (including its largest allowed thumb).
        // Shift it down only as far as the wrapped captions need.
        (self.stacked_caption_end() / self.s - 26.0).ceil().max(0.0)
    }

    pub(crate) fn rail_clip(&self, row: Rect) -> Rect {
        if !self.stacked {
            return row;
        }
        Rect::from_min_max(pos2(row.left(), row.top() + self.stacked_caption_end()), row.right_bottom())
    }

    pub(crate) fn paint(&self, painter: &Painter, row: Rect, opacity: f32) {
        let inner = Rect::from_min_max(
            pos2(row.left() + self.pad, row.top()),
            pos2(row.right() - self.pad, if self.stacked { self.rail_clip(row).top() } else { row.bottom() }),
        ).intersect(painter.clip_rect());
        if !inner.is_positive() {
            return;
        }
        let palette = SteamSkinPalette::steam_deck_dark();
        let p = painter.with_clip_rect(inner);
        let mut dim = p.clone();
        dim.set_opacity(opacity * 0.55);
        let x = row.left() + self.pad;
        let (title_at, title_align, reason_at, reason_align) = if self.stacked {
            (
                pos2(x, row.top() + 8.0 * self.s),
                Align2::LEFT_TOP,
                pos2(x, row.top() + self.reason_top()),
                Align2::LEFT_TOP,
            )
        } else {
            let y = row.top() + 20.0 * self.s;
            (
                pos2(x, y),
                Align2::LEFT_CENTER,
                pos2(row.right() - self.pad, y),
                Align2::RIGHT_CENTER,
            )
        };
        paint::line_galley(&dim, title_at, title_align, self.title.text(), self.title.clone(), palette.text_primary);
        paint::line_galley(&p, reason_at, reason_align, self.reason.text(), self.reason.clone(), palette.text_secondary);
    }
}

/// Performance overlay level uses a compact leading band inside its existing
/// row. Return the *real* travel range so the host's existing touch/step gate
/// tests the newly painted centers rather than the legacy lower rail.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_hud_overlay_slider(
    p: &Painter,
    rect: Rect,
    label: &str,
    value: &str,
    fraction: f32,
    ticks: &[&str; 5],
    focused: bool,
    scale: f32,
    motion: Option<primitives::SpSliderFocus>,
) -> Rect {
    let visible = rect.intersect(p.clip_rect());
    if !primitives::rect_is_finite(rect) || !visible.is_positive() {
        return Rect::NOTHING;
    }
    let s = primitives::sanitize_scale(scale);
    let p = p.with_clip_rect(visible);
    let palette = SteamSkinPalette::steam_deck_dark();
    let contrast = p.ctx().data(|d| {
        d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
    });
    let idle = !focused && !contrast;
    let ink = if idle { SpPalette::FIELD_LABEL } else { palette.text_primary };
    let value_ink = if focused { palette.text_primary } else { palette.text_secondary };
    let title_font = w::font(16.0 * s);
    let value_font = w::font_medium(15.0 * s);
    let title_height = p.fonts_mut(|fonts| fonts.row_height(&title_font).max(fonts.row_height(&value_font)));
    let pad = (16.0 * s).min(rect.width() * 0.16);
    let inner = rect.width() - 2.0 * pad;
    let aside = if value.is_empty() { 0.0 } else {
        (paint::text_width(&p, value, value_font.clone()) + 8.0 * s).min(inner * 0.52)
    };
    let title_y = rect.top() + (12.0 * s).max(title_height * 0.5);
    let label_right = rect.right() - pad - aside;
    let title_clip = Rect::from_min_max(
        pos2(rect.left() + pad, rect.top()), pos2(label_right, title_y + title_height * 0.5),
    ).intersect(visible);
    paint_qam_field_surface(&p, rect, focused, s);
    if title_clip.is_positive() {
        paint::line(&p.with_clip_rect(title_clip), pos2(rect.left() + pad, title_y),
            Align2::LEFT_CENTER, label, title_font, ink, title_clip.width());
    }
    if aside > 0.0 {
        let value_clip = Rect::from_min_max(
            pos2(label_right, rect.top()), pos2(rect.right() - pad, title_y + title_height * 0.5),
        ).intersect(visible);
        if value_clip.is_positive() {
            // Retain right alignment and isolate it from the localized title.
            p.with_clip_rect(value_clip).text(pos2(rect.right() - pad, title_y),
                Align2::RIGHT_CENTER, value, value_font, value_ink);
        }
    }

    // Keep the existing horizontal full/compact rail, true knob size and
    // ToggleMotion-independent focus-pop animation. Only the Y lanes change.
    let slider_s = s.max((rect.width() / 300.0).min(s * 1.3).min(4.0));
    let tick_visible = rect.width() >= 180.0 * s;
    let full_rail = tick_visible && rect.width() >= (320.0 * s).max(356.0);
    let (pad_left, pad_right) = if full_rail { (14.0 * slider_s, 10.0 * slider_s) } else { (pad, pad) };
    let width = rect.width() - pad_left - pad_right;
    let track_height = (SpMetrics::SLIDER_TRACK_HEIGHT * slider_s).max(4.0);
    let knob_radius = (0.5 * SpMetrics::SLIDER_HANDLE_DIAMETER * slider_s).min(width * 0.5);
    let track_clip_top = title_y + title_height * 0.5 + 2.0 * s;
    let rail_y = (rect.top() + 39.0 * s).max(track_clip_top + knob_radius);
    let font = w::font_bold(10.0 * if full_rail { slider_s } else { s });
    let tick_height = p.fonts_mut(|fonts| fonts.row_height(&font));
    let tick_y = rail_y + knob_radius + 2.0 * s;
    if width <= 0.0 || rail_y + knob_radius > rect.bottom() {
        return Rect::NOTHING;
    }
    let rail = Rect::from_min_size(
        pos2(rect.left() + pad_left, rail_y - track_height * 0.5), egui::vec2(width, track_height),
    );
    // Clip transient focus-pop to the rail band, not into the title band.
    let track_clip = Rect::from_min_max(pos2(rect.left(), track_clip_top), rect.right_bottom())
        .intersect(visible);
    let rail_painter = p.with_clip_rect(track_clip);
    let travel = primitives::paint_sp_slider_control(
        &rail_painter, rail, fraction, (tick_visible && !full_rail).then_some(5), focused, false,
        slider_s, full_rail, motion,
    );
    if tick_visible && travel.width() > 0.0 && tick_y + tick_height <= rect.bottom() {
        let notch_ink = if idle { Color32::from_rgb(150, 150, 150) } else { palette.text_secondary };
        let step = travel.width() / 4.0;
        let width = (step * 0.85).min(48.0 * s).max(1.0);
        for (i, text) in ticks.iter().enumerate() {
            paint::line(&p, pos2(travel.left() + i as f32 * step, tick_y), Align2::CENTER_TOP,
                text, font.clone(), notch_ink, width);
        }
    }
    let geom = primitives::compute_sp_slider_geometry(rail, fraction, slider_s);
    usable_hud_overlay_travel(travel, track_clip, geom.handle_radius)
}

/// The returned rect is also the edit contract. A cut thumb must not hand
/// an invisible or partially painted stop to the host's input path.
fn usable_hud_overlay_travel(travel: Rect, clip: Rect, knob_radius: f32) -> Rect {
    if !primitives::rect_is_finite(travel) || !travel.is_positive() || !clip.is_positive()
        || !knob_radius.is_finite() || knob_radius <= 0.0
    {
        return Rect::NOTHING;
    }
    // The two end-stop thumb bounds enclose all five positions. Measure the
    // base thumb, not the transient focus pop, which is intentionally clipped.
    let band = Rect::from_min_max(
        pos2(travel.left() - knob_radius, travel.top().min(travel.center().y - knob_radius)),
        pos2(travel.right() + knob_radius, travel.bottom().max(travel.center().y + knob_radius)),
    );
    // Tolerate float round-off at equal computed edges, never a physical cut.
    if clip.expand(0.0001).contains_rect(band) { travel } else { Rect::NOTHING }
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

fn readout_icon_label(kind: ReadoutKind) -> (&'static str, &'static str) {
    use ReadoutKind as K;
    match kind {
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
    }
}

fn readout_columns(row_width: f32, scale: f32) -> (f32, f32) {
    let left = (42.0 * scale).min(row_width * 0.25);
    (left, (row_width - 10.0 * scale - left).max(1.0))
}

struct StackedReadout {
    label: std::sync::Arc<egui::Galley>,
    value: std::sync::Arc<egui::Galley>,
    value_y: f32,
    height: f32,
}

fn stacked_readout(p: &Painter, width: f32, s: f32, label: &str, label_width: f32, value: &str) -> StackedReadout {
    let font_size = SpTypography::ACTIVITY_META * s;
    let label = wrap_performance_field(
        p, label, w::font_semibold(stacked_label_size(font_size, width, label_width)), Color32::PLACEHOLDER, width,
    );
    let value = wrap_performance_field(p, value, w::font_medium(font_size), Color32::PLACEHOLDER, width);
    let value_y = (28.0 * s).max(7.0 * s + label.size().y + 4.0 * s);
    let height = MIN_READOUT_ROW.max(((value_y + value.size().y) / s + 8.0).ceil());
    StackedReadout { label, value, value_y, height }
}

/// Use the same text and width as the painter before Focus registers the row.
/// The scroll extent therefore grows with actual glyphs, not with guessed lines.
pub(crate) fn readout_row_height(p: &Painter, row_width: f32, scale: f32, kind: ReadoutKind, value: &str) -> f32 {
    let s = primitives::sanitize_scale(scale);
    let (_, width) = readout_columns(row_width, s);
    let (_, label) = readout_icon_label(kind);
    let font_size = SpTypography::ACTIVITY_META * s;
    let label_width = paint::text_width(p, label, w::font_semibold(font_size));
    let value_width = paint::text_width(p, value, w::font_medium(font_size));
    if !value.contains('\n') && inline_readout(width, label_width, value_width, s) {
        MIN_READOUT_ROW
    } else {
        stacked_readout(p, width, s, label, label_width, value).height
    }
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
    let (icon, label) = readout_icon_label(model.kind);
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
    let (left, width) = readout_columns(rect.width(), s);
    let left = rect.left() + left;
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
    // Fixed-height profile rows are owned by another caller. Preserve their
    // established pill layout; diagnostic rows have already reserved the
    // full measured stack in perf_status before reaching this painter.
    if !matches!(model.kind, K::GlobalProfile | K::PerGameProfile) {
        let stack = stacked_readout(&p, width, s, label, title_width, model.value);
        p.galley(pos2(left, rect.top() + 7.0 * s), stack.label, title_fg);
        p.galley(pos2(left, rect.top() + stack.value_y), stack.value, value_fg);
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
    fn w40_performance_unavailable_reason_wraps_under_label_not_glyph_or_toggle() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for scale in [1.0_f32, 1.25, 1.42, 1.5] {
                let compact = DisabledToggleRow::measure(ui.painter(), 110.0 * scale, scale, "i",
                    "半速率着色", "请启动支持该功能的游戏后重试；当前游戏没有可用的性能控制".repeat(2).as_str());
                let wide = DisabledToggleRow::measure(ui.painter(), 280.0 * scale, scale, "i",
                    "半速率着色", "请启动支持该功能的游戏后重试；当前游戏没有可用的性能控制".repeat(2).as_str());
                let columns = wide.columns;
                let glyph = columns.icon.expect("wide lane retains glyph");
                assert!(glyph.max < columns.text.min && columns.text.max < columns.switch.min);
                assert!(compact.columns.icon.is_none());
                for row in [&compact, &wide] {
                    assert!(row.reason.rows.len() > 1);
                    assert!(row.reason_y >= row.label_y + row.label.size().y);
                    assert!(row.reason_y + row.reason.size().y < row.height() * scale);
                }
                assert!(compact.height() > wide.height());
            }
        });
        out.textures_delta.clear();
    }

    #[test]
    fn w42_passive_slider_keeps_localized_reason_above_the_rail_without_shrinking_type() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 720.0));
        let fixtures = [
            (130.0, "帧率限制", "暂时无法读取实际帧率限制。请返回正在运行的游戏后重试。", true),
            (140.0, "Limite d’images", "Impossible de lire les paramètres actuels. Revenez au jeu et réessayez.", true),
            (145.0, "Ограничение частоты кадров", "Не удалось прочитать текущее состояние. Вернитесь в игру и повторите попытку.", true),
            (365.0, "Scaling filter", "Unavailable", false),
        ];
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            for (width, title, reason, stacked) in fixtures {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                let mut rail_clip = Rect::NOTHING;
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        let caption = DisabledSliderCaption::measure(ui.painter(), width * s, s, title, reason);
                        assert_eq!(caption.stacked, stacked);
                        assert_eq!(caption.extra_height() > 0.0, stacked);
                        let row = Rect::from_min_size(pos2(36.0, 52.0), vec2(width * s, (76.0 + caption.extra_height()) * s));
                        rail_clip = caption.rail_clip(row);
                        caption.paint(ui.painter(), row, 1.0);
                    },
                );
                out.textures_delta.clear(); // Keep paint shapes; this fixture has no renderer.
                let find = |value| out.shapes.iter().find_map(|shape| match &shape.shape {
                    Shape::Text(t) if t.galley.text() == value => {
                        Some((t.galley.rect.translate(t.pos.to_vec2()), shape.clip_rect, &t.galley))
                    }
                    _ => None,
                });
                let (heading, heading_clip, heading_galley) = find(title).expect("full title");
                let (detail, detail_clip, detail_galley) = find(reason).expect("full localized reason");
                assert!(heading_clip.expand(0.5).contains_rect(heading));
                assert!(detail_clip.expand(0.5).contains_rect(detail));
                assert_eq!(heading_galley.job.sections[0].format.font_id, w::font_semibold(16.0 * s));
                assert_eq!(detail_galley.job.sections[0].format.font_id, w::font_medium(11.0 * s));
                if stacked {
                    assert!(detail_galley.rows.len() > 1);
                    assert!((heading.left() - detail.left()).abs() < 0.5);
                    assert!(heading.bottom() < detail.top());
                    assert!(detail.bottom() < rail_clip.top());
                } else {
                    assert!(heading.right() + 2.0 * s < detail.left());
                }
            }
        }
    }

    #[test]
    fn w40_overlay_slider_keeps_five_real_travel_centers_inside_raised_visible_rail() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 720.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for s in [1.0_f32, 1.25, 1.42, 1.5] {
                for width in [128.0, 280.0, 380.0] {
                    let row = Rect::from_min_size(pos2(80.0, 60.0), vec2(width * s, 76.0 * s));
                    let ticks = ["Off", "1", "2", "3", "4"];
                    let track = paint_hud_overlay_slider(ui.painter(), row, "Overlay level", "Off",
                        0.0, &ticks, false, s, None);
                    assert!(row.contains_rect(track) && track.is_positive());
                    assert!(track.center().y < row.top() + 46.0 * s,
                        "live HUD rail should no longer sink to the old row-bottom anchor");
                    for i in 0..5 {
                        let x = track.left() + track.width() * i as f32 / 4.0;
                        assert!(row.contains(pos2(x, track.center().y)));
                    }
                    let hidden = ui.painter().with_clip_rect(row.translate(vec2(0.0, 100.0 * s)));
                    assert_eq!(paint_hud_overlay_slider(&hidden, row, "Overlay level", "Off",
                        0.0, &ticks, false, s, None), Rect::NOTHING);
                }
            }
        });
        out.textures_delta.clear();
    }

    #[test]
    fn w41_clipped_hud_slider_returns_no_edit_travel_even_with_visible_centers() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0));
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), ..Default::default()
        }, |ui| {
            for s in [1.0_f32, 1.25, 1.42, 1.5] {
                for width in [128.0, 280.0, 380.0] {
                    let row = Rect::from_min_size(pos2(60.0, 60.0), vec2(width * s, 76.0 * s));
                    let ticks = ["Off", "1", "2", "3", "4"];
                    for notch in 0..5 {
                        let draw = |p: &Painter| paint_hud_overlay_slider(p, row,
                            "Performance overlay level", ticks[notch], notch as f32 / 4.0,
                            &ticks, true, s, None);
                        let full = draw(ui.painter());
                        assert!(full.is_positive() && row.contains_rect(full));
                        let cut = Rect::from_min_max(
                            pos2(row.left(), full.center().y - s), row.max);
                        assert!(cut.contains(full.center()));
                        assert_eq!(draw(&ui.painter().with_clip_rect(cut)), Rect::NOTHING);
                        let next_focus = row.translate(vec2(0.0, row.height()));
                        assert_eq!(draw(&ui.painter().with_clip_rect(next_focus)), Rect::NOTHING);
                    }
                }
            }
        });
        out.textures_delta.clear();
    }

    #[test]
    fn w40_performance_unavailable_columns_and_mode_allocation_stay_separate() {
        for scale in [1.0_f32, 1.25, 1.42, 1.5] {
            for units in [0.0, 24.0, 80.0, 110.0, 144.0, 240.0, 300.0] {
                let width = units * scale;
                let c = performance_toggle_columns(width, scale, true);
                assert!(c.text.min >= 0.0 && c.text.max <= c.switch.min);
                assert!(c.switch.max <= width);
                assert!(c.icon.is_none_or(|icon| icon.max < c.text.min));
            }
            let row = Rect::from_min_size(Pos2::ZERO, vec2(240.0 * scale, VIEW_MODE_ROW_HEIGHT * scale));
            let face = view_mode_button_face(row, scale).unwrap();
            assert!((face.top() - 10.0 * scale).abs() < 0.001);
            assert!((row.bottom() - face.bottom() - 10.0 * scale).abs() < 0.001);
            assert_eq!(PERFORMANCE_SETTINGS_SECTION_GAP, 24.0);
        }
    }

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
