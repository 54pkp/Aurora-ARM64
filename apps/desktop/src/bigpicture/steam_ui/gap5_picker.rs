//! Measured centered option sheets for controller, compatibility and settings. IDs and labels come from
//! the live caller, not from a captured game, user or tool installation.
use std::sync::Arc;

use super::{
    gap5_geometry::{self, Menu},
    primitives::{self, SpDropdownOutcome},
};
use crate::bigpicture::{
    BigPicture,
    focus::{Focus, Place},
    paint,
};
use egui::{
    Align2, Color32, CornerRadius, FontId, Galley, Id, Painter, Pos2, Rect, Stroke, StrokeKind, Ui,
    text::LayoutJob, pos2, vec2,
};
use i18n::t;
use ui::{icons, widgets as w};

// This is also the legacy Library portrait admission gate, not the
// measure/fit policy of the option renderer. Keep that admission unchanged.
pub(crate) fn unit(bp: &mut BigPicture, ui: &Ui, view: Rect, scale: f32) -> Option<f32> {
    if !bp.is_steam_skin() || bp.in_game() { return None; }
    let a = bp.settings.ensure_accessibility_loaded();
    super::settings_paint::publish_native_text_scale(ui.ctx(), a.ui_text_scale_pct);
    if a.high_contrast || a.ui_text_scale_pct > 100 { return None; }
    let u = super::gap14::reference(view, ui.ctx().pixels_per_point(), scale, true)?
        .min(view.width()/752.0).min(view.height()/178.0);
    (u*91.0 >= paint::MIN_HIT_TARGET_PX).then_some(u)
}

/// Layout unit for real option sheets, independent of the legacy portrait
/// and paired-board admission gates. The adaptive renderer owns the actual
/// clipping, minimum target height and scrolling at this scale.
pub(crate) fn adaptive_unit(view: Rect, scale: f32) -> f32 {
    let s = primitives::sanitize_scale(scale);
    if view.is_finite() && view.width() > 0.0 {
        (view.width() / 1920.0).clamp(0.5 * s, s / 1.5)
    } else {
        0.5 * s
    }
}

/// The legacy Gap4 board is not the scrollable option sheet.
pub(crate) fn gap4_unit(bp: &mut BigPicture, ui: &Ui, view: Rect, scale: f32) -> Option<f32> {
    let u = unit(bp, ui, view, scale)?;
    let screen = ui.ctx().content_rect();
    let live_contrast = ui.ctx().data(|d| d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false));
    (!live_contrast && bp.settings.ensure_accessibility_loaded().ui_text_scale_pct == 100
        && screen.is_finite() && screen.width() >= 760.0*u && screen.height() >= 420.0*u).then_some(u)
}

#[derive(Clone, Copy, Debug)]
struct PickerAccess {
    contrast: bool,
    zoomed: bool,
    text_pct: u8,
}
impl PickerAccess {
    fn from_ui(ui: &Ui) -> Self {
        let (contrast, zoomed) = ui.ctx().data(|d| (
            d.get_temp(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false),
            // This flag only gates the extra overflow hint. The responsive
            // page multiplier includes DPI, so it cannot tell default from zoom.
            d.get_temp::<u8>(Id::unique("aurora_decky_live_scale_pct")).is_some_and(|pct| pct > 100),
        ));
        // Native text T must not use the combined view/Decky scale.
        Self { contrast, zoomed, text_pct: super::settings_paint::native_text_scale_pct(ui.ctx()) }
    }
}

#[derive(Clone, Copy)]
struct ScrollDrag {
    start: Pos2,
    last_y: f32,
    dragging: bool,
}

#[derive(Clone, PartialEq)]
struct PickerGeometry {
    clip: Rect,
    body: Rect,
    rows_body: Rect,
    row_heights: Vec<f32>,
    pixels_per_point: f32,
}

#[derive(Clone, Default)]
struct PickerState {
    active: Option<usize>,
    offset: f32,
    geometry: Option<PickerGeometry>,
    options: Option<Id>,
    frame: Option<u64>,
    reflow_frame: Option<u64>,
    retired_contact: Option<u64>,
    reveal: bool,
    reveal_frame: Option<u64>,
    drag: Option<ScrollDrag>,
}

impl PickerState {
    fn observe(
        &mut self, frame: u64, geometry: PickerGeometry, options: Id, contact: bool,
    ) -> (bool, bool, bool) {
        let first = self.frame.is_none_or(|last| frame.saturating_sub(last) > 1);
        let changed = self.geometry.as_ref().is_some_and(|old| old != &geometry)
            || self.options.is_some_and(|old| old != options);
        if changed || first {
            self.reflow_frame = Some(frame);
            self.drag = None;
        }
        let reflow = self.reflow_frame == Some(frame);
        if contact && (reflow || self.retired_contact.is_some()) {
            self.retired_contact = Some(frame);
        } else if !contact && self.retired_contact != Some(frame) {
            // Another layout pass may not replay the pointer edge. Demand a
            // distinct neutral frame before the next independent contact.
            self.retired_contact = None;
        }
        let new_frame = self.frame != Some(frame);
        self.frame = Some(frame);
        self.geometry = Some(geometry);
        self.options = Some(options);
        (new_frame, reflow, self.retired_contact.is_some())
    }

    /// Track the gesture only if it started in the scroll body. The release of
    /// a drag (including a release back over its starting row) is never a pick.
    fn drag_delta(
        &mut self, body: Rect, pos: Option<Pos2>, pressed: bool, down: bool, released: bool,
    ) -> (f32, bool) {
        if pressed {
            self.drag = pos.filter(|pt| body.contains(*pt)).map(|start| ScrollDrag {
                start,
                last_y: start.y,
                dragging: false,
            });
        }
        let mut delta = 0.0;
        let mut suppress = false;
        if let Some(drag) = &mut self.drag {
            if (down || released) && let Some(pt) = pos {
                drag.dragging |= (pt - drag.start).length() > 8.0;
                if drag.dragging {
                    delta = pt.y - drag.last_y;
                    drag.last_y = pt.y;
                }
            }
            suppress = drag.dragging;
        }
        if released || !down {
            self.drag = None;
        }
        (delta, suppress)
    }
}

#[derive(Clone, Copy)]
struct PickerColors {
    base: Color32,
    selected: Color32,
    focus: Color32,
    ink: Color32,
    focus_ink: Color32,
    edge: Color32,
}

impl PickerColors {
    fn new(high_contrast: bool) -> Self {
        if high_contrast {
            Self {
                base: Color32::BLACK,
                selected: Color32::from_rgb(25, 45, 72),
                focus: Color32::WHITE,
                ink: Color32::WHITE,
                focus_ink: Color32::BLACK,
                edge: Color32::WHITE,
            }
        } else {
            Self {
                base: Color32::from_rgb(35, 38, 46),
                selected: Color32::from_rgb(61, 68, 80),
                focus: Color32::WHITE,
                ink: Color32::from_rgb(220, 222, 223),
                focus_ink: Color32::from_rgb(14, 20, 27),
                edge: Color32::from_rgb(113, 120, 135),
            }
        }
    }
}

fn wrapped_label(p: &Painter, label: &str, font: FontId, width: f32, max_rows: usize) -> Arc<Galley> {
    let mut job = LayoutJob::simple(label.to_owned(), font, Color32::PLACEHOLDER, width.max(1.0));
    job.wrap.max_rows = max_rows;
    job.wrap.overflow_character = Some('\u{2026}');
    p.layout_job(job)
}

struct OptionRow {
    galley: Arc<Galley>,
    left: f32,
    height: f32,
}

// Real Settings listbox metrics (official CSS at the current logical unit).
// Width is the maximum real label plus both paddings, with the measured
// 280 CSS minimum. No checkmark column or unrelated popup dimensions.
fn settings_metrics(
    p: &Painter, screen: Rect, options: &[&str], css: f32, access: PickerAccess, min_hit: f32,
    submenu: Option<usize>,
) -> Option<gap5_geometry::PickerMetrics> {
    if !screen.is_finite() || !css.is_finite() || css <= 0.0
        || screen.width() < 2.0 * min_hit || screen.height() < min_hit {
        return None;
    }
    let font_size = 16.0 * css * super::settings_paint::text_scale_factor(access.text_pct);
    if !font_size.is_finite() || font_size <= 0.0 { return None; }
    let label_width = options.iter().enumerate().map(|(i,label)| {
        let ink=p.layout_no_wrap((*label).into(),w::font(font_size),Color32::WHITE).size().x;
        // More has a 16 CSS icon, 4 CSS right inset and 6 CSS gap
        // instead of the ordinary 14 CSS right padding. Reserve only
        // the additional 12 CSS; all other native sheet rows are unchanged.
        ink + if submenu == Some(i) {12.0*css} else {0.0}
    }).fold(0.0_f32, f32::max);
    let gutter = (8.0 * css).min((screen.width() - 2.0 * min_hit) * 0.5);
    let padding = 14.0 * css;
    let width = (label_width + 2.0 * padding).max(280.0 * css)
        .max(2.0 * min_hit).min(screen.width() - 2.0 * gutter);
    Some(gap5_geometry::PickerMetrics {
        width, max_height: screen.height(), font_size,
        padding: padding.min(width * 0.20), compact: false,
    })
}

// Listbox chrome has transparent outer margins; the rows themselves are
// square and there is no bordered/shadowed dialog card or second scrim.
// Preserve the native shell's four outside strips and scope their IDs to
// this actual owner, without making padding/scroll slivers clickable rows.
fn settings_outside_clicked(ui: &Ui, screen: Rect, card: Rect, id: Id) -> bool {
    let card = card.intersect(screen);
    let strips = [
        Rect::from_min_max(screen.min, pos2(screen.right(), card.top())),
        Rect::from_min_max(pos2(screen.left(), card.bottom()), screen.max),
        Rect::from_min_max(pos2(screen.left(), card.top()), pos2(card.left(), card.bottom())),
        Rect::from_min_max(pos2(card.right(), card.top()), pos2(screen.right(), card.bottom())),
    ];
    let mut clicked = false;
    for (i, strip) in strips.into_iter().enumerate() {
        if strip.is_positive() {
            clicked |= ui.interact(strip, id.with(("settings-outside", i)), egui::Sense::click()).clicked();
        }
    }
    clicked
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn show(
    ui: &Ui, focus: &mut Focus, screen: Rect, id: Id, menu: Menu, options: &[&str],
    selected: Option<usize>, unit: f32, scale: f32,
) -> SpDropdownOutcome {
    // Menu::Resolution also supplies row metrics for the right-trackpad picker.
    // Do not label that existing call as Resolution; its owner can name the
    // action explicitly via show_with_title.
    let title = match menu {
        Menu::Gyro => t!("Gyro behavior"),
        Menu::Proton => t!("Compatibility tool"),
        Menu::Language => t!("Language"),
        Menu::Resolution => t!("Options"),
    };
    show_with_title(ui, focus, screen, id, menu, options, selected, unit, scale, title)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn show_with_title(
    ui: &Ui, focus: &mut Focus, screen: Rect, id: Id, menu: Menu, options: &[&str],
    selected: Option<usize>, unit: f32, scale: f32, title: &str,
) -> SpDropdownOutcome {
    show_catalog(ui, focus, screen, id, menu, options, selected, unit, scale, title, None, None)
}

/// The actual parent catalogue distinguishes navigation and dismissal from
/// selectable values. Child catalogues pass neither row; generic callers keep
/// their established appearance and semantics through show_with_title.
#[allow(clippy::too_many_arguments)]
pub(crate) fn show_catalog(
    ui: &Ui, focus: &mut Focus, screen: Rect, id: Id, menu: Menu, options: &[&str],
    selected: Option<usize>, unit: f32, scale: f32, title: &str,
    submenu: Option<usize>, cancel: Option<usize>,
) -> SpDropdownOutcome {
    show_catalog_impl(ui, focus, screen, id, menu, options, selected, unit, scale, title, submenu, cancel, false, CompatPickerPass::Normal)
}

/// A fenced Compatibility repaint may retain only a complete row at the
/// exact last painted geometry. It never inherits scroll or touch activation.
#[allow(clippy::too_many_arguments)]
pub(super) fn show_compat_repaint(
    ui: &Ui, focus: &mut Focus, screen: Rect, id: Id, options: &[&str],
    selected: Option<usize>, unit: f32, scale: f32, title: &str, retain: Option<usize>,
) -> SpDropdownOutcome {
    show_catalog_impl(ui, focus, screen, id, Menu::Proton, options, selected, unit, scale,
        title, None, None, false, CompatPickerPass::WitnessedRepaint(retain))
}

/// Only the explicitly routed Settings family uses this appearance. All
/// focus, scroll, touch drain, accessible widget and selection logic is the
/// same actual native picker engine, including the one-frame terminal fence.
#[allow(clippy::too_many_arguments)]
pub(crate) fn show_settings_options(
    ui: &Ui, focus: &mut Focus, screen: Rect, id: Id, options: &[&str],
    selected: Option<usize>, css: f32, scale: f32, cancel: Option<usize>,
) -> SpDropdownOutcome {
    show_settings_catalog(ui, focus, screen, id, options, selected, css, scale, None, cancel)
}

/// The caller has matched the focused region by its full key in the same
/// request. The selection checkmark still belongs to the saved option.
#[allow(clippy::too_many_arguments)]
pub(crate) fn show_remapped_region_options(
    ui: &Ui, focus: &mut Focus, screen: Rect, id: Id, options: &[&str],
    selected: Option<usize>, css: f32, scale: f32, cancel: Option<usize>,
) -> SpDropdownOutcome {
    show_catalog_impl(ui, focus, screen, id, Menu::Proton, options, selected, css, scale, "",
        None, cancel, true, CompatPickerPass::RemappedRegion)
}

/// The guard belongs to this exact source on this frame. Cancel is never
/// a guarded device; read-only choices remain navigable to read their reason.
#[allow(clippy::too_many_arguments)]
pub(crate) fn show_guarded_settings_options(
    ui: &Ui, focus: &mut Focus, screen: Rect, id: Id, options: &[&str],
    selected: Option<usize>, css: f32, scale: f32, cancel: Option<usize>, denied: &[Option<String>],
) -> SpDropdownOutcome {
    show_catalog_impl(ui, focus, screen, id, Menu::Proton, options, selected, css, scale, "",
        None, cancel, true, CompatPickerPass::Guarded(denied))
}

/// Nested Settings catalogue: More is a navigation row, not a saved option,
/// and a child deliberately has neither More nor a fictitious Cancel row.
#[allow(clippy::too_many_arguments)]
pub(crate) fn show_settings_catalog(
    ui: &Ui, focus: &mut Focus, screen: Rect, id: Id, options: &[&str],
    selected: Option<usize>, css: f32, scale: f32, submenu: Option<usize>, cancel: Option<usize>,
) -> SpDropdownOutcome {
    show_catalog_impl(ui, focus, screen, id, Menu::Proton, options, selected, css, scale, "",
        submenu, cancel, true, CompatPickerPass::Normal)
}

/// Compatibility tools are identified by their complete displayed label.
/// Retain the Compatibility tool's existing reveal policy and chrome.
#[allow(clippy::too_many_arguments)]
pub(crate) fn show_compatibility_tool_options(
    ui: &Ui, focus: &mut Focus, screen: Rect, id: Id, options: &[&str],
    selected: Option<usize>, css: f32, scale: f32,
) -> SpDropdownOutcome {
    show_catalog_impl(ui, focus, screen, id, Menu::Proton, options, selected, css, scale, "",
        None, None, true, CompatPickerPass::RevealClipped)
}
/// Distinct native entry points: clipped Settings rows reveal before a new
/// confirmation; a fenced Properties repaint can retain a witnessed row only.
#[derive(Clone, Copy)]
enum CompatPickerPass<'a> {
    Guarded(&'a [Option<String>]),
    Normal,
    RemappedRegion,
    RevealClipped,
    WitnessedRepaint(Option<usize>),
}

#[allow(clippy::too_many_arguments)]
fn show_catalog_impl(
    ui: &Ui, focus: &mut Focus, screen: Rect, id: Id, menu: Menu, options: &[&str],
    selected: Option<usize>, unit: f32, scale: f32, title: &str,
    submenu: Option<usize>, cancel: Option<usize>, settings: bool, pass: CompatPickerPass<'_>,
) -> SpDropdownOutcome {
    let available = |i: usize| match pass { CompatPickerPass::Guarded(guards) if cancel != Some(i) =>
        matches!(guards.get(i), Some(None)), _ => true };
    let compatibility_reveal = matches!(pass, CompatPickerPass::RevealClipped);
    let native_settings = settings && !compatibility_reveal;
    let compat_repaint = match pass {
        CompatPickerPass::WitnessedRepaint(candidate) => Some(candidate),
        _ => None,
    };
    let state_key = id.with("picker-state");
    let terminal_key = id.with("picker-terminal-frame");
    let frame = ui.ctx().cumulative_frame_nr();
    if ui.ctx().data(|d| d.get_temp::<u64>(terminal_key)) == Some(frame) {
        // A repeated egui pass must not emit another Back/selection.
        focus.take_press();
        return SpDropdownOutcome::Open;
    }
    let finish = || ui.ctx().data_mut(|d| {
        d.remove::<PickerState>(state_key);
        d.insert_temp(terminal_key, frame);
    });
    let min_hit = paint::MIN_HIT_TARGET_PX;
    // A nested overlay may deliberately paint against the viewport rather
    // than the platform safe area. Neither its broad Ui clip nor the
    // caller's view alone can admit an option outside the usable content.
    let screen = screen.intersect(ui.ctx().content_rect())
        .intersect(ui.clip_rect()).intersect(ui.painter().clip_rect());
    let access = PickerAccess::from_ui(ui);
    let p = ui.painter();
    let metrics = if settings {
        settings_metrics(p, screen, options, unit, access, min_hit, submenu)
    } else {
        gap5_geometry::picker_metrics(menu, screen.width(), screen.height(), unit, access.text_pct, min_hit)
    };
    let Some(metrics) = metrics.filter(|_| !options.is_empty() && primitives::rect_is_finite(screen))
    else {
        focus.take_press();
        finish();
        return SpDropdownOutcome::Cancelled;
    };
    let mut colors = PickerColors::new(access.contrast);
    if settings && !access.contrast {
        colors.ink = Color32::from_rgb(184, 188, 191);
    }
    let n = options.len();
    let pad = metrics.padding;
    let mut font = if settings { w::font(metrics.font_size) } else { w::font_medium(metrics.font_size) };
    let line_height = |font: &FontId| {
        p.layout_no_wrap("Mg".into(), font.clone(), Color32::WHITE).size().y.max(1.0)
    };
    if line_height(&font) + 2.0 > metrics.max_height {
        // Physical limit: reduce only when there isn't room for one line,
        // not merely because the sheet became narrow.
        font.size *= (metrics.max_height - 2.0) / line_height(&font);
    }
    let check_size = (24.0 * unit).max(14.0).min(metrics.width * 0.17);
    // The reference sheet has no extra heading. Adaptive/contrast variants
    // get a consistent, non-selectable title above the scrolling options.
    let title_galley = (!settings && (metrics.compact || access.contrast || access.text_pct > 100)
        && !title.is_empty()).then(|| {
        wrapped_label(p, title, font.clone(), metrics.width - 2.0 * pad, 1)
    });
    let line_h = line_height(&font);
    let title_galley = title_galley.filter(|g| {
        metrics.max_height - (g.size().y + pad) >= min_hit.max(line_h + 2.0)
    });
    let title_height = title_galley.as_ref().map_or(0.0, |g| g.size().y + pad);
    let max_view_height = metrics.max_height - title_height;
    let y_pad = (pad * 0.32).max(1.0).min(((max_view_height - line_h) * 0.5).max(1.0));
    // Use the actual vertical budget instead of truncating a real option
    // at four lines when a short list can show the rest of its identity.
    let max_lines = (((max_view_height - 2.0 * y_pad) / line_h).floor() as usize).max(1);
    let measure_rows = |width: f32| options.iter().enumerate().map(|(i, label)| {
        let left = if !settings && menu == Menu::Gyro && i > 0 && i + 1 < n {
            (99.0 * unit).min(metrics.width * 0.20).max(pad)
        } else { pad };
        let text_width = if settings {
            let right = if submenu == Some(i) { (26.0*unit).min(width*0.30).max(pad) } else { pad };
            width - left - right
        } else { width - left - pad - check_size - pad * 0.4 };
        let galley = wrapped_label(p, label, font.clone(), text_width, max_lines);
        let natural = if settings {
            // Official resolution parent More measures 48.5 CSS instead of
            // the 48 CSS value/Cancel rows. The same wrapped/min-hit floor
            // still owns the shape and pointer rectangle at small scales.
            (if submenu == Some(i) { 48.5 } else { 48.0 }) * unit
        } else { menu.height(i, n) * unit };
        OptionRow {
            height: gap5_geometry::picker_row_height(
                natural, galley.size().y, y_pad, min_hit, max_view_height,
            ),
            galley,
            left,
        }
    }).collect::<Vec<_>>();

    // The official listbox includes transparent 15/40 CSS scroll padding
    // and a separate 2 CSS separator before Cancel. On small viewports
    // preserve room for at least one complete physical target.
    let outer_pad = if settings { 55.0_f32.min(((max_view_height - min_hit) / unit).max(0.0)) * unit }
        else { 0.0 };
    let top_pad = outer_pad * (15.0 / 55.0);
    let bottom_pad = outer_pad - top_pad;
    let cancel_gap = if settings && cancel.is_some() { 2.0 * unit } else { 0.0 };
    let extent = |rows: &[OptionRow]| {
        rows.iter().map(|row| row.height).sum::<f32>() + top_pad + bottom_pad + cancel_gap
    };
    let mut rows = measure_rows(metrics.width);
    let lane_width = if native_settings && extent(&rows) > max_view_height + 0.5
        && (access.contrast || access.text_pct > 100 || access.zoomed)
    {
        // The thumb is a position hint, never part of an option's hit box.
        // Leave ordinary 100% native listbox geometry unchanged.
        (12.0 * unit).max(8.0).min(metrics.width - min_hit)
    } else {
        0.0
    };
    if lane_width > 0.0 {
        rows = measure_rows(metrics.width - lane_width);
    }
    let total = extent(&rows);
    let view_height = total.min(max_view_height);
    let card = Rect::from_center_size(screen.center(), vec2(metrics.width, title_height + view_height));
    let body = Rect::from_min_max(pos2(card.left(), card.top() + title_height), card.max);
    let rows_body = Rect::from_min_max(body.min, body.max - vec2(lane_width, 0.0));
    let dismissed_outside = if settings {
        // Real same-frame Glow dialog callback (3 CSS Gaussian and single
        // 0.85 veil). Never use an extra legacy modal shell scrim or card.
        super::modal_backdrop_gl::paint_dialog_backdrop(p, screen, unit, 1.0);
        settings_outside_clicked(ui, screen, card, id)
    } else {
        primitives::sp_modal_shell(ui, screen, card, 1.0, None, scale).dismissed_outside
    };
    let chrome = p.with_clip_rect(card);
    if !settings {
        chrome.rect_filled(card, CornerRadius::ZERO, colors.base);
    }
    if let Some(galley) = title_galley {
        paint::line_galley(&chrome, pos2(card.left() + pad, card.top() + title_height * 0.5),
            Align2::LEFT_CENTER, title, galley, colors.ink);
        chrome.hline(card.x_range(), body.top(), Stroke::new(1.0, colors.edge));
        let title_rect = Rect::from_min_max(card.min, pos2(card.right(), body.top()));
        ui.interact(title_rect, id.with("title"), egui::Sense::hover()).widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), title)
        });
    }

    let row_id = |i: usize| id.with(i);
    let existing = focus.current.and_then(|cur| (0..n).find(|&i| row_id(i) == cur));
    let mut state: PickerState = existing.and_then(|_| ui.ctx().data(|d| d.get_temp(state_key)))
        .unwrap_or_default();
    let option_snapshot = Id::new((options, selected, submenu, cancel));
    let replaced = state.options.is_some_and(|old| old != option_snapshot);
    // The shared picker separates the trigger and reveal paints, including
    // extra egui passes. The compatibility-specific entry keeps its existing
    // synchronous reveal policy; all other sheets require a fresh edge.
    let deferred_reveal = !compatibility_reveal;
    let apply_deferred_reveal = deferred_reveal && state.reveal && !replaced
        && state.frame != Some(frame);
    let reveal_only = !replaced && (state.reveal
        || (deferred_reveal && state.reveal_frame == Some(frame)));
    let (wheel, position, pressed, down, released, contact, escape) = ui.input(|i| {
        let wheel = if i.pointer.hover_pos().is_some_and(|pt| body.contains(pt)) {
            i.smooth_scroll_delta.y
        } else { 0.0 };
        let pressed = i.pointer.primary_pressed();
        let down = i.pointer.primary_down();
        let released = i.pointer.primary_released();
        let contact = pressed || down || released
            || i.events.iter().any(|event| matches!(event, egui::Event::Touch { .. }));
        (wheel, i.pointer.interact_pos(), pressed, down, released, contact,
            i.key_pressed(egui::Key::Escape))
    });
    let mut row_heights: Vec<_> = rows.iter().map(|row| row.height).collect();
    if settings { row_heights.extend([top_pad, bottom_pad, cancel_gap]); }
    let geometry = PickerGeometry {
        clip: screen,
        body,
        rows_body,
        row_heights,
        pixels_per_point: ui.ctx().pixels_per_point(),
    };
    let retain = compat_repaint.flatten().filter(|&i| {
        Some(i) == existing && state.active == Some(i)
            && state.frame.is_some_and(|last| last <= frame && frame - last <= 1)
            && state.geometry.as_ref() == Some(&geometry)
            && {
                let start = rows[..i].iter().map(|row| row.height).sum::<f32>();
                start + 0.01 >= state.offset
                    && start + rows[i].height - 0.01 <= state.offset + body.height()
            }
    });
    let reset = (replaced || compat_repaint.is_some()) && retain.is_none();
    // A remap supplies a new index, never a license to reuse a drag,
    // scroll offset, reveal pass or confirmation from the previous list.
    let remapped_region = matches!(pass, CompatPickerPass::RemappedRegion);
    let active = if reveal_only { state.active.filter(|&i| i < n) } else { None }
        .or(existing.filter(|&i| !reset || (remapped_region && Some(i) != cancel)))
        .or(selected.filter(|&i| i < n)).unwrap_or(0);
    focus.current = Some(row_id(active));
    if reset {
        state.active = None;
        state.offset = 0.0;
        if deferred_reveal {
            state.reveal = false;
            state.reveal_frame = None;
        }
        focus.by_pointer = false;
    }
    focus.hide_ring();
    if compat_repaint.is_some() {
        state.reflow_frame = Some(frame);
        state.drag = None;
    }
    let (new_frame, reflow, mut retired) = state.observe(frame, geometry, option_snapshot, contact);
    if reveal_only && contact {
        // A new physical edge on the moving row is not a confirmation of
        // its new geometry. Retire it through the next distinct neutral frame.
        state.retired_contact = Some(frame);
        state.drag = None;
        retired = true;
    }
    let wheel_reflow = settings && wheel != 0.0;
    if native_settings && wheel_reflow && contact {
        // A later up after scrolling belongs to the old row rectangle.
        state.retired_contact = Some(frame);
        state.drag = None;
        retired = true;
    }
    let (drag, scrolling) = if new_frame && !retired {
        state.drag_delta(rows_body, position, pressed, down, released)
    } else {
        (0.0, state.drag.is_some_and(|drag| drag.dragging))
    };
    if reveal_only || reflow || !new_frame || (deferred_reveal && retired)
        || focus.moved || focus.last_dir.is_some() || escape || wheel_reflow
    {
        focus.take_press();
    }
    if reveal_only || reflow || retired || !new_frame || escape || wheel_reflow {
        // Keep today's geometry registered for the next genuine press, but
        // don't let a contact from a different rectangle move or choose focus.
        focus.retire_drawer_pointer_for_repaint();
    }
    let reveal_offset = state.reveal && (!deferred_reveal || apply_deferred_reveal);
    let previous = Some((if !reflow && !reveal_offset {
        state.active.unwrap_or(usize::MAX)
    } else { usize::MAX }, state.offset));
    let above = rows[..active].iter().map(|row| row.height).sum::<f32>() + top_pad
        + if cancel.is_some_and(|i| active >= i) { cancel_gap } else { 0.0 };
    let scroll_input = if new_frame && !reflow && !reveal_only && (!retired || native_settings) {
        wheel + drag // normal wheel scrolling stays independent of a retired pick
    } else { 0.0 };
    let offset = if retain.is_some() { state.offset } else {
        gap5_geometry::scroll(previous, active, above, above + rows[active].height,
            body.height(), total, scroll_input)
    };
    if !deferred_reveal || apply_deferred_reveal {
        state.reveal = false;
    }
    if apply_deferred_reveal {
        state.reveal_frame = Some(frame);
    }
    let p = p.with_clip_rect(body);
    let mut y = body.top() - offset + top_pad;
    let mut picked = None;
    let mut rects = Vec::with_capacity(n);
    for (i, (label, row)) in options.iter().zip(&rows).enumerate() {
        if cancel == Some(i) { y += cancel_gap; }
        let rect = Rect::from_min_size(pos2(rows_body.left(), y), vec2(rows_body.width(), row.height));
        rects.push(rect);
        y += row.height;
        let visible = rect.intersect(rows_body);
        let target_fits = visible.is_positive() && visible.height() + 0.01 >= min_hit;
        // Keep all IDs in the controller's order, but give pointer input only
        // to a real-sized visible target, never to clipped slivers or drags.
        let allowed = available(i);
        let hit = focus.item(ui, row_id(i), rect,
            if allowed && target_fits && !scrolling { rows_body } else { Rect::NOTHING }, Place::Page);
        // Keep a readable real widget at the same geometry. Do not register a
        // click target or play a confirmation cue for a disabled choice.
        let passive = (!allowed && visible.is_positive()).then(|| ui.interact(visible, row_id(i), egui::Sense::hover()));
        if let Some(response) = hit.response.as_ref().or(passive.as_ref()) {
            response.widget_info(|| {
                let navigation = submenu == Some(i) || cancel == Some(i);
                if settings && submenu == Some(i) {
                    // Parent focus may stand on More for a saved child value,
                    // but never represent that navigation as a saved radio.
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), *label)
                } else {
                    egui::WidgetInfo::selected(
                        if navigation { egui::WidgetType::Button } else { egui::WidgetType::RadioButton },
                        ui.is_enabled() && available(i), selected == Some(i), *label)
                }
            });
        }
        if hit.activated && available(i) && !scrolling && !wheel_reflow && !reveal_only {
            let fully_revealed = rect.top() + 0.01 >= body.top()
                && rect.bottom() - 0.01 <= body.bottom();
            if target_fits && fully_revealed {
                picked = Some(i);
            } else {
                // A partly visible multiline option can still expose a real
                // pointer target, but confirm must first reveal its full label.
                state.reveal = true;
                if settings {
                    focus.current = Some(row_id(i));
                }
                if deferred_reveal {
                    // Retire the trigger's capture; the reveal paint cannot
                    // reuse it, even if primary release is replayed.
                    state.retired_contact = contact.then_some(frame);
                    state.drag = None;
                    focus.retire_drawer_pointer_for_repaint();
                }
                ui.ctx().request_repaint();
            }
        }
    }
    // A hover may move Focus while registering the rows. Paint only the
    // resolved focus ID so a pointer crossing cannot highlight two rows.
    for (i, ((label, row), rect)) in options.iter().zip(rows).zip(rects).enumerate() {
        let visible = rect.intersect(rows_body);
        if !visible.is_positive() { continue; }
        let checked = selected == Some(i);
        let focused = focus.current == Some(row_id(i));
        let ink = if focused { colors.focus_ink } else if !available(i) && !access.contrast {
            colors.ink.gamma_multiply(0.78)
        } else { colors.ink };
        if focused {
            p.rect_filled(rect, 0, colors.focus);
        } else if settings {
            p.rect_filled(rect, 0, colors.base);
        } else if checked {
            p.rect_filled(rect, 0, colors.selected);
        }
        let label_painter = p.with_clip_rect(visible);
        paint::line_galley(&label_painter, pos2(rect.left() + row.left, rect.center().y), Align2::LEFT_CENTER,
            label, row.galley, ink);
        if submenu == Some(i) {
            // Navigation-only, even when selectedWithin is true. Leave the
            // separate real value check to the chosen child entry.
            let (center, half, stroke) = if settings {
                // Reference More row SVG lives in a 16×14 CSS box, four CSS
                // from the right. Paint the little chevron inside that box;
                // its reserved ink budget is not another action/hit target.
                let size=(16.0*unit).min(rect.width()*0.18).min(rect.height()*0.50);
                (pos2(rect.right()-4.0*unit-size*0.5,rect.center().y),size*0.22,
                    Stroke::new((1.5*unit).max(1.0),ink))
            } else {
                (pos2(rect.right()-pad-check_size*0.25,rect.center().y),check_size*0.22,
                    Stroke::new((unit*2.5).max(1.0),ink))
            };
            let tip = center + vec2(half, 0.0);
            label_painter.line_segment([center + vec2(-half, -half), tip], stroke);
            label_painter.line_segment([tip, center + vec2(-half, half)], stroke);
        } else if checked && !settings {
            p.text(pos2(rect.right() - pad, rect.center().y), Align2::RIGHT_CENTER,
                icons::CHECK, w::font(check_size), ink);
        }
        if cancel == Some(i) && settings {
            let gap = Rect::from_min_max(pos2(rect.left(), rect.top() - cancel_gap), rect.right_top());
            p.rect_filled(gap, 0, if access.contrast { colors.edge } else { Color32::BLACK });
        } else if cancel == Some(i) {
            // The separator belongs to the root dismissal row, not an extra
            // focusable item. Use the same clipped row bounds as its hit.
            label_painter.hline(rect.x_range(), rect.top(),
                Stroke::new((unit * 3.0).max(1.0), if access.contrast { colors.edge } else { Color32::BLACK }));
        }
    }
    if (!native_settings && (!settings || access.contrast) || lane_width > 0.0)
        && total > body.height() + 0.5
    {
        let h = (body.height() * body.height() / total).clamp(12.0_f32.min(body.height()), body.height());
        let top = body.top() + (body.height() - h) * offset / (total - body.height());
        if lane_width > 0.0 {
            let lane = Rect::from_min_max(rows_body.right_top(), body.max);
            p.rect_filled(lane, 0, colors.base);
            let width = (3.0 * unit).clamp(3.0, lane_width * 0.5);
            let thumb = Rect::from_min_size(pos2(lane.center().x - width * 0.5, top), vec2(width, h));
            p.rect_filled(thumb, 1, if access.contrast { colors.edge } else { colors.ink });
        } else {
            let right = body.right() - 2.0;
            let thumb = Rect::from_min_size(pos2(right - 3.0, top), vec2(3.0, h));
            p.rect_filled(thumb, 1, colors.edge);
        }
    }
    if access.contrast {
        chrome.rect_stroke(card, 0, Stroke::new(1.0, colors.edge), StrokeKind::Inside);
    }
    // This native Settings sheet has its own current focus and Cancel; the
    // launcher's background focus receipt cannot describe either. Protect
    // the real clipped list, including the pass that still paints on close.
    if settings && ui.is_visible() && ui.is_enabled() {
        crate::shell::protect_visible_settings_popup(ui.ctx(), card.intersect(screen).intersect(chrome.clip_rect()));
    }
    let closed = (new_frame && !reflow && !retired && !scrolling && !wheel_reflow && !reveal_only && dismissed_outside)
        || (new_frame && escape);
    if closed || picked.is_some() {
        finish();
    } else {
        state.offset = offset;
        state.active = focus.current.and_then(|cur| (0..n).find(|&i| row_id(i) == cur));
        ui.ctx().data_mut(|d| d.insert_temp(state_key, state));
    }
    if closed { SpDropdownOutcome::Cancelled }
    else if let Some(i) = picked { SpDropdownOutcome::Selected(i) }
    else { SpDropdownOutcome::Open }
}

/// Observe the actual previously measured tool-list geometry without
/// modifying picker state or manufacturing a hit rectangle.
#[cfg(test)]
pub(crate) fn compatibility_test_geometry(ctx:&egui::Context,id:Id,n:usize)
    -> (Rect,Vec<Rect>,bool) {
    let state=ctx.data(|d|d.get_temp::<PickerState>(id.with("picker-state"))).expect("measured picker");
    let g=state.geometry.expect("painted picker geometry");
    let mut y=g.body.top()-state.offset+g.row_heights[n];
    let rects=g.row_heights[..n].iter().map(|&h|{
        let r=Rect::from_min_size(pos2(g.body.left(),y),vec2(g.body.width(),h));
        y+=h;
        r
    }).collect();
    (g.body,rects,state.reveal)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    fn test_context() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.insert(w::font_medium(30.0).family, fallback);
        ctx.set_fonts(fonts);
        ctx
    }

    #[test]
    fn m57q_nested_fractional_safe_area_keeps_last_option_focus_and_shrinks_offset() {
        use egui::{RawInput, SafeAreaInsets, UiBuilder, ViewportId};
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 420.0));
        let requested = Rect::from_min_max(pos2(8.0, 6.0), pos2(622.0, 411.0));
        // Parent intentionally grants a broad local clip (e.g. overlay
        // chrome). The current platform content rect is tighter and shifted.
        let parent_clip = Rect::from_min_max(pos2(25.0, 12.0), pos2(611.0, 396.0));
        let insets = SafeAreaInsets(egui::epaint::MarginF32 {
            left: 48.25, right: 45.75, top: 37.5, bottom: 71.25,
        });
        let long = ["First", "Second", "Third", "Fourth", "Fifth", "Sixth",
            "Seventh", "Eighth", "Ninth", "Tenth", "Eleventh", "Last option\nSecond line"];
        let short = ["First", "New final"];
        for settings in [false, true] {
            for (scale, ppp, text_pct) in [(1.17, 1.25, 125u8), (1.42, 1.37, 142), (1.50, 1.55, 150)] {
                let ctx = test_context();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                let mut textures = FrameTextures::default();
                let mut focus = Focus::default();
                let key = Id::unique(("m57q-nested-sheet", settings, text_pct));
                let last = long.len()-1;
                let mut time = 0.0;
                let mut draw = |options: &[&str], selected: usize, confirm: bool| {
                    time += 0.05;
                    let mut raw = RawInput { screen_rect: Some(viewport), safe_area_insets: Some(insets),
                        time: Some(time), focused: true, ..Default::default() };
                    raw.viewports.entry(ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
                    let mut result = SpDropdownOutcome::Cancelled;
                    let mut safe = Rect::NOTHING;
                    let mut out = ctx.run_ui(raw, |ui| {
                        safe = ui.ctx().content_rect();
                        let mut nested = ui.new_child(UiBuilder::new().max_rect(requested));
                        nested.set_clip_rect(parent_clip);
                        assert!(!safe.contains_rect(nested.clip_rect()), "fixture must cross a real safe inset");
                        super::super::settings_paint::publish_native_text_scale(nested.ctx(), text_pct);
                        nested.ctx().data_mut(|d| {
                            d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true);
                            d.insert_temp(Id::unique("aurora_decky_live_scale_pct"), text_pct);
                        });
                        focus.begin_drawer(&nested, None, confirm, |_| false, false);
                        let unit = if settings {
                            super::super::chrome::steam_launcher_css_scale(requested, scale, nested.ctx().pixels_per_point())
                        } else { adaptive_unit(requested, scale) };
                        result = if settings {
                            // Actual resolution child catalogue has neither
                            // its own More navigation row nor invented Cancel.
                            show_settings_catalog(&nested, &mut focus, requested, key, options,
                                Some(selected), unit, scale, None, None)
                        } else {
                            show_with_title(&nested, &mut focus, requested, key, Menu::Resolution,
                                options, Some(selected), unit, scale, "Synthetic options")
                        };
                    });
                    textures.finish(&mut out);
                    (result, safe.intersect(requested).intersect(parent_clip), out)
                };
                for _ in 0..2 {
                    let (result, safe, _) = draw(&long, last, false);
                    assert_eq!(result, SpDropdownOutcome::Open);
                    let state = ctx.data(|d| d.get_temp::<PickerState>(key.with("picker-state"))).unwrap();
                    let geom = state.geometry.as_ref().unwrap();
                    assert_eq!(geom.clip, safe, "nested picker must use current platform safe aperture");
                    assert!(safe.expand(0.01).contains_rect(geom.body)
                        && safe.expand(0.01).contains_rect(geom.rows_body));
                }
                let (result, safe, out) = draw(&long, last, false);
                assert_eq!(result, SpDropdownOutcome::Open);
                let state = ctx.data(|d| d.get_temp::<PickerState>(key.with("picker-state"))).unwrap();
                let g = state.geometry.as_ref().unwrap();
                assert_eq!(state.active, Some(last));
                assert!((g.pixels_per_point-ppp).abs() < 0.01);
                let total: f32 = g.row_heights.iter().sum();
                assert!(state.offset > 0.0 && state.offset <= total-g.body.height()+0.01);
                assert!(g.row_heights[..long.len()].iter().all(|&h| h+0.01 >= paint::MIN_HIT_TARGET_PX));
                let top_pad = if settings {g.row_heights[long.len()]} else {0.0};
                let y = g.body.top()-state.offset+top_pad+g.row_heights[..last].iter().sum::<f32>();
                let row = Rect::from_min_size(pos2(g.rows_body.left(), y),
                    vec2(g.rows_body.width(), g.row_heights[last]));
                assert!(g.rows_body.expand(0.01).contains_rect(row));
                let hit = crate::test_textures::last_pass_widget(&ctx, key.with(last)).unwrap().interact_rect;
                assert!(safe.expand(0.01).contains_rect(hit) && hit.height()+0.01 >= paint::MIN_HIT_TARGET_PX);
                assert!((hit.min-row.min).length() < 0.05 && (hit.max-row.max).length() < 0.05);
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
                    if r.fill == Color32::WHITE && (r.rect.min-row.min).length()<0.05
                        && (r.rect.max-row.max).length()<0.05 && r.corner_radius==CornerRadius::ZERO)));
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
                    if r.stroke.color==Color32::WHITE && r.stroke.width==1.0
                        && r.stroke_kind==StrokeKind::Inside && safe.expand(0.01).contains_rect(r.rect)
                        && r.rect.expand(0.01).contains_rect(g.body))), "high contrast border stays inside safe aperture");
                let (result, safe, _) = draw(&short, 1, false);
                assert_eq!(result, SpDropdownOutcome::Open);
                let state = ctx.data(|d| d.get_temp::<PickerState>(key.with("picker-state"))).unwrap();
                let g = state.geometry.as_ref().unwrap();
                let total: f32 = g.row_heights.iter().sum();
                assert_eq!(state.active, Some(1));
                assert_eq!(g.clip, safe);
                assert!(state.offset >= 0.0 && state.offset <= (total-g.body.height()).max(0.0)+0.01);
                assert!(state.offset.abs() < 0.01, "short child list fits; old scroll must converge");
                assert_eq!(draw(&short, 1, false).0, SpDropdownOutcome::Open);
                assert_eq!(draw(&short, 1, true).0, SpDropdownOutcome::Selected(1));
            }
        }
    }

    #[test]
    fn w52_settings_option_sheet_actual_square_rows_regular_text_and_cancel_gap() {
        let rows = ["Default", "Built-in output", "Cancel"];
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let body = Rect::from_min_max(pos2(0.0, 40.0), pos2(1353.5, 719.5));
        for (s, ppp) in [(1.0, 1.0), (1.25, 1.0), (1.42, 1.42), (1.5, 1.42)] {
            let ctx = test_context();
            let mut textures = FrameTextures::default();
            let mut focus = Focus::default();
            let key = Id::unique("settings-short-fixture");
            let mut raw = egui::RawInput { screen_rect: Some(full), focused: true, ..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
            let mut output = ctx.run_ui(raw, |ui| {
                focus.begin_drawer(ui, None, false, |_| false, false);
                assert_eq!(show_settings_options(ui, &mut focus, body, key, &rows, Some(0), s, s, Some(2)),
                           SpDropdownOutcome::Open);
                let state = ui.ctx().data(|d| d.get_temp::<PickerState>(key.with("picker-state"))).unwrap();
                let geom = state.geometry.unwrap();
                assert!(body.contains_rect(geom.body));
                assert!((geom.body.width() - 280.0*s).abs() < 0.05);
                assert!((geom.body.height() - 201.0*s).abs() < 0.05);
                assert!((geom.row_heights[0] - 48.0*s).abs() < 0.05);
                for (actual, expected) in geom.row_heights[3..].iter().zip([15.0*s, 40.0*s, 2.0*s]) {
                    assert!((*actual - expected).abs() < 0.05);
                }
                assert!((geom.pixels_per_point - ppp).abs() < 0.01);
                assert_eq!(focus.current, Some(key.with(0usize)));
            });
            textures.finish(&mut output);
            let gid = ctx.data(|d| d.get_temp::<PickerState>(key.with("picker-state"))).unwrap().geometry.unwrap();
            let focus_rect = Rect::from_min_size(pos2(gid.body.left(), gid.body.top()+15.0*s),
                vec2(gid.body.width(), 48.0*s));
            let focus_painted = output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
                if r.fill == Color32::WHITE && (r.rect.min-focus_rect.min).length() < 0.05
                    && (r.rect.max-focus_rect.max).length() < 0.05 && r.corner_radius == CornerRadius::ZERO));
            assert!(focus_painted, "actual full-width square focus row");
            for label in rows {
                assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                    if t.galley.job.text == label && !t.galley.elided
                        && t.galley.job.sections.iter().all(|sec| sec.format.font_id.family == egui::FontFamily::Proportional))),
                    "only real regular labels: {label}");
            }
            assert!(!output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                if t.galley.job.text == icons::CHECK)), "no independent selection check glyph");
        }
    }

    #[test]
    fn m37a_only_a_proven_region_remap_keeps_focus_on_replacement() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 480.0));
        let old = ["Automatic", "Hangzhou", "Cancel"];
        let new = ["Automatic", "[42] Hangzhou", "[41] Hangzhou", "Cancel"];
        for (remapped, candidate, expected) in [(true, 2usize, 2usize), (false, 2, 0), (true, 3, 0)] {
            let ctx = test_context();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut textures = FrameTextures::default();
            let key = Id::unique("m37a-region-focus");
            let mut focus = Focus::default();
            let mut draw = |focus: &mut Focus, rows: &[&str], revision: bool, confirm: bool| {
                let mut shown = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    focus.begin_drawer(ui, None, confirm, |_| false, false);
                    shown = Some(if revision {
                        show_remapped_region_options(ui, focus, screen, key, rows, Some(0), 1.0, 1.0, Some(3))
                    } else {
                        show_settings_options(ui, focus, screen, key, rows, Some(0), 1.0, 1.0, Some(rows.len() - 1))
                    });
                });
                textures.finish(&mut out);
                assert_eq!(shown, Some(SpDropdownOutcome::Open));
            };
            draw(&mut focus, &old, false, false);
            focus.current = Some(key.with(1usize));
            draw(&mut focus, &old, false, false);
            assert_eq!(focus.current, Some(key.with(1usize)));
            focus.current = Some(key.with(candidate));
            draw(&mut focus, &new, remapped, true);
            assert_eq!(focus.current, Some(key.with(expected)));
            draw(&mut focus, &new, false, false);
            assert_eq!(focus.current, Some(key.with(expected)));
        }
    }

    #[test]
    fn w53_native_settings_clipped_choice_and_scroll_lane() {
        use egui::{Event, Modifiers, PointerButton, TouchPhase};

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(252.0, 164.0));
        let key = Id::unique("w53-native-settings-output-picker");
        // Synthetic public output names. Hard line breaks guarantee real
        // multiline labels at both scales: only the viewport can hide the tail.
        let labels = [
            ("\u{73b0}\u{5728}\u{7528}\u{8fd9}\u{4e2a}\n\u{5730}\u{5927}\u{548c}\u{4e3b}\u{9053}\n\u{6709}\u{5bf9}\u{9053}\u{6765}\n\u{73a9}\u{8005} USB-A", true),
            ("\u{041e}\u{0431}\u{0449}\u{0438}\u{0439}\n\u{043a}\u{0430}\u{043d}\u{0430}\u{043b}\n\u{0412}\u{044b}\u{0445}\u{043e}\u{0434}\nUSB-B", false),
        ];
        for (label, touch) in labels {
            for (view_scale, text_pct, contrast) in [
                (1.0, 100, false), (1.0, 100, true), (1.5, 150, false), (1.5, 150, true),
                (1.5, 100, false),
            ] {
                let ctx = test_context();
                ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
                if touch {
                    let mut fonts = egui::FontDefinitions::default();
                    fonts.font_data.insert("w53_zh".into(), Arc::new(egui::FontData::from_static(
                        include_bytes!("sort_font_w52/DroidSansFallback-W52.ttf"),
                    )));
                    fonts.families.get_mut(&egui::FontFamily::Proportional).unwrap().push("w53_zh".into());
                    ctx.set_fonts(fonts);
                }
                let mut prefs = crate::app::Prefs::default();
                prefs.bigpicture_scale = view_scale;
                crate::bigpicture::publish_decky_live_accessibility_keys(
                    &ctx, &prefs,
                    &crate::bigpicture::system::accessibility::AccessibilityConfig {
                        ui_text_scale_pct: text_pct, high_contrast: contrast, ..Default::default()
                    },
                );
                super::super::settings_paint::publish_native_text_scale(&ctx, text_pct);
                let mut textures = FrameTextures::default();
                let mut focus = Focus::default();
                let mut time = 1.0;
                let rows = ["Default", "Built-in", "Headphones", label, "Digital", "Monitor", "Cancel"];
                let mut draw = |events: Vec<Event>, repeat: bool| {
                    let mut result = Vec::new();
                    time += 1.0 / 60.0;
                    let mut output = ctx.run_ui(egui::RawInput {
                        focused: true, time: Some(time), screen_rect: Some(screen), events,
                        ..Default::default()
                    }, |ui| {
                        let css = super::super::chrome::steam_launcher_css_scale(
                            screen, view_scale, ui.ctx().pixels_per_point(),
                        );
                        focus.begin_drawer(ui, None, false, |_| false, false);
                        let mut present = || show_settings_options(
                            ui, &mut focus, screen, key, &rows, Some(0), css, view_scale, Some(6),
                        );
                        result.push(present());
                        if repeat { result.push(present()); }
                        if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                            assert!(crate::bigpicture::input::keyboard_root(ui.ctx(), false, false)
                                .contains(&crate::bigpicture::Press::B));
                        }
                    });
                    textures.finish(&mut output);
                    let tail = output.shapes.iter().find_map(|shape| {
                        let egui::Shape::Text(text) = &shape.shape else { return None; };
                        if text.galley.job.text != label { return None; }
                        assert!(!text.galley.elided, "the popup, not text ellipsis, hides the tail");
                        assert!(text.galley.rows.len() >= 4);
                        Some((text.galley.rows.last().unwrap().rect().translate(text.pos.to_vec2()),
                              shape.clip_rect))
                    });
                    let thumb = output.shapes.iter().find_map(|shape| {
                        let egui::Shape::Rect(rect) = &shape.shape else { return None; };
                        let color = if contrast { Color32::WHITE } else { Color32::from_rgb(184, 188, 191) };
                        (rect.fill == color && (2.5..=6.0).contains(&rect.rect.width())
                             && rect.corner_radius == CornerRadius::same(1)).then_some(rect.rect)
                    });
                    (result, tail, thumb)
                };
                let state = || ctx.data(|d| d.get_temp::<PickerState>(key.with("picker-state")).unwrap());
                let contact = |pos: Pos2, pressed: bool, serial: u64| {
                    let mut events = vec![Event::PointerMoved(pos)];
                    if touch {
                        events.push(Event::Touch {
                            device_id: egui::TouchDeviceId(1), id: egui::TouchId(serial),
                            phase: if pressed { TouchPhase::Start } else { TouchPhase::End },
                            pos, force: None,
                        });
                    }
                    events.push(Event::PointerButton {
                        pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
                    });
                    events
                };
                let wheel = |delta| Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, delta),
                    phase: TouchPhase::Move, source: egui::MouseWheelSource::Wheel,
                    modifiers: Modifiers::NONE,
                };

                let first = draw(vec![], false);
                assert_eq!(first.0, [SpDropdownOutcome::Open]);
                let geometry = state().geometry.unwrap();
                let target_top = geometry.row_heights[..3].iter().sum::<f32>() + geometry.row_heights[rows.len()];
                // Scroll so the first 46 points of the target remain visible;
                // never invent geometry to decide where to tap.
                let scroll = target_top + paint::MIN_HIT_TARGET_PX + 2.0 - geometry.body.height();
                assert!(scroll > 0.0);
                assert_eq!(draw(vec![Event::PointerMoved(geometry.body.center()), wheel(-scroll)], false).0,
                           [SpDropdownOutcome::Open]);
                let mut scrolled = None;
                for _ in 0..48 { scrolled = Some(draw(vec![], false)); }
                let (outcomes, tail, thumb) = scrolled.unwrap();
                assert_eq!(outcomes, [SpDropdownOutcome::Open]);
                assert!((state().offset - scroll).abs() < 0.5, "real wheel offset");
                let (tail, clip) = tail.expect("painted clipped multiline row");
                assert!(clip.height() >= paint::MIN_HIT_TARGET_PX && !clip.contains_rect(tail));
                let hit = ctx.read_response(key.with(3usize)).expect("actual clipped row").interact_rect;
                assert_eq!(hit, clip);
                let has_lane = view_scale > 1.0 || text_pct > 100 || contrast;
                assert_eq!(thumb.is_some(), has_lane);
                if let Some(thumb) = thumb {
                    assert!(thumb.top() > first.2.unwrap().top(), "the thumb follows actual wheel movement");
                    assert!(thumb.left() > hit.right(), "the hint never overlaps the row hit");
                    // Test directly beside the still actionable row, not in
                    // outer dismiss padding or beyond the clip.
                    for (serial, point) in [(1, thumb.center()), (5, pos2(thumb.center().x, clip.center().y))] {
                        for pressed in [true, false] {
                            assert_eq!(draw(contact(point, pressed, serial), false).0, [SpDropdownOutcome::Open]);
                        }
                        assert!(!state().reveal, "neither the thumb nor the lane can activate a row");
                    }
                } else {
                    assert_eq!(geometry.rows_body, geometry.body, "100% keeps the official square row width");
                }

                let old = pos2(hit.right() - 2.0, hit.center().y);
                assert_eq!(draw(contact(old, true, 2), false).0, [SpDropdownOutcome::Open]);
                assert_eq!(draw(contact(old, false, 2), true).0,
                           [SpDropdownOutcome::Open, SpDropdownOutcome::Open]);
                assert!(state().reveal);
                assert_eq!(state().active, Some(3), "the same authoritative row ID is revealed");

                // The next paint moves the row. Even a down against the old
                // visible rectangle and its late up must not commit.
                assert_eq!(draw(contact(old, true, 3), false).0, [SpDropdownOutcome::Open]);
                assert_eq!(draw(contact(old, false, 3), false).0, [SpDropdownOutcome::Open]);
                let (_, tail, _) = draw(vec![], false);
                let (tail, clip) = tail.expect("painted revealed original label");
                assert!(clip.contains_rect(tail), "distinguishing tail is fully visible");
                assert!(!state().reveal);
                let complete = ctx.read_response(key.with(3usize)).expect("same option is now complete").interact_rect;
                assert_eq!(complete, clip);
                let next = pos2(complete.right() - 2.0, complete.center().y);
                assert_eq!(draw(contact(next, true, 4), false).0, [SpDropdownOutcome::Open]);
                assert_eq!(draw(contact(next, false, 4), true).0,
                           [SpDropdownOutcome::Selected(3), SpDropdownOutcome::Open]);
                assert!(ctx.data(|d| d.get_temp::<PickerState>(key.with("picker-state"))).is_none());

                // Back at the picker boundary is Escape; physical B is
                // consumed by the unchanged Settings host before drawing.
                assert_eq!(draw(vec![], false).0, [SpDropdownOutcome::Open]);
                let back = Event::Key { key: egui::Key::Escape, physical_key: None,
                    pressed: true, repeat: false, modifiers: Modifiers::NONE };
                assert_eq!(draw(vec![Event::PointerMoved(geometry.body.center()), wheel(-30.0), back], true).0,
                           [SpDropdownOutcome::Cancelled, SpDropdownOutcome::Open]);
                assert!(ctx.data(|d| d.get_temp::<PickerState>(key.with("picker-state"))).is_none());
            }
        }
    }

    #[test]
    fn w52_settings_native_game_catalogue_more_has_own_arrow_row_and_terminal_fence() {
        let rows=["Native","1920x1080","1600x900","1280x720","1024x576","800x450","640x360","More options","Cancel"];
        let full=Rect::from_min_size(Pos2::ZERO,vec2(1600.,1050.));
        for (s,ppp,text_pct) in [(1.,1.,100),(1.25,1.,125),(1.42,1.42,100),(1.5,1.42,150)] {
            let ctx=test_context();
            let mut textures=FrameTextures::default();
            ctx.options_mut(|opts| opts.max_passes=1.try_into().unwrap());
            super::super::settings_paint::publish_native_text_scale(&ctx,text_pct);
            let key=Id::unique("settings-game-catalogue");
            let mut focus=Focus::default();
            let raw=||{
                let mut raw=egui::RawInput{screen_rect:Some(full),focused:true,..Default::default()};
                raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point=Some(ppp);
                raw
            };
            let mut output=ctx.run_ui(raw(),|ui|{
                focus.begin_drawer(ui,None,false,|_|false,false);
                assert_eq!(show_settings_catalog(ui,&mut focus,full,key,&rows,Some(7),s,s,Some(7),Some(8)),
                    SpDropdownOutcome::Open);
            });
            textures.finish(&mut output);
            let geom=ctx.data(|d|d.get_temp::<PickerState>(key.with("picker-state"))).unwrap().geometry.unwrap();
            assert!(full.contains_rect(geom.body));
            assert!((geom.pixels_per_point-ppp).abs()<0.01);
            assert_eq!(focus.current,Some(key.with(7usize)));
            assert!(geom.row_heights[7]+0.01>=48.5*s);
            for (a,b) in geom.row_heights[9..].iter().zip([15.0*s,40.0*s,2.0*s]) {
                assert!((*a-b).abs()<0.05);
            }
            if text_pct==100 {
                assert!((geom.body.width()-280.*s).abs()<0.05);
                assert!((geom.body.height()-489.5*s).abs()<0.1);
            }
            let top=geom.body.top()+15.*s+geom.row_heights[..7].iter().sum::<f32>();
            let more=Rect::from_min_size(pos2(geom.body.left(),top),vec2(geom.body.width(),geom.row_heights[7]));
            let focused=output.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Rect(r)
                if r.fill==Color32::WHITE && (r.rect.min-more.min).length()<0.05
                    && (r.rect.max-more.max).length()<0.05 && r.corner_radius==CornerRadius::ZERO));
            assert!(focused,"actual full-width white More focus row");
            let arrow_box=Rect::from_min_max(pos2(more.right()-20.*s,more.center().y-7.*s),
                pos2(more.right()-4.*s,more.center().y+7.*s));
            let arrow=output.shapes.iter().filter(|shape|matches!(&shape.shape,egui::Shape::LineSegment{points,..}
                if points.iter().all(|p|arrow_box.expand(0.01).contains(*p)))).count();
            assert_eq!(arrow,2,"one navigation arrow, inside the measured right icon box");
            assert!(output.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Text(g)
                if g.galley.job.text=="More options" && !g.galley.elided
                    && g.pos.x+g.galley.size().x<arrow_box.left())));
            assert!(!output.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Text(t)
                if t.galley.job.text==icons::CHECK)));
            let mut output=ctx.run_ui(raw(),|ui|{
                focus.begin_drawer(ui,None,true,|_|false,false);
                assert_eq!(show_settings_catalog(ui,&mut focus,full,key,&rows,Some(7),s,s,Some(7),Some(8)),
                    SpDropdownOutcome::Selected(7));
                // Even another immediate call cannot replay the More action.
                focus.begin_drawer(ui,None,true,|_|false,false);
                assert_eq!(show_settings_catalog(ui,&mut focus,full,key,&rows,Some(7),s,s,Some(7),Some(8)),
                    SpDropdownOutcome::Open);
            });
            textures.finish(&mut output);
        }
    }

    #[test]
    fn w194_picker_opens_on_saved_tool_and_accepts_only_explicit_input() {
        let ctx=test_context();
        let mut textures=FrameTextures::default();
        let mut focus=Focus::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(1920.,1080.));
        let key=Id::unique(("fixture-picker",7u32));
        let rows=["Auto","Tool A","Tool B","Cancel"];
        let mut frame=|active:Option<usize>,press:bool,events:Vec<egui::Event>| {
            let mut result=SpDropdownOutcome::Open;
            let mut frame_output=ctx.run_ui(egui::RawInput { screen_rect:Some(screen),events,..Default::default() }, |ui| {
                if let Some(i)=active { focus.current=Some(key.with(i)); }
                focus.begin(ui,None,press);
                result=show(ui,&mut focus,screen,key,Menu::Proton,&rows,Some(1),1.,1.8);
            });
            textures.finish(&mut frame_output);
            (result,focus.current)
        };
        assert_eq!(frame(None,false,vec![]),(SpDropdownOutcome::Open,Some(key.with(1usize))));
        assert_eq!(frame(Some(2),true,vec![]).0,SpDropdownOutcome::Selected(2));
        let escape=egui::Event::Key {key:egui::Key::Escape,physical_key:None,pressed:true,
            repeat:false,modifiers:egui::Modifiers::NONE};
        assert_eq!(frame(None,false,vec![escape]).0,SpDropdownOutcome::Cancelled);
    }

    #[allow(clippy::too_many_arguments)]
    fn picker_frame(
        ctx: &egui::Context, textures: &mut FrameTextures, focus: &mut Focus, screen: Rect, key: Id,
        menu: Menu, rows: &[&str], dir: Option<crate::bigpicture::focus::Dir>, a: bool,
        events: Vec<egui::Event>,
    ) -> SpDropdownOutcome {
        let mut result = SpDropdownOutcome::Cancelled;
        let mut frame_output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
            focus.begin_drawer(ui, dir, a, |_| false, false);
            result = show(ui, focus, screen, key, menu, rows, Some(0), 1.0, 1.42);
        });
        textures.finish(&mut frame_output);
        result
    }

    #[test]
    fn w07_picker_large_contrast_wraps_labels_and_distinguishes_focus() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.data_mut(|data| {
            data.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true);
            data.insert_temp(Id::unique(super::super::settings_paint::NATIVE_TEXT_SCALE_KEY), 150u8);
        });
        let mut frame_output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let style = PickerAccess::from_ui(ui);
            let colors = PickerColors::new(style.contrast);
            let name = "A compatibility tool with a very long translated name";
            let font = FontId::proportional(27.0);
            let galley = wrapped_label(ui.painter(), name, font, 145.0, 4);
            assert_eq!(style.text_pct, 150);
            assert_ne!(colors.selected, colors.base);
            assert_ne!(colors.selected, colors.focus);
            assert_eq!((colors.ink, colors.focus_ink), (Color32::WHITE, Color32::BLACK));
            assert!(galley.rows.len() > 1);
            assert!(galley.size().x <= 146.0);
            assert!(galley.rows.len() <= 4);
        });
        textures.finish(&mut frame_output);
    }

    #[test]
    fn w07_picker_compact_controller_end_select_and_escape() {
        use crate::bigpicture::focus::Dir;
        let rows = ["Auto", "Game resolution one", "Tool two", "Tool three",
            "Tool four", "Tool five", "End option", "Cancel"];
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(285.0, 198.0));
        for menu in [Menu::Gyro, Menu::Proton, Menu::Language, Menu::Resolution] {
            let ctx = test_context();
            let mut textures = FrameTextures::default();
            super::super::settings_paint::publish_native_text_scale(&ctx, 150);
            let mut focus = Focus::default();
            let origin = Id::unique("source control");
            let key = origin.with("option sheet");
            focus.current = Some(origin);
            assert_eq!(picker_frame(&ctx, &mut textures, &mut focus, screen, key, menu, &rows, None, false, vec![]), SpDropdownOutcome::Open);
            assert_eq!(focus.current, Some(key.with(0usize)));
            for i in 1..rows.len() - 1 {
                assert_eq!(picker_frame(&ctx, &mut textures, &mut focus, screen, key, menu, &rows, Some(Dir::Down), false, vec![]), SpDropdownOutcome::Open);
                assert_eq!(focus.current, Some(key.with(i)));
            }
            let scrolled: PickerState = ctx.data(|d| d.get_temp(key.with("picker-state"))).unwrap();
            assert!(scrolled.offset > 0.0);
            assert_eq!(picker_frame(&ctx, &mut textures, &mut focus, screen, key, menu, &rows, None, true, vec![]),
                SpDropdownOutcome::Selected(rows.len() - 2));
            assert!(ctx.data(|d| d.get_temp::<PickerState>(key.with("picker-state"))).is_none());
            // Parent routes restore the real row. Re-entering from that row
            // must not keep the prior menu focus or scroll offset.
            focus.current = Some(origin);
            assert_eq!(picker_frame(&ctx, &mut textures, &mut focus, screen, key, menu, &rows, None, false, vec![]), SpDropdownOutcome::Open);
            assert_eq!(focus.current, Some(key.with(0usize)));
            let escape = egui::Event::Key { key: egui::Key::Escape, physical_key: None,
                pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
            assert_eq!(picker_frame(&ctx, &mut textures, &mut focus, screen, key, menu, &rows, None, true, vec![escape]), SpDropdownOutcome::Cancelled);
        }
    }

    #[test]
    fn w52_picker_frames_retire_contacts_on_shift_and_equal_total_row_reflow() {
        let clip = Rect::from_min_size(pos2(35.0, 22.0), vec2(310.0, 185.0));
        let geometry = |clip: Rect, rows, ppp| PickerGeometry {
            clip,
            body: clip.shrink(4.0),
            rows_body: clip.shrink(4.0),
            row_heights: rows,
            pixels_per_point: ppp,
        };
        let stamp = Id::new("same native options");
        let mut state = PickerState::default();
        let first = geometry(clip, vec![78.0, 98.0], 1.0);
        assert_eq!(state.observe(0, first.clone(), stamp, false), (true, true, false));
        assert_eq!(state.observe(1, first, stamp, true), (true, false, false));
        let relocated = geometry(clip.translate(vec2(74.0, 0.0)), vec![78.0, 98.0], 1.0);
        assert_eq!(state.observe(2, relocated.clone(), stamp, true), (true, true, true));
        assert_eq!(state.observe(2, relocated.clone(), stamp, false), (false, true, true));
        assert_eq!(state.observe(3, relocated.clone(), stamp, true), (true, false, true));
        assert_eq!(state.observe(4, relocated.clone(), stamp, false), (true, false, false));
        let reversed = PickerGeometry { row_heights: vec![98.0, 78.0], ..relocated };
        assert_eq!(state.observe(5, reversed.clone(), stamp, false), (true, true, false));
        let physical_change = PickerGeometry { pixels_per_point: 1.42, ..reversed };
        assert_eq!(state.observe(6, physical_change, stamp, true), (true, true, true));
    }

    #[test]
    fn w52_picker_shifted_live_clip_drains_old_release_and_emits_one_escape() {
        use egui::{Event, Modifiers, PointerButton};
        let ctx = test_context();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(580.0, 410.0));
        let old = Rect::from_min_size(pos2(37.0, 29.0), vec2(295.0, 178.0));
        let shifted = old.translate(vec2(24.0, 0.0));
        let key = Id::unique("w52 picker clip owner");
        let rows = ["One", "Another option with a translated name", "Three", "Four", "Cancel"];
        let mut draw = |clip: Rect, inputs, duplicate| {
            let mut result = Vec::new();
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events: inputs, ..Default::default()
            }, |ui| {
                super::super::settings_paint::publish_native_text_scale(ui.ctx(), 150);
                ui.set_clip_rect(clip);
                focus.begin_drawer(ui, None, false, |_| false, false);
                result.push(show(ui, &mut focus, screen, key, Menu::Language, &rows, Some(0), 1.0, 1.42));
                if duplicate {
                    result.push(show(ui, &mut focus, screen, key, Menu::Language, &rows, Some(0), 1.0, 1.42));
                }
            });
            textures.finish(&mut output);
            result
        };
        assert_eq!(draw(old, vec![], false), vec![SpDropdownOutcome::Open]);
        let geometry = |ctx: &egui::Context| {
            ctx.data(|d| d.get_temp::<PickerState>(key.with("picker-state"))).unwrap().geometry.unwrap()
        };
        let prior = geometry(&ctx);
        assert_eq!(prior.clip, old);
        assert!(old.contains_rect(prior.body));
        let point = pos2(prior.body.center().x, prior.body.top() + prior.row_heights[0] * 0.5);
        let edge = |pressed| Event::PointerButton {
            pos: point, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
        };
        assert_eq!(draw(old, vec![Event::PointerMoved(point), edge(true)], false),
            vec![SpDropdownOutcome::Open]);
        assert_eq!(draw(shifted, vec![edge(false)], false), vec![SpDropdownOutcome::Open]);
        let current = geometry(&ctx);
        assert_eq!(current.body, prior.body.translate(vec2(24.0, 0.0)));
        assert!(shifted.contains_rect(current.body));
        assert_eq!(draw(shifted, vec![], false), vec![SpDropdownOutcome::Open]);
        let escape = Event::Key { key: egui::Key::Escape, physical_key: None,
            pressed: true, repeat: false, modifiers: Modifiers::NONE };
        assert_eq!(draw(shifted, vec![escape], true),
            vec![SpDropdownOutcome::Cancelled, SpDropdownOutcome::Open]);
    }

    #[test]
    fn w53_generic_picker_clipped_pointer_reveals_before_fresh_confirm() {
        use egui::{Event, Modifiers, PointerButton, TouchPhase};

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(440.0, 520.0));
        let aperture = Rect::from_min_size(pos2(39.0, 21.0), vec2(310.0, 248.0));
        let label = "Choix\navanc\u{e9}";
        let rows = ["Auto", label, "Other", "Cancel"];
        for touch in [false, true] {
            let ctx = test_context();
            ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
            super::super::settings_paint::publish_native_text_scale(&ctx, 150);
            let mut textures = FrameTextures::default();
            let mut focus = Focus::default();
            let root = Id::unique(("generic clipped picker root", touch));
            focus.current = Some(root);
            let key = root.with("upper aperture");
            let mut draw = |events, duplicate| {
                let mut results = Vec::new();
                let mut output = ctx.run_ui(egui::RawInput {
                    focused: true, screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(aperture);
                    focus.begin_drawer(ui, None, false, |_| false, false);
                    let mut present = || show(ui, &mut focus, screen, key, Menu::Language,
                        &rows, Some(0), 1.0, 1.5);
                    results.push(present());
                    if duplicate { results.push(present()); }
                });
                textures.finish(&mut output);
                let painted = output.shapes.iter().find_map(|paint| {
                    let egui::Shape::Text(text) = &paint.shape else { return None; };
                    (text.galley.job.text == label).then(|| {
                        (text.galley.rect.translate(text.pos.to_vec2()), paint.clip_rect)
                    })
                });
                (results, painted)
            };
            let state = || ctx.data(|d| d.get_temp::<PickerState>(key.with("picker-state")).unwrap());
            let edge = |pos, pressed, contact| {
                let mut events = vec![Event::PointerMoved(pos)];
                if touch {
                    events.push(Event::Touch {
                        device_id: egui::TouchDeviceId(1), id: egui::TouchId(contact),
                        phase: if pressed { TouchPhase::Start } else { TouchPhase::End },
                        pos, force: None,
                    });
                }
                events.push(Event::PointerButton {
                    pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
                });
                events
            };

            let (opened, painted) = draw(vec![], false);
            assert_eq!(opened, [SpDropdownOutcome::Open]);
            let geometry = state().geometry.unwrap();
            assert_eq!(geometry.clip, aperture);
            assert!(aperture.contains_rect(geometry.body));
            let (label_rect, label_clip) = painted.expect("visible part of translated label");
            assert!(!label_clip.contains_rect(label_rect));
            let hit = ctx.read_response(key.with(1usize)).expect("registered clipped row").interact_rect;
            assert!(hit.height() >= paint::MIN_HIT_TARGET_PX);
            let point = hit.center();
            assert_eq!(draw(edge(point, true, 1), false).0, [SpDropdownOutcome::Open]);
            assert_eq!(draw(edge(point, false, 1), true).0,
                [SpDropdownOutcome::Open, SpDropdownOutcome::Open]);
            assert!(state().reveal);
            assert_eq!(state().active, Some(1));

            // Simulate pressing again before the new rectangle is witnessed.
            assert_eq!(draw(edge(point, true, 2), false).0, [SpDropdownOutcome::Open]);
            assert_eq!(draw(edge(point, false, 2), false).0, [SpDropdownOutcome::Open]);
            let (_, painted) = draw(vec![], false);
            let (label_rect, label_clip) = painted.expect("complete translated label");
            assert!(label_clip.contains_rect(label_rect));
            let revealed = ctx.read_response(key.with(1usize)).expect("revealed row").interact_rect;
            let point = revealed.center();
            assert_eq!(draw(edge(point, true, 3), false).0, [SpDropdownOutcome::Open]);
            assert_eq!(draw(edge(point, false, 3), true).0,
                [SpDropdownOutcome::Selected(1), SpDropdownOutcome::Open]);

            let back = Event::Key { key: egui::Key::Escape, physical_key: None,
                pressed: true, repeat: false, modifiers: Modifiers::NONE };
            assert_eq!(draw(vec![], false).0, [SpDropdownOutcome::Open]);
            assert_eq!(draw(vec![back], true).0,
                [SpDropdownOutcome::Cancelled, SpDropdownOutcome::Open]);
        }
    }

    #[test]
    fn w07_picker_touch_drag_scrolls_without_picking() {
        use egui::{Event, Modifiers, PointerButton};
        let rows = ["One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight"];
        let ctx = test_context();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(280.0, 192.0));
        let key = Id::unique("touchable menu");
        let start = pos2(140.0, 150.0);
        let end = pos2(140.0, 81.0);
        let click = |pos, pressed| Event::PointerButton { pos, pressed, button: PointerButton::Primary,
            modifiers: Modifiers::NONE };
        let mut draw = |events| picker_frame(
            &ctx, &mut textures, &mut focus, screen, key, Menu::Language, &rows, None, false, events);
        assert_eq!(draw(vec![]), SpDropdownOutcome::Open);
        assert_eq!(draw(vec![Event::PointerMoved(start), click(start, true)]), SpDropdownOutcome::Open);
        assert_eq!(draw(vec![Event::PointerMoved(end)]), SpDropdownOutcome::Open);
        assert_eq!(draw(vec![click(end, false), Event::PointerGone]), SpDropdownOutcome::Open);
        let state: PickerState = ctx.data(|d| d.get_temp(key.with("picker-state"))).unwrap();
        assert!((state.offset - (start.y - end.y)).abs() < 0.1);
        assert!(state.drag.is_none());
    }


    #[test]
    fn w53_picker_live_scale_shrink_long_hold_and_drag_drain_to_fresh_last_row() {
        use egui::{Event, Modifiers, PointerButton, TouchPhase};
        let big = ["Auto", "First", "Second", "Third", "Fourth", "Fifth", "Final"];
        let small = ["Auto", "New final"];
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(430.0, 300.0));
        for settings in [false, true] {
            for touch in [false, true] {
                for (zoom, ppp, text_pct) in [(1.0, 1.0, 100), (1.42, 1.42, 142), (1.50, 1.50, 150)] {
                    let ctx = test_context();
                    ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                    let mut textures = FrameTextures::default();
                    let mut focus = Focus::default();
                    let id = Id::unique(("w53-live-scale-shrink", settings, touch, text_pct));
                    let mut time = 1.0;
                    let mut draw = |rows: &[&str], selected: Option<usize>, scale: f32, dpi: f32, text, events, dt: f64, repeat| {
                        time += dt;
                        let mut raw = egui::RawInput {
                            focused: true, screen_rect: Some(screen), time: Some(time), events, ..Default::default()
                        };
                        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(dpi);
                        let mut results = Vec::new();
                        let mut out = ctx.run_ui(raw, |ui| {
                            super::super::settings_paint::publish_native_text_scale(ui.ctx(), text);
                            ui.ctx().data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_scale_pct"), (scale * 100.0).round() as u8));
                            focus.begin_drawer(ui, None, false, |_| false, false);
                            let mut show = || if settings {
                                show_settings_options(ui, &mut focus, screen, id, rows, selected, scale, scale, None)
                            } else {
                                super::show(ui, &mut focus, screen, id, Menu::Language, rows, selected, scale, scale)
                            };
                            results.push(show());
                            if repeat { results.push(show()); }
                        });
                        textures.finish(&mut out);
                        (results, focus.current)
                    };
                    let state = || ctx.data(|d| d.get_temp::<PickerState>(id.with("picker-state")).expect("live picker"));
                    let hit = |index: usize, full: bool| {
                        let s = state();
                        let g = s.geometry.unwrap();
                        let top_pad = if settings { g.row_heights[g.row_heights.len() - 3] } else { 0.0 };
                        let y = g.body.top() - s.offset + top_pad + g.row_heights[..index].iter().sum::<f32>();
                        let row = Rect::from_min_size(pos2(g.rows_body.left(), y), vec2(g.rows_body.width(), g.row_heights[index]));
                        let actual = crate::test_textures::last_pass_widget(&ctx, id.with(index)).expect("real row registration").interact_rect;
                        assert!(g.rows_body.contains_rect(actual));
                        let expected = row.intersect(g.rows_body);
                        if full { assert!(g.rows_body.expand(0.01).contains_rect(row)); }
                        assert!((expected.min - actual.min).length() < 0.05 && (expected.max - actual.max).length() < 0.05,
                            "fully revealed row and actual hit must agree: {row:?} / {actual:?}");
                        assert!(actual.height() + 0.01 >= paint::MIN_HIT_TARGET_PX);
                        (actual.center(), g.rows_body.expand(0.01).contains_rect(row))
                    };
                    let edge = |p: Pos2, pressed: bool, serial: u64| {
                        let mut v = vec![Event::PointerMoved(p)];
                        if touch { v.push(Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(serial),
                            phase: if pressed { TouchPhase::Start } else { TouchPhase::End }, pos: p, force: None }); }
                        v.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
                        v
                    };
                    let old_zoom = if text_pct == 100 { 1.50 } else { 1.0 };
                    let old_ppp = if text_pct == 100 { 1.50 } else { 1.0 };
                    let old_text = if text_pct == 100 { 150 } else { 100 };
                    let last = big.len() - 1;
                    assert_eq!(draw(&big, Some(last), old_zoom, old_ppp, old_text, vec![], 0.02, false),
                        (vec![SpDropdownOutcome::Open], Some(id.with(last))));
                    assert_eq!(state().active, Some(last));
                    assert!((state().geometry.unwrap().pixels_per_point - old_ppp).abs() < 0.01);
                    let old_point = hit(last, true).0;
                    assert_eq!(draw(&big, Some(last), old_zoom, old_ppp, old_text, edge(old_point, true, 1), 0.02, false).0,
                        [SpDropdownOutcome::Open]);
                    // Hold for a real >1.0s interval, then change both the
                    // aperture/text scale and the option count before release.
                    assert_eq!(draw(&big, Some(last), old_zoom, old_ppp, old_text, vec![], 1.10, false).0,
                        [SpDropdownOutcome::Open]);
                    assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, vec![], 0.02, false),
                        (vec![SpDropdownOutcome::Open], Some(id.with(1usize))));
                    let s = state();
                    let g = s.geometry.unwrap();
                    let top_pad = if settings { g.row_heights[g.row_heights.len() - 3] } else { 0.0 };
                    assert!((g.pixels_per_point - ppp).abs() < 0.01);
                    assert_eq!(super::super::settings_paint::native_text_scale_pct(&ctx), text_pct);
                    let row_top = g.body.top() - s.offset + top_pad + g.row_heights[0];
                    let new_point = pos2(g.rows_body.center().x, row_top + g.row_heights[1] * 0.5);
                    assert!(g.rows_body.contains(new_point));
                    assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, edge(new_point, false, 1), 0.02, true).0,
                        [SpDropdownOutcome::Open, SpDropdownOutcome::Open]);
                    assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, vec![], 0.02, false).0,
                        [SpDropdownOutcome::Open]);
                    let point = hit(1, true).0;
                    // A stationary long hold on unchanged geometry also
                    // must not be interpreted as a short row tap.
                    assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, edge(point, true, 5), 0.02, false).0,
                        [SpDropdownOutcome::Open]);
                    assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, vec![], 1.10, false).0,
                        [SpDropdownOutcome::Open]);
                    assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, edge(point, false, 5), 0.02, true).0,
                        [SpDropdownOutcome::Open, SpDropdownOutcome::Open]);
                    assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, vec![], 0.02, false).0,
                        [SpDropdownOutcome::Open]);
                    let away = point - vec2(0.0, 36.0);
                    assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, edge(point, true, 2), 0.02, false).0,
                        [SpDropdownOutcome::Open]);
                    let mut move_events = vec![Event::PointerMoved(away)];
                    if touch { move_events.push(Event::Touch {device_id:egui::TouchDeviceId(1),id:egui::TouchId(2),
                        phase:TouchPhase::Move,pos:away,force:None}); }
                    assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, move_events, 0.02, false).0,
                        [SpDropdownOutcome::Open]);
                    assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, edge(point, false, 2), 0.02, true).0,
                        [SpDropdownOutcome::Open, SpDropdownOutcome::Open]);
                    assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, vec![], 0.02, false).0,
                        [SpDropdownOutcome::Open]);
                    let (p, full) = hit(1, false);
                    if !full {
                        // Intentional independent scroll can leave the focused
                        // row partly visible. The next tap reveals it only.
                        assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, edge(p, true, 4), 0.02, false).0,
                            [SpDropdownOutcome::Open]);
                        assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, edge(p, false, 4), 0.02, true).0,
                            [SpDropdownOutcome::Open, SpDropdownOutcome::Open]);
                        assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, vec![], 0.02, false).0,
                            [SpDropdownOutcome::Open]);
                    }
                    let p = hit(1, true).0;
                    assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, edge(p, true, 3), 0.02, false).0,
                        [SpDropdownOutcome::Open]);
                    assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, edge(p, false, 3), 0.02, true).0,
                        [SpDropdownOutcome::Selected(1), SpDropdownOutcome::Open]);
                    assert_eq!(draw(&small, Some(1), zoom, ppp, text_pct, vec![], 0.02, false).0, [SpDropdownOutcome::Open]);
                    assert_eq!(draw(&[], None, zoom, ppp, text_pct, vec![], 0.02, true).0,
                        [SpDropdownOutcome::Cancelled, SpDropdownOutcome::Open]);
                    assert!(ctx.data(|d| d.get_temp::<PickerState>(id.with("picker-state"))).is_none());
                }
            }
        }
    }

}
