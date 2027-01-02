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
    SECTION_GAP_CSS, SECTION_HEADER_HEIGHT_CSS, paint_battery_summary, performance_toggle_columns,
    paint_qam_section_header_tinted, paint_row_separator,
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

/// Read-only driver/provider facts. A provider value only has a meaning
/// alongside its reported mode; a kernel sample is never a target or an
/// apply receipt. A real zero-Hz sample is distinct from a missing sample.
pub(crate) fn gpu_clock_readback_notes(
    mode: Option<bool>,
    provider_mhz: Option<u16>,
    measured_hz: Option<u64>,
) -> [Option<String>; 3] {
    [
        mode.map(|manual| {
            (if manual { t!("GPU: manual") } else { t!("GPU: auto") }).to_owned()
        }),
        mode.zip(provider_mhz.filter(|&target| target != 0)).map(|(manual, target)| {
            let value = format!("{target} MHz");
            if manual {
                t!("Provider GPU target: {value}", value = value)
            } else {
                t!("Stored auto-mode target (not the measured clock): {value}", value = value)
            }
        }),
        measured_hz
            .filter(|&hz| hz <= u64::from(u16::MAX) * 1_000_000)
            .map(|hz| t!("Measured GPU frequency: {value}", value = gpu_hz_label(hz))),
    ]
}

/// Reuse the installed Steam locale; clean installs without that bundle keep
/// the existing application translation. No embedded Steam dictionary.
pub(crate) fn battery_full_label() -> String {
    i18n::steam_loc_or("#QuickAccess_Tab_Perf_BatteryFull", t!("Fully charged"))
}

/// Values already resolved by the host telemetry panel. No sampling here.
pub(crate) struct BatteryHero {
    pub percent: Option<u8>,
    pub full: bool,
    pub charging: bool,
    pub fault: bool,
    pub low: bool,
    pub ac: Option<bool>,
}

impl BatteryHero {
    pub(crate) fn is_low(&self) -> bool {
        self.low || self.percent.is_some_and(|p| p <= 15)
    }

    pub(crate) fn shows_full(&self) -> bool {
        self.full && !self.fault && !self.is_low() && self.percent.is_none_or(|p| p >= 95)
    }

    fn visual(&self) -> (String, Option<f32>, Color32, bool) {
        let percent = self.percent.map(|p| p.min(100));
        let low = self.is_low();
        let full = self.shows_full();
        let primary = if self.fault {
            t!("Battery fault").to_owned()
        } else if full {
            battery_full_label()
        } else if let Some(p) = percent {
            format!("{p}%")
        } else if low {
            t!("Low battery").to_owned()
        } else if self.charging {
            t!("Charging").to_owned()
        } else {
            t!("Unavailable").to_owned()
        };
        let powered = (full && self.ac == Some(true)) || (self.charging && self.ac != Some(false));
        let color = if self.fault || low {
            SpPalette::DESTRUCTIVE_RED
        } else if powered {
            QamPalette::BATTERY_GREEN
        } else {
            QamPalette::WHITE
        };
        let fraction = if self.fault {
            None
        } else {
            percent.map(|p| f32::from(p) * 0.01).or(full.then_some(1.0))
        };
        (primary, fraction, color, powered && !self.fault)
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
    let ink = if model.fault || model.is_low() {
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

/// Only pixels: no card, dismissal hit, focus or readback receipt.
pub(crate) fn paint_battery_exit_veil(ui: &Ui, aperture: Rect) -> bool {
    let clip = aperture.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
    let ctx = ui.ctx();
    if !clip.is_finite() || !clip.is_positive() || ctx.will_discard()
        || ui.is_sizing_pass() || !ui.is_visible() || !ui.is_enabled()
    {
        return false;
    }
    let key = ui.id().with(("qam-battery-exit-veil", ctx.viewport_id()));
    let pass = ctx.cumulative_pass_nr();
    let fresh = ctx.data_mut(|data| {
        if data.get_temp::<u64>(key) == Some(pass) { return false; }
        data.insert_temp(key, pass);
        true
    });
    if fresh {
        // Same painter, opacity and palette as the live full-battery shell.
        ui.painter().with_clip_rect(clip)
            .rect_filled(clip, egui::CornerRadius::ZERO, SpPalette::MODAL_SCRIM_40);
    }
    fresh
}

/// Read-only details of a current confirmed full sample. The QAM host owns
/// the source, all input admission, and restoration of the hero's focus.
pub(crate) fn draw_full_battery_details(
    ui: &Ui, focus: &mut Focus, bounds: Rect, scale: f32, detail: &str, confirm: bool,
) -> Option<bool> {
    let screen = bounds.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
    if !screen.is_finite() || !screen.is_positive() || ui.ctx().will_discard()
        || !ui.is_visible() || !ui.is_enabled()
    { return None; }
    let s = primitives::sanitize_scale(scale)
        .min(screen.width() / 320.0).min(screen.height() / 220.0);
    let width = (480.0 * s).min(screen.width() - 16.0 * s);
    let pad = 24.0 * s;
    let lane = width - 2.0 * pad;
    let p = ui.painter();
    let title_ink = SpPalette::HIGH_EMPHASIS;
    let title = wrap_performance_field(p, t!("Battery"), w::font_semibold(22.0 * s), title_ink, lane);
    let body = wrap_performance_field(p, detail, w::font(16.0 * s), SpPalette::FIELD_LABEL, lane);
    let button_h = (48.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let height = 2.0 * pad + title.size().y + 12.0 * s + body.size().y + 18.0 * s + button_h;
    if lane < paint::MIN_HIT_TARGET_PX || height + 16.0 * s > screen.height() { return None; }
    let card = Rect::from_center_size(screen.center(), egui::vec2(width, height));
    let chrome = primitives::sp_modal_dialog_shell(ui, screen, card, 1.0, s);
    let clip = card.intersect(screen);
    let p = p.with_clip_rect(clip);
    let origin = card.min + egui::vec2(pad, pad);
    let body_top = origin.y + title.size().y + 12.0 * s;
    p.galley(origin, title, title_ink);
    p.galley(pos2(origin.x, body_top), body, SpPalette::FIELD_LABEL);
    let button = Rect::from_min_max(
        pos2(card.left() + pad, card.bottom() - pad - button_h),
        pos2(card.right() - pad, card.bottom() - pad),
    );
    let id = egui::Id::unique("qam-full-battery-details-ok");
    focus.begin(ui, None, confirm);
    let hit = primitives::sp_button(
        ui, focus, id, button, clip, None, t!("OK"), primitives::SpButtonKind::Neutral, None, s,
    );
    focus.end(&[id], id);
    Some(chrome.dismissed_outside || hit.activated)
}

/// Keep the allocated layout row and its outer breathing space separate
/// from the actual mode-switch face (reference: a 40-point button).
pub(crate) const VIEW_MODE_ROW_HEIGHT: f32 = PERFORMANCE_MODE_ROW_HEIGHT_CSS;
/// Layout space before the advanced section, shared with the QAM reference painter.
pub(crate) const PERFORMANCE_SETTINGS_SECTION_GAP: f32 = SECTION_GAP_CSS;
/// The public reference heading is 22 CSS, then a distinct 22 CSS gap
/// before the current profile caption. Do not reuse generic DrawerRows gaps.
pub(crate) const PERFORMANCE_SETTINGS_HEADER_HEIGHT: f32 = SECTION_HEADER_HEIGHT_CSS;
pub(crate) const PERFORMANCE_SETTINGS_SCOPE_GAP: f32 = 22.0;
const VIEW_MODE_FACE_HEIGHT: f32 = 40.0;

/// The same rect is used for focus, pointer/touch clipping and painting.
/// Offscreen faces remain navigable by the host, never by a larger hit row.
pub(crate) fn view_mode_button_face(row: Rect, scale: f32) -> Option<Rect> {
    if !primitives::rect_is_finite(row) || !row.is_positive()
        || !row.width().is_finite() || !row.height().is_finite() { return None; }
    let s = primitives::sanitize_scale(scale);
    let height = (VIEW_MODE_FACE_HEIGHT * s).min(row.height());
    // Do not reconstruct the original x bounds from center +/- width/2:
    // at real fractional-scale drawer coordinates that is one ULP wider
    // on either side and the strict painter would reject the entire face.
    let top = (row.top() + (row.height() - height) * 0.5).clamp(row.top(), row.bottom());
    let bottom = (top + height).min(row.bottom());
    let face = Rect::from_min_max(pos2(row.left(), top), pos2(row.right(), bottom));
    (face.is_positive() && row.contains_rect(face)).then_some(face)
}

/// All callers use the same ancestor as the painter, including a narrower
/// surface painter clip. This never expands an invisible face's hit region.
pub(crate) fn view_mode_button_clip(ui: &Ui, clip: Rect) -> Rect {
    let ancestor = clip.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
    if primitives::rect_is_finite(ancestor) && ancestor.is_positive() {
        ancestor
    } else {
        Rect::NOTHING
    }
}

// The action can flip immediately after painting. Preserve only the public
// action actually presented, never a caller-supplied string or next state.
#[derive(Clone, Copy)]
struct ViewModeFace {
    pass: u64,
    face: Rect,
    label: &'static str,
}

fn view_mode_key(ui: &Ui) -> egui::Id {
    egui::Id::unique(("qam-view-mode-face", ui.ctx().viewport_id(), ui.layer_id(), ui.id()))
}

pub(crate) fn take_view_mode_label(ui: &Ui, face: Rect, active: bool) -> Option<&'static str> {
    let key = view_mode_key(ui);
    let shown = ui.ctx().data_mut(|d| {
        let shown = d.get_temp::<ViewModeFace>(key);
        d.remove::<ViewModeFace>(key);
        shown
    })?;
    if !active || !ui.is_visible() || !ui.is_enabled() || ui.ctx().will_discard()
        || shown.pass != ui.ctx().cumulative_pass_nr() || shown.face != face
    { return None; }
    paint::qa_record_control(ui.painter(), face, shown.label);
    Some(shown.label)
}

/// The mode switch owns no state; the host retains the stable focus item.
/// The caller passes the actual face, not the allocated layout rectangle.
pub(crate) fn draw_view_mode_button(
    ui: &Ui, row: Rect, face: Rect, clip: Rect, scale: f32, focused: bool,
    label: &str, advanced_body: bool,
) {
    let key = view_mode_key(ui);
    ui.ctx().data_mut(|d| d.remove::<ViewModeFace>(key));
    let ancestor = view_mode_button_clip(ui, clip);
    if !primitives::rect_is_finite(row) || !row.is_positive()
        || !primitives::rect_is_finite(face) || !face.is_positive() || !row.contains_rect(face)
        || !ancestor.is_positive()
    { return; }
    let s = primitives::sanitize_scale(scale);
    // The face alone is the interactive target. These separator strokes
    // belong to the allocated outer row and do not enlarge its hit region.
    let border = ui.painter().with_clip_rect(ancestor);
    let span = Rangef::new(row.left(), row.right());
    paint_row_separator(&border, span, row.top(), s);
    if advanced_body && !focused {
        paint_row_separator(&border, span, row.bottom(), s);
    }
    let visible = face.intersect(ancestor);
    if !visible.is_positive() { return; }
    let radius = paint::radius(2.0 * s);
    if focused {
        // The drawer child owns the full pane, including the asymmetric
        // content gutters. Only paint spans those gutters, never input.
        let pane = ui.max_rect();
        let outer = Rect::from_min_max(pos2(pane.left(), row.top()), pos2(pane.right(), row.bottom()));
        if primitives::rect_is_finite(outer) && outer.is_positive() {
            border.rect_filled(outer, radius, QamPalette::SURFACE_15);
            let shadow_clip = outer.intersect(ancestor);
            if ui.is_enabled() && shadow_clip.is_positive() {
                // Focused QAM DialogButton: 0/4/4 CSS at .25 black. Keep
                // the decoration in the ancestor row, outside the hit math.
                let d = (4.0 * s).round().clamp(1.0, 127.0);
                let shadow = egui::epaint::Shadow {
                    offset: [0, d as i8], blur: d as u8, spread: 0,
                    color: Color32::from_black_alpha(64),
                };
                border.with_clip_rect(shadow_clip).add(shadow.as_shape(face, radius));
            }
        }
    }
    let p = ui.painter().with_clip_rect(visible);
    let palette = SteamSkinPalette::steam_deck_dark();
    p.rect_filled(face, radius, if focused { palette.focus_fill } else { palette.value_pill_bg });
    // The QAM secondary DialogButton uses the neutral field ink when idle
    // and neutral-6 ink on its white focus face. Preserve explicit high
    // contrast, and keep text metrics, activation and the existing shadow.
    let high_contrast = ui.ctx().data(|d| {
        d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
    });
    let ink = if focused { SpPalette::GREYNEUTRAL_6 }
        else if high_contrast { SpPalette::HIGH_EMPHASIS }
        else { SpPalette::FIELD_LABEL };
    let font = w::font_medium(SpTypography::FIELD_LABEL * s);
    let width = (face.width() - 12.0 * s).max(1.0);
    let mut galley = paint::layout_line(&p, label, font.clone(), ink, width);
    if galley.elided {
        // A long translated mode name may fit on two lines even when the
        // stock one-line face elides. Keep the exact hit face and nominal
        // font size; only admit the complete, contained action label.
        let mut wrapped = wrap_performance_field(&p, label, font.clone(), ink, width);
        // The managed font's default leading can be 21px at size 16.
        // For two lines trim leading only in whole physical pixels, and
        // reject the tight layout unless every glyph stays in its own row.
        if !wrapped.elided && wrapped.rows.len() == 2 && wrapped.size().y > face.height() {
            let ppp = p.ctx().pixels_per_point();
            let line = (face.height() * 0.5 * ppp).floor() / ppp;
            if line >= font.size {
                let mut job = (*wrapped.job).clone();
                for section in &mut job.sections { section.format.line_height = Some(line); }
                let tight = p.layout_job(job);
                if tight.rows.iter().all(|row| {
                    let ink = row.visuals.mesh_bounds;
                    ink.top() >= -0.01 && ink.bottom() <= row.size.y + 0.01
                }) { wrapped = tight; }
            }
        }
        let bounds = Align2::CENTER_CENTER.anchor_size(face.center(), wrapped.size());
        if !wrapped.elided && face.contains_rect(bounds) {
            galley = wrapped;
        }
    }
    let text = Align2::CENTER_CENTER.anchor_size(face.center(), galley.size());
    let origin = text.min - galley.rect.min.to_vec2();
    let public = if advanced_body { t!("Basic View") } else { t!("Advanced View") };
    if focused && label == public && ancestor.contains_rect(face) && !galley.elided
        && face.contains_rect(text) && ui.is_visible() && ui.is_enabled() && !ui.ctx().will_discard()
    {
        let pass = ui.ctx().cumulative_pass_nr();
        ui.ctx().data_mut(|d| d.insert_temp(key, ViewModeFace { pass, face, label: public }));
    }
    p.galley(origin, galley, ink);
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

#[derive(Clone, Copy)]
enum PerformanceToggleGlyph {
    FrameLimit,
    Tearing,
    HalfRate,
    GpuClock,
}

impl PerformanceToggleGlyph {
    fn for_icon(icon: &str) -> Option<Self> {
        match icon {
            icons::CHART_BAR => Some(Self::FrameLimit),
            icons::SWAP => Some(Self::Tearing),
            icons::GRID => Some(Self::HalfRate),
            icons::CLOCK => Some(Self::GpuClock),
            _ => None,
        }
    }

    fn paint(self, painter: &Painter, center: Pos2, scale: f32, ink: Color32) {
        let at = |x, y| center + egui::vec2(x * scale, y * scale);
        let fill = |x, y, w, h| {
            painter.rect_filled(Rect::from_min_max(at(x, y), at(x + w, y + h)), 0, ink);
        };
        let stroke = egui::Stroke::new(1.35 * scale, ink);
        let path = |points: &[(f32, f32)]| {
            painter.add(egui::Shape::line(points.iter().map(|&(x, y)| at(x, y)).collect(), stroke));
        };
        match self {
            Self::FrameLimit => {
                fill(-8.0, -6.5, 5.2, 13.0);
                fill(-0.5, -6.5, 2.4, 13.0);
                fill(3.1, -6.5, 1.5, 13.0);
                fill(5.6, -6.5, 0.95, 13.0);
            }
            Self::Tearing => {
                path(&[(-7.8, 0.8), (-6.9, -2.7), (-5.1, -4.8), (-2.9, -5.2),
                    (-0.6, -3.1), (2.1, -5.0), (4.8, -5.3), (6.9, -3.9), (7.7, -1.6),
                    (3.4, 1.6), (1.8, 1.1), (-0.4, 3.2)]);
                path(&[(-8.0, 1.6), (-3.5, 6.1), (-0.1, 2.9), (-1.4, 2.0), (0.6, 0.6)]);
            }
            Self::HalfRate => {
                let columns = [(-8.2, 4.0_f32), (-4.2, 4.0), (-0.2, 3.2), (3.0, 2.6), (5.6, 2.3)];
                for (i, (x, w)) in columns.into_iter().enumerate() {
                    let count = if i < 2 { 4 } else if i < 4 { 5 } else { 7 };
                    let h = 15.0 / count as f32;
                    for y in 0..count {
                        if (i + y) % 2 == 0 {
                            fill(x, -7.5 + h * y as f32, w, h);
                        }
                    }
                }
            }
            Self::GpuClock => {
                for tick in 0..11 {
                    let angle = (165.0_f32 + 21.0 * tick as f32).to_radians();
                    let (dy, dx) = angle.sin_cos();
                    let r = if tick % 2 == 0 { 6.2 } else { 7.0 };
                    painter.line_segment([at(dx * r, dy * r + 1.5), at(dx * 8.2, dy * 8.2 + 1.5)], stroke);
                }
                painter.line_segment([at(0.0, 2.0), at(3.6, -3.1)], stroke);
                painter.circle_filled(at(0.0, 2.0), 1.4 * scale, ink);
            }
        }
    }
}

const STOCK_PERFORMANCE_TOGGLE_PITCH: f32 = 42.0;

fn stock_performance_toggle_columns(width: f32, scale: f32, has_glyph: bool) -> PerformanceToggleColumns {
    // Relative to the complete field: the stock 38-point pill ends 20
    // points before the edge. Scale down that extra clearance in a narrow pane.
    let extra_right = (4.0 * scale).min(width.max(0.0) * 0.04);
    let mut columns = performance_toggle_columns(width - extra_right, scale, has_glyph);
    // Stock performance rows reserve a 36-point icon lane plus 10 points
    // to the caption. Compact fields keep label/switch room before the icon.
    if let Some(glyph) = columns.icon {
        if columns.text.max >= glyph.min + 80.0 * scale {
            columns.icon = Some(Rangef::new(glyph.min, glyph.min + 36.0 * scale));
            columns.text.min = glyph.min + 46.0 * scale;
        } else {
            columns.icon = None;
            columns.text.min = glyph.min;
        }
    }
    columns
}

fn paint_stock_performance_surface(p: &Painter, rect: Rect, focused: bool, s: f32) {
    if focused {
        paint_qam_focused_surface(p, rect, paint::radius((4.0 * s).min(rect.height() * 0.5)), s);
    }
    let left = (16.0 * s).min(rect.width() * 0.16);
    let right = (13.0 * s).min(rect.width() * 0.16);
    let inside = Rect::from_min_max(rect.min + egui::vec2(left, 0.0),
        rect.max - egui::vec2(right, 0.0));
    paint_qam_field_surface(p, inside, false, s);
}

fn stock_toggle_pill(rect: Rect, switch: Rangef, cy: f32, s: f32) -> (Rect, f32) {
    let pill_scale = s.min(switch.span() / SpMetrics::TOGGLE_WIDTH);
    let h = SpMetrics::TOGGLE_HEIGHT * pill_scale;
    (Rect::from_min_max(pos2(rect.left() + switch.min, cy - h * 0.5),
        pos2(rect.left() + switch.max, cy + h * 0.5)), pill_scale)
}

pub(crate) fn stock_performance_toggle_height(p: &Painter, width: f32, icon: &str, label: &str, scale: f32) -> f32 {
    let s = primitives::sanitize_scale(scale);
    let columns = stock_performance_toggle_columns(width, s, PerformanceToggleGlyph::for_icon(icon).is_some());
    // Measure both inks once so entering focus or enabling high-contrast
    // changes no target geometry and cannot rebind an in-flight gesture.
    let h = [w::font(16.0 * s), w::font_semibold(16.0 * s)].into_iter().map(|font|
        wrap_performance_field(p, label, font, Color32::PLACEHOLDER, columns.text.span()).size().y)
        .fold(0.0_f32, f32::max);
    (h / s + 8.0).ceil().max(STOCK_PERFORMANCE_TOGGLE_PITCH)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_stock_performance_toggle(
    painter: &Painter, rect: Rect, icon: &str, label: &str, on: bool, focused: bool,
    scale: f32, palette: &SteamSkinPalette,
) {
    let visible = rect.intersect(painter.clip_rect());
    if !primitives::rect_is_finite(rect) || !visible.is_positive() { return; }
    let s = primitives::sanitize_scale(scale);
    let p = painter.with_clip_rect(visible);
    let glyph = PerformanceToggleGlyph::for_icon(icon);
    let columns = stock_performance_toggle_columns(rect.width(), s, glyph.is_some());
    let cy = rect.center().y;
    paint_stock_performance_surface(&p, rect, focused, s);
    if let (Some(glyph), Some(slot)) = (glyph, columns.icon) {
        let clip = Rect::from_min_max(pos2(rect.left() + slot.min, rect.top()),
            pos2(rect.left() + slot.max, rect.bottom())).intersect(visible);
        if clip.is_positive() {
            // The available switch has the same high-emphasis label and
            // icon when either on or off. The unavailable painter stays dim.
            glyph.paint(&p.with_clip_rect(clip), pos2(rect.left() + slot.center(), cy), s,
                if focused { palette.text_primary } else { SpPalette::FIELD_LABEL });
        }
    }
    let high_contrast = p.ctx().data(|d| {
        d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
    });
    let (font, ink) = if focused || high_contrast {
        (w::font_semibold(16.0 * s), palette.text_primary)
    } else {
        (w::font(16.0 * s), SpPalette::FIELD_LABEL)
    };
    let tx = rect.left() + columns.text.min;
    let text_clip = Rect::from_min_max(pos2(tx, rect.top()),
        pos2(rect.left() + columns.text.max, rect.bottom())).intersect(visible);
    if text_clip.is_positive() {
        let galley = wrap_performance_field(&p, label, font, ink, columns.text.span());
        let y = cy - galley.size().y * 0.5;
        p.with_clip_rect(text_clip).galley(pos2(tx, y), galley, ink);
    }
    let (pill, pill_scale) = stock_toggle_pill(rect, columns.switch, cy, s);
    let clip = pill.intersect(visible);
    if clip.is_positive() {
        primitives::sp_toggle(&p.with_clip_rect(clip), pill, on, focused, if on { 1.0 } else { 0.0 }, pill_scale);
    }
}

impl DisabledToggleRow {
    pub(crate) fn measure(p: &Painter, field_width: f32, scale: f32, icon: &str, label: &str, reason: &str) -> Self {
        let scale = primitives::sanitize_scale(scale);
        let palette = SteamSkinPalette::steam_deck_dark();
        let stock = PerformanceToggleGlyph::for_icon(icon).is_some();
        let columns = if stock { stock_performance_toggle_columns(field_width, scale, true) }
            else { performance_toggle_columns(field_width, scale, !icon.is_empty()) };
        let width = columns.text.span();
        let contrast = p.ctx().data(|d| {
            d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
        });
        let label_font = if contrast { w::font_semibold(16.0 * scale) } else { w::font(16.0 * scale) };
        let label_ink = if contrast { palette.text_primary } else { SpPalette::FIELD_LABEL };
        let line_height = p.fonts_mut(|fonts| fonts.row_height(&label_font));
        let label = wrap_performance_field(p, label, label_font, label_ink, width);
        let reason = wrap_performance_field(p, reason, w::font_medium(12.0 * scale), palette.text_secondary, width);
        // The switch and the label are in disjoint columns. A short reason
        // begins immediately under the measured label, not under the bottom
        // of the independent switch lane. Preserve full wrapped text instead
        // of reserving a second control-height block or eliding the reason.
        let (label_y, control_y, reason_y, padding) = if stock {
            let padding = scale;
            let first_line = label.rows.first().map_or(line_height, |r| r.size.y);
            let label_y = padding;
            let control_y = (label_y + first_line * 0.5)
                .max(padding + SpMetrics::TOGGLE_HEIGHT * scale * 0.5);
            let reason_y = label_y + label.size().y + scale;
            (label_y, control_y, reason_y, padding)
        } else {
            let padding = 8.0 * scale;
            let control_height = line_height.max(SpMetrics::TOGGLE_HEIGHT * scale);
            let control_y = padding + control_height * 0.5;
            let label_y = control_y - line_height * 0.5;
            let reason_y = (label_y + label.size().y).max(padding + control_height) + 4.0 * scale;
            (label_y, control_y, reason_y, padding)
        };
        let minimum = if stock { STOCK_PERFORMANCE_TOGGLE_PITCH } else { 48.0 };
        let bottom = (reason_y + reason.size().y)
            .max(control_y + SpMetrics::TOGGLE_HEIGHT * scale * 0.5);
        let height = ((bottom + padding) / scale).ceil().max(minimum);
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
        if PerformanceToggleGlyph::for_icon(icon).is_some() {
            paint_stock_performance_surface(&p, rect, false, s);
        } else {
            paint_qam_field_surface(&p, rect, false, s);
        }
        if let Some(glyph) = self.columns.icon {
            let slot = Rect::from_min_max(
                pos2(rect.left() + glyph.min, rect.top()),
                pos2(rect.left() + glyph.max, rect.bottom()),
            ).intersect(visible);
            if slot.is_positive() {
                let glyph_painter = dim.with_clip_rect(slot);
                let center = pos2(rect.left() + glyph.center(), rect.top() + self.control_y);
                if let Some(stock) = PerformanceToggleGlyph::for_icon(icon) {
                    stock.paint(&glyph_painter, center, s, palette.text_primary);
                } else {
                    glyph_painter.text(center, Align2::CENTER_CENTER, icon, w::font(20.0 * s), palette.text_secondary);
                }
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
            let (pill, pill_scale) = stock_toggle_pill(rect, switch, rect.top() + self.control_y, s);
            let clip = visible.intersect(pill);
            if clip.is_positive() {
                let pill_painter = dim.with_clip_rect(clip);
                if let Some(on) = selected {
                    primitives::sp_toggle(&pill_painter, pill, on, false, if on { 1.0 } else { 0.0 }, pill_scale);
                } else {
                    pill_painter.rect_filled(pill, pill.height() * 0.5, palette.text_secondary.gamma_multiply(0.35));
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

/// Measure a disabled/paused/unread Performance slider row so wrapped localized
/// captions never overlap the neutral rail or stop legend.
pub(crate) fn disabled_performance_slider_height(
    p: &Painter,
    width: f32,
    scale: f32,
    title: &str,
    reason: &str,
    has_stops: bool,
) -> f32 {
    let s = primitives::sanitize_scale(scale);
    let caption = DisabledSliderCaption::measure(p, width, s, title, reason);
    let base = if has_stops { 76.0 } else { 64.0 };
    let caption_bottom = if caption.stacked {
        caption.stacked_caption_end()
    } else {
        20.0 * s + 0.5 * caption.title.size().y.max(caption.reason.size().y) + 3.0 * s
    };
    let radius = 0.5 * SpMetrics::SLIDER_HANDLE_DIAMETER * s;
    let legend = if has_stops {
        p.fonts_mut(|fonts| fonts.row_height(&w::font_bold(10.0 * s)))
    } else {
        0.0
    };
    let min_rail_y = caption_bottom + radius + 2.0 * s;
    let needed = ((min_rail_y + radius + legend + s) / s).ceil();
    (base + caption.extra_height()).max(needed)
}

/// Paint a disabled, paused, pending, or unread Performance slider. Renders
/// only the neutral unfilled track and passive stop labels — never a selected
/// thumb, blue active fill, active tick, or focus highlight.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_disabled_performance_slider(
    p: &Painter,
    rect: Rect,
    title: &str,
    reason: &str,
    stops: &[&str],
    scale: f32,
    opacity: f32,
) {
    let visible = rect.intersect(p.clip_rect());
    if !primitives::rect_is_finite(rect) || !visible.is_positive() {
        return;
    }
    let s = primitives::sanitize_scale(scale);
    let p = p.with_clip_rect(visible);
    paint_qam_field_surface(&p, rect, false, s);
    let caption = DisabledSliderCaption::measure(&p, rect.width(), s, title, reason);
    let (inset_left, inset_right) = performance_rail_insets(rect.width(), s);
    let left = rect.left() + inset_left;
    let right = rect.right() - inset_right;
    let width = right - left;
    let radius = 0.5 * SpMetrics::SLIDER_HANDLE_DIAMETER * s;
    let has_stops = (2..=8).contains(&stops.len());
    let legend_font = w::font_bold(10.0 * s);
    let legend_h = if has_stops {
        p.fonts_mut(|fonts| fonts.row_height(&legend_font))
    } else {
        0.0
    };
    let caption_bottom = if caption.stacked {
        caption.stacked_caption_end()
    } else {
        20.0 * s + 0.5 * caption.title.size().y.max(caption.reason.size().y) + 3.0 * s
    };
    let rail_y = (rect.bottom() - if has_stops {
        (30.0 * s).max(radius + legend_h + s)
    } else {
        (18.0 * s).max(radius + s)
    }).max(rect.top() + caption_bottom + radius + 2.0 * s);
    let track_height = SpMetrics::SLIDER_TRACK_HEIGHT * s;
    let rail_clip = caption.rail_clip(rect).intersect(visible);
    if width > 2.0 * radius && rail_y + track_height * 0.5 <= rect.bottom() && rail_clip.is_positive() {
        let mut disabled = p.with_clip_rect(rail_clip);
        disabled.set_opacity(opacity * 0.55);
        let rail = Rect::from_min_max(
            pos2(left, rail_y - track_height * 0.5),
            pos2(right, rail_y + track_height * 0.5),
        );
        // Unfilled neutral rail only: never depict a selected stop, blue fill,
        // upright active tick, or handle circle for an unavailable/paused slider.
        disabled.rect_filled(rail, paint::radius(track_height * 0.5), SpPalette::SLIDER_TRACK_UNFILLED);
        let travel = rail.shrink2(egui::vec2(radius, 0.0));
        let legend_y = rail_y + radius;
        if has_stops && travel.is_positive() && legend_y + legend_h <= rect.bottom() {
            let ink = Color32::from_rgb(150, 150, 150);
            let step = travel.width() / (stops.len() - 1) as f32;
            for (i, stop) in stops.iter().enumerate() {
                let (x, align, text_width) = match (stops.len(), i) {
                    (2, 0) => (left, Align2::LEFT_TOP, (0.45 * width).max(1.0)),
                    (2, _) => (right, Align2::RIGHT_TOP, (0.45 * width).max(1.0)),
                    _ => (travel.left() + i as f32 * step, Align2::CENTER_TOP, (step * 0.9).min(48.0 * s).max(1.0)),
                };
                paint::line(&disabled, pos2(x, legend_y), align, stop, legend_font.clone(), ink, text_width);
            }
        }
    }
    caption.paint(&p, rect, opacity);
}

/// Overlay labels retain the existing five stops; the selected stop is already
/// shown by the thumb, so deliberately do not repeat its text beside the title.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_hud_overlay_slider(
    p: &Painter,
    rect: Rect,
    label: &str,
    _value: &str,
    fraction: f32,
    ticks: &[&str; 5],
    focused: bool,
    scale: f32,
    motion: Option<primitives::SpSliderFocus>,
) -> Rect {
    paint_performance_slider(p, rect, label, "", Some(fraction), ticks, focused, scale, motion)
}

fn performance_rail_insets(width: f32, s: f32) -> (f32, f32) {
    ((16.0 * s).min(width * 0.16), (13.0 * s).min(width * 0.16))
}

/// The same measured galley geometry drives row allocation, painting,
/// clipping, and the rail returned to the host's existing edit gate.
struct PairedHeader {
    title: std::sync::Arc<egui::Galley>,
    value: std::sync::Arc<egui::Galley>,
    stacked: bool,
    title_y: f32,
    value_y: f32,
    bottom: f32,
    rail_y: f32,
    height: f32,
}

fn measure_paired_header(p: &Painter, width: f32, s: f32, title: &str, caption: &str) -> PairedHeader {
    let available = width.max(1.0);
    let font = w::font(16.0 * s);
    let line = p.fonts_mut(|fonts| fonts.row_height(&font));
    let title_line = p.layout_no_wrap(title.to_owned(), font.clone(), Color32::PLACEHOLDER);
    let value_line = p.layout_no_wrap(caption.to_owned(), font.clone(), Color32::PLACEHOLDER);
    let title_only = caption.is_empty();
    let stacked = title.contains('\n') || caption.contains('\n')
        || title_line.size().x + if title_only { 0.0 } else { value_line.size().x + 8.0 * s } > available;
    let normal_center = (10.0 * s).max(line * 0.5);
    let top = normal_center - line * 0.5;
    let (title, value, title_y, value_y) = if stacked {
        let title = wrap_performance_field(p, title, font.clone(), Color32::PLACEHOLDER, available);
        let value = wrap_performance_field(p, caption, font, Color32::PLACEHOLDER, available);
        let value_y = if title_only { top } else { top + title.size().y + 3.0 * s };
        (title, value, top, value_y)
    } else {
        let title_y = (normal_center - title_line.size().y * 0.5).max(0.0);
        let value_y = (normal_center - value_line.size().y * 0.5).max(0.0);
        (title_line, value_line, title_y, value_y)
    };
    let ink_bottom = if title_only { title_y + title.size().y }
        else { (title_y + title.size().y).max(value_y + value.size().y) };
    let nominal_bottom = normal_center + line * 0.5;
    let extension = if stacked {
        ((ink_bottom + 2.0 * s - nominal_bottom) / s).ceil().max(0.0) * s
    } else { 0.0 };
    // Use actual galley extent for the clip, including a small point of
    // rounding room. No guess from nominal font row-height alone.
    let bottom = ink_bottom.max(nominal_bottom) + 0.5 * s;
    let radius = SpMetrics::SLIDER_HANDLE_DIAMETER * s * 0.5;
    let rail_y = (normal_center + extension + 28.0 * s).max(bottom + s + radius);
    let legend = p.fonts_mut(|fonts| fonts.row_height(&w::font_bold(10.0 * s)));
    let height = (76.0 + extension / s)
        .max(((rail_y + radius + legend + s) / s).ceil());
    PairedHeader { title, value, stacked, title_y, value_y, bottom, rail_y, height }
}

pub(crate) fn paired_performance_row_height(p: &Painter, width: f32, s: f32, title: &str, caption: &str) -> f32 {
    let s = primitives::sanitize_scale(s);
    let (left, right) = performance_rail_insets(width, s);
    measure_paired_header(p, width - left - right, s, title, caption).height
}

/// HUD's long localized title uses the same measured header as the live
/// rail. The selected number is already indicated by the five stops.
pub(crate) fn hud_overlay_row_height(p: &Painter, width: f32, s: f32, title: &str) -> f32 {
    paired_performance_row_height(p, width, s, title, "")
}

/// The QAM performance rail uses the same header, complete track face and
/// thumb geometry across the launcher, native viewport and a narrow drawer.
/// The returned rect represents only thumb centers, never the painted endcaps.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_performance_slider(
    p: &Painter,
    rect: Rect,
    title: &str,
    caption: &str,
    fraction: Option<f32>,
    stops: &[&str],
    focused: bool,
    scale: f32,
    motion: Option<primitives::SpSliderFocus>,
) -> Rect {
    let visible = rect.intersect(p.clip_rect());
    if !primitives::rect_is_finite(rect) || !visible.is_positive() {
        return Rect::NOTHING;
    }
    // Invalid projections must look disabled and issue no focus highlight or
    // input target. Only a normalized finite fraction from the typed host admits a thumb.
    let fraction = fraction.filter(|value| value.is_finite() && (0.0..=1.0).contains(value));
    let s = primitives::sanitize_scale(scale);
    let p = p.with_clip_rect(visible);
    let palette = SteamSkinPalette::steam_deck_dark();
    let contrast = p.ctx().data(|d| {
        d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
    });
    let (inset_left, inset_right) = performance_rail_insets(rect.width(), s);
    let left = rect.left() + inset_left;
    let right = rect.right() - inset_right;
    let width = right - left;
    let radius = 0.5 * SpMetrics::SLIDER_HANDLE_DIAMETER * s;
    let header = measure_paired_header(&p, width, s, title, caption);
    let header_bottom = rect.top() + header.bottom;
    let rail_y = rect.top() + header.rail_y;
    let header_clip = Rect::from_min_max(pos2(left, rect.top()), pos2(right, header_bottom))
        .intersect(visible);
    let legend_font = w::font_bold(10.0 * s);
    let legend_h = p.fonts_mut(|fonts| fonts.row_height(&legend_font));
    let legend_y = rail_y + radius;
    // The paired FPS control carries the current profile's exact value and
    // its bounded endpoints. A visible thumb band alone is not a complete
    // editable row when a scope switch/reflow leaves its caption or range
    // under a neighboring clip. Keep the current values passively painted,
    // but retire focus motion and return no edit travel until all are visible.
    // Empty-caption HUD rails and callers without paired bounds retain their
    // original independent geometry contract.
    let complete_value = if !caption.is_empty() && stops.len() == 2 {
        let title_rect = Align2::LEFT_TOP.anchor_size(
            pos2(left, rect.top() + header.title_y), header.title.size());
        let (value_x, align) = if header.stacked { (left, Align2::LEFT_TOP) } else { (right, Align2::RIGHT_TOP) };
        let value_rect = align.anchor_size(pos2(value_x, rect.top() + header.value_y), header.value.size());
        let complete_header = !header.title.elided && !header.value.elided
            && header_clip.expand(0.0001).contains_rect(title_rect)
            && header_clip.expand(0.0001).contains_rect(value_rect);
        let complete_bounds = legend_y + legend_h <= rect.bottom()
            && stops.iter().enumerate().all(|(i, stop)| {
                let (x, align) = if i == 0 { (left, Align2::LEFT_TOP) } else { (right, Align2::RIGHT_TOP) };
                let galley = paint::layout_line(&p, stop, legend_font.clone(),
                    Color32::PLACEHOLDER, 0.45 * width);
                let bounds = align.anchor_size(pos2(x, legend_y), galley.size());
                !stop.is_empty() && !galley.elided && visible.expand(0.0001).contains_rect(bounds)
            });
        complete_header && complete_bounds
    } else { true };
    let focused = focused && fraction.is_some() && complete_value;
    let idle = !focused && !contrast;
    let title_ink = if idle { SpPalette::FIELD_LABEL } else { palette.text_primary };
    if caption.is_empty() {
        paint_qam_field_surface(&p, rect, focused, s);
    } else {
        paint_stock_performance_surface(&p, rect, focused, s);
    }
    if header_clip.is_positive() {
        let hp = p.with_clip_rect(header_clip);
        paint::line_galley(&hp, pos2(left, rect.top() + header.title_y), Align2::LEFT_TOP,
            title, header.title, title_ink);
        if !caption.is_empty() {
            let (value_x, align) = if header.stacked { (left, Align2::LEFT_TOP) } else { (right, Align2::RIGHT_TOP) };
            paint::line_galley(&hp, pos2(value_x, rect.top() + header.value_y), align,
                caption, header.value, title_ink);
        }
    }
    if width <= 2.0 * radius {
        return Rect::NOTHING;
    }
    let track_height = SpMetrics::SLIDER_TRACK_HEIGHT * s;
    let rail_clip_top = header_bottom + s;
    if rail_y + radius > rect.bottom() {
        return Rect::NOTHING;
    }
    let rail = Rect::from_min_max(
        pos2(left, rail_y - track_height * 0.5),
        pos2(right, rail_y + track_height * 0.5),
    );
    // Focus animation may extend beyond the base thumb; it may not paint
    // into the title or turn a partly clipped stop into a writable stop.
    let rail_clip = Rect::from_min_max(pos2(rect.left(), rail_clip_top), rect.right_bottom())
        .intersect(visible);
    let rail_painter = p.with_clip_rect(rail_clip);
    let travel = if let Some(fraction) = fraction {
        primitives::paint_sp_slider_control(&rail_painter, rail, fraction,
            None, focused, false, s, true, motion)
    } else {
        // Off is not a selected limit. The remembered step remains in the
        // host controller, but gives no coloured fill, thumb, or edit target.
        rail_painter.rect_filled(rail, paint::radius(track_height * 0.5), SpPalette::SLIDER_TRACK_UNFILLED);
        rail.shrink2(egui::vec2(radius, 0.0))
    };
    if (2..=8).contains(&stops.len()) && travel.is_positive()
        && legend_y + legend_h <= rect.bottom()
    {
        let ink = if idle { Color32::from_rgb(150, 150, 150) } else { palette.text_secondary };
        let step = travel.width() / (stops.len() - 1) as f32;
        for (i, stop) in stops.iter().enumerate() {
            let (x, align, text_width) = match (stops.len(), i) {
                (2, 0) => (left, Align2::LEFT_TOP, 0.45 * width),
                (2, _) => (right, Align2::RIGHT_TOP, 0.45 * width),
                _ => (travel.left() + i as f32 * step, Align2::CENTER_TOP, (step * 0.9).min(48.0 * s)),
            };
            paint::line(&p, pos2(x, legend_y), align, stop, legend_font.clone(), ink, text_width);
        }
    }
    if fraction.is_some() && complete_value { usable_hud_overlay_travel(travel, rail_clip, radius) }
    else { Rect::NOTHING }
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
    // Match the measured reference's 16pt semibold, normal case, subdued
    // heading. The section divider belongs to the preceding mode row, not
    // under this heading or across its information action.
    paint_qam_section_header_tinted(&p, title_rect, title, QamPalette::RAIL_ICON_IDLE, s);
    if let Some(badge) = badge {
        let center = badge.center() + egui::vec2(0.0, (2.0*s).min((badge.height()*0.5-8.75*s).max(0.0)));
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
    let height = ((value_y + value.size().y) / s + 8.0).ceil();
    StackedReadout { label, value, value_y, height }
}

fn readout_min_height(kind: ReadoutKind) -> f32 {
    if matches!(kind, ReadoutKind::GlobalProfile | ReadoutKind::PerGameProfile) {
        64.0
    } else {
        MIN_READOUT_ROW
    }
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
        readout_min_height(kind)
    } else {
        stacked_readout(p, width, s, label, label_width, value).height.max(readout_min_height(kind))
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
    let (left, width) = readout_columns(rect.width(), s);
    // A narrowed icon lane must shrink with its copy inset, rather than
    // drawing the fixed-size icon across the translated profile text.
    if matches!(model.kind, K::GlobalProfile | K::PerGameProfile) {
        let icon_lane = Rect::from_min_max(rect.min, pos2(rect.left() + left, rect.bottom()));
        let icon_x = (22.0 * s).min(left * 0.5 + s);
        let icon_size = (20.0 * s).min((2.0 * icon_x.min(left - icon_x) - 2.0 * s).max(1.0));
        let icon_clip = visible.intersect(icon_lane);
        if icon_clip.is_positive() {
            p.with_clip_rect(icon_clip).text(
                rect.left_center() + egui::vec2(icon_x, 0.0),
                Align2::CENTER_CENTER, icon, w::font(icon_size), icon_fg,
            );
        }
    } else {
        p.text(
            rect.left_center() + egui::vec2(22.0 * s, 0.0),
            Align2::CENTER_CENTER, icon, w::font(20.0 * s), icon_fg,
        );
    }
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
    // Profile scope and diagnostic rows now both reserve this exact stack at
    // their production allocation point. Keep the supplied value intact.
    let stack = stacked_readout(&p, width, s, label, title_width, model.value);
    p.galley(pos2(left, rect.top() + 7.0 * s), stack.label, title_fg);
    p.galley(pos2(left, rect.top() + stack.value_y), stack.value, value_fg);
}

fn stacked_label_size(size: f32, available: f32, measured: f32) -> f32 {
    size * (available / measured.max(1.0)).clamp(0.78, 1.0)
}

fn inline_readout(available: f32, label: f32, value: f32, scale: f32) -> bool {
    label + value + 12.0 * scale <= available
}

pub(crate) fn preset_dropdown_scale(screen: Rect, scale: f32) -> Option<f32> {
    // The writable Performance preset passes an empty title to the picker.
    // Reserving the preview's title here can close a still usable modal.
    fit_preset_dropdown_scale(screen, scale, 0.0)
}

fn fit_preset_dropdown_scale(screen: Rect, scale: f32, header: f32) -> Option<f32> {
    if !primitives::rect_is_finite(screen) || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let list_padding = 16.0;
    let chrome = list_padding + header;
    let min_row = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, 0.5);
    let height = screen.height() * 0.85;
    // Keep one complete input row. The 44-point minimum still applies when
    // the nominal row scales below it; the scrollable list handles the rest.
    let s = primitives::sanitize_scale(scale)
        .min(height / (chrome + SpMetrics::FIELD_ROW_HEIGHT))
        .min((height - min_row) / chrome);
    (s >= 0.5 && screen.width() * 0.90 - list_padding * s >= min_row).then_some(s)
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
        // This preview actually paints a title; keep its header allowance.
        let Some(scale) = fit_preset_dropdown_scale(screen, scale, 48.0) else {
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
        let mut textures = crate::test_textures::FrameTextures::default();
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
        textures.finish(&mut out);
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
                let mut textures = crate::test_textures::FrameTextures::default();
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
                textures.finish(&mut out);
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
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 720.0));
        for s in [1.0_f32, 1.25, 1.42, 1.4375, 1.5] {
            for (width, title, force_wrap) in [
                (128.0, "Overlay level", false), (280.0, "Overlay level", false),
                (380.0, "Overlay level", false), (128.0, "Performance overlay level", true),
            ] {
                let ticks = ["Off", "1", "2", "3", "4"];
                let mut row = Rect::NOTHING;
                let mut track = Rect::NOTHING;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    // The native host now measures the full title before
                    // allocation (ae4242326); a fixed 76-point fixture was
                    // the old intentionally single-line contract.
                    let height = hud_overlay_row_height(ui.painter(), width * s, s, title);
                    row = Rect::from_min_size(pos2(80.0, 60.0), vec2(width * s, height * s));
                    track = paint_hud_overlay_slider(ui.painter(), row, title, "Off",
                        0.0, &ticks, false, s, None);
                    assert!(row.contains_rect(track) && track.is_positive());
                    let (left, right) = performance_rail_insets(row.width(), s);
                    let measured = measure_paired_header(ui.painter(), row.width() - left - right, s, title, "");
                    let single_line = ui.painter().fonts_mut(|fonts| fonts.row_height(&w::font(16.0 * s)));
                    let extra_title = (measured.title.size().y - single_line).max(0.0);
                    assert!(!measured.title.elided);
                    if force_wrap {
                        assert!(measured.stacked && measured.title.rows.len() > 1 && height > 76.0);
                    }
                    if measured.title.rows.len() == 1 {
                        // Preserve the original compact raised-rail assertion.
                        assert!(track.center().y < row.top() + 46.0 * s);
                    }
                    // The old raised threshold still holds relative to the
                    // title's *actual* extra ink, not an arbitrary taller row.
                    assert!(track.center().y - extra_title < row.top() + 46.0 * s,
                        "live HUD rail should no longer sink to the old row-bottom anchor");
                    assert!(row.top() + measured.title_y + measured.title.size().y
                        < track.center().y - 12.0 * s);
                    assert!((track.center().y - row.top() - measured.rail_y).abs() < 0.001);
                    for i in 0..5 {
                        let x = track.left() + track.width() * i as f32 / 4.0;
                        assert!(row.contains(pos2(x, track.center().y)));
                    }
                    let hidden = ui.painter().with_clip_rect(row.translate(vec2(0.0, row.height() + s)));
                    assert_eq!(paint_hud_overlay_slider(&hidden, row, title, "Off",
                        0.0, &ticks, false, s, None), Rect::NOTHING);
                    let cut = Rect::from_min_max(pos2(row.left(), track.center().y - s), row.max);
                    assert_eq!(paint_hud_overlay_slider(&ui.painter().with_clip_rect(cut), row, title, "Off",
                        0.0, &ticks, false, s, None), Rect::NOTHING);
                });
                textures.finish(&mut out);
                let painted_title = out.shapes.iter().any(|shape| match &shape.shape {
                    Shape::Text(t) if t.galley.text() == title => {
                        let ink = t.galley.rect.translate(t.pos.to_vec2());
                        !t.galley.elided && shape.clip_rect.expand(0.01).contains_rect(ink)
                            && ink.bottom() < track.center().y - 12.0 * s
                    }
                    _ => false,
                });
                assert!(painted_title, "allocated title must be painted completely above the rail");
                let rail = out.shapes.iter().find_map(|shape| match &shape.shape {
                    Shape::Rect(r) if r.fill == SpPalette::SLIDER_TRACK_UNFILLED
                        && (r.rect.height() - 6.0*s).abs() < 0.001
                        && (r.rect.center().y - track.center().y).abs() < 0.001
                        => Some(r.rect),
                    _ => None,
                }).expect("real full rail at the five-stop centers");
                assert!((track.left() - rail.left() - 12.0*s).abs() < 0.001);
                assert!((rail.right() - track.right() - 12.0*s).abs() < 0.001);
                if width >= 280.0 {
                    for tick in ticks {
                        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                            Shape::Text(t) if t.galley.text() == tick && !t.galley.elided)));
                    }
                }
            }
        }
    }

    #[test]
    fn w48_stock_qam_rail_uses_full_caps_keeps_real_centers_and_hides_overlay_value() {
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            for width in [128.0_f32, 299.0, 402.0] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 500.0));
                let row = Rect::from_min_size(pos2(30.0, 40.0), vec2(width * s, 76.0 * s));
                let left = row.left() + 16.0 * s;
                let right = row.right() - 13.0 * s;
                let mut track = Rect::NOTHING;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    track = paint_hud_overlay_slider(ui.painter(), row, "Overlay level", "REDUNDANT",
                        0.5, &["Off", "1", "2", "3", "4"], false, s, None);
                });
                textures.finish(&mut out);
                assert!((track.left() - (left + 12.0 * s)).abs() < 0.001);
                assert!((track.right() - (right - 12.0 * s)).abs() < 0.001);
                let rail = out.shapes.iter().find_map(|draw| match &draw.shape {
                    Shape::Rect(r) if r.fill == SpPalette::SLIDER_TRACK_UNFILLED
                        && (r.rect.height() - 6.0 * s).abs() < 0.001 => Some(r.rect),
                    _ => None,
                }).expect("full-width solid rail");
                assert!((rail.left() - left).abs() < 0.001 && (rail.right() - right).abs() < 0.001);
                for draw in &out.shapes {
                    match &draw.shape {
                        Shape::Text(t) => assert_ne!(t.galley.text(), "REDUNDANT"),
                        Shape::LineSegment { points, .. } if (points[0].x - points[1].x).abs() < 0.001 =>
                            panic!("unexpected upright stroke on performance rail"),
                        _ => {}
                    }
                }
            }
        }
    }

    #[test]
    fn m46n_reloaded_scope_restores_the_right_cap_without_painting_a_remembered_off_thumb() {
        use client::perf_profile::{
            FpsLimit::{Fps24, Fps60, Fps120, Off}, LoadStatus, PROFILES_FILENAME, ProfileStore,
            load_from_path, save_to_path_verified,
        };

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(PROFILES_FILENAME);
        let mut store = ProfileStore::default();
        store.update_active(None, |p| p.fps_limit = Fps24);
        for (app, cap) in [(41, Fps120), (42, Fps60)] {
            assert!(store.set_per_game_enabled(app, true));
            assert!(store.update_active(Some(app), |p| p.fps_limit = cap));
        }
        assert!(store.update_active(Some(41), |p| p.fps_limit = Off));
        save_to_path_verified(&path, &store).unwrap();
        drop(store);

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(855.0, 682.0));
        let row = Rect::from_min_size(pos2(48.0, 128.0), vec2(299.0, 76.0));
        let paint = |app, expected_cap: Option<u32>, expected_center: Option<f32>| {
            let (store, status) = load_from_path(&path);
            assert_eq!(status, LoadStatus::Loaded);
            let selected = store.active_profile(app).fps_limit.as_u32();
            assert_eq!(selected, expected_cap);
            let fraction = selected.map(|value| (value - 24) as f32 / 96.0);
            let caption = selected.map_or_else(|| t!("Off").to_owned(), |v| format!("{v} FPS"));
            let mut rail = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                rail = paint_performance_slider(ui.painter(), row, "FPS limit", &caption, fraction,
                    &["24", "120"], false, 1.0, None);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let mut thumbs = out.shapes.iter().filter_map(|shape| match &shape.shape {
                Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG => Some(c.center),
                _ => None,
            });
            let caption_visible = out.shapes.iter().any(|shape| matches!(&shape.shape,
                Shape::Text(t) if t.galley.text() == caption && !t.galley.elided
                    && shape.clip_rect.expand(0.01).contains_rect(t.galley.rect.translate(t.pos.to_vec2()))));
            assert!(caption_visible, "the exact selected value must survive a scope change");
            if let Some(x) = expected_center {
                assert!(rail.is_positive());
                let expected = pos2(rail.left() + x * rail.width(), rail.center().y);
                assert!(thumbs.next().unwrap().distance(expected) < 0.01);
            } else {
                assert_eq!(rail, Rect::NOTHING);
            }
            assert!(thumbs.next().is_none(), "no stale thumb from a previous scope");
        };
        paint(None, Some(24), Some(0.0));
        paint(Some(42), Some(60), Some(0.375));
        paint(Some(41), None, None);
        let (mut store, _) = load_from_path(&path);
        assert_eq!(store.remembered_fps(Some(41)), Some(Fps120));
        assert!(store.set_per_game_enabled(41, false));
        save_to_path_verified(&path, &store).unwrap();
        paint(Some(41), Some(24), Some(0.0));
        assert!(store.set_per_game_enabled(41, true));
        let own_cap = store.remembered_fps(Some(41)).unwrap();
        assert!(store.update_active(Some(41), |p| p.fps_limit = own_cap));
        save_to_path_verified(&path, &store).unwrap();
        paint(Some(41), Some(120), Some(1.0));
        paint(Some(42), Some(60), Some(0.375));
    }

    #[test]
    fn m51h_fps_scope_off_idle_and_view_gap_paint_only_the_current_profile() {
        use client::perf_profile::{FpsLimit::{Fps24, Fps60, Fps120, Off}, ProfileStore,
            LoadStatus, PROFILES_FILENAME, load_from_path, save_to_path_verified};
        use egui::{Event, Modifiers, PointerButton, RawInput};

        let mut store = ProfileStore::default();
        assert!(store.update_active(None, |p| p.fps_limit = Fps24));
        for (app, cap) in [(41, Fps120), (42, Fps60)] {
            assert!(store.set_per_game_enabled(app, true));
            assert!(store.update_active(Some(app), |p| p.fps_limit = cap));
        }
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(PROFILES_FILENAME);
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(855.0, 682.0));
        let row = Rect::from_min_size(pos2(48.0, 128.0), vec2(299.0, 76.0));
        let press = |at, pressed| Event::PointerButton {
            pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let paint = |store: &ProfileStore, app, shown, events: Vec<Event>| {
            let cap = store.active_profile(app).fps_limit.as_u32();
            let fraction = cap.map(|v| (v - 24) as f32 / 96.0);
            let caption = cap.map_or_else(|| "Off".to_owned(), |v| format!("{v} FPS"));
            let mut travel = Rect::NOTHING;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                if shown {
                    travel = paint_performance_slider(ui.painter(), row, "FPS limit", &caption,
                        fraction, &["24", "120"], true, 1.0, None);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let thumbs: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG => Some(c.center),
                _ => None,
            }).collect();
            if let Some(value) = fraction.filter(|_| shown) {
                assert!(travel.is_positive());
                assert_eq!(thumbs.len(), 1);
                let center = pos2(travel.left() + travel.width() * value, travel.center().y);
                assert!(thumbs[0].distance(center) < 0.01);
            } else {
                assert_eq!(travel, Rect::NOTHING);
                assert!(thumbs.is_empty(), "held old focus cannot paint a remembered Off cap or hidden rail");
            }
            if shown {
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                    Shape::Text(t) if t.galley.text() == caption && !t.galley.elided)));
            }
            travel
        };

        let bar = paint(&store, Some(41), true, vec![]);
        let at = bar.right_center();
        paint(&store, Some(41), true, vec![Event::PointerMoved(at), press(at, true)]);
        assert!(store.update_active(Some(41), |p| p.fps_limit = Off));
        assert_eq!(store.remembered_fps(Some(41)), Some(Fps120));
        save_to_path_verified(&path, &store).unwrap();
        let (readback, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Loaded);
        store = readback;
        assert_eq!(store.remembered_fps(Some(41)), Some(Fps120));
        paint(&store, Some(41), true, vec![Event::PointerMoved(bar.center())]);
        paint(&store, None, false, vec![press(at, false), Event::PointerGone]);
        paint(&store, None, true, vec![]);
        assert_eq!(store.active_profile(None).fps_limit, Fps24);
        assert_eq!(store.active_profile(Some(41)).fps_limit, Off);
        assert_eq!(store.active_profile(Some(42)).fps_limit, Fps60);

        let restore = store.remembered_fps(Some(41)).unwrap();
        assert!(store.update_active(Some(41), |p| p.fps_limit = restore));
        paint(&store, Some(41), true, vec![]);
        paint(&store, Some(42), true, vec![]);
        assert_eq!(store.active_profile(None).fps_limit, Fps24);
        assert_eq!(store.active_profile(Some(41)).fps_limit, Fps120);
        assert_eq!(store.active_profile(Some(42)).fps_limit, Fps60);
    }

    #[test]
    fn w49_paired_fps_shares_stock_rail_centres_and_off_has_no_target() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 520.0));
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            for width in [129.0, 299.0, 402.0] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let value = "120 FPS (119.88 Hz)";
                let title = "FPS limit";
                for fraction in [Some(0.0), Some(0.625), Some(1.0), None, Some(f32::NAN), Some(-0.01), Some(1.01)] {
                     let admitted = fraction.filter(|f| f.is_finite() && (0.0..=1.0).contains(f));
                    let mut bar = Rect::NOTHING;
                    let mut row = Rect::NOTHING;
                    let mut overlay = Rect::NOTHING;
                    let caption = if admitted.is_some() { value } else { "Off (119.88 Hz)" };
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        let height = paired_performance_row_height(ui.painter(), width * s, s, title, caption);
                        row = Rect::from_min_size(pos2(36.0, 28.0), vec2(width * s, height * s));
                        if width < 150.0 && admitted.is_some() { assert!(height > 76.0); }
                        bar = paint_performance_slider(ui.painter(), row, title, caption, fraction,
                            &["24", "120"], false, s, None);
                        if width >= 299.0 {
                            let other = Rect::from_min_size(row.min + vec2(0.0, 160.0), vec2(width * s, 76.0 * s));
                            overlay = paint_hud_overlay_slider(ui.painter(), other, "Overlay", "", 0.5,
                                &["Off", "1", "2", "3", "4"], false, s, None);
                        }
                    });
                    textures.finish(&mut out);
                    let rail = out.shapes.iter().find_map(|draw| match &draw.shape {
                        Shape::Rect(r) if r.fill == SpPalette::SLIDER_TRACK_UNFILLED
                            && row.contains_rect(r.rect) && (r.rect.height() - 6.0 * s).abs() < 0.001 => Some(r.rect),
                        _ => None,
                    }).expect("full FPS rail painted");
                    let (left, right) = performance_rail_insets(row.width(), s);
                    assert!((rail.left() - (row.left() + left)).abs() < 0.001);
                    assert!((rail.right() - (row.right() - right)).abs() < 0.001);
                    let value_visible = out.shapes.iter().any(|draw| match &draw.shape {
                        Shape::Text(t) if t.galley.text() == caption => {
                            let bounds = t.galley.rect.translate(t.pos.to_vec2());
                            !t.galley.elided && draw.clip_rect.expand(0.01).contains_rect(bounds)
                                && bounds.bottom() < rail.top()
                        }
                        _ => false,
                    });
                    assert!(value_visible, "source FPS/Hz words must fit above the rail");
                    let circles: Vec<_> = out.shapes.iter().filter_map(|draw| match &draw.shape {
                        Shape::Circle(c) if rail.expand(12.0 * s).contains(c.center) => Some(c.center),
                        _ => None,
                    }).collect();
                    if let Some(fraction) = admitted {
                        assert!((bar.left() - rail.left() - 12.0 * s).abs() < 0.001);
                        assert!((rail.right() - bar.right() - 12.0 * s).abs() < 0.001);
                        assert!(circles.iter().any(|c| (c.x - (bar.left() + bar.width() * fraction)).abs() < 0.001));
                        if width >= 299.0 {
                            assert!((overlay.left() - bar.left()).abs() < 0.001);
                            assert!((overlay.right() - bar.right()).abs() < 0.001);
                            assert!((overlay.center().y - bar.center().y - 160.0).abs() < 0.001);
                        }
                    } else {
                        assert_eq!(bar, Rect::NOTHING);
                        assert!(circles.is_empty(), "Off must not depict the remembered target");
                    }
                }
            }
        }
    }

    #[test]
    fn w50_hud_localized_title_allocates_full_ink_and_real_five_stops() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0));
        for s in [1.0_f32, 1.42, 1.5] {
            for width in [128.0_f32, 299.0, 380.0] {
                for title in ["Nivel de superposición de rendimiento",
                    "Niveau de l'overlay de performances", "Уровень оверлея производительности",
                    "性能叠层级别"]
                {
                    let mut row = Rect::NOTHING;
                    let mut travel = Rect::NOTHING;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        let h = hud_overlay_row_height(ui.painter(), width * s, s, title);
                        row = Rect::from_min_size(pos2(60.0, 60.0), vec2(width * s, h * s));
                        travel = paint_hud_overlay_slider(ui.painter(), row, title, "Not repeated",
                            0.5, &["Off", "1", "2", "3", "4"], false, s, None);
                        assert!(travel.is_positive() && row.contains_rect(travel));
                        let cut = Rect::from_min_max(pos2(row.left(), travel.center().y - s), row.max);
                        assert_eq!(paint_hud_overlay_slider(&ui.painter().with_clip_rect(cut), row,
                            title, "", 0.5, &["Off", "1", "2", "3", "4"], false, s, None), Rect::NOTHING);
                    });
                    textures.finish(&mut out);
                    let title_at = out.shapes.iter().find_map(|shape| match &shape.shape {
                        Shape::Text(t) if t.galley.text() == title => {
                            let bounds = t.galley.rect.translate(t.pos.to_vec2());
                            assert!(!t.galley.elided);
                            assert!(shape.clip_rect.expand(0.01).contains_rect(bounds));
                            Some(bounds)
                        }
                        _ => None,
                    }).expect("complete localized title");
                    assert!(row.contains_rect(title_at));
                    assert!(title_at.bottom() < travel.center().y - 12.0 * s);
                    for i in 0..5 {
                        let x = travel.left() + travel.width() * i as f32 / 4.0;
                        assert!(row.contains(pos2(x, travel.center().y)));
                    }
                    assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape,
                        Shape::Text(t) if t.galley.text() == "Not repeated")));
                }
            }
        }
    }

    #[test]
    fn w41_clipped_hud_slider_returns_no_edit_travel_even_with_visible_centers() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0));
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), ..Default::default()
        }, |ui| {
            for s in [1.0_f32, 1.25, 1.42, 1.5] {
                for width in [128.0, 280.0, 380.0] {
                    let title = "Performance overlay level";
                    let h = hud_overlay_row_height(ui.painter(), width * s, s, title);
                    let row = Rect::from_min_size(pos2(60.0, 60.0), vec2(width * s, h * s));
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
        textures.finish(&mut out);
    }

    #[test]
    fn w48_stock_qam_gray_reason_keeps_the_control_lane_short_without_faking_a_value() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 500.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for scale in [1.0_f32, 1.25, 1.42, 1.5] {
                let compact = DisabledToggleRow::measure(ui.painter(), 112.0 * scale, scale,
                    icons::CLOCK, "Manual GPU clock", "GPU settings unavailable");
                let wide = DisabledToggleRow::measure(ui.painter(), 299.0 * scale, scale,
                    icons::CLOCK, "Manual GPU clock", "Unavailable");
                assert!(compact.columns.icon.is_none());
                let glyph = wide.columns.icon.expect("official icon lane");
                assert!((glyph.center() / scale - 34.0).abs() < 0.001);
                assert!((wide.columns.text.min / scale - 62.0).abs() < 0.001);
                assert!(wide.columns.text.max < wide.columns.switch.min);
                assert!(wide.height() <= 45.0);
                assert!(compact.height() > wide.height());
                assert!(wide.reason_y + wide.reason.size().y < wide.height() * scale);
                assert!(!wide.label.elided && !wide.reason.elided && !compact.reason.elided);
                assert!(wide.reason_y >= wide.label_y + wide.label.size().y);
                let rect = Rect::from_min_size(pos2(30.0, 40.0), vec2(299.0 * scale, wide.height() * scale));
                wide.paint(ui.painter(), rect, icons::CLOCK, None, 1.0);
            }
        });
        textures.finish(&mut out);
        // The thermometer/clock dial has a small pivot; unknown toggle
        // state must never paint a white switched On or Off handle.
        assert!(!out.shapes.iter().any(|draw| matches!(&draw.shape,
            Shape::Circle(c) if c.radius >= 6.0)));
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
    fn w52_focused_mode_uses_clipped_full_pane_while_face_stays_inset() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            let outer = Rect::from_min_size(pos2(80.25, 60.5), vec2(300.0*s, 60.0*s));
            let span = super::super::panel_paint::qam_content_span(outer, s);
            let row = Rect::from_min_max(pos2(span.min, outer.top()), pos2(span.max, outer.bottom()));
            let face = view_mode_button_face(row, s).unwrap();
            let clip = Rect::from_min_max(pos2(outer.left() + 5.0*s, 0.0), screen.max);
            for focused in [true, false] {
                let mut expected = outer;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(outer));
                    child.set_clip_rect(clip);
                    expected.min.x = child.max_rect().left();
                    expected.max.x = child.max_rect().right();
                    draw_view_mode_button(&child, row, face, clip, s, focused, t!("Advanced View"), false);
                });
                textures.finish(&mut out);
                let wrapper = out.shapes.iter().find(|shape| matches!(&shape.shape,
                    Shape::Rect(r) if r.rect == expected && r.fill == QamPalette::SURFACE_15));
                assert_eq!(wrapper.is_some(), focused);
                if let Some(shape) = wrapper { assert_eq!(shape.clip_rect, clip); }
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                    Shape::Rect(r) if r.rect == face && shape.clip_rect == face)));
                assert!(!face.contains(pos2(row.left() - s, row.center().y)));
                assert!((expected.width() - 300.0*s).abs() <= 1.0);
            }
        }
    }

    #[test]
    fn w52_view_action_requires_current_visible_focused_static_face() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let row = Rect::from_min_size(pos2(30.0, 80.0), vec2(400.0, VIEW_MODE_ROW_HEIGHT));
        let face = view_mode_button_face(row, 1.0).unwrap();
        let cut = Rect::from_min_max(screen.min, pos2(screen.right(), face.bottom() - 1.0));
        for (label, advanced) in [(t!("Basic View"), true), (t!("Advanced View"), false)] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                for (clip, focused, active, caption, expected) in [
                    (screen, true, true, label, Some(label)),
                    (screen, false, true, label, None),
                    (cut, true, true, label, None),
                    (screen, true, false, label, None),
                    (screen, true, true, "synthetic-private-note", None),
                ] {
                    paint::qa_begin_frame(true);
                    draw_view_mode_button(ui, row, face, clip, 1.0, focused, caption, advanced);
                    assert_eq!(take_view_mode_label(ui, face, active), expected);
                    assert_eq!(paint::qa_lookup_label(face).as_deref(), expected);
                    assert_eq!(take_view_mode_label(ui, face, active), None);
                    paint::qa_begin_frame(false);
                }
                draw_view_mode_button(ui, row, face, screen, 1.0, true, label, advanced);
            });
            textures.finish(&mut out);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                assert_eq!(take_view_mode_label(ui, face, true), None);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w51_mode_switch_face_preserves_exact_fractional_drawer_bounds_and_paints() {
        // Both row bounds were reproduced from the actual native rail chain.
        // The old center-based width exceeds the real row by one ULP.
        for (s, left, right, overflow) in [
            (1.3396226_f32, 1432.8774414_f32, 1791.2264404_f32, 1),
            (1.42_f32, 1518.8499756_f32, 1899.4099121_f32, -1),
            (1.4375_f32, 1518.8499756_f32, 1904.0999756_f32, 0),
        ] {
            let row = Rect::from_min_max(pos2(left, 320.0), pos2(right, 320.0 + VIEW_MODE_ROW_HEIGHT*s));
            let old = Rect::from_center_size(row.center(), vec2(row.width(), VIEW_MODE_FACE_HEIGHT*s));
            if overflow > 0 { assert!(old.right() > row.right()); }
            if overflow < 0 { assert!(old.left() < row.left()); }
            let face = view_mode_button_face(row, s).unwrap();
            assert_eq!((face.left(),face.right()), (row.left(),row.right()));
            assert!(face.is_positive() && row.contains_rect(face));
            assert!((face.height() - 40.0*s).abs() < 0.001);
            assert!(!face.contains(pos2(face.center().x, row.top() + s)));
            assert!(!face.contains(pos2(face.center().x, row.bottom() - s)));
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
            for (label, advanced) in [("Basic View", true), ("Advanced View", false)] {
                let cut = Rect::from_min_max(screen.min, pos2(screen.right(), face.center().y));
                for (clip, surface_clip) in [(screen,screen), (cut,screen), (screen,cut)] {
                    let mut expected = Rect::NOTHING;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        ui.set_clip_rect(ui.clip_rect().intersect(surface_clip));
                        let ancestor = view_mode_button_clip(ui, clip);
                        assert_eq!(ancestor, clip.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect()));
                        expected = face.intersect(ancestor);
                        assert!(expected.is_positive());
                        draw_view_mode_button(ui,row,face,clip,s,false,label,advanced);
                    });
                    textures.finish(&mut out);
                    let painted = out.shapes.iter().find_map(|shape| match &shape.shape {
                        Shape::Rect(r) if r.rect == face => Some(shape.clip_rect),
                        _ => None,
                    }).expect("the real face must never disappear at fractional coordinates");
                    assert_eq!(painted, expected, "paint and exact visible hit use identical face clip");
                }
            }
        }
    }

    #[test]
    fn m51w_mode_switch_wraps_long_localized_action_without_expanding_hit_face() {
        crate::builtin::with_language(i18n::Lang::Russian, || {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(980.0, 940.0));
            for s in [1.0_f32, 1.42, 1.5] {
                for advanced in [true, false, true] {
                    let label = if advanced { t!("Basic View") } else { t!("Advanced View") };
                    let mut face = Rect::NOTHING;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let font = w::font_medium(SpTypography::FIELD_LABEL * s);
                        let word_width = label.split_whitespace()
                            .map(|word| paint::text_width(ui.painter(), word, font.clone()))
                            .fold(0.0_f32,f32::max);
                        let full = paint::text_width(ui.painter(), label, font.clone());
                        let width = word_width + 2.0*s;
                        assert!(full > width, "the real long locale must wrap");
                        let row = Rect::from_min_size(pos2(40.0, 60.0), vec2(width + 12.0*s, VIEW_MODE_ROW_HEIGHT*s));
                        face = view_mode_button_face(row,s).expect("same stock face");
                        let cut = Rect::from_min_max(screen.min, pos2(screen.right(),face.bottom()-1.0));
                        draw_view_mode_button(ui,row,face,cut,s,true,label,advanced);
                        assert_eq!(take_view_mode_label(ui,face,true),None,
                            "clipped bottom after scroll must not admit an old label");
                    });
                    textures.finish(&mut out);
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        assert_eq!(take_view_mode_label(ui,face,true),None, "new pass cannot borrow old view's receipt");
                        let row = Rect::from_min_max(pos2(face.left(),face.top()-10.0*s),pos2(face.right(),face.bottom()+10.0*s));
                        draw_view_mode_button(ui,row,face,screen,s,true,label,advanced);
                        assert_eq!(take_view_mode_label(ui,face,true),Some(label));
                        assert_eq!(take_view_mode_label(ui,face,true),None);
                    });
                    textures.finish(&mut out);
                    let captions: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                        Shape::Text(t) if t.galley.text() == label => Some((t,shape.clip_rect)),_=>None
                    }).collect();
                    assert_eq!(captions.len(),1);
                    let (caption,clip)=captions[0];
                    assert!(!caption.galley.elided);
                    assert!(caption.galley.rows.len()>1);
                    let bounds=caption.galley.rect.translate(caption.pos.to_vec2());
                    assert!(clip.contains_rect(bounds) && face.contains_rect(bounds));
                    assert!((face.height()-40.0*s).abs()<0.01);
                }
            }
        });
    }

    #[test]
    fn w52_performance_mode_label_preserves_reference_inks_and_focus_face() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 750.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            for advanced in [false, true] {
                let label = if advanced { t!("Basic View") } else { t!("Advanced View") };
                let row = Rect::from_min_size(pos2(30.0, 60.0), vec2(268.0 * s, VIEW_MODE_ROW_HEIGHT * s));
                let face = view_mode_button_face(row, s).unwrap();
                let mut prior_size = None;
                for (focused, contrast, expected) in [
                    (false, false, Color32::from_rgb(220, 222, 223)),
                    (true, false, Color32::from_rgb(35, 38, 46)),
                    (false, true, Color32::WHITE),
                    (true, true, Color32::from_rgb(35, 38, 46)),
                ] {
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("aurora_decky_live_high_contrast"), contrast));
                        draw_view_mode_button(ui, row, face, screen, s, focused, label, advanced);
                        assert_eq!(take_view_mode_label(ui, face, true), focused.then_some(label));
                    });
                    textures.finish(&mut out);
                    let mut text = out.shapes.iter().filter_map(|draw| match &draw.shape {
                        Shape::Text(t) if t.galley.text() == label => Some((t, draw.clip_rect)),
                        _ => None,
                    });
                    let (caption, clip) = text.next().expect("painted mode caption");
                    assert!(text.next().is_none());
                    assert_eq!(caption.fallback_color, expected);
                    assert_eq!(clip, face);
                    assert!(!caption.galley.elided);
                    let size = caption.galley.size();
                    if let Some(prior) = prior_size { assert_eq!(size, prior); }
                    prior_size = Some(size);
                    assert!((face.height() - 40.0 * s).abs() < 0.01);
                }
            }
        }
    }

    #[test]
    fn w52_performance_stock_glyph_distinguishes_available_off_on_focus_and_unknown() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 750.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let palette = SteamSkinPalette::steam_deck_dark();
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            let width = 299.0 * s;
            let rect = Rect::from_min_size(pos2(40.0, 60.0), vec2(width, 60.0 * s));
            let columns = stock_performance_toggle_columns(width, s, true);
            let slot = columns.icon.expect("stock field has an icon lane");
            let lane = Rect::from_min_max(pos2(rect.left() + slot.min, rect.top()),
                pos2(rect.left() + slot.max, rect.bottom()));
            for (on, focused, unavailable) in [
                (false, false, false), (true, false, false),
                (false, true, false), (true, true, false),
                (false, false, true),
            ] {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    if unavailable {
                        let row = DisabledToggleRow::measure(ui.painter(), width, s, icons::CHART_BAR,
                            "Disable Frame Limit", "Unavailable");
                        row.paint(ui.painter(), rect, icons::CHART_BAR, None, 1.0);
                    } else {
                        paint_stock_performance_toggle(ui.painter(), rect, icons::CHART_BAR,
                            "Disable Frame Limit", on, focused, s, &palette);
                    }
                });
                textures.finish(&mut out);
                // The real FrameLimit painter contributes four narrow
                // 13-CSS-high bars, all clipped to the same dedicated lane.
                let bars: Vec<_> = out.shapes.iter().filter_map(|draw| match &draw.shape {
                    Shape::Rect(r) if lane.contains_rect(r.rect)
                        && (r.rect.height() - 13.0 * s).abs() < 0.01
                        && r.rect.width() <= 6.0 * s => Some((r.fill, draw.clip_rect)),
                    _ => None,
                }).collect();
                assert_eq!(bars.len(), 4);
                for (ink, clip) in bars {
                    assert!(lane.contains_rect(clip));
                    if unavailable {
                        assert!(ink.a() < 255, "unavailable glyph must be visibly dim");
                    } else {
                        assert_eq!(ink, if focused { Color32::WHITE } else { Color32::from_rgb(220, 222, 223) });
                    }
                }
                if unavailable {
                    assert!(!out.shapes.iter().any(|draw| matches!(&draw.shape,
                        Shape::Circle(c) if c.radius >= 6.0 * s)));
                }
            }
        }
    }

    #[test]
    fn w52_performance_focus_button_shadow_stays_paint_only_at_both_drawer_widths() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 750.0));
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            for pane_width in [492.0_f32, 660.0] {
                let row = Rect::from_min_size(pos2(30.0, 60.0), vec2(pane_width - 32.0 * s, VIEW_MODE_ROW_HEIGHT * s));
                let face = view_mode_button_face(row, s).unwrap();
                let cut = Rect::from_min_max(screen.min, pos2(screen.right(), face.center().y));
                for (focused, clip) in [(false, screen), (true, screen), (true, cut)] {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    ui::install_fonts(&ctx);
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        draw_view_mode_button(ui, row, face, clip, s, focused, t!("Basic View"), true);
                        let label = take_view_mode_label(ui, face, true);
                        assert_eq!(label.is_some(), focused && clip.contains_rect(face));
                    });
                    textures.finish(&mut out);
                    let mut shadows = out.shapes.iter().filter_map(|shape| match &shape.shape {
                        Shape::Rect(r) if r.fill == Color32::from_black_alpha(64) => Some((shape.clip_rect, r.rect)),
                        _ => None,
                    });
                    if focused {
                        let (actual_clip, bounds) = shadows.next().expect("visible focused button shadow");
                        assert!(clip.contains_rect(actual_clip));
                        assert!(actual_clip.top() >= row.top() && actual_clip.bottom() <= row.bottom());
                        assert!(bounds.center().y > face.center().y && bounds.bottom() < row.bottom());
                    }
                    assert!(shadows.next().is_none());
                    assert!((face.height() - 40.0 * s).abs() < 0.01);
                }
            }
        }
    }

    #[test]
    fn w50_performance_mode_row_dividers_do_not_expand_face_or_underline_heading() {
        for s in [1.0_f32, 1.42, 1.5] {
            for advanced in [false, true] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 750.0));
                let row = Rect::from_min_size(pos2(60.0, 60.0), vec2(268.0*s, VIEW_MODE_ROW_HEIGHT*s));
                let face = view_mode_button_face(row, s).unwrap();
                let heading = Rect::from_min_size(
                    pos2(row.left(), row.bottom() + PERFORMANCE_SETTINGS_SECTION_GAP*s),
                    vec2(row.width(), PERFORMANCE_SETTINGS_HEADER_HEIGHT*s));
                let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    draw_view_mode_button(ui, row, face, screen, s, false,
                        if advanced { "Basic View" } else { "Advanced View" }, advanced);
                    if advanced { draw_performance_settings_title(ui, heading, screen, s, "Performance settings"); }
                });
                textures.finish(&mut frame);
                let separators: Vec<_> = frame.shapes.iter().filter_map(|shape| match &shape.shape {
                    Shape::Rect(r) if r.fill == QamPalette::HAIRLINE => Some(r.rect),
                    _ => None,
                }).collect();
                assert_eq!(separators.len(), if advanced { 2 } else { 1 });
                assert!(separators.iter().any(|sep| (sep.center().y - row.top()).abs() < 2.0*s));
                if advanced {
                    assert!(separators.iter().any(|sep| (sep.center().y - row.bottom()).abs() < 2.0*s));
                    assert!(frame.shapes.iter().any(|shape| matches!(&shape.shape,
                        Shape::Text(t) if t.galley.text() == "Performance settings")));
                }
                assert!((face.height() - 40.0*s).abs() < 0.01);
                assert!(separators.iter().all(|sep| !sep.intersects(face)));
            }
        }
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
    fn m43p_titleless_preset_requires_one_complete_input_row() {
        for scale in [1.0, 1.5, 3.0] {
            let compact = Rect::from_min_size(pos2(24.25, 14.75), vec2(320.0, 72.0));
            let fitted = preset_dropdown_scale(compact, scale).expect("the titleless modal still fits");
            let available = compact.height() * 0.85 - 16.0 * fitted;
            assert!(fitted >= 0.5 && fitted <= scale);
            assert!(available + 0.001 >= paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, fitted));
            assert_eq!(fit_preset_dropdown_scale(compact, scale, 48.0), None,
                "the titled read-only browser has different chrome");
        }

        let normal = Rect::from_min_size(Pos2::ZERO, vec2(420.0, 180.0));
        assert_eq!(preset_dropdown_scale(normal, 1.5), Some(1.5));
        let too_short = Rect::from_min_size(Pos2::ZERO, vec2(320.0, 50.0));
        let too_narrow = Rect::from_min_size(Pos2::ZERO, vec2(40.0, 180.0));
        assert_eq!(preset_dropdown_scale(too_short, 1.5), None, "never offer a clipped base row");
        assert_eq!(preset_dropdown_scale(too_narrow, 1.5), None, "never offer a sliver");
        assert_eq!(preset_dropdown_scale(normal, f32::NAN), None);
    }

    #[test]
    fn preset_browser_only_dismisses_and_does_not_change_the_checked_preset() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1024., 640.));
        let mut menu = PresetPreview::default();
        menu.open(1);
        let mut frame = |menu: &mut PresetPreview, input: Option<Press>| {
            if let Some(input) = input {
                menu.input(input);
            }
            let mut closed = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                closed = menu.draw(ui, screen, 1.0, ["Eco", "Balanced", "Performance"]);
            });
            textures.finish(&mut out);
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
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(420.0, 180.0));
        assert!(preset_dropdown_scale(screen, 3.0).is_some_and(|s| s < 3.0));
        let mut menu = PresetPreview::default();
        menu.open(1);
        let mut frame = |menu: &mut PresetPreview, screen, input| {
            if let Some(input) = input {
                menu.input(input);
            }
            let mut closed = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                closed = menu.draw(ui, screen, 3.0, ["Eco", "Balanced", "Performance"]);
            });
            textures.finish(&mut out);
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
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut fonts = egui::FontDefinitions::default();
            let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
            fonts.families.insert(w::font_medium(14.).family, fallback);
            ctx.set_fonts(fonts);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                draw_battery_hero(ui, rect, rect, s, focused, &BatteryHero {
                    percent: Some(75), full: false, charging: false, fault: false, low: false, ac: None,
                });
            });
            textures.finish(&mut out);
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
        let mut model = BatteryHero {
            percent: None, full: false, charging: false, fault: false, low: false, ac: None,
        };
        let (label, fraction, color, lightning) = model.visual();
        assert_eq!(label, t!("Unavailable"));
        assert_eq!(fraction, None);
        assert_ne!(color, SpPalette::FRIEND_IN_GAME);
        assert!(!lightning);
        model.full = true;
        assert_eq!(model.visual().0, battery_full_label());
        assert_eq!(model.visual().1, Some(1.0));
        assert!(!model.visual().3, "full is not evidence of external power");
        model.ac = Some(true);
        assert!(model.visual().3);
        model.ac = Some(false);
        assert!(!model.visual().3, "an unplugged full pack does not show a bolt");
        model.ac = None;
        model.percent = Some(8);
        let (label, fraction, color, _) = model.visual();
        assert_eq!(label, "8%");
        assert!((fraction.unwrap() - 0.08).abs() < 0.0001);
        assert_eq!(color, SpPalette::DESTRUCTIVE_RED);
        model.percent = None;
        model.low = true;
        let (label, fraction, color, lightning) = model.visual();
        assert_eq!(label, t!("Low battery"));
        assert_eq!(fraction, None);
        assert_eq!(color, SpPalette::DESTRUCTIVE_RED);
        assert!(!lightning, "a low status cannot look full");
        model.low = false;
        model.full = false;
        model.charging = true;
        let (label, fraction, color, lightning) = model.visual();
        assert_eq!(label, t!("Charging"));
        assert_eq!(fraction, None, "charging status is not a percentage");
        assert_eq!(color, QamPalette::BATTERY_GREEN);
        assert!(lightning);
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
            let mut textures = crate::test_textures::FrameTextures::default();
            let scale = 1.42;
            let pane = Rect::from_min_size(pos2(1518.0, 141.0), vec2(width, 66.0 * scale));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                draw_battery_hero(ui, pane, pane, scale, false, &BatteryHero {
                    percent: Some(100), full: true, charging: false, fault: false, low: false, ac: Some(true),
                });
            });
            textures.finish(&mut out);
            assert!(out.shapes.iter().any(|item| has_full_visible_text(
                &item.shape, item.clip_rect.expand(0.01), &battery_full_label(),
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
                    assert_eq!(text.galley.text(), battery_full_label(), "primary has no supplemental diagnostic text");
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
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(pane), ..Default::default() }, |ui| {
                draw_battery_hero(ui, pane, pane, 1.0, false, &BatteryHero {
                    percent, full: fault, charging: false, fault, low: false, ac: None,
                });
            });
            textures.finish(&mut out);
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
            let mut textures = crate::test_textures::FrameTextures::default();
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
            textures.finish(&mut visible);
            assert!(visible.shapes.iter().any(|item| has_full_visible_text(
                &item.shape,
                item.clip_rect,
                thermal_status
            )));
            assert!(
                ctx.read_response(row_id).is_none(),
                "the renderer must not add a second, actionable row"
            );

            let mut clipped = frame(Rect::NOTHING);
            textures.finish(&mut clipped);
            assert!(!clipped.shapes.iter().any(|item| has_full_visible_text(
                &item.shape,
                item.clip_rect,
                thermal_status
            )));
        }
    }

    #[test]
    fn m4_performance_narrow_thermals_keep_both_complete_value_groups() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let rect = Rect::from_min_size(Pos2::new(320.0, 100.0), vec2(116.0, 66.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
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
        textures.finish(&mut output);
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
    }

    #[test]
    fn w52_qam_profile_dropdown_preserves_long_copy_and_indicator_in_both_shells() {
        use super::super::{panel_paint as pp, rail};
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let title = "Профиль производительности";
        let value = "Current sustained high performance profile unavailable";
        for game in [false, true] {
            for zoom in [100, 150, 200] {
                let host = if game { screen } else {
                    Rect::from_min_max(screen.min, pos2(screen.right(), screen.bottom() - 41.5 * 1.42))
                };
                let (layout, s) = rail::compute_calibrated_qam_layout(host, 1.90, 1.0, zoom, false, 1.0, game);
                let expected_width = if game { 660.0 } else { 492.03 * f32::from(zoom) / 100.0 };
                assert!((layout.panel_rect.width() - expected_width).abs() < 0.5);
                assert_eq!(layout.rail_rect.right(), layout.content_pane.left());
                assert_eq!(layout.header_rect.bottom(), layout.viewport.top());
                assert!(layout.viewport.bottom() < layout.panel_rect.bottom());
                let span = pp::qam_content_span(layout.content_pane, s);
                let row = Rangef::new(span.min - 16.0*s, span.max + 16.0*s);
                for focused in [false, true] {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    ui::install_fonts(&ctx);
                    let mut bounds = Rect::NOTHING;
                    let mut compact_height = 0.0;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        let p = ui.painter().with_clip_rect(layout.viewport);
                        compact_height = pp::qam_dropdown_row_height(&p, row, span, "Performance profile", "Balanced", s);
                        let height = pp::qam_dropdown_row_height(&p, row, span, title, value, s);
                        bounds = Rect::from_min_size(pos2(row.min, layout.viewport.top() + 4.0*s),
                            vec2(row.span(), height*s));
                        pp::paint_qam_dropdown_row(&p, bounds, span, title, value, focused, s);
                    });
                    textures.finish(&mut out);
                    if zoom == 100 {
                        assert!((compact_height - 86.0).abs() < 0.01);
                    }
                    assert!(bounds.bottom() <= layout.viewport.bottom());
                    let locate = |expected: &str| out.shapes.iter().find_map(|shape| match &shape.shape {
                        Shape::Text(t) if t.galley.job.text == expected => {
                            let ink = Rect::from_min_size(t.pos, t.galley.size());
                            assert!(!t.galley.elided, "{expected}");
                            assert!(shape.clip_rect.expand(0.5).contains_rect(ink), "{expected}: {ink:?}");
                            assert!(layout.viewport.expand(0.5).contains_rect(ink));
                            Some(ink)
                        }
                        _ => None
                    }).expect("complete translated field");
                    let label = locate(title);
                    let selected = locate(value);
                    let indicator = out.shapes.iter().find_map(|shape| match &shape.shape {
                        Shape::Path(path) if path.points.len() == 3 => {
                            Some(path.points.iter().map(|pt| pt.x).fold(f32::INFINITY, f32::min))
                        }
                        _ => None
                    }).expect("downward indicator");
                    assert!(label.bottom() < selected.top());
                    assert!(selected.right() + 0.5 < indicator, "selected value encroached on the arrow");
                    if game && zoom == 200 {
                        assert!(bounds.height() > 86.0*s, "long copy must grow the scroll row, not the panel");
                        // The logical row has the same size when scrolled
                        // partly out of view; nothing escapes the body clip.
                        let cut = bounds.translate(vec2(0.0, layout.viewport.bottom() - bounds.center().y));
                        assert!(cut.top() < layout.viewport.bottom() && cut.bottom() > layout.viewport.bottom());
                        let mut clipped = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(screen), ..Default::default()
                        }, |ui| pp::paint_qam_dropdown_row(
                            &ui.painter().with_clip_rect(layout.viewport),
                            cut, span, title, value, focused, s,
                        ));
                        textures.finish(&mut clipped);
                        let field_shapes: Vec<_> = clipped.shapes.iter().filter(|shape| match &shape.shape {
                            Shape::Text(t) => t.galley.job.text == title || t.galley.job.text == value,
                            Shape::Path(path) => path.points.len() == 3,
                            _ => false,
                        }).collect();
                        assert!(!field_shapes.is_empty());
                        for shape in field_shapes {
                            assert!(layout.viewport.expand(0.01).contains_rect(shape.clip_rect));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w52_qam_profile_readout_reserves_multiline_game_name_and_separate_icon() {
        use super::super::{panel_paint as pp, rail};
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let value = "Per-game · A Very Long Game Title With Extended Alternate Localized Name (#553420)";
        for zoom in [100, 150, 200] {
            let (layout, s) = rail::compute_calibrated_qam_layout(screen, 1.90, 1.0, zoom, false, 1.0, true);
            let span = pp::qam_content_span(layout.content_pane, s);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut bounds = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                let height = readout_row_height(ui.painter(), span.span(), s, ReadoutKind::PerGameProfile, value);
                bounds = Rect::from_min_size(pos2(span.min, layout.viewport.top() + 4.0*s),
                    vec2(span.span(), height*s));
                let model = PerformanceReadout { kind: ReadoutKind::PerGameProfile, value, alert: false };
                draw_readout(ui, bounds, layout.viewport, s, true, &model);
            });
            textures.finish(&mut out);
            assert!(bounds.bottom() <= layout.viewport.bottom());
            if zoom == 200 {
                assert!(bounds.height() > 64.0*s);
            }
            let (icon, heading) = readout_icon_label(ReadoutKind::PerGameProfile);
            let find = |expected: &str| out.shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Text(t) if t.galley.job.text == expected => Some((Rect::from_min_size(t.pos, t.galley.size()), shape.clip_rect, t.galley.rows.len(), t.galley.elided)),
                _ => None,
            }).expect("complete supplied readout");
            let (heading, heading_clip, _, heading_elided) = find(heading);
            let (copy, copy_clip, lines, copy_elided) = find(value);
            let (icon, icon_clip, _, _) = find(icon);
            assert!(!heading_elided && !copy_elided);
            assert!(heading_clip.expand(0.5).contains_rect(heading));
            assert!(copy_clip.expand(0.5).contains_rect(copy));
            assert!(icon_clip.right() <= copy.left() + 0.01);
            assert!(icon.intersect(icon_clip).right() <= copy.left() + 0.01);
            assert!(heading.bottom() < copy.top());
            assert!(lines > 1);
            assert!(ctx.read_response(Id::unique(("bp-qa", "perf-profile-scope"))).is_none());
        }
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
                let mut textures = crate::test_textures::FrameTextures::default();
                let model = PerformanceReadout { kind, value, alert };
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ui| draw_readout(ui, rect, screen, 1.0, focused, &model),
                );
                textures.finish(&mut output);
                assert!(
                    output.shapes.iter().any(|item| has_full_visible_text(
                        &item.shape,
                        item.clip_rect,
                        value
                    )),
                    "{row} dropped host value {value:?}"
                );
                assert!(ctx.read_response(Id::unique(("bp-qa", row))).is_none());
            }
        }
    }

    fn assert_neutral_performance_rail(
        out: &egui::FullOutput,
        row: Rect,
        scale: f32,
        passive: bool,
        label: &str,
    ) -> Rect {
        // Identify the real track rectangle by geometry first; an active or
        // unfaded rail of the same size must not satisfy the color contract.
        let left = row.left() + 16.0 * scale;
        let right = row.right() - 13.0 * scale;
        let height = SpMetrics::SLIDER_TRACK_HEIGHT * scale;
        let rails: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|draw| match &draw.shape {
                Shape::Rect(r)
                    if row.contains_rect(r.rect)
                        && (r.rect.left() - left).abs() < 0.01
                        && (r.rect.right() - right).abs() < 0.01
                        && (r.rect.height() - height).abs() < 0.01 =>
                {
                    Some((r, draw.clip_rect))
                }
                _ => None,
            })
            .collect();
        assert_eq!(rails.len(), 1, "{label}: expected one neutral rail");
        let (rail, clip) = rails[0];
        let neutral = SpPalette::SLIDER_TRACK_UNFILLED;
        // egui's painter applies set_opacity to Color32 before queuing the
        // shape. Disabled paint is dimmed; the Off track isn't.
        let expected = if passive { neutral.gamma_multiply(0.55) } else { neutral };
        assert_eq!(rail.fill, expected, "{label}: neutral rail color/opacity");
        assert!(rail.fill.a() > 0 && rail.rect.is_positive(), "{label}: real rail ink");
        assert!(clip.contains_rect(rail.rect), "{label}: fully visible in the painter clip");
        assert_eq!(rail.stroke, egui::Stroke::NONE, "{label}: no rail outline");
        rail.rect
    }

    fn performance_test_press(at: Pos2) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(at),
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::Key {
                key: egui::Key::ArrowRight,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    fn performance_test_input_state(ui: &egui::Ui) -> (bool, bool, Option<Id>, Rect) {
        let (press, right) = ui.input(|input| {
            (input.pointer.primary_pressed(), input.key_pressed(egui::Key::ArrowRight))
        });
        (press, right, ui.memory(|memory| memory.focused()), ui.cursor())
    }

    #[test]
    fn m28c_disabled_and_off_performance_sliders_paint_unfilled_rail_without_thumb_or_focus() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 800.0));
        let cases: &[(&str, &str, &[&str], &[f32])] = &[
            ("Performance overlay level", "Loading…", &["Off", "1", "2", "3", "4"], &[299.0, 402.0]),
            ("FPS limit", "暂时无法读取实际帧率限制。请返回正在运行的游戏后重试。", &["24", "120"], &[130.0, 299.0]),
            ("Scaling mode", "Waiting for a runtime receipt", &["Auto", "Integer", "Fit", "Stretch", "Fill"], &[145.0, 299.0, 402.0]),
            ("Scaling filter", "Read-only", &["Linear", "Pixel", "FSR"], &[299.0, 402.0]),
            ("Sharpness", "Impossible de lire les paramètres actuels.", &[], &[140.0, 299.0]),
        ];
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            for &(title, reason, stops, widths) in cases {
                for &width in widths {
                    let ctx = egui::Context::default();
                    ui::install_fonts(&ctx);
                    let mut row = Rect::NOTHING;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen),
                        events: performance_test_press(pos2(80.0, 86.0)),
                        ..Default::default()
                    }, |ui| {
                        let has_stops = (2..=8).contains(&stops.len());
                        let h = disabled_performance_slider_height(
                            ui.painter(), width * s, s, title, reason, has_stops,
                        );
                        assert!(h >= if has_stops { 76.0 } else { 64.0 });
                        row = Rect::from_min_size(pos2(36.0, 40.0), vec2(width * s, h * s));
                        let input = performance_test_input_state(ui);
                        assert!(row.contains(pos2(80.0, 86.0)) && input.0 && input.1);
                        paint_disabled_performance_slider(ui.painter(), row, title, reason, stops, s, 1.0);
                        assert_eq!(performance_test_input_state(ui), input, "passive rail changes no input, focus or layout");
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    let rail = assert_neutral_performance_rail(
                        &out, row, s, true, &format!("{title} @ w={width} s={s}"),
                    );
                    for draw in &out.shapes {
                        match &draw.shape {
                            Shape::Circle(c) => panic!(
                                "{title} @ w={width} s={s}: disabled slider must never paint thumb circle at {:?}",
                                c.center
                            ),
                            Shape::Rect(r) => {
                                for dim in [1.0, 0.55] {
                                    assert_ne!(r.fill, SpPalette::BLUE_8.gamma_multiply(dim), "{title}: no active blue fill");
                                    assert_ne!(r.fill, SpPalette::GREYNEUTRAL_8.gamma_multiply(dim), "{title}: no focus highlight");
                                }
                            }
                            Shape::LineSegment { points, stroke } => {
                                assert_ne!(stroke.color, SpPalette::BLUE_8, "{title}: no active blue tick");
                                assert_ne!(stroke.color, SpPalette::BLUE_8.gamma_multiply(0.55), "{title}: no dimmed active tick");
                                assert!((points[0].x - points[1].x).abs() > 0.01,
                                    "{title}: no upright tick line");
                            }
                            _ => {}
                        }
                    }
                    let find = |text: &str| out.shapes.iter().find_map(|draw| match &draw.shape {
                        Shape::Text(t) if t.galley.text() == text => Some((
                            t.galley.rect.translate(t.pos.to_vec2()),
                            draw.clip_rect,
                            t.galley.elided,
                        )),
                        _ => None,
                    });
                    let (title_box, title_clip, title_elided) = find(title).expect("title painted");
                    let (reason_box, reason_clip, reason_elided) = find(reason).expect("reason painted");
                    assert!(!title_elided && !reason_elided);
                    assert!(title_clip.expand(0.5).contains_rect(title_box));
                    assert!(reason_clip.expand(0.5).contains_rect(reason_box));
                    assert!(title_box.bottom() < rail.top() + 0.01);
                    assert!(reason_box.bottom() < rail.top() + 0.01);
                }
            }

            // Even when a caller passes focused=true, an Off or invalid fraction
            // must paint no focus highlight, no blue fill, no thumb, and return NOTHING.
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            for invalid in [None, Some(f32::NAN), Some(-0.25), Some(1.25)] {
                let events = if invalid.is_none() {
                    performance_test_press(pos2(80.0, 86.0))
                } else {
                    Vec::new()
                };
                let mut bar = Rect::NOTHING;
                let mut row = Rect::NOTHING;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    let h = paired_performance_row_height(ui.painter(), 299.0 * s, s, "FPS limit", "Off (120 Hz)");
                    row = Rect::from_min_size(pos2(36.0, 40.0), vec2(299.0 * s, h * s));
                    let input = performance_test_input_state(ui);
                    if invalid.is_none() {
                        assert!(row.contains(pos2(80.0, 86.0)) && input.0 && input.1);
                    }
                    bar = paint_performance_slider(
                        ui.painter(), row, "FPS limit", "Off (120 Hz)", invalid,
                        &["24", "120"], true, s, None,
                    );
                    assert_eq!(performance_test_input_state(ui), input, "off/invalid rail changes no input, focus or layout");
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert_eq!(bar, Rect::NOTHING);
                assert_neutral_performance_rail(&out, row, s, false, "off/invalid FPS limit");
                for draw in &out.shapes {
                    match &draw.shape {
                        Shape::Circle(_) => panic!("off/invalid slider must not paint a thumb"),
                        Shape::Rect(r) => {
                            assert_ne!(r.fill, SpPalette::BLUE_8);
                            assert_ne!(r.fill, SpPalette::GREYNEUTRAL_8, "off/invalid slider must not paint focus surface");
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod w14_gpu_discrete_paint_contract {
    use super::*;
    use egui::{Id, Shape, vec2};
    #[test]
    fn m26o_gpu_driver_facts_keep_mode_target_and_physical_sample_separate() {
        let manual = gpu_clock_readback_notes(Some(true), Some(724), Some(583_680_000));
        let manual_value = "724 MHz";
        let manual_hz = "583.68 MHz";
        assert_eq!(manual, [
            Some(t!("GPU: manual").to_owned()),
            Some(t!("Provider GPU target: {value}", value = manual_value)),
            Some(t!("Measured GPU frequency: {value}", value = manual_hz)),
        ]);

        let automatic = gpu_clock_readback_notes(Some(false), Some(724), Some(0));
        let auto_hz = "0 MHz";
        assert_eq!(automatic, [
            Some(t!("GPU: auto").to_owned()),
            Some(t!("Stored auto-mode target (not the measured clock): {value}", value = manual_value)),
            Some(t!("Measured GPU frequency: {value}", value = auto_hz)),
        ]);

        // A target alone does not tell us which policy is active. A missing
        // target also does not invalidate an explicit Auto mode readback.
        assert_eq!(gpu_clock_readback_notes(None, Some(724), None), [None, None, None]);
        assert_eq!(gpu_clock_readback_notes(Some(false), Some(0), Some(u64::MAX)),
            [Some(t!("GPU: auto").to_owned()), None, None]);
    }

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

    #[test]
    fn m53h_paired_fps_caption_and_bounds_must_survive_visible_scope_reflow() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 1000.0));
        for (s, width) in [(1.0_f32, 299.0_f32), (1.42, 129.0), (1.5, 299.0)] {
            for (title, caption, fraction) in [
                ("FPS limit", "120 FPS (120 Hz)", 1.0_f32),
                ("Limite de fréquence d’images", "60 FPS (119.88 Hz)", 0.375),
                ("FPS limit", "24 FPS (60 Hz)", 0.0),
            ] {
                let mut shapes = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()}, |ui| {
                    let p = ui.painter();
                    let h = paired_performance_row_height(p, width*s, s, title, caption);
                    let row = Rect::from_min_size(pos2(50.0,40.0), vec2(width*s,h*s));
                    let ticks=["24","120"];
                    let full=paint_performance_slider(p,row,title,caption,Some(fraction),&ticks,true,s,None);
                    assert!(full.is_positive(), "complete FPS rail s={s} width={width}");
                    let radius=0.5*SpMetrics::SLIDER_HANDLE_DIAMETER*s;
                    let band=Rect::from_min_max(pos2(full.left()-radius,full.center().y-radius),
                        pos2(full.right()+radius,full.center().y+radius));
                    let top=Rect::from_min_max(pos2(row.left(),band.top()-0.25*s),row.max);
                    let bottom=Rect::from_min_max(row.min,pos2(row.right(),band.bottom()+0.25*s));
                    for clip in [top,bottom] {
                        assert!(clip.contains_rect(band), "full thumb travel still visible");
                        let cut=paint_performance_slider(&p.with_clip_rect(clip),row,title,caption,
                            Some(fraction),&ticks,true,s,None);
                        assert_eq!(cut,Rect::NOTHING,"caption or bounded endpoints cut, no stale focus/edit travel");
                    }
                    assert_eq!(paint_performance_slider(p,row,title,"Off",None,&ticks,true,s,None),Rect::NOTHING);
                    let restored=paint_performance_slider(p,row,title,caption,Some(fraction),&ticks,true,s,None);
                    assert_eq!(restored,full);
                    assert!(paint_hud_overlay_slider(p,row,"Overlay level","",0.5,
                        &["Off","1","2","3","4"],false,s,None).is_positive());
                });
                textures.finish(&mut shapes);
            }
        }
    }

    #[test]
    fn m53h_profile_switch_off_scaling_and_cut_fps_release_keep_each_profile() {
        use client::perf_profile::{FpsLimit, RefreshTarget, ScalingMode, ProfileStore, ProfileScope};
        use egui::{Event,Modifiers,PointerButton,RawInput};
        let mut store=ProfileStore::default();
        store.update_active(None,|p|{p.fps_limit=FpsLimit::Fps24;p.scaling_mode=ScalingMode::Fit;p.refresh_target=RefreshTarget::Hz60;});
        for (app,fps,scale,refresh) in [(41,FpsLimit::Fps120,ScalingMode::Fill,RefreshTarget::Hz120),
            (42,FpsLimit::Fps60,ScalingMode::Integer,RefreshTarget::Hz120)]{
            assert!(store.set_per_game_enabled(app,true));
            assert!(store.update_active(Some(app),|p|{p.fps_limit=fps;p.scaling_mode=scale;p.refresh_target=refresh;}));
        }
        let ctx=egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(855.0,682.0));
        let rowid=Id::unique("m53h-profile-fps");
        let press=|pos,pressed|Event::PointerButton{pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
        let mut paint=|store:&ProfileStore,app,clip_bottom:bool,events:Vec<Event>| {
            let profile=store.active_profile(app);
            let cap=profile.fps_limit.as_u32();
            let fraction=cap.map(|v|(v-24) as f32/96.0);
            let caption=cap.map_or_else(||"Off".to_owned(),|v|format!("{v} FPS ({} Hz)",profile.refresh_target.as_hz().unwrap()));
            let mut bar=Rect::NOTHING;
            let mut full=Rect::NOTHING;
            let mut result=(false,false);
            let mut out=ctx.run_ui(RawInput{screen_rect:Some(screen),events,..Default::default()}, |ui|{
                let p=ui.painter();
                let title="FPS limit";
                let h=paired_performance_row_height(p,299.0,1.0,title,&caption);
                let row=Rect::from_min_size(pos2(48.0,128.0),vec2(299.0,h));
                let radius=SpMetrics::SLIDER_HANDLE_DIAMETER*0.5;
                let (left,right)=performance_rail_insets(row.width(),1.0);
                let header=measure_paired_header(p,row.width()-left-right,1.0,title,&caption);
                let y=row.top()+header.rail_y;
                full=Rect::from_min_max(pos2(row.left()+left+radius,y-3.0),pos2(row.right()-right-radius,y+3.0));
                let clip=if clip_bottom {Rect::from_min_max(row.min,pos2(row.right(),y+radius+0.25))}else{row};
                bar=paint_performance_slider(&p.with_clip_rect(clip),row,title,&caption,fraction,&["24","120"],true,1.0,None);
                // Actual shared pointer contact guard: only current painted travel is writable.
                let hit=if bar.is_positive(){bar.expand(radius).intersect(clip)}else{Rect::NOTHING};
                let (down,up)=ui.input(|i|(i.pointer.primary_down(),i.pointer.primary_released()));
                result=primitives::visible_selection_pointer(ui,rowid,hit,clip,bar.is_positive(),up,
                    down&&ui.rect_contains_pointer(hit));
            });
            textures.finish(&mut out);
            let thumbs:Vec<_>=out.shapes.iter().filter_map(|draw|match &draw.shape{
                Shape::Circle(c) if c.fill==SpPalette::FOCUS_BG=>Some(c.center),_=>None}).collect();
            if let Some(frac)=fraction {
                assert_eq!(thumbs.len(),1);
                let target=pos2(full.left()+full.width()*frac,full.center().y);
                assert!(thumbs[0].distance(target)<0.01,"readback uses only new profile");
            }else{assert!(thumbs.is_empty());assert_eq!(bar,Rect::NOTHING);}
            if clip_bottom {assert_eq!(bar,Rect::NOTHING);}
            else{assert!(out.shapes.iter().any(|draw|matches!(&draw.shape,Shape::Text(t) if t.galley.text()==caption&&!t.galley.elided)));}
            (bar,result)
        };
        let full=paint(&store,Some(41),false,vec![]).0;
        assert!(full.is_positive());
        let contact=full.right_center();
        assert_eq!(paint(&store,Some(41),false,vec![Event::PointerMoved(contact),press(contact,true)]).1,(false,true));
        assert_eq!(store.active_scope(Some(42)),ProfileScope::PerGame(42));
        assert_eq!(store.active_profile(Some(42)).scaling_mode,ScalingMode::Integer);
        assert_eq!(paint(&store,Some(42),true,vec![]).1,(false,false));
        assert_eq!(paint(&store,Some(42),false,vec![press(contact,false)]).1,(false,false));
        assert_eq!(store.active_profile(Some(42)).fps_limit,FpsLimit::Fps60);
        assert!(store.update_active(Some(41),|p|p.fps_limit=FpsLimit::Off));
        assert_eq!(store.remembered_fps(Some(41)),Some(FpsLimit::Fps120));
        assert_eq!(paint(&store,Some(41),false,vec![]).0,Rect::NOTHING);
        assert!(store.set_per_game_enabled(41,false));
        assert_eq!(store.active_scope(Some(41)),ProfileScope::Global);
        assert_eq!(store.active_profile(Some(41)).scaling_mode,ScalingMode::Fit);
        let global=paint(&store,None,false,vec![]).0;
        let fresh=global.left_center();
        assert_eq!(paint(&store,None,false,vec![Event::PointerMoved(fresh),press(fresh,true)]).1,(false,true));
        assert_eq!(paint(&store,None,false,vec![press(fresh,false)]).1,(true,false));
        assert_eq!(store.active_profile(None).fps_limit,FpsLimit::Fps24);
        assert_eq!(store.active_profile(Some(42)).fps_limit,FpsLimit::Fps60);
        assert!(store.set_per_game_enabled(41,true));
        assert_eq!(store.active_profile(Some(41)).scaling_mode,ScalingMode::Fill);
        assert_eq!(store.active_profile(Some(41)).fps_limit,FpsLimit::Off);
    }
    #[test]
    fn m53h_cut_range_retires_the_old_focus_pop_without_erasing_new_readback() {
        let ctx=egui::Context::default();
        ui::install_fonts(&ctx);
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(855.0,682.0));
        let mut textures=crate::test_textures::FrameTextures::default();
        let mut now=1.0;
        let mut frame=|caption:&str,frac:f32,cut:bool|{
            let mut bar=Rect::NOTHING;
            let mut raw=egui::RawInput{screen_rect:Some(screen),time:Some(now),focused:true,..Default::default()};
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused=Some(true);
            now+=0.05;
            let mut out=ctx.run_ui(raw,|ui|{
                let p=ui.painter();
                let title="FPS limit";
                let h=paired_performance_row_height(p,299.0,1.0,title,caption);
                let row=Rect::from_min_size(pos2(48.0,128.0),vec2(299.0,h));
                let (left,right)=performance_rail_insets(row.width(),1.0);
                let header=measure_paired_header(p,row.width()-left-right,1.0,title,caption);
                let radius=SpMetrics::SLIDER_HANDLE_DIAMETER*0.5;
                let clip=if cut {Rect::from_min_max(row.min,pos2(row.right(),row.top()+header.rail_y+radius+0.25))}else{row};
                bar=paint_performance_slider(&p.with_clip_rect(clip),row,title,caption,
                    Some(frac),&["24","120"],true,1.0,
                    Some(primitives::SpSliderFocus{id:Id::unique("m53h-focus-motion"),animate:true}));
            });
            textures.finish(&mut out);
            let focus=out.shapes.iter().any(|shape|matches!(&shape.shape,Shape::Rect(r)
                if r.fill==SpPalette::GREYNEUTRAL_8&&r.stroke.color==SpPalette::FOCUS_BG));
            let thumb=out.shapes.iter().find_map(|shape|match &shape.shape{
                Shape::Circle(c) if c.fill==SpPalette::FOCUS_BG=>Some((c.center,c.radius)),
                _=>None}).expect("current thumb remains readable");
            (bar,focus,thumb)
        };
        let (a,focused,(_,r))=frame("120 FPS (120 Hz)",1.0,false);
        assert!(a.is_positive()&&focused&&r>12.0);
        let (cut,focused,(_,radius))=frame("60 FPS (120 Hz)",0.375,true);
        assert!(!focused,"a clipped paired range cannot paint the prior focus face");
        assert_eq!(cut,Rect::NOTHING);
        assert!((radius-12.0).abs()<0.001,"old focus pop must retire, but not paint a stale value");
        let (b,focused,(center,new_radius))=frame("60 FPS (120 Hz)",0.375,false);
        assert!(b.is_positive()&&focused);
        assert!((new_radius-r).abs()<0.001,"fresh visible scope focus pop may start independently");
        assert!(center.distance(pos2(b.left()+0.375*b.width(),b.center().y))<0.01);
    }


}
